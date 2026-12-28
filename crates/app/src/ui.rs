//! Native desktop views for the lightweight client.
use crate::{
    daemon::{DaemonCommand, DaemonEvent, DaemonHandle, TransferSnapshot},
    diagnostics::{self, DiagnosticReport, Severity},
    tray::{AppTray, TrayAction},
    win32_window,
};
use egui::{
    Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions,
    Vec2, ViewportCommand,
};
use mi_core::{
    AccountRecord, AppConfig, UpdateSource,
    config::TrayOpenMode,
    discovery::DeviceEndpoint,
    paths,
    updater::{self, CheckOutcome, DownloadProgress, DownloadResult, ReleaseInfo},
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

mod account;
pub(crate) mod artwork;
#[cfg(target_os = "linux")]
pub(crate) mod receive_confirm;
mod send;
mod settings;

pub(crate) mod theme;
use theme::{WindowTheme, palette};

const WIN_W: f32 = 748.0;
const WIN_H_LOGIN: f32 = 608.0;
const WIN_H_SETTINGS: f32 = 678.0;
const WIN_H_LAUNCH: f32 = 580.0;
const WIN_H_SEND: f32 = 500.0;
const MAX_AVATAR_BYTES: u64 = 20 * 1024 * 1024;
const DIAG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const SEND_AWAITING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const UPDATE_UP_TO_DATE_DURATION: std::time::Duration = std::time::Duration::from_secs(3);
const UPDATE_ERROR_BANNER_DURATION: std::time::Duration = std::time::Duration::from_secs(4);
pub const UPDATE_WIN_W: f32 = 480.0;
pub const UPDATE_WIN_H: f32 = 546.0;
const GITHUB_REPO_URL: &str = "https://github.com/Aurum807/mi-hyperconnect-lite";
const STAR_PROMPT_THRESHOLD: u32 = 5;
const MAX_UPDATE_PAYLOAD_BYTES: u64 = 256 * 1024;

enum UpdateDownloadMsg {
    Progress(DownloadProgress),
    Done(Result<DownloadResult, String>),
}

pub fn demo_release_info() -> ReleaseInfo {
    ReleaseInfo {
        tag: "v2.5.0".into(),
        version: "2.5.0".into(),
        name: "v2.5.0 示例更新".into(),
        body: "## 更新亮点\n- 新增自动检查更新与国内镜像加速下载\n- 优化局域网与手机个人热点文件传输稳定性\n- 支持用户按需开启高速传输（Wi-Fi 直连）\n\n## 修复内容\n- 修复部分机型在热点场景下发送文件提示连接失败的问题\n- 增强网络接口瞬间波动时的会话容错能力".into(),
        published_at: "2026-12-23".into(),
        html_url: updater::GITHUB_RELEASES_PAGE.into(),
        asset: Some(updater::ReleaseAsset {
            name: updater::expected_asset_name().into(),
            url: format!(
                "{}v2.5.0/{}",
                updater::ALLOWED_DOWNLOAD_PREFIX,
                updater::expected_asset_name()
            ),
            size: 5_600_000,
        }),
        checksums_url: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SendUiMode {
    /// Standalone picker with preselected files.
    ContextMenu,
    /// Launched from Settings / Tray or transitioned after a right-click send completes.
    InApp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Login,
    Settings,
    Launch,
    SendFiles,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsSubPage {
    Main,
    ClipboardSync,
    LanPcTransfer,
}

impl Screen {
    pub fn window_width(self) -> f32 {
        match self {
            Self::SendFiles => 840.0,
            Self::Login | Self::Launch => 480.0,
            Self::Settings => WIN_W,
        }
    }

    pub fn window_height(self) -> f32 {
        match self {
            Screen::Login => WIN_H_LOGIN,
            Screen::Settings => WIN_H_SETTINGS,
            Screen::Launch => WIN_H_LAUNCH,
            Screen::SendFiles => WIN_H_SEND,
        }
    }
}

/// Returns true when the window should use OS-native decorations instead of
/// the borderless custom chrome (either via persisted config or the
/// `MI_HC_NATIVE_TITLEBAR=1` override for Win10 DPI troubleshooting).
pub fn should_use_native_titlebar(config: &AppConfig) -> bool {
    config.native_titlebar
        || std::env::var("MI_HC_NATIVE_TITLEBAR")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Pure helper capping a desired `[width, height]` (egui logical points) to
/// `work_area` so the window never overflows the current monitor at high DPI
/// scaling (e.g. 1080p @ 150%/200%, 768p @ 125%).
///
/// When `native_titlebar` is enabled, reserves extra vertical space (`40pt`)
/// for the OS titlebar and window frame so the inner client area + non-client
/// chrome stays strictly inside `work_area` (P2-M1).
fn clamped_window_size_for_work_area(
    desired: [f32; 2],
    work_area: Option<[f32; 2]>,
    native_titlebar: bool,
) -> [f32; 2] {
    let Some([work_w, work_h]) = work_area else {
        return desired;
    };
    let chrome_h = if native_titlebar { 40.0 } else { 0.0 };
    let usable_h = (work_h - chrome_h).max(320.0);
    let max_w = if work_w >= 384.0 {
        (work_w - 24.0).max(360.0)
    } else {
        work_w.max(300.0)
    };
    let max_h = if usable_h >= 484.0 {
        (usable_h - 24.0).max(460.0)
    } else {
        (usable_h - 16.0).max(320.0)
    };
    [desired[0].min(max_w), desired[1].min(max_h)]
}

/// Cap a desired `[width, height]` (egui logical points) to the primary work
/// area before a window handle exists.
pub fn clamped_window_size(desired: [f32; 2], native_titlebar: bool) -> [f32; 2] {
    clamped_window_size_for_work_area(
        desired,
        win32_window::primary_work_area_logical_size(),
        native_titlebar,
    )
}

pub struct MiApp {
    screen: Screen,
    settings_sub_page: SettingsSubPage,
    config: AppConfig,
    account: Option<AccountRecord>,
    avatar_tex: Option<TextureHandle>,
    avatar_loaded_path: Option<PathBuf>,
    qr_tex: Option<TextureHandle>,
    show_qr_panel: bool,
    qr_status: String,
    session_status: String,
    lan_pc_listening_port: Option<u16>,
    lan_pc_advertising: bool,
    devices: Vec<DeviceEndpoint>,
    refreshing: bool,
    connected_peers: Vec<(std::net::Ipv4Addr, u16)>,
    send_queue: Vec<PathBuf>,
    send_mode: SendUiMode,
    send_awaiting_result: bool,
    send_awaiting_since: Option<std::time::Instant>,
    /// Snapshot of the queue taken when the in-flight send was dispatched.
    /// The success terminal state removes only these entries, so files
    /// appended while sending are never swallowed (FIX_PLAN 2.2).
    sending_files: Vec<PathBuf>,
    send_result_overlay: Option<(bool, String, std::time::Instant)>,
    transfer: Option<TransferSnapshot>,
    logs: VecDeque<String>,
    daemon: Option<DaemonHandle>,
    /// Held when GUI falls back to an in-process daemon so no duplicate daemon
    /// can ever run concurrently with a background daemon (F-M4).
    _in_process_daemon_guard: Option<crate::single_instance::InstanceGuard>,
    /// True when IPC failed AND another daemon already holds the single-instance mutex:
    /// blocks direct config writes, duplicate tray creation, and hide-to-tray (R-F1).
    ipc_blocked: bool,
    preview_mode: bool,
    feature_hub_mode: bool,
    settings_tab: settings::Tab,
    tray: Option<AppTray>,
    tray_state_mode: TrayOpenMode,
    allow_quit: bool,
    daemon_close_requested: bool,
    native_titlebar: bool,
    last_window_w: f32,
    last_window_h: f32,
    last_pixels_per_point: f32,
    last_work_area: Option<[f32; 2]>,
    last_outer_pos: Option<[f32; 2]>,
    pos_dirty_at: Option<std::time::Instant>,
    show_devices_modal: bool,
    show_logs_modal: bool,
    show_diagnostics_modal: bool,
    show_star_prompt: bool,
    /// Set when the Star prompt is closed via its × button: do not pop it
    /// again this session (FIX_PLAN 3.2). In-memory only, not persisted.
    star_prompt_snoozed_this_session: bool,
    /// Last emitted UI-size diagnostic signature, for de-duplication so
    /// identical frames do not spam the log (FIX_PLAN 2.6-5).
    last_ui_size_diag: Option<String>,
    diag_report: Option<DiagnosticReport>,
    diag_rx: Option<std::sync::mpsc::Receiver<DiagnosticReport>>,
    diag_deadline: Option<std::time::Instant>,
    diag_timed_out: bool,
    diag_copied: bool,
    path_text: String,
    device_name_text: String,
    device_name_ime_composing: bool,
    dir_presets: Vec<(&'static str, PathBuf)>,
    dir_exists: bool,
    dir_check_rx: Option<std::sync::mpsc::Receiver<(u64, bool)>>,
    dir_check_gen: u64,
    dir_check_due_at: Option<std::time::Instant>,
    dir_check_started_at: Option<std::time::Instant>,
    theme: WindowTheme,
    window_visible: Arc<AtomicBool>,
    update_checking: bool,
    update_check_manual: bool,
    update_check_rx: Option<std::sync::mpsc::Receiver<Result<CheckOutcome, String>>>,
    update_status_banner: Option<(String, Severity, std::time::Instant)>,
    update_available: Option<ReleaseInfo>,
    #[cfg(windows)]
    firewall_status: Option<(bool, String)>,
    #[cfg(windows)]
    firewall_rx: Option<std::sync::mpsc::Receiver<crate::firewall::FirewallOutcome>>,
}

impl MiApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        initial_screen: Screen,
        preview_step: Option<u8>,
        initial_send_files: Vec<PathBuf>,
        send_mode: SendUiMode,
    ) -> Self {
        let theme = WindowTheme::new(&cc.egui_ctx, config.appearance);
        let preview_mode = preview_step.is_some();
        let mut config = config;
        if preview_mode {
            config.device_name = if cfg!(windows) {
                "Windows PC"
            } else {
                "Linux PC"
            }
            .into();
            config.receive_dir = if cfg!(windows) {
                PathBuf::from(r"C:\Users\Demo\Downloads\MiHyperConnect")
            } else {
                PathBuf::from("/home/demo/Downloads/MiHyperConnect")
            };
            if preview_step == Some(14) {
                config.clipboard_sync_mode = mi_core::ClipboardSyncMode::AllowList;
                config.clipboard_target_peers = vec!["demo1".into()];
            }
        }
        let feature_hub_mode = config.setup_completed && preview_step.is_none();
        let path_text = config.receive_dir.display().to_string();
        let device_name_text = config.device_name.clone();

        let (account, qr_status, session_status, devices) = if preview_mode {
            let demo_acc = AccountRecord {
                id: "demo-pc".into(),
                user_id: "1234567890".into(),
                profile: mi_core::DeviceProfile::Pc,
                region: mi_core::ServiceRegion::Cn,
                label: "小米用户".into(),
                avatar_path: None,
            };
            let demo_dev = vec![
                DeviceEndpoint {
                    local_ip: std::net::Ipv4Addr::new(192, 168, 1, 10),
                    ip: std::net::Ipv4Addr::new(192, 168, 1, 24),
                    port: 51888,
                    name: "Xiaomi 17 Pro".into(),
                    device_type: 1,
                    instance: "demo1".into(),
                },
                DeviceEndpoint {
                    local_ip: std::net::Ipv4Addr::new(192, 168, 1, 10),
                    ip: std::net::Ipv4Addr::new(192, 168, 1, 25),
                    port: 51888,
                    name: "Xiaomi Pad".into(),
                    device_type: 2,
                    instance: "demo2".into(),
                },
            ];
            (
                Some(demo_acc),
                "扫码登录已就绪".into(),
                "已就绪 · 在线 2 台设备".into(),
                demo_dev,
            )
        } else {
            (
                None,
                "请使用手机或平板扫码登录".into(),
                "等待启动".into(),
                Vec::new(),
            )
        };

        let window_visible = Arc::new(AtomicBool::new(true));
        let (daemon, tray, in_process_daemon_guard, ipc_fallback_err) = if preview_mode {
            (None, None, None, None)
        } else {
            match crate::ipc::ensure_daemon_and_connect(
                cc.egui_ctx.clone(),
                initial_screen == Screen::SendFiles,
            ) {
                Ok(h) => {
                    if config.setup_completed {
                        let _ = h.send_reliable(
                            DaemonCommand::StartService,
                            std::time::Duration::from_millis(250),
                        );
                    }
                    // Remote daemon owns the system tray icon (avoids duplicate icons!).
                    (Some(h), None, None, None)
                }
                Err(e) => {
                    // Hold the same lock as --daemon for the full lifetime of the fallback.
                    if let Some(daemon_guard) = crate::single_instance::acquire_daemon() {
                        tracing::warn!("IPC unavailable, falling back to in-process daemon: {e:#}");
                        let popup_tx = crate::popup_win32::spawn_popup_thread(config.appearance);
                        let popup_sink = popup_tx.clone();
                        let confirm_fn = crate::popup_win32::make_confirm_offer_fn(popup_tx);
                        // Non-primary fallback: skip destructive P2P/partial startup cleanup,
                        // but still forward transfer & clipboard popups like `main.rs` (M-26).
                        let h = crate::daemon::spawn_daemon_with_sink(
                            config.clone(),
                            crate::daemon::Startup::Embedded,
                            move |ev: &DaemonEvent| match ev {
                                DaemonEvent::AppearanceChanged(mode) => {
                                    popup_sink.set_appearance(*mode)
                                }
                                DaemonEvent::TransferUpdated(snap) => {
                                    if snap.as_ref().is_none_or(|s| s.show_popup) {
                                        let _ = popup_sink.send(
                                            crate::popup_win32::PopupUpdate::Transfer(snap.clone()),
                                        );
                                    }
                                }
                                DaemonEvent::ClipboardToast {
                                    direction,
                                    preview,
                                    kind,
                                    meta,
                                    thumb_path,
                                } => {
                                    let _ = popup_sink.send(
                                        crate::popup_win32::PopupUpdate::Clipboard(
                                            crate::popup_win32::ClipboardToastPayload {
                                                direction: direction.clone(),
                                                preview: preview.clone(),
                                                kind: kind.clone(),
                                                meta: meta.clone(),
                                                thumb_path: thumb_path.clone(),
                                            },
                                        ),
                                    );
                                }
                                _ => {}
                            },
                            Some((cc.egui_ctx.clone(), window_visible.clone())),
                            Some(confirm_fn),
                        );
                        if config.setup_completed {
                            let _ = h.send_reliable(
                                DaemonCommand::StartService,
                                std::time::Duration::from_millis(250),
                            );
                        }
                        let tr = if config.show_tray_icon {
                            let ctx_wake = cc.egui_ctx.clone();
                            AppTray::new(
                                Arc::new(move || ctx_wake.request_repaint()),
                                config.tray_open_mode,
                            )
                            .ok()
                        } else {
                            None
                        };
                        (Some(h), tr, Some(daemon_guard), None)
                    } else {
                        let msg = format!(
                            "后台服务正在运行，但无法连接（{e}）。请从托盘重新打开窗口，或重启小米互联轻量版。"
                        );
                        tracing::error!("{msg}");
                        (None, None, None, Some(msg))
                    }
                }
            }
        };
        let ipc_blocked = ipc_fallback_err.is_some();
        let dir_presets = build_dir_presets();
        let (dir_exists, dir_check_rx, dir_check_gen, dir_check_started_at) =
            if preview_mode || ipc_blocked {
                (true, None, 0, None)
            } else {
                let (tx, rx) = std::sync::mpsc::channel();
                let path = config.receive_dir.clone();
                let ctx_wake = cc.egui_ctx.clone();
                let started = std::thread::Builder::new()
                    .name("mi-dir-check".into())
                    .spawn(move || {
                        let exists = path.exists();
                        let _ = tx.send((1u64, exists));
                        ctx_wake.request_repaint();
                    })
                    .ok();
                if started.is_some() {
                    (false, Some(rx), 1, Some(std::time::Instant::now()))
                } else {
                    (false, None, 1, None)
                }
            };

        let connected_peers = if preview_mode {
            vec![
                (std::net::Ipv4Addr::new(192, 168, 1, 24), 51888),
                (std::net::Ipv4Addr::new(192, 168, 1, 25), 51888),
            ]
        } else {
            Vec::new()
        };

        let tray_state_mode = config.tray_open_mode;
        let native_titlebar = should_use_native_titlebar(&config);
        let [initial_w, initial_h] = clamped_window_size(
            [
                initial_screen.window_width(),
                initial_screen.window_height(),
            ],
            native_titlebar,
        );
        let initial_ppp = cc.egui_ctx.pixels_per_point();
        let mut app = Self {
            screen: initial_screen,
            settings_sub_page: match preview_step {
                Some(14) => SettingsSubPage::ClipboardSync,
                Some(15) => SettingsSubPage::LanPcTransfer,
                _ => SettingsSubPage::Main,
            },
            config,
            account,
            avatar_tex: None,
            avatar_loaded_path: None,
            qr_tex: None,
            show_qr_panel: preview_step == Some(11),
            qr_status,
            session_status: ipc_fallback_err.clone().unwrap_or(session_status),
            lan_pc_listening_port: None,
            lan_pc_advertising: false,
            devices,
            refreshing: false,
            connected_peers,
            send_queue: initial_send_files,
            send_mode,
            send_awaiting_result: false,
            send_awaiting_since: None,
            sending_files: Vec::new(),
            send_result_overlay: None,
            transfer: None,
            logs: {
                let mut logs = VecDeque::from([format!(
                    "小米互联轻量版 v{}（纯 Rust 原生协议）已启动",
                    env!("CARGO_PKG_VERSION")
                )]);
                if let Some(err) = ipc_fallback_err {
                    logs.push_back(err);
                }
                logs
            },
            daemon,
            _in_process_daemon_guard: in_process_daemon_guard,
            ipc_blocked,
            preview_mode,
            feature_hub_mode: feature_hub_mode || matches!(preview_step, Some(4 | 10 | 12..=15)),
            settings_tab: match preview_step {
                Some(12) => settings::Tab::General,
                Some(13) => settings::Tab::About,
                _ => settings::Tab::Connect,
            },
            tray,
            tray_state_mode,
            allow_quit: false,
            daemon_close_requested: false,
            native_titlebar,
            last_window_w: initial_w,
            last_window_h: initial_h,
            last_pixels_per_point: initial_ppp,
            last_work_area: win32_window::primary_work_area_logical_size(),
            last_outer_pos: None,
            pos_dirty_at: None,
            show_devices_modal: false,
            show_logs_modal: false,
            show_diagnostics_modal: preview_step == Some(4),
            show_star_prompt: matches!(preview_step, Some(8 | 9)),
            star_prompt_snoozed_this_session: false,
            last_ui_size_diag: None,
            diag_report: (preview_step == Some(4)).then(diagnostics::demo_report),
            diag_rx: None,
            diag_deadline: None,
            diag_timed_out: false,
            diag_copied: false,
            path_text,
            device_name_text,
            device_name_ime_composing: false,
            dir_presets,
            dir_exists,
            dir_check_rx,
            dir_check_gen,
            dir_check_due_at: None,
            dir_check_started_at,
            theme,
            window_visible,
            update_checking: false,
            update_check_manual: false,
            update_check_rx: None,
            update_status_banner: None,
            update_available: None,
            #[cfg(windows)]
            firewall_status: None,
            #[cfg(windows)]
            firewall_rx: None,
        };
        if initial_screen == Screen::SendFiles {
            app.refresh_devices();
        } else if !preview_mode && !ipc_blocked {
            app.start_update_check(&cc.egui_ctx, false);
        }
        app
    }

    fn apply_clamped_window_size(
        &mut self,
        ctx: &egui::Context,
        desired: [f32; 2],
        work_area: Option<[f32; 2]>,
    ) {
        let [w, h] = clamped_window_size_for_work_area(desired, work_area, self.native_titlebar);
        if (self.last_window_w - w).abs() > 1.0 || (self.last_window_h - h).abs() > 1.0 {
            self.last_window_w = w;
            self.last_window_h = h;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(w, h)));
        }
    }

    fn sync_dpi_window_size(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let work_area = win32_window::window_work_area_logical_size(frame);
        let work_area_changed = match (self.last_work_area, work_area) {
            (Some(a), Some(b)) => (a[0] - b[0]).abs() > 1.0 || (a[1] - b[1]).abs() > 1.0,
            (None, Some(_)) => true,
            _ => false,
        };
        if work_area.is_some() {
            self.last_work_area = work_area;
        }
        let ppp = ctx.pixels_per_point();
        if (ppp - self.last_pixels_per_point).abs() <= 0.01 && !work_area_changed {
            return;
        }
        self.last_pixels_per_point = ppp;
        let desired = [self.screen.window_width(), self.screen.window_height()];
        self.apply_clamped_window_size(ctx, desired, work_area);
    }

    fn refresh_devices(&self) {
        if !self.refreshing
            && let Some(daemon) = &self.daemon
        {
            let _ = daemon.tx.try_send(DaemonCommand::RefreshDevices);
        }
    }

    fn navigate(&mut self, ctx: &egui::Context, next: Screen, hub_mode: bool) {
        if next == Screen::SendFiles {
            self.refresh_devices();
        }
        self.screen = next;
        ctx.request_repaint();
        self.settings_sub_page = SettingsSubPage::Main;
        self.feature_hub_mode = hub_mode;
        self.show_devices_modal = false;
        self.show_logs_modal = false;
        self.show_diagnostics_modal = false;
        let desired = [self.screen.window_width(), self.screen.window_height()];
        self.apply_clamped_window_size(ctx, desired, self.last_work_area);
    }

    fn record_window_pos(&mut self, ctx: &egui::Context) {
        if self.preview_mode || self.ipc_blocked {
            return;
        }
        if let Some(rect) = ctx.input(|i| i.viewport().outer_rect) {
            // Convert host-monitor egui logical points -> physical pixels -> system-DPI
            // logical points so saved positions share the exact coordinate space used by
            // `clamp_pos_to_virtual_screen` and winit `with_position` on mixed-DPI setups (FA-H2).
            let host_ppp = ctx.pixels_per_point();
            let sys_scale = win32_window::system_dpi_scale();
            let ratio =
                if cfg!(windows) && host_ppp.is_finite() && host_ppp > 0.0 && sys_scale > 0.0 {
                    host_ppp / sys_scale
                } else {
                    1.0
                };
            let p = [rect.min.x * ratio, rect.min.y * ratio];
            if !p[0].is_finite() || !p[1].is_finite() {
                return;
            }
            let moved = self
                .last_outer_pos
                .is_none_or(|prev| (prev[0] - p[0]).abs() > 1.5 || (prev[1] - p[1]).abs() > 1.5);
            if moved {
                self.last_outer_pos = Some(p);
                if self.screen == Screen::SendFiles {
                    self.config.send_window_pos = Some(p);
                } else {
                    self.config.settings_window_pos = Some(p);
                }
                self.pos_dirty_at = Some(std::time::Instant::now());
            }
        }
    }

    fn persist_window_pos_sync(&mut self, ctx: &egui::Context) {
        if self.preview_mode || self.ipc_blocked {
            return;
        }
        self.record_window_pos(ctx);
        if self.pos_dirty_at.take().is_some()
            && let Some(pos) = self.last_outer_pos
        {
            let is_send = self.screen == Screen::SendFiles;
            if let Some(d) = &self.daemon
                && !d.send_reliable(
                    DaemonCommand::UpdateWindowPos { is_send, pos },
                    std::time::Duration::from_millis(250),
                )
            {
                tracing::warn!(
                    "UpdateWindowPos IPC enqueue timed out; persisting directly to disk"
                );
                let _ = AppConfig::save_window_pos(is_send, pos);
            }
        }
    }

    fn start_diagnostics(&mut self, ctx: &egui::Context) {
        if self.preview_mode {
            self.diag_report = Some(diagnostics::demo_report());
            return;
        }
        if self.diag_rx.is_some() {
            return;
        }
        self.diag_report = None;
        self.diag_copied = false;
        self.diag_timed_out = false;
        let cfg = self.config.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_wake = ctx.clone();
        match std::thread::Builder::new()
            .name("mi-diagnostics".into())
            .spawn(move || {
                let report = diagnostics::run_diagnostics(&cfg);
                let _ = tx.send(report);
                ctx_wake.request_repaint();
            }) {
            Ok(_) => {
                self.diag_rx = Some(rx);
                self.diag_deadline = Some(std::time::Instant::now() + DIAG_TIMEOUT);
            }
            Err(err) => {
                self.diag_deadline = None;
                tracing::warn!("failed to spawn diagnostics thread: {err}");
            }
        }
    }

    fn poll_diagnostics(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.diag_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(report) => {
                self.diag_report = Some(report);
                self.diag_rx = None;
                self.diag_deadline = None;
                self.diag_timed_out = false;
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if self
                    .diag_deadline
                    .is_some_and(|d| std::time::Instant::now() >= d)
                {
                    tracing::warn!("diagnostics timed out after {}s", DIAG_TIMEOUT.as_secs());
                    self.diag_rx = None;
                    self.diag_deadline = None;
                    self.diag_timed_out = true;
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.diag_rx = None;
                self.diag_deadline = None;
            }
        }
    }

    fn spawn_dir_exists_check(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.preview_mode {
            return;
        }
        self.dir_check_gen = self.dir_check_gen.wrapping_add(1);
        let check_gen = self.dir_check_gen;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_wake = ctx.clone();
        if std::thread::Builder::new()
            .name("mi-dir-check".into())
            .spawn(move || {
                let exists = path.exists();
                let _ = tx.send((check_gen, exists));
                ctx_wake.request_repaint();
            })
            .is_ok()
        {
            self.dir_check_rx = Some(rx);
            self.dir_check_started_at = Some(std::time::Instant::now());
        }
    }

    fn schedule_dir_exists_check(&mut self, ctx: &egui::Context, delay_ms: u64) {
        if self.preview_mode {
            return;
        }
        if delay_ms == 0 {
            self.dir_check_due_at = None;
            let path = self.config.receive_dir.clone();
            self.spawn_dir_exists_check(ctx, path);
        } else {
            self.dir_check_due_at =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(delay_ms));
            ctx.request_repaint_after(std::time::Duration::from_millis(delay_ms));
        }
    }

    fn poll_dir_exists_check(&mut self, ctx: &egui::Context) {
        if let Some(due) = self.dir_check_due_at {
            if std::time::Instant::now() >= due {
                self.dir_check_due_at = None;
                let path = self.config.receive_dir.clone();
                self.spawn_dir_exists_check(ctx, path);
            } else {
                let wait = due.saturating_duration_since(std::time::Instant::now());
                ctx.request_repaint_after(wait);
            }
        }
        let Some(rx) = self.dir_check_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((check_gen, exists)) => {
                if check_gen == self.dir_check_gen {
                    self.dir_exists = exists;
                    self.dir_check_rx = None;
                    self.dir_check_started_at = None;
                    ctx.request_repaint();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if self
                    .dir_check_started_at
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10))
                {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.dir_check_rx = None;
                self.dir_check_started_at = None;
            }
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let Some(daemon) = &self.daemon else {
            return;
        };
        let mut pending_avatar: Option<PathBuf> = None;
        let mut daemon_disconnected = false;
        loop {
            let ev = match daemon.rx.try_recv() {
                Ok(ev) => ev,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    daemon_disconnected = true;
                    break;
                }
            };
            match ev {
                DaemonEvent::AccountUpdated(rec) => {
                    pending_avatar = rec.as_ref().and_then(|r| r.avatar_path.clone());
                    let account_changed = self.account.as_ref().map(|a| a.id.as_str())
                        != rec.as_ref().map(|a| a.id.as_str());
                    if account_changed {
                        handle_account_updated_send_state(
                            &mut self.send_awaiting_result,
                            &mut self.send_awaiting_since,
                        );
                    }
                    if rec.is_some() {
                        self.show_qr_panel = false;
                        // Release QR texture immediately after login (fixes AUDIT 1.3).
                        self.qr_tex = None;
                    }
                    self.account = rec;
                }
                DaemonEvent::QrReady { png_bytes } => {
                    if let Ok(img) = mi_core::common::decode_image_limited(&png_bytes) {
                        let rgba = img.to_rgba8();
                        let size = [rgba.width() as usize, rgba.height() as usize];
                        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                        self.qr_tex =
                            Some(ctx.load_texture("xiaomi-qr", color, TextureOptions::LINEAR));
                    }
                }
                DaemonEvent::QrStatus(s) => self.qr_status = s,
                DaemonEvent::DevicesUpdated(list) => self.devices = list,
                DaemonEvent::DiscoveryRefreshing(active) => self.refreshing = active,
                DaemonEvent::AppearanceChanged(mode) => {
                    if self.config.appearance != mode {
                        self.config.appearance = mode;
                        self.theme.select(ctx, mode);
                    }
                }
                DaemonEvent::ConnectedPeersUpdated(keys) => self.connected_peers = keys,
                DaemonEvent::AppendSendFiles(paths) => {
                    // External appends (e.g. Explorer right-click) are kept
                    // even while a send is in flight: the success terminal
                    // state only removes the `sending_files` snapshot, so
                    // these additions cannot be swallowed (FIX_PLAN 2.2).
                    if self.screen == Screen::SendFiles {
                        for p in paths {
                            if !self.send_queue.contains(&p) {
                                self.send_queue.push(p);
                            }
                        }
                    }
                }
                DaemonEvent::SessionState(s) => self.session_status = s,
                DaemonEvent::TransferUpdated(t) => {
                    if let Some(ref tr) = t {
                        let now = std::time::Instant::now();
                        if self.send_awaiting_result && !tr.done && tr.direction.starts_with("发送")
                        {
                            self.send_awaiting_since = Some(now);
                        }
                        if handle_terminal_send_transfer(
                            tr,
                            self.screen == Screen::SendFiles,
                            &mut self.send_awaiting_result,
                            &mut self.send_awaiting_since,
                            &mut self.send_queue,
                            &mut self.sending_files,
                            &mut self.send_result_overlay,
                            now,
                        ) {
                            if !tr.failed
                                && !self.preview_mode
                                && let Ok((count, dismissed)) = AppConfig::record_send_success()
                            {
                                self.config.send_success_count = count;
                                self.config.star_prompt_dismissed = dismissed;
                                if count >= STAR_PROMPT_THRESHOLD
                                    && !dismissed
                                    && !self.star_prompt_snoozed_this_session
                                {
                                    self.show_star_prompt = true;
                                }
                            }
                            ctx.request_repaint_after(std::time::Duration::from_millis(80));
                        }
                    }
                    self.transfer = t;
                }
                DaemonEvent::ClipboardToast { .. } => {}
                DaemonEvent::LanPcStatus {
                    listening_port,
                    advertising,
                } => {
                    self.lan_pc_listening_port = listening_port;
                    self.lan_pc_advertising = advertising;
                }
                DaemonEvent::Log(line) => {
                    self.logs.push_back(line);
                    while self.logs.len() > 120 {
                        self.logs.pop_front();
                    }
                }
            }
        }
        if daemon_disconnected {
            if self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc)
                && !self.preview_mode
                && !self.daemon_close_requested
            {
                tracing::info!("daemon IPC disconnected; closing idle GUI window");
                self.daemon_close_requested = true;
                self.ipc_blocked = true;
                self.allow_quit = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            if handle_send_channel_disconnected(
                &mut self.send_awaiting_result,
                &mut self.send_awaiting_since,
                &mut self.send_result_overlay,
                std::time::Instant::now(),
            ) {
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
            }
        }
        if let Some(path) = pending_avatar
            && self.avatar_loaded_path.as_ref() != Some(&path)
            && let Ok(bytes) = read_file_capped(&path, MAX_AVATAR_BYTES)
            && let Ok(img) = mi_core::common::decode_image_limited(&bytes)
        {
            let masked = make_circular_rgba(&img, 152);
            let color = egui::ColorImage::from_rgba_unmultiplied([152, 152], &masked);
            self.avatar_tex =
                Some(ctx.load_texture("xiaomi-avatar", color, TextureOptions::LINEAR));
            self.avatar_loaded_path = Some(path);
        }
    }

    fn save_config(&mut self, ctx: &egui::Context) {
        // Only a connected daemon or the lock-owning fallback may persist settings.
        if self.preview_mode || self.ipc_blocked {
            return;
        }
        self.schedule_dir_exists_check(ctx, 0);
        let Some(d) = &self.daemon else { return };
        if !d.send_reliable(
            DaemonCommand::UpdateConfig(self.config.clone()),
            std::time::Duration::from_millis(250),
        ) {
            self.logs
                .push_back("保存设置指令未能入队（IPC 通道繁忙或已断开），请重试。".into());
        }
        if !d.is_remote_ipc {
            if self.tray.is_none() && self.config.show_tray_icon {
                self.tray_state_mode = self.config.tray_open_mode;
                let ctx_wake = ctx.clone();
                self.tray = AppTray::new(
                    Arc::new(move || ctx_wake.request_repaint()),
                    self.config.tray_open_mode,
                )
                .ok();
            } else if let Some(tray) = &mut self.tray {
                if self.tray_state_mode != self.config.tray_open_mode {
                    self.tray_state_mode = self.config.tray_open_mode;
                    tray.set_mode(self.config.tray_open_mode);
                }
                tray.set_visible(self.config.show_tray_icon);
            }
        }
    }

    fn close_or_hide(&mut self, ctx: &egui::Context) {
        self.persist_window_pos_sync(ctx);
        let is_remote = self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc);
        if is_remote || self.ipc_blocked {
            // Drain recently queued UpdateConfig / StartService commands before
            // exiting the GUI process so settings are never dropped (H-05).
            if let Some(d) = &self.daemon {
                d.flush_pending_before_exit(std::time::Duration::from_millis(300));
            }
            // Exit GUI child process cleanly so OpenGL/CJK font/textures return to 0 MB!
            self.allow_quit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if self.config.setup_completed
            && self.config.show_tray_icon
            && self.tray.is_some()
            && !self.allow_quit
        {
            self.window_visible
                .store(false, std::sync::atomic::Ordering::Release);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        } else {
            self.allow_quit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        let colors = theme::colors_for(ctx.theme());
        let star_modal_visible = self.show_star_prompt && self.send_result_overlay.is_none();
        if self.show_devices_modal
            || self.show_logs_modal
            || self.show_diagnostics_modal
            || star_modal_visible
        {
            egui::Area::new(egui::Id::new("modal_scrim"))
                .fixed_pos(Pos2::ZERO)
                .order(egui::Order::Middle)
                .interactable(true)
                .show(ctx, |ui| {
                    let rect = ctx.screen_rect();
                    ui.allocate_exact_size(rect.size(), Sense::click());
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(14), colors.scrim);
                });
        }
        if self.show_devices_modal {
            let mut open = true;
            egui::Window::new("局域网设备")
                .open(&mut open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(372.0, 260.0))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&self.session_status)
                                .size(12.0)
                                .color(colors.muted),
                        );
                        let label = if self.refreshing {
                            "扫描中…"
                        } else {
                            "刷新扫描"
                        };
                        if soft_button(ui, label, Vec2::new(76.0, 26.0)).clicked() {
                            self.refresh_devices();
                        }
                    });
                    ui.separator();
                    // BLE placeholders are send targets, not LAN ConnectDevice endpoints.
                    let lan_devices: Vec<_> = self
                        .devices
                        .iter()
                        .filter(|ep| !ep.instance.starts_with("ble:"))
                        .cloned()
                        .collect();
                    if lan_devices.is_empty() {
                        ui.label(
                            RichText::new(
                                "暂未发现设备，请确保与手机/平板同一局域网并登录同一小米账号。",
                            )
                            .size(12.0)
                            .color(colors.muted),
                        );
                    } else {
                        for ep in lan_devices {
                            let is_conn = self.connected_peers.contains(&(ep.ip, ep.port));
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "● {} ({})",
                                        ep.name,
                                        if is_conn { "已连接" } else { "已发现" }
                                    ))
                                    .size(12.5)
                                    .color(if is_conn {
                                        colors.success
                                    } else {
                                        colors.primary
                                    }),
                                );
                                if soft_button(ui, "连接", Vec2::new(48.0, 24.0)).clicked()
                                    && let Some(d) = &self.daemon
                                {
                                    let _ = d.tx.try_send(DaemonCommand::ConnectDevice(ep.clone()));
                                }
                                if soft_button(ui, "发送文件", Vec2::new(66.0, 24.0)).clicked()
                                {
                                    self.show_devices_modal = false;
                                    self.send_mode = SendUiMode::InApp;
                                    self.navigate(ctx, Screen::SendFiles, true);
                                }
                            });
                        }
                    }
                    if let Some(tr) = &self.transfer {
                        ui.separator();
                        let ratio =
                            (tr.transferred as f32 / tr.total.max(1) as f32).clamp(0.0, 1.0);
                        ui.label(
                            RichText::new(format!("{} · {}", tr.status, tr.filename))
                                .size(12.0)
                                .color(if tr.failed {
                                    colors.error
                                } else {
                                    colors.primary
                                }),
                        );
                        ui.add(egui::ProgressBar::new(ratio).fill(if tr.failed {
                            colors.error
                        } else {
                            colors.link
                        }));
                        if tr.failed
                            && soft_button(ui, "解析日志定位原因", Vec2::new(124.0, 26.0)).clicked()
                        {
                            self.show_devices_modal = false;
                            self.start_diagnostics(ctx);
                            self.show_diagnostics_modal = true;
                        }
                    }
                });
            if !open {
                self.show_devices_modal = false;
            }
        }
        if self.show_logs_modal {
            let mut open = true;
            egui::Window::new("运行日志")
                .open(&mut open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(388.0, 290.0))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(206.0)
                        .show(ui, |ui| {
                            for line in self.logs.iter().rev() {
                                ui.label(RichText::new(line).size(11.5).color(colors.secondary));
                            }
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if soft_button(ui, "解析日志", Vec2::new(84.0, 26.0)).clicked() {
                            self.show_logs_modal = false;
                            self.start_diagnostics(ctx);
                            self.show_diagnostics_modal = true;
                        }
                        if ui.link("打开日志目录").clicked() && !self.preview_mode {
                            let _ = std::fs::create_dir_all(paths::logs_dir());
                            let _ = open::that(paths::logs_dir());
                        }
                    });
                });
            if !open {
                self.show_logs_modal = false;
            }
        }
        if self.show_diagnostics_modal {
            let mut open = true;
            let modal_size = Vec2::new(
                (ctx.screen_rect().width() - 52.0).clamp(260.0, 448.0),
                (ctx.screen_rect().height() - 76.0).clamp(204.0, 436.0),
            );
            let report_height = (ctx.screen_rect().height() - 248.0).clamp(85.0, 266.0);
            egui::Window::new("日志诊断与反馈")
                .open(&mut open)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(modal_size)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let mut reanalyze = false;
                    let mut copy_md: Option<String> = None;
                    if self.diag_report.is_none() {
                        ui.add_space(120.0);
                        ui.vertical_centered(|ui| {
                            if self.diag_rx.is_some() {
                                ui.add(egui::Spinner::new().size(24.0).color(colors.link));
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("正在后台分析日志与网络环境，请稍候…")
                                        .size(12.5)
                                        .color(colors.secondary),
                                );
                            } else {
                                let msg = if self.diag_timed_out {
                                    "日志诊断超时（15 秒），请点击重试。"
                                } else {
                                    "未能生成诊断报告，请重试。"
                                };
                                ui.label(RichText::new(msg).size(12.5).color(colors.secondary));
                                ui.add_space(10.0);
                                if soft_button(ui, "重新解析", Vec2::new(88.0, 28.0)).clicked() {
                                    reanalyze = true;
                                }
                            }
                        });
                    }
                    if let Some(report) = &self.diag_report {
                        let (badge_bg, badge_fg) = match report.overall {
                            Severity::Ok => (colors.success_bg, colors.success),
                            Severity::Warn => (colors.warning_bg, colors.warning),
                            Severity::Error => (colors.error_bg, colors.error),
                        };
                        ui.horizontal(|ui| {
                            Frame::new()
                                .fill(badge_bg)
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(10, 4))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(report.overall_label())
                                            .size(12.0)
                                            .strong()
                                            .color(badge_fg),
                                    );
                                });
                            ui.label(
                                RichText::new(format!(
                                    "扫描 {} 行 · {} KB",
                                    report.stats.lines_scanned,
                                    report.log_size_bytes / 1024
                                ))
                                .size(11.5)
                                .color(colors.muted),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if soft_button(ui, "重新解析", Vec2::new(72.0, 26.0)).clicked() {
                                    reanalyze = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "发现设备 {} · 建连 {} · 成功 {} · 失败 {} · 36018: {} · 超时 {}",
                                report.stats.discovered_events,
                                report.stats.sessions_connected,
                                report.stats.transfers_completed,
                                report.stats.transfers_failed,
                                report.stats.code_36018_count,
                                report.stats.tcp_timeout_count,
                            ))
                            .size(11.0)
                            .color(colors.secondary),
                        );
                        ui.separator();
                        egui::ScrollArea::vertical().max_height(report_height).show(ui, |ui| {
                            if report.issues.is_empty() {
                                Frame::new()
                                    .fill(colors.success_bg)
                                    .stroke(Stroke::new(1.0_f32, colors.success_border))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new("近期日志未检测到典型传输错误。")
                                                .size(12.5)
                                                .strong()
                                                .color(colors.success),
                                        );
                                        ui.label(
                                            RichText::new("如刚刚传输失败，请先复现一次后点击右上角「重新解析」。")
                                                .size(11.5)
                                                .color(colors.secondary),
                                        );
                                    });
                            } else {
                                for issue in &report.issues {
                                    let (bg, border, title_fg) = match issue.severity {
                                        Severity::Error => (
                                            colors.error_bg,
                                            colors.error_border,
                                            colors.error,
                                        ),
                                        Severity::Warn => (
                                            colors.warning_bg,
                                            colors.warning_border,
                                            colors.warning,
                                        ),
                                        Severity::Ok => (colors.success_bg, colors.success_border, colors.success),
                                    };
                                    Frame::new()
                                        .fill(bg)
                                        .stroke(Stroke::new(1.0_f32, border))
                                        .corner_radius(CornerRadius::same(12))
                                        .inner_margin(Margin::same(10))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}（{}次）",
                                                    issue.title, issue.count
                                                ))
                                                .size(12.0)
                                                .strong()
                                                .color(title_fg),
                                            );
                                            if !issue.evidence.is_empty() {
                                                ui.label(
                                                    RichText::new(diagnostics::redact_sensitive(&issue.evidence))
                                                        .size(10.5)
                                                        .color(colors.muted),
                                                );
                                            }
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new(format!("原因：{}", issue.cause))
                                                    .size(11.0)
                                                    .color(colors.primary),
                                            );
                                            ui.label(
                                                RichText::new(format!("建议：{}", issue.suggestion))
                                                    .size(11.0)
                                                    .color(colors.secondary),
                                            );
                                        });
                                    ui.add_space(6.0);
                                }
                            }
                            if !report.env_notes.is_empty() {
                                ui.add_space(2.0);
                                Frame::new()
                                    .fill(colors.card)
                                    .stroke(Stroke::new(1.0_f32, colors.border))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(Margin::same(9))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new("环境检查").size(11.5).strong().color(colors.primary),
                                        );
                                        for note in &report.env_notes {
                                            ui.label(
                                                RichText::new(format!("• {}", diagnostics::redact_sensitive(note)))
                                                    .size(11.0)
                                                    .color(colors.secondary),
                                            );
                                        }
                                    });
                            }
                        });
                        ui.separator();
                        ui.horizontal(|ui| {
                            let label = if self.diag_copied {
                                "已复制报告"
                            } else {
                                "复制反馈报告"
                            };
                            if soft_button(ui, label, Vec2::new(108.0, 28.0)).clicked() {
                                copy_md = Some(report.to_feedback_markdown());
                            }
                            if soft_button(ui, "打开日志目录", Vec2::new(96.0, 28.0)).clicked() && !self.preview_mode {
                                let _ = std::fs::create_dir_all(paths::logs_dir());
                                let _ = open::that(paths::logs_dir());
                            }
                            if ui.link("邮件反馈").clicked() && !self.preview_mode {
                                let _ = open::that(format!(
                                    "mailto:lizijin542@gmail.com?subject=MiHyperConnect%20v{}%20Feedback",
                                    env!("CARGO_PKG_VERSION")
                                ));
                            }
                        });
                    }
                    if reanalyze {
                        self.start_diagnostics(ctx);
                    }
                    if let Some(md) = copy_md {
                        ctx.copy_text(md);
                        self.diag_copied = true;
                    }
                });
            if !open {
                self.show_diagnostics_modal = false;
            }
        }
        if star_modal_visible {
            let mut open_repo = false;
            let mut dismiss = false;
            let mut snooze = false;
            egui::Window::new("star_prompt_modal")
                .title_bar(false)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(340.0, 196.0))
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .frame(
                    Frame::new()
                        .fill(colors.window)
                        .stroke(Stroke::new(1.0_f32, colors.border))
                        .corner_radius(CornerRadius::same(16))
                        .inner_margin(Margin::same(20)),
                )
                .show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let w = ui.available_width();
                    // × in the top-right corner: closes without persisting
                    // `star_prompt_dismissed`, but snoozes the prompt for
                    // the rest of this session (FIX_PLAN 3.2).
                    let close_rect = Rect::from_min_size(
                        Pos2::new(ui.max_rect().right() - 24.0, ui.max_rect().top()),
                        Vec2::splat(24.0),
                    );
                    let close_resp = ui
                        .interact(close_rect, ui.id().with("star_prompt_close"), Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    artwork::glyph(ui,"x",close_rect.center(),16.0,if close_resp.hovered() {colors.primary} else {colors.muted},"×");
                    if close_resp.clicked() {
                        snooze = true;
                    }
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("如果觉得好用，就点一个 Star")
                                .size(16.0)
                                .strong()
                                .color(colors.primary),
                        );
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(format!(
                                "您已成功发送 {} 次文件！\n开源不易，前往 GitHub 点亮 Star 是最大的鼓励。",
                                self.config.send_success_count.max(STAR_PROMPT_THRESHOLD)
                            ))
                            .size(12.0)
                            .color(colors.secondary),
                        );
                    });
                    ui.add_space(20.0);
                    if primary_button(ui, "点 Star", w, 38.0).clicked() {
                        open_repo = true;
                        dismiss = true;
                    }
                    ui.add_space(10.0);
                    if soft_button(ui, "知道了", Vec2::new(w, 36.0)).clicked() {
                        dismiss = true;
                    }
                });
            if open_repo && !self.preview_mode {
                let _ = open::that(GITHUB_REPO_URL);
            }
            if snooze {
                self.show_star_prompt = false;
                self.star_prompt_snoozed_this_session = true;
            }
            if dismiss {
                self.show_star_prompt = false;
                self.config.star_prompt_dismissed = true;
                if !self.preview_mode {
                    let _ = AppConfig::dismiss_star_prompt();
                }
            }
        }
    }

    fn push_log(&mut self, line: String) {
        self.logs.push_back(line);
        while self.logs.len() > 120 {
            self.logs.pop_front();
        }
    }

    fn start_update_check(&mut self, ctx: &egui::Context, manual: bool) {
        if self.preview_mode {
            self.update_status_banner = Some((
                "预览模式不检查更新".into(),
                Severity::Ok,
                std::time::Instant::now() + UPDATE_UP_TO_DATE_DURATION,
            ));
            return;
        }
        if self.update_checking {
            if manual {
                self.update_check_manual = true;
            }
            return;
        }
        self.update_checking = true;
        self.update_check_manual = manual;
        if manual {
            self.update_status_banner = None;
            // Pick up any download-source change saved from the standalone Update window.
            self.config.update_source = AppConfig::load().update_source;
        }
        let source = self.config.update_source;
        let current = env!("CARGO_PKG_VERSION").to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        self.update_check_rx = Some(rx);
        let ctx_wake = ctx.clone();
        if std::thread::Builder::new()
            .name("mi-update-check".into())
            .spawn(move || {
                let res = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt
                        .block_on(updater::check_for_updates(&current, source))
                        .map_err(|e| format!("{e:#}")),
                    Err(e) => Err(format!("创建异步运行时失败：{e}")),
                };
                let _ = tx.send(res);
                ctx_wake.request_repaint();
            })
            .is_err()
        {
            self.update_checking = false;
            self.update_check_rx = None;
            if manual {
                self.update_status_banner = Some((
                    "检查失败，点击重试".into(),
                    Severity::Warn,
                    std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                ));
            }
        }
    }

    #[cfg(windows)]
    fn start_firewall_config(&mut self, ctx: &egui::Context) {
        if self.preview_mode || self.ipc_blocked || self.firewall_rx.is_some() {
            return;
        }
        self.firewall_status = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_bg = ctx.clone();
        match std::thread::Builder::new()
            .name("mi-firewall".into())
            .spawn(move || {
                let outcome = crate::firewall::configure_windows_firewall();
                let _ = tx.send(outcome);
                ctx_bg.request_repaint();
            }) {
            Ok(_) => self.firewall_rx = Some(rx),
            Err(e) => self.firewall_status = Some((false, format!("无法启动防火墙配置：{e}"))),
        }
    }

    #[cfg(windows)]
    fn poll_firewall_config(&mut self, ctx: &egui::Context) {
        use crate::firewall::FirewallOutcome;
        use std::sync::mpsc::TryRecvError;
        let Some(rx) = &self.firewall_rx else { return };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
                return;
            }
            Err(TryRecvError::Disconnected) => FirewallOutcome::Failed("配置任务异常中断".into()),
        };
        self.firewall_rx = None;
        self.firewall_status = Some(match outcome {
            FirewallOutcome::Configured => {
                self.push_log("已添加 Windows 防火墙本地子网 TCP/UDP 入站放行规则".into());
                (true, "已为本程序添加本地子网入站放行规则。".into())
            }
            FirewallOutcome::Cancelled => (false, "已取消管理员授权。".into()),
            FirewallOutcome::Failed(err) => {
                let detail = format!("防火墙配置失败：{err}");
                self.push_log(detail.clone());
                (false, detail)
            }
        });
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        if let Some((_, _, expires_at)) = &self.update_status_banner {
            let now = std::time::Instant::now();
            if now >= *expires_at {
                self.update_status_banner = None;
            } else {
                ctx.request_repaint_after(expires_at.saturating_duration_since(now));
            }
        }

        if let Some(rx) = self.update_check_rx.as_ref() {
            match rx.try_recv() {
                Ok(res) => {
                    self.update_checking = false;
                    self.update_check_rx = None;
                    let manual = self.update_check_manual;
                    self.update_check_manual = false;
                    match res {
                        Ok(CheckOutcome::UpdateAvailable(info)) => {
                            self.push_log(format!(
                                "发现新版本 {}（当前 v{}）",
                                info.tag,
                                env!("CARGO_PKG_VERSION")
                            ));
                            self.update_status_banner = None;
                            if manual && let Err(err) = spawn_update_window_process(&info) {
                                self.push_log(format!("打开更新窗口失败：{err:#}"));
                                self.update_status_banner = Some((
                                    "打开更新窗口失败".into(),
                                    Severity::Warn,
                                    std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                                ));
                                ctx.request_repaint_after(UPDATE_ERROR_BANNER_DURATION);
                            }
                            self.update_available = Some(info);
                        }
                        Ok(CheckOutcome::UpToDate { .. }) => {
                            self.update_available = None;
                            if manual {
                                self.update_status_banner = Some((
                                    "已是最新版本".into(),
                                    Severity::Ok,
                                    std::time::Instant::now() + UPDATE_UP_TO_DATE_DURATION,
                                ));
                                ctx.request_repaint_after(UPDATE_UP_TO_DATE_DURATION);
                            }
                        }
                        Err(err) => {
                            self.push_log(format!("检查更新失败：{err}"));
                            if manual {
                                self.update_status_banner = Some((
                                    "检查失败，点击重试".into(),
                                    Severity::Warn,
                                    std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                                ));
                                ctx.request_repaint_after(UPDATE_ERROR_BANNER_DURATION);
                            }
                        }
                    }
                    ctx.request_repaint();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.update_checking = false;
                    self.update_check_rx = None;
                    if self.update_check_manual {
                        self.update_status_banner = Some((
                            "检查失败，点击重试".into(),
                            Severity::Warn,
                            std::time::Instant::now() + UPDATE_ERROR_BANNER_DURATION,
                        ));
                    }
                    self.update_check_manual = false;
                }
            }
        }
    }

    fn render_check_update_footer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, width: f32) {
        let colors = palette(ui);
        let (label, color, can_click, opens_existing) = if self.update_checking {
            ("正在检查更新…".to_owned(), colors.muted, false, false)
        } else if let Some((ref text, level, _)) = self.update_status_banner {
            let color = match level {
                Severity::Ok if self.preview_mode => colors.secondary,
                Severity::Ok => colors.success,
                Severity::Warn => colors.warning,
                Severity::Error => colors.error,
            };
            (text.clone(), color, text != "已是最新版本", false)
        } else if let Some(ref info) = self.update_available {
            (
                format!("发现新版本 {} · 点击更新", info.tag),
                colors.link,
                true,
                true,
            )
        } else {
            ("检查更新".to_owned(), colors.muted, true, false)
        };

        let (row, _) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
        let font = FontId::proportional(11.5);
        let text_w = ui
            .painter()
            .layout_no_wrap(label.clone(), font.clone(), color)
            .size()
            .x
            + 16.0;
        let hit = Rect::from_center_size(row.center(), Vec2::new(text_w.min(width), 18.0));
        let sense = if can_click {
            Sense::click()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(hit, ui.id().with("footer_check_update"), sense);
        let resp = if can_click {
            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            resp
        };
        let fg = if resp.hovered() && can_click {
            colors.link_hover
        } else {
            color
        };
        ui.painter()
            .text(hit.center(), Align2::CENTER_CENTER, label, font, fg);
        if resp.clicked() && can_click {
            if opens_existing && let Some(ref info) = self.update_available {
                let info_clone = info.clone();
                if let Err(err) = spawn_update_window_process(&info_clone) {
                    self.push_log(format!("打开更新窗口失败：{err:#}"));
                }
            } else {
                self.start_update_check(ctx, true);
            }
        }
    }
}

fn spawn_update_window_process(info: &ReleaseInfo) -> anyhow::Result<()> {
    let dir = paths::try_data_dir()?;
    mi_core::common::ensure_private_dir_sync(&dir)?;
    let payload_path = dir.join(format!("update-info-{}.json", uuid::Uuid::new_v4()));
    let json = serde_json::to_vec(info)?;
    mi_core::common::write_private_file_sync(&payload_path, &json)?;
    let exe = std::env::current_exe()?;
    match std::process::Command::new(exe)
        .arg("--update-ui")
        .arg("--update-payload")
        .arg(&payload_path)
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&payload_path);
            Err(err.into())
        }
    }
}

/// Reads and deletes a transient update payload file only if it lives directly
/// inside the trusted app data directory and stays within size limits.
pub fn load_update_payload(path: &std::path::Path) -> Option<ReleaseInfo> {
    let data_dir = paths::try_data_dir().ok()?.canonicalize().ok()?;
    let canonical = path.canonicalize().ok()?;
    if canonical.parent() != Some(data_dir.as_path()) {
        tracing::warn!(
            "refusing to read update payload outside data dir: {}",
            path.display()
        );
        return None;
    }
    let meta = std::fs::metadata(&canonical).ok()?;
    if !meta.is_file() || meta.len() > MAX_UPDATE_PAYLOAD_BYTES {
        let _ = std::fs::remove_file(&canonical);
        return None;
    }
    let bytes = std::fs::read(&canonical).ok();
    let _ = std::fs::remove_file(&canonical);
    let raw = bytes?;
    let mut info: ReleaseInfo = serde_json::from_slice(&raw).ok()?;
    // Re-validate `html_url` on payload load so a tampered local JSON file
    // cannot open an arbitrary URL or local path (X2-2).
    if !updater::is_safe_release_html_url(&info.html_url) {
        info.html_url = updater::GITHUB_RELEASES_PAGE.to_owned();
    }
    Some(info)
}

/// Sets the download-done signal on drop, so every download-thread exit path
/// (success, failure, cancellation, or panic unwind) releases `on_exit`'s wait.
struct DownloadDoneGuard(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl Drop for DownloadDoneGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        match lock.lock() {
            Ok(mut done) => *done = true,
            Err(poisoned) => *poisoned.into_inner() = true,
        }
        cvar.notify_all();
    }
}

pub struct UpdateWindowApp {
    info: ReleaseInfo,
    config: AppConfig,
    preview_mode: bool,
    native_titlebar: bool,
    theme: WindowTheme,
    last_window_w: f32,
    last_window_h: f32,
    last_pixels_per_point: f32,
    last_work_area: Option<[f32; 2]>,
    dl_rx: Option<std::sync::mpsc::Receiver<UpdateDownloadMsg>>,
    dl_cancel: Option<Arc<AtomicBool>>,
    dl_done_signal: Option<Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>>,
    dl_progress: Option<DownloadProgress>,
    dl_result: Option<DownloadResult>,
    dl_error: Option<String>,
    /// Background self-install thread result channel (FIX_PLAN 2.1-3):
    /// `launch_self_install` extracts and version-checks synchronously, so
    /// it runs off the UI thread while the window shows 正在准备安装….
    install_rx: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    /// Last emitted UI-size diagnostic signature (FIX_PLAN 2.6-5).
    last_ui_size_diag: Option<String>,
}

impl UpdateWindowApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        info: ReleaseInfo,
        preview_mode: bool,
    ) -> Self {
        let theme = WindowTheme::new(&cc.egui_ctx, config.appearance);
        let native_titlebar = should_use_native_titlebar(&config);
        let [initial_w, initial_h] =
            clamped_window_size([UPDATE_WIN_W, UPDATE_WIN_H], native_titlebar);
        let initial_ppp = cc.egui_ctx.pixels_per_point();
        Self {
            info,
            config,
            preview_mode,
            native_titlebar,
            theme,
            last_window_w: initial_w,
            last_window_h: initial_h,
            last_pixels_per_point: initial_ppp,
            last_work_area: None,
            dl_rx: None,
            dl_cancel: None,
            dl_done_signal: None,
            dl_progress: None,
            dl_result: None,
            dl_error: None,
            install_rx: None,
            last_ui_size_diag: None,
        }
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        if self.dl_rx.is_some() || self.install_rx.is_some() {
            return;
        }
        if self.preview_mode {
            self.dl_error =
                Some("预览模式下不执行实际下载（正式更新时将直接下载并校验 SHA-256）".into());
            return;
        }
        let info = self.info.clone();
        let source = self.config.update_source;
        let dest_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(PathBuf::from))
            .unwrap_or_else(|| self.config.receive_dir.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        // Fresh signal per download attempt: a previous thread's guard can only
        // set its own (already discarded) signal, never this attempt's.
        let done_signal = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let done_guard = DownloadDoneGuard(done_signal.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.dl_rx = Some(rx);
        self.dl_cancel = Some(cancel);
        self.dl_done_signal = Some(done_signal);
        self.dl_progress = Some(DownloadProgress {
            downloaded: 0,
            total: info.asset.as_ref().map_or(0, |a| a.size),
        });
        self.dl_result = None;
        self.dl_error = None;
        let ctx_wake = ctx.clone();

        if std::thread::Builder::new()
            .name("mi-update-download".into())
            .spawn(move || {
                // Dropped on every exit path (incl. panic unwind): marks the
                // download thread finished so `on_exit` stops waiting.
                let _done_guard = done_guard;
                let res = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt
                        .block_on(updater::download_release_asset(
                            &info,
                            source,
                            &dest_dir,
                            cancel_bg,
                            |p| {
                                let _ = tx.send(UpdateDownloadMsg::Progress(p));
                                ctx_wake.request_repaint();
                            },
                        ))
                        .map_err(|e| format!("{e:#}")),
                    Err(e) => Err(format!("创建下载运行时失败：{e}")),
                };
                let _ = tx.send(UpdateDownloadMsg::Done(res));
                ctx_wake.request_repaint();
            })
            .is_err()
        {
            self.dl_rx = None;
            self.dl_cancel = None;
            self.dl_done_signal = None;
            self.dl_progress = None;
            self.dl_error = Some("无法启动后台下载线程".into());
        }
    }

    fn poll_download(&mut self, ctx: &egui::Context) {
        let mut done = false;
        let mut disconnected = false;
        let mut msgs = Vec::new();
        if let Some(rx) = self.dl_rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(msg) => msgs.push(msg),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
        let mut auto_install_zip: Option<PathBuf> = None;
        for msg in msgs {
            match msg {
                UpdateDownloadMsg::Progress(p) => {
                    self.dl_progress = Some(p);
                }
                UpdateDownloadMsg::Done(res) => {
                    done = true;
                    match res {
                        Ok(res) => {
                            #[cfg(target_os = "windows")]
                            if !self.preview_mode {
                                auto_install_zip = Some(res.path.clone());
                            }
                            self.dl_result = Some(res);
                            self.dl_error = None;
                        }
                        Err(err) => {
                            self.dl_error = Some(err);
                        }
                    }
                    ctx.request_repaint();
                }
            }
        }
        if done {
            self.dl_rx = None;
            self.dl_cancel = None;
            self.dl_done_signal = None;
            if let Some(zip_path) = auto_install_zip {
                self.start_install(ctx, zip_path);
            }
        } else if disconnected {
            // Download thread exited without sending Done (e.g. panicked):
            // unstick the UI instead of leaving it in "downloading" forever.
            self.dl_rx = None;
            self.dl_cancel = None;
            self.dl_done_signal = None;
            self.dl_error = Some("下载线程意外中断，请重试".into());
        }
    }

    /// Spawn `updater::launch_self_install` on a background thread so its
    /// synchronous extract / `--version` check cannot freeze the UI
    /// (FIX_PLAN 2.1-3). The result is polled in `poll_install` and folded
    /// back into `dl_error`; `dl_result` is kept so the 打开文件夹 /
    /// 浏览器打开 fallbacks stay available after a failure (J5).
    fn start_install(&mut self, ctx: &egui::Context, zip_path: PathBuf) {
        if self.install_rx.is_some() || self.dl_rx.is_some() {
            return;
        }
        if self.preview_mode {
            self.dl_error = Some("预览模式下不执行实际安装".into());
            return;
        }
        self.dl_error = None;
        let tag = self.info.tag.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_wake = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("mi-update-install".into())
            .spawn(move || {
                let res =
                    updater::launch_self_install(&zip_path, &tag).map_err(|err| format!("{err:#}"));
                let _ = tx.send(res);
                ctx_wake.request_repaint();
            });
        match spawned {
            Ok(_) => self.install_rx = Some(rx),
            Err(_) => {
                self.dl_error = Some(
                    "无法启动后台安装线程，请点击「打开文件夹」手动解压替换，或通过浏览器重新下载"
                        .into(),
                );
            }
        }
    }

    fn poll_install(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.install_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(())) => {
                self.install_rx = None;
                // Helper script is running; close like the old synchronous
                // path did so it can replace the executable.
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Ok(Err(err)) => {
                self.install_rx = None;
                self.dl_error = Some(format!("自动安装失败：{err}"));
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // Keep the spinner / 正在准备安装… state animating.
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.install_rx = None;
                self.dl_error =
                    Some("安装线程意外中断，请重试，或点击「打开文件夹」手动解压替换".into());
                ctx.request_repaint();
            }
        }
    }
}

impl eframe::App for UpdateWindowApp {
    #[cfg(target_os = "linux")]
    fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
        self.theme.input(raw);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.native_titlebar {
            visuals.panel_fill.to_normalized_gamma_f32()
        } else {
            egui::Rgba::TRANSPARENT.to_array()
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let ppp = ctx.pixels_per_point();
        let work_area = win32_window::window_work_area_logical_size(frame);
        let work_area_changed = match (self.last_work_area, work_area) {
            (Some([pw, ph]), Some([cw, ch])) => (pw - cw).abs() > 1.0 || (ph - ch).abs() > 1.0,
            (None, Some(_)) => true,
            _ => false,
        };
        if (ppp - self.last_pixels_per_point).abs() > 0.01 || work_area_changed {
            self.last_pixels_per_point = ppp;
            self.last_work_area = work_area;
            let [w, h] = clamped_window_size_for_work_area(
                [UPDATE_WIN_W, UPDATE_WIN_H],
                work_area,
                self.native_titlebar,
            );
            if (self.last_window_w - w).abs() > 1.0 || (self.last_window_h - h).abs() > 1.0 {
                self.last_window_w = w;
                self.last_window_h = h;
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(w, h)));
            }
        }
        self.poll_download(ctx);
        self.poll_install(ctx);
        log_ui_size_diag(ctx, &mut self.last_ui_size_diag, "update");
        let downloading = self.dl_rx.is_some();
        let installing = self.install_rx.is_some();

        self.theme.frame(ctx, frame, self.native_titlebar);
        let colors = theme::colors_for(ctx.theme());
        let outer_frame = Frame::new()
            .corner_radius(if self.native_titlebar { 0 } else { 22 })
            .fill(colors.window)
            .stroke(Stroke::new(1.0_f32, colors.outline))
            .inner_margin(Margin::same(20));

        egui::CentralPanel::default()
            .frame(outer_frame)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let w = ui.available_width();

                let (row, _) = ui.allocate_exact_size(Vec2::new(w, 32.0), Sense::hover());
                if chrome(ui, frame, row, self.native_titlebar, "小米互联轻量版") {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                ui.add_space(16.0);

                // Version banner card
                Frame::new()
                    .fill(colors.card)
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("有可用更新 {}", self.info.tag))
                                    .size(16.0)
                                    .strong()
                                    .color(colors.primary),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if !self.info.published_at.is_empty() {
                                    ui.label(
                                        RichText::new(&self.info.published_at)
                                            .size(11.0)
                                            .color(colors.muted),
                                    );
                                }
                            });
                        });
                        ui.add_space(4.0);
                        let size_hint = self
                            .info
                            .asset
                            .as_ref()
                            .map(|a| format!("  ·  约 {}", format_bytes_mb(a.size)))
                            .unwrap_or_default();
                        ui.label(
                            RichText::new(format!(
                                "当前版本 v{}  →  最新版本 {}{}",
                                env!("CARGO_PKG_VERSION"),
                                self.info.tag,
                                size_hint
                            ))
                            .size(11.5)
                            .color(colors.secondary),
                        );
                    });

                ui.add_space(12.0);
                ui.label(
                    RichText::new("更新内容")
                        .size(12.5)
                        .strong()
                        .color(colors.primary),
                );
                ui.add_space(6.0);

                // Release notes scrollable box — reserves exact space for the
                // cards, optional status banner, button row, and frame margins
                // so the bottom gap always matches the 20px outer padding.
                // Error and result render independently (J5), so reserve
                // space for both when both are present; estimate wrapped
                // line counts so a long error cannot push the buttons out.
                // Card heights measured from the actual layout below:
                // inner_margin 8+8, title ~18, body lines ~15-16 each,
                // plus the 10px gap after each card. Chars-per-line is
                // derived from the window width so long paths/errors wrap
                // to the same line count the reserve assumes; under-
                // reserving here is what pushed the button row flush
                // against the bottom edge after a download finished.
                let chars_per_line = ((w - 24.0) / 6.0).max(20.0);
                let error_reserve = self.dl_error.as_ref().map_or(0.0, |err| {
                    let lines = (err.chars().count() as f32 / chars_per_line)
                        .ceil()
                        .clamp(1.0, 6.0);
                    16.0 + lines * 16.0 + 10.0
                });
                let result_reserve = self.dl_result.as_ref().map_or(0.0, |res| {
                    let path_len = res.path.display().to_string().chars().count();
                    let lines = (path_len as f32 / chars_per_line).ceil().clamp(1.0, 4.0);
                    16.0 + 18.0 + lines * 15.0 + 10.0
                });
                let status_reserve = if downloading {
                    44.0 + error_reserve + result_reserve
                } else if installing {
                    34.0 + error_reserve + result_reserve
                } else {
                    error_reserve + result_reserve
                };
                // 24 (notes Frame inner_margin v) + 12 (gap) + 52 (source slider)
                // + 12 (gap) + status_reserve + 40 (button row). No extra
                // slack: the outer frame's 20px inner_margin is the bottom
                // padding, equal to the left/right/top padding.
                let reserve_bottom = 24.0 + 12.0 + 52.0 + 12.0 + status_reserve + 40.0;
                let notes_h = (ui.available_height() - reserve_bottom).max(48.0);
                Frame::new()
                    .fill(colors.card)
                    .stroke(Stroke::new(1.0_f32, colors.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .max_height(notes_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                render_release_notes(ui, &self.info.body);
                            });
                    });

                ui.add_space(12.0);

                // Download source slider card (GitHub / 国内镜像源)
                let (scard, _) = ui.allocate_exact_size(Vec2::new(w, 52.0), Sense::hover());
                ui.painter()
                    .rect_filled(scard, CornerRadius::same(14), colors.card);
                ui.painter().rect_stroke(
                    scard,
                    CornerRadius::same(14),
                    Stroke::new(1.0_f32, colors.border),
                    StrokeKind::Inside,
                );
                if paint_update_source_slider(
                    ui,
                    scard,
                    14.0,
                    &mut self.config.update_source,
                    !downloading,
                ) && !self.preview_mode
                {
                    let src = self.config.update_source;
                    std::thread::spawn(move || {
                        let _ = AppConfig::save_update_source(src);
                    });
                }

                ui.add_space(12.0);

                // Progress / completion / error status
                if downloading && let Some(p) = self.dl_progress {
                    let ratio = if p.total > 0 {
                        (p.downloaded as f32 / p.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let text = if p.total > 0 {
                        format!(
                            "正在下载… {} / {}（{}%）",
                            format_bytes_mb(p.downloaded),
                            format_bytes_mb(p.total),
                            (ratio * 100.0).round() as i32
                        )
                    } else {
                        format!("正在下载… {}", format_bytes_mb(p.downloaded))
                    };
                    ui.label(RichText::new(text).size(11.5).color(colors.secondary));
                    ui.add_space(5.0);
                    ui.add(
                        egui::ProgressBar::new(ratio)
                            .fill(colors.link)
                            .corner_radius(CornerRadius::same(4))
                            .desired_height(8.0),
                    );
                    ui.add_space(10.0);
                }
                if installing {
                    // FIX_PLAN 2.1-3: self-install prep runs in background.
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(14.0).color(colors.link));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("正在自动解压并启动新版…")
                                .size(11.5)
                                .color(colors.secondary),
                        );
                    });
                    ui.add_space(10.0);
                }
                // J5: the error card renders independently and first, so a
                // failed install is never masked by the earlier download
                // success card; both can be visible at once.
                if let Some(ref err) = self.dl_error {
                    Frame::new()
                        .fill(colors.error_bg)
                        .stroke(Stroke::new(1.0_f32, colors.error_border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(err).size(11.0).color(colors.error));
                        });
                    ui.add_space(10.0);
                }
                if let Some(ref res) = self.dl_result {
                    Frame::new()
                        .fill(colors.success_bg)
                        .stroke(Stroke::new(1.0_f32, colors.success_border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let title = if res.verified {
                                "✓ 下载完成，已通过 SHA-256 校验"
                            } else {
                                "✓ 下载完成（该版本未附带校验文件）"
                            };
                            ui.label(
                                RichText::new(title)
                                    .size(12.0)
                                    .strong()
                                    .color(colors.success),
                            );
                            ui.label(
                                RichText::new(res.path.display().to_string())
                                    .size(10.5)
                                    .color(colors.secondary),
                            );
                        });
                    ui.add_space(10.0);
                }

                // Bottom action row — full-width balanced & centered with cards above
                // Typed explicitly: on non-Windows nothing assigns it, and
                // an untyped `None` fails type inference there (FIX_PLAN 1.1).
                #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
                let mut install_now: Option<PathBuf> = None;
                let mut open_dir = None;
                let mut open_browser = false;
                let mut start_dl = false;
                let mut cancel_dl = false;
                let btn_h = 40.0_f32;
                let gap = 10.0_f32;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if downloading {
                        let bw = (w - gap) * 0.5;
                        if soft_button(ui, "取消下载", Vec2::new(bw, btn_h)).clicked() {
                            cancel_dl = true;
                        }
                        ui.add_space(gap);
                        if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                            open_browser = true;
                        }
                    } else if installing {
                        // Install prep in background: no second install click,
                        // but the folder / browser fallbacks stay available.
                        let bw = (w - 16.0) / 3.0;
                        let _ = soft_button(ui, "正在准备安装…", Vec2::new(bw, btn_h));
                        ui.add_space(8.0);
                        if soft_button(ui, "打开文件夹", Vec2::new(bw, btn_h)).clicked()
                            && let Some(ref res) = self.dl_result
                        {
                            open_dir = res.path.parent().map(PathBuf::from);
                        }
                        ui.add_space(8.0);
                        if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                            open_browser = true;
                        }
                    } else if let Some(ref res) = self.dl_result {
                        #[cfg(target_os = "windows")]
                        {
                            let bw = (w - 16.0) / 3.0;
                            let install_label = if self.dl_error.is_some() {
                                "重试安装重启"
                            } else {
                                "立即安装重启"
                            };
                            if primary_button(ui, install_label, bw, btn_h).clicked() {
                                install_now = Some(res.path.clone());
                            }
                            ui.add_space(8.0);
                            if soft_button(ui, "打开文件夹", Vec2::new(bw, btn_h)).clicked() {
                                open_dir = res.path.parent().map(PathBuf::from);
                            }
                            ui.add_space(8.0);
                            if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                                open_browser = true;
                            }
                        }
                        #[cfg(not(target_os = "windows"))]
                        {
                            let bw = (w - gap) * 0.5;
                            if primary_button(ui, "打开文件夹", bw, btn_h).clicked() {
                                open_dir = res.path.parent().map(PathBuf::from);
                            }
                            ui.add_space(gap);
                            if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                                open_browser = true;
                            }
                        }
                    } else if self.info.asset.is_some() {
                        let label = if self.dl_error.is_some() {
                            "重试下载"
                        } else {
                            "立即下载"
                        };
                        let bw = (w - gap) * 0.5;
                        if primary_button(ui, label, bw, btn_h).clicked() {
                            start_dl = true;
                        }
                        ui.add_space(gap);
                        if soft_button(ui, "浏览器打开", Vec2::new(bw, btn_h)).clicked() {
                            open_browser = true;
                        }
                    } else if soft_button(ui, "浏览器打开", Vec2::new(w, btn_h)).clicked() {
                        open_browser = true;
                    }
                });
                if start_dl {
                    self.start_download(ctx);
                }
                if cancel_dl && let Some(flag) = &self.dl_cancel {
                    flag.store(true, std::sync::atomic::Ordering::Release);
                }
                if open_browser && !self.preview_mode {
                    let _ = open::that(&self.info.html_url);
                }
                if let Some(zip_path) = install_now {
                    // Background thread + 正在准备安装… state (FIX_PLAN 2.1-3);
                    // failures land in `dl_error` via `poll_install`.
                    self.start_install(ctx, zip_path);
                }
                if let Some(dir) = open_dir {
                    let _ = open::that(dir);
                }
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(cancel) = &self.dl_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        // Briefly wait for the download thread to finish `.part` cleanup
        // before the process exits; bounded so closing never hangs.
        if let Some(signal) = &self.dl_done_signal {
            let (lock, cvar) = &**signal;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
            let mut done = match lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            while !*done {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (guard, _timeout) = match cvar.wait_timeout(done, remaining) {
                    Ok(pair) => pair,
                    Err(poisoned) => poisoned.into_inner(),
                };
                done = guard;
            }
        }
    }
}

fn format_bytes_mb(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn render_release_notes(ui: &mut egui::Ui, body: &str) {
    let colors = palette(ui);
    let text = if body.trim().is_empty() {
        "暂无更新说明，可前往 GitHub Release 页面查看详情。"
    } else {
        body
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            ui.add_space(5.0);
            continue;
        }
        if let Some(heading) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            ui.add_space(2.0);
            ui.label(
                RichText::new(heading.trim())
                    .size(12.5)
                    .strong()
                    .color(colors.primary),
            );
            ui.add_space(2.0);
        } else if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            ui.label(
                RichText::new(format!("• {}", bullet.replace("**", "").replace('`', "")))
                    .size(11.5)
                    .color(colors.secondary),
            );
        } else {
            ui.label(
                RichText::new(trimmed.replace("**", ""))
                    .size(11.5)
                    .color(colors.secondary),
            );
        }
    }
}

fn paint_update_source_slider(
    ui: &mut egui::Ui,
    row: Rect,
    pad: f32,
    source: &mut UpdateSource,
    enabled: bool,
) -> bool {
    let colors = palette(ui);
    let is_mirror = *source == UpdateSource::Mirror;
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 7.5),
        Align2::LEFT_CENTER,
        "下载源",
        FontId::proportional(13.0),
        colors.primary,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.0),
        Align2::LEFT_CENTER,
        if is_mirror {
            "当前：国内镜像源（gh-proxy.com）"
        } else {
            "当前：GitHub 官方源（github.com）"
        },
        FontId::proportional(10.6),
        colors.muted,
    );
    let track_w = 136.0_f32;
    let track_h = 28.0_f32;
    let track = Rect::from_min_size(
        Pos2::new(row.right() - pad - track_w, row.center().y - track_h * 0.5),
        Vec2::new(track_w, track_h),
    );
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let resp = ui.interact(track, ui.id().with("update_source_slider"), sense);
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let mut changed = false;
    if enabled && resp.clicked() {
        let next = if let Some(p) = resp.interact_pointer_pos() {
            if p.x >= track.center().x {
                UpdateSource::Mirror
            } else {
                UpdateSource::GitHub
            }
        } else if is_mirror {
            UpdateSource::GitHub
        } else {
            UpdateSource::Mirror
        };
        if next != *source {
            *source = next;
            changed = true;
        }
    }
    let now_mirror = *source == UpdateSource::Mirror;
    let t = ui.ctx().animate_bool_responsive(resp.id, now_mirror);
    ui.painter()
        .rect_filled(track, CornerRadius::same(14), colors.track);
    ui.painter().rect_stroke(
        track,
        CornerRadius::same(14),
        Stroke::new(1.0_f32, colors.border),
        StrokeKind::Inside,
    );
    let thumb_w = (track_w - 6.0) * 0.5;
    let thumb_x = egui::lerp(track.left() + 3.0..=track.left() + 3.0 + thumb_w, t);
    let thumb = Rect::from_min_size(
        Pos2::new(thumb_x, track.top() + 3.0),
        Vec2::new(thumb_w, track_h - 6.0),
    );
    ui.painter().rect_filled(
        thumb,
        CornerRadius::same(11),
        if enabled {
            colors.accent
        } else {
            colors.toggle_off
        },
    );
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.25 + 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "GitHub",
        FontId::proportional(11.0),
        if now_mirror {
            colors.secondary
        } else {
            Color32::WHITE
        },
    );
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.75 - 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "国内镜像",
        FontId::proportional(11.0),
        if now_mirror {
            Color32::WHITE
        } else {
            colors.secondary
        },
    );
    changed
}

impl eframe::App for MiApp {
    #[cfg(target_os = "linux")]
    fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
        self.theme.input(raw);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.native_titlebar {
            visuals.panel_fill.to_normalized_gamma_f32()
        } else {
            egui::Rgba::TRANSPARENT.to_array()
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.sync_dpi_window_size(ctx, frame);
        log_ui_size_diag(ctx, &mut self.last_ui_size_diag, "main");
        self.drain_events(ctx);
        self.theme.frame(ctx, frame, self.native_titlebar);
        if self.ipc_blocked {
            // Do not present editable settings, login or send actions without a daemon.
            let colors = theme::colors_for(ctx.theme());
            let outer = Frame::new()
                .corner_radius(if self.native_titlebar { 0 } else { 22 })
                .fill(colors.window)
                .stroke(Stroke::new(1.0_f32, colors.outline))
                .inner_margin(Margin::same(20));
            egui::CentralPanel::default().frame(outer).show(ctx, |ui| {
                let (row, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::hover());
                if chrome(ui, frame, row, self.native_titlebar, "小米互联轻量版") {
                    self.close_or_hide(ctx);
                }
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("无法连接后台服务")
                            .size(18.0)
                            .color(colors.primary),
                    );
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(&self.session_status)
                            .size(13.0)
                            .color(colors.secondary),
                    );
                    ui.add_space(20.0);
                    if primary_button(ui, "关闭", 112.0, 36.0).clicked() {
                        self.close_or_hide(ctx);
                    }
                });
            });
            return;
        }
        #[cfg(windows)]
        self.poll_firewall_config(ctx);
        if self.send_awaiting_result {
            let now = std::time::Instant::now();
            if check_send_awaiting_timeout(
                &mut self.send_awaiting_result,
                &mut self.send_awaiting_since,
                now,
            ) {
                self.logs
                    .push_back("后台仍在准备文件或等待手机确认，请稍候…".into());
                if let Some(t) = self.transfer.as_mut()
                    && !t.done
                {
                    t.status = "后台仍在准备或等待设备确认…".into();
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(80));
            } else if let Some(since) = self.send_awaiting_since {
                let rem =
                    SEND_AWAITING_TIMEOUT.saturating_sub(now.saturating_duration_since(since));
                ctx.request_repaint_after(rem.max(std::time::Duration::from_millis(80)));
            }
        }
        self.poll_diagnostics(ctx);
        self.poll_dir_exists_check(ctx);
        self.poll_updates(ctx);
        self.record_window_pos(ctx);
        if let Some(dirty_at) = self.pos_dirty_at
            && dirty_at.elapsed() >= std::time::Duration::from_millis(450)
        {
            self.persist_window_pos_sync(ctx);
        }
        if let Some(tray) = &self.tray
            && let Some(action) = tray.poll_action()
        {
            match action {
                TrayAction::ShowSend => {
                    self.window_visible
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.send_mode = SendUiMode::InApp;
                    self.navigate(ctx, Screen::SendFiles, true);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::ShowHub => {
                    self.window_visible
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.navigate(ctx, Screen::Settings, true);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::Quit => {
                    self.persist_window_pos_sync(ctx);
                    if let Some(d) = &self.daemon {
                        d.send_shutdown_and_flush(std::time::Duration::from_millis(800));
                    }
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        let is_remote = self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc);
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_quit
            && !is_remote
            && self.config.show_tray_icon
            && self.tray.is_some()
            && self.config.setup_completed
        {
            self.window_visible
                .store(false, std::sync::atomic::Ordering::Release);
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }

        if self.screen == Screen::SendFiles {
            self.render_send_files(ctx, frame);
        } else if self.screen == Screen::Settings {
            self.render_settings(ctx, frame);
        } else {
            let colors = theme::colors_for(ctx.theme());
            let login = self.screen == Screen::Login;
            let outer = Frame::new()
                .corner_radius(if self.native_titlebar { 0 } else { 22 })
                .fill(if login { colors.login } else { colors.window })
                .stroke(Stroke::new(1.0_f32, colors.outline))
                .inner_margin(Margin::same(20));
            egui::CentralPanel::default().frame(outer).show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let (row, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::hover());
                if chrome(ui, frame, row, self.native_titlebar, "小米互联轻量版") {
                    self.close_or_hide(ctx);
                }
                ui.add_space(12.0);
                egui::ScrollArea::vertical()
                    .id_salt(if login {
                        "login_scroll"
                    } else {
                        "launch_scroll"
                    })
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let width = ui.available_width().max(120.0);
                        if login {
                            self.render_login(ui, ctx, width);
                        } else {
                            self.render_launch(ui, ctx, width);
                        }
                    });
            });
        }
        self.render_modals(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.preview_mode
            && !self.ipc_blocked
            && self.pos_dirty_at.take().is_some()
            && let Some(pos) = self.last_outer_pos
        {
            let is_send = self.screen == Screen::SendFiles;
            let _ = AppConfig::save_window_pos(is_send, pos);
            if let Some(d) = &self.daemon {
                let _ = d.send_reliable(
                    DaemonCommand::UpdateWindowPos { is_send, pos },
                    std::time::Duration::from_millis(150),
                );
            }
        }
        // Never shut down the background daemon when closing the Settings window!
        if let Some(d) = &self.daemon
            && !d.is_remote_ipc
        {
            let _ = d.tx.try_send(DaemonCommand::Shutdown);
        }
    }
}

fn chrome(ui: &mut egui::Ui, _frame: &eframe::Frame, row: Rect, native: bool, title: &str) -> bool {
    let colors = palette(ui);
    let close =
        Rect::from_center_size(row.right_center() - Vec2::new(10.0, 0.0), Vec2::splat(28.0));
    if !native {
        let drag = Rect::from_min_max(
            Pos2::ZERO,
            Pos2::new(close.left() - 4.0, row.bottom() + 4.0),
        );
        if ui
            .interact(drag, ui.id().with("title_drag"), Sense::drag())
            .drag_started()
        {
            #[cfg(target_os = "windows")]
            win32_window::begin_drag(_frame);
            #[cfg(not(target_os = "windows"))]
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
    }
    let icon = Rect::from_center_size(row.left_center() + Vec2::new(14.0, 0.0), Vec2::splat(28.0));
    if !artwork::paint(ui, "app", icon) {
        draw_device_glyph(ui, icon.center(), 4, colors.link, 1.15);
    }
    ui.painter().text(
        icon.right_center() + Vec2::new(8.0, 0.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(14.0),
        colors.primary,
    );
    if native {
        return false;
    }
    let r = ui
        .interact(close, ui.id().with("title_close"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.hovered() {
        ui.painter()
            .circle_filled(close.center(), 14.0, colors.hover);
    }
    artwork::glyph(
        ui,
        "x",
        close.center(),
        18.0,
        if r.hovered() {
            colors.primary
        } else {
            colors.secondary
        },
        "×",
    );
    r.clicked()
}

fn paint_tray_mode_row(ui: &mut egui::Ui, row: Rect, pad: f32, mode: &mut TrayOpenMode) -> bool {
    let colors = palette(ui);
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 7.5),
        Align2::LEFT_CENTER,
        "托盘打开设置方式",
        FontId::proportional(13.0),
        colors.primary,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.0),
        Align2::LEFT_CENTER,
        "从托盘打开设置",
        FontId::proportional(10.6),
        colors.muted,
    );
    let track_w = 96.0_f32;
    let track_h = 26.0_f32;
    let track = Rect::from_min_size(
        Pos2::new(row.right() - pad - track_w, row.center().y - track_h * 0.5),
        Vec2::new(track_w, track_h),
    );
    let resp = ui
        .interact(track, ui.id().with("tray_open_mode_slider"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let mut changed = false;
    if resp.clicked() {
        let clicked_right = resp
            .interact_pointer_pos()
            .is_some_and(|p| p.x >= track.center().x);
        let next = if clicked_right {
            TrayOpenMode::RightClick
        } else if resp.interact_pointer_pos().is_some() {
            TrayOpenMode::DoubleClick
        } else if *mode == TrayOpenMode::DoubleClick {
            TrayOpenMode::RightClick
        } else {
            TrayOpenMode::DoubleClick
        };
        if next != *mode {
            *mode = next;
            changed = true;
        }
    }
    let is_right = *mode == TrayOpenMode::RightClick;
    let t = ui.ctx().animate_bool_responsive(resp.id, is_right);
    ui.painter()
        .rect_filled(track, CornerRadius::same(13), colors.track);
    ui.painter().rect_stroke(
        track,
        CornerRadius::same(13),
        Stroke::new(1.0_f32, colors.border),
        StrokeKind::Inside,
    );
    let thumb_w = (track_w - 6.0) * 0.5;
    let thumb_x = egui::lerp(track.left() + 3.0..=track.left() + 3.0 + thumb_w, t);
    let thumb = Rect::from_min_size(
        Pos2::new(thumb_x, track.top() + 3.0),
        Vec2::new(thumb_w, track_h - 6.0),
    );
    ui.painter()
        .rect_filled(thumb, CornerRadius::same(10), colors.accent);
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.25 + 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "双击",
        FontId::proportional(11.0),
        if is_right {
            colors.secondary
        } else {
            Color32::WHITE
        },
    );
    ui.painter().text(
        Pos2::new(track.left() + track_w * 0.75 - 1.0, track.center().y),
        Align2::CENTER_CENTER,
        "右键",
        FontId::proportional(11.0),
        if is_right {
            Color32::WHITE
        } else {
            colors.secondary
        },
    );
    changed
}

fn paint_toggle_row(
    ui: &mut egui::Ui,
    row: Rect,
    pad: f32,
    title: &str,
    sub: &str,
    on: &mut bool,
    id: &str,
) -> bool {
    let colors = palette(ui);
    let toggle_w = 36.0_f32;
    let toggle_h = 16.0_f32;
    let toggle_rect = Rect::from_min_size(
        Pos2::new(
            row.right() - pad - toggle_w,
            row.center().y - toggle_h * 0.5,
        ),
        Vec2::new(toggle_w, toggle_h),
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y - 7.5),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        colors.primary,
    );
    ui.painter().text(
        Pos2::new(row.left() + pad, row.center().y + 9.0),
        Align2::LEFT_CENTER,
        fit_line(ui, sub, row.width() - pad * 2.0 - 50.0, 11.0),
        FontId::proportional(11.0),
        colors.muted,
    );

    // Entire right-hand pill + row click toggles reliably
    let resp = ui
        .interact(row, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let mut changed = false;
    if resp.clicked() {
        *on = !*on;
        changed = true;
    }
    let how_on = ui.ctx().animate_bool_responsive(resp.id, *on);
    let fill = if *on {
        colors.toggle_on
    } else {
        colors.toggle_off
    };
    ui.painter().rect_filled(toggle_rect, 8.0, fill);
    let thumb = Rect::from_min_size(
        toggle_rect.min + Vec2::new(1.5 + 12.0 * how_on, 1.5),
        Vec2::new(21.0, 13.0),
    );
    let shadow = egui::Shadow {
        offset: [0, 1],
        blur: 4,
        spread: 0,
        color: Color32::from_black_alpha(18),
    };
    ui.painter().add(shadow.as_shape(thumb, 7));
    ui.painter().rect_filled(thumb, 7.0, Color32::WHITE);
    changed
}

fn primary_button(ui: &mut egui::Ui, label: &str, width: f32, height: f32) -> egui::Response {
    let colors = palette(ui);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if resp.is_pointer_button_down_on() {
        colors.accent_pressed
    } else if resp.hovered() || resp.has_focus() {
        colors.accent_hover
    } else {
        colors.accent
    };
    ui.painter().rect_filled(rect, rect.height() * 0.5, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(14.0),
        Color32::WHITE,
    );
    resp
}

fn soft_button(ui: &mut egui::Ui, label: &str, size: Vec2) -> egui::Response {
    let colors = palette(ui);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_button_body(
        ui,
        rect,
        &resp,
        label,
        colors.soft,
        colors.soft_hover,
        colors.primary,
        12.0,
    );
    resp
}

fn paint_soft_button(ui: &mut egui::Ui, rect: Rect, label: &str, id: &str) -> egui::Response {
    let colors = palette(ui);
    let resp = ui
        .interact(rect, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_button_body(
        ui,
        rect,
        &resp,
        label,
        colors.soft,
        colors.soft_hover,
        colors.primary,
        12.0,
    );
    resp
}

fn paint_preset_button(
    ui: &mut egui::Ui,
    rect: Rect,
    label: &str,
    id: impl std::hash::Hash,
) -> egui::Response {
    let colors = palette(ui);
    let resp = ui
        .interact(rect, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    paint_button_body(
        ui,
        rect,
        &resp,
        label,
        colors.raised,
        colors.soft,
        colors.secondary,
        11.0,
    );
    resp
}

#[allow(clippy::too_many_arguments)]
fn paint_button_body(
    ui: &mut egui::Ui,
    rect: Rect,
    resp: &egui::Response,
    label: &str,
    bg: Color32,
    hover_bg: Color32,
    fg: Color32,
    font_size: f32,
) {
    let fill = if resp.hovered() { hover_bg } else { bg };
    ui.painter().rect_filled(rect, rect.height() * 0.5, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        fg,
    );
}

fn centered_link_bar(ui: &mut egui::Ui, width: f32, items: &[&str]) -> Option<usize> {
    let colors = palette(ui);
    let sep = "   ·   ";
    let font = FontId::proportional(12.0);
    let widths: Vec<f32> = items
        .iter()
        .map(|s| {
            ui.painter()
                .layout_no_wrap((*s).into(), font.clone(), colors.secondary)
                .size()
                .x
                + 8.0
        })
        .collect();
    let sep_w = ui
        .painter()
        .layout_no_wrap(sep.into(), font.clone(), colors.muted)
        .size()
        .x;
    let total_w: f32 = widths.iter().sum::<f32>() + sep_w * items.len().saturating_sub(1) as f32;

    let (row, _) = ui.allocate_exact_size(Vec2::new(width, 22.0), Sense::hover());
    let mut x = row.center().x - total_w * 0.5;
    let mut clicked = None;
    for (i, label) in items.iter().enumerate() {
        let r = Rect::from_min_size(Pos2::new(x, row.top()), Vec2::new(widths[i], 22.0));
        let resp = ui
            .interact(r, ui.id().with(("link_bar", items[0], i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let color = if resp.hovered() {
            colors.link
        } else {
            colors.secondary
        };
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *label,
            font.clone(),
            color,
        );
        if resp.clicked() {
            clicked = Some(i);
        }
        x += widths[i];
        if i + 1 < items.len() {
            ui.painter().text(
                Pos2::new(x + sep_w * 0.5, row.center().y),
                Align2::CENTER_CENTER,
                sep,
                font.clone(),
                Color32::from_rgb(148, 163, 184),
            );
            x += sep_w;
        }
    }
    clicked
}

fn draw_device_glyph(ui: &egui::Ui, c: Pos2, device_type: u32, fg: Color32, scale: f32) {
    let stroke = Stroke::new(1.6_f32 * scale.max(1.0), fg);
    match device_type {
        // Tablet (2)
        2 => {
            let r = Rect::from_center_size(c, Vec2::new(18.0 * scale, 14.0 * scale));
            ui.painter()
                .rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Middle);
            ui.painter()
                .circle_filled(Pos2::new(r.right() - 2.6 * scale, c.y), 1.1 * scale, fg);
        }
        // PC / Laptop (4, 21)
        4 | 21 => {
            let screen = Rect::from_center_size(
                Pos2::new(c.x, c.y - 1.5 * scale),
                Vec2::new(16.0 * scale, 11.0 * scale),
            );
            ui.painter()
                .rect_stroke(screen, CornerRadius::same(2), stroke, StrokeKind::Middle);
            ui.painter().line_segment(
                [
                    Pos2::new(c.x - 10.0 * scale, c.y + 6.0 * scale),
                    Pos2::new(c.x + 10.0 * scale, c.y + 6.0 * scale),
                ],
                stroke,
            );
        }
        // Phone (1 or default)
        _ => {
            let r = Rect::from_center_size(c, Vec2::new(12.0 * scale, 19.0 * scale));
            ui.painter()
                .rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Middle);
            ui.painter().line_segment(
                [
                    Pos2::new(c.x - 2.2 * scale, r.bottom() - 2.5 * scale),
                    Pos2::new(c.x + 2.2 * scale, r.bottom() - 2.5 * scale),
                ],
                stroke,
            );
        }
    }
}

fn fit_line(ui: &egui::Ui, text: &str, width: f32, size: f32) -> String {
    let colors = palette(ui);
    let text = text.replace(['\n', '\r'], " ");
    let fits = |value: &str| {
        ui.painter()
            .layout_no_wrap(value.to_owned(), FontId::proportional(size), colors.primary)
            .size()
            .x
            <= width
    };
    if fits(&text) {
        return text;
    }
    let chars: Vec<_> = text.chars().collect();
    let mut good = String::from("…");
    let mut low = 1;
    let mut high = chars.len().min(96);
    while low <= high {
        let len = low + (high - low) / 2;
        let suffix = (len / 2).min(12);
        let abbreviated = format!(
            "{}…{}",
            chars[..len - suffix].iter().collect::<String>(),
            chars[chars.len() - suffix..].iter().collect::<String>()
        );
        if fits(&abbreviated) {
            good = abbreviated;
            low = len + 1;
        } else {
            high = len - 1;
        }
    }
    good
}

fn char_display_units(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

/// Wraps a device orb label into up to two centered lines using half-width display units
/// (ASCII = 1, CJK/wide = 2), adding an ellipsis only when the name exceeds two lines.
fn wrap_orb_name_two_lines(s: &str, max_units_per_line: usize) -> (String, Option<String>) {
    let trimmed = s.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut line1 = String::new();
    let mut units1 = 0usize;
    let mut idx = 0usize;
    while idx < chars.len() {
        let w = char_display_units(chars[idx]);
        if units1 + w > max_units_per_line && !line1.is_empty() {
            break;
        }
        line1.push(chars[idx]);
        units1 += w;
        idx += 1;
    }
    if idx < chars.len()
        && chars[idx].is_ascii_alphanumeric()
        && let Some(prev_space) = (0..idx).rev().find(|&i| chars[i].is_whitespace())
        && prev_space > 0
        && idx - prev_space <= 6
    {
        idx = prev_space;
        line1 = chars[..idx].iter().collect();
    }
    let line1 = line1.trim_end().to_owned();
    if idx >= chars.len() {
        return (line1, None);
    }
    // Skip leading whitespace on the second line for cleaner centering.
    while idx < chars.len() && chars[idx].is_whitespace() {
        idx += 1;
    }
    if idx >= chars.len() {
        return (line1, None);
    }
    let rest = &chars[idx..];
    let rest_units: usize = rest.iter().map(|&c| char_display_units(c)).sum();
    if rest_units <= max_units_per_line {
        let line2: String = rest.iter().collect();
        return (line1, Some(line2));
    }
    let budget = max_units_per_line.saturating_sub(2);
    let mut line2 = String::new();
    let mut units2 = 0usize;
    for &ch in rest {
        let w = char_display_units(ch);
        if units2 + w > budget && !line2.is_empty() {
            break;
        }
        line2.push(ch);
        units2 += w;
    }
    line2.push('…');
    (line1, Some(line2))
}

#[allow(dead_code)]
fn draw_device_icon(ui: &egui::Ui, rect: Rect, device_type: u32, connected: bool) {
    let colors = palette(ui);
    let bg = if connected {
        colors.success_bg
    } else {
        colors.track
    };
    let fg = if connected {
        colors.success
    } else {
        colors.secondary
    };
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    draw_device_glyph(ui, rect.center(), device_type, fg, 1.0);
}

fn draw_default_avatar(ui: &egui::Ui, rect: Rect) {
    if artwork::paint(ui, "avatar", rect) {
        return;
    }
    let c = rect.center();
    let rad = rect.width() * 0.5;
    ui.painter()
        .circle_filled(c, rad, Color32::from_rgb(171, 178, 193));
    ui.painter()
        .circle_filled(Pos2::new(c.x, c.y - rad * 0.16), rad * 0.30, Color32::WHITE);
    ui.painter().circle_filled(
        Pos2::new(c.x, c.y + rad * 0.56),
        rad * 0.52,
        Color32::from_rgb(241, 245, 249),
    );
}

fn make_circular_rgba(img: &image::DynamicImage, size: u32) -> Vec<u8> {
    let resized = img.resize_to_fill(size, size, image::imageops::FilterType::CatmullRom);
    let mut raw = resized.to_rgba8().into_raw();
    let center = size as f32 * 0.5;
    let r = size as f32 * 0.5 - 0.5;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            let dist = (dx * dx + dy * dy).sqrt() - r;
            let a = (0.7 - dist).clamp(0.0, 1.0);
            let idx = ((y * size + x) * 4 + 3) as usize;
            raw[idx] = (raw[idx] as f32 * a) as u8;
        }
    }
    raw
}

fn build_dir_presets() -> Vec<(&'static str, PathBuf)> {
    #[cfg(target_os = "windows")]
    {
        let dl = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(paths::default_receive_dir);
        let desk = directories::UserDirs::new()
            .and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| dl.clone());
        vec![
            ("D:\\小米互联", PathBuf::from(r"D:\小米互联服务")),
            ("下载 / 接收", dl.join("MiHyperConnect")),
            ("桌面", desk),
            ("下载目录", dl),
        ]
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = directories::UserDirs::new()
            .map(|u| u.home_dir().to_path_buf())
            .unwrap_or_else(paths::data_dir);
        let dl = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| home.join("Downloads"));
        let desk = directories::UserDirs::new()
            .and_then(|u| u.desktop_dir().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| home.join("Desktop"));
        vec![
            ("主目录 / 互传", home.join("MiHyperConnect")),
            ("下载 / 接收", dl.join("MiHyperConnect")),
            ("桌面", desk),
            ("下载目录", dl),
        ]
    }
}

fn draw_demo_qr(ui: &mut egui::Ui, size: f32) {
    if let Ok(code) = qrcode::QrCode::new("https://example.com/mi-hyperconnect-demo") {
        let matrix = code.to_colors();
        let w = code.width();
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), Color32::WHITE);
        let cell = (size - 16.0) / w as f32;
        for y in 0..w {
            for x in 0..w {
                if matrix[y * w + x] == qrcode::Color::Dark {
                    let r = Rect::from_min_size(
                        Pos2::new(
                            rect.left() + 8.0 + x as f32 * cell,
                            rect.top() + 8.0 + y as f32 * cell,
                        ),
                        Vec2::splat(cell),
                    );
                    ui.painter()
                        .rect_filled(r, CornerRadius::ZERO, Color32::from_rgb(28, 31, 40));
                }
            }
        }
    }
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn is_supported_font_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let ext = ext.to_ascii_lowercase();
            matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc")
        })
}

const MAX_FONTCONFIG_CJK_CANDIDATES: usize = 32;
#[cfg(not(target_os = "windows"))]
const FC_MATCH_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1800);

/// fontconfig encodes a variable-font instance in the upper 16 bits of `%{index}`
/// (`namedinstance << 16 | face_index`), while `ab_glyph` only understands a plain
/// face index inside a collection. Mask the instance off so a fontconfig hit like
/// `262146` (Noto Sans CJK SC Regular) resolves to face 2 instead of being rejected.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn normalize_fc_index(index: u32) -> u32 {
    index & 0xffff
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn parse_fc_match_output(output: &str) -> Vec<(String, u32)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in output.lines() {
        let Some((raw_path, raw_index)) = line.split_once('\t') else {
            continue;
        };
        let path = raw_path.trim();
        if path.is_empty() || !is_supported_font_path(path) {
            continue;
        }
        let Ok(index) = raw_index.trim().parse::<u32>() else {
            continue;
        };
        let index = normalize_fc_index(index);
        let key = (path.to_owned(), index);
        if seen.insert(key.clone()) {
            out.push(key);
            if out.len() >= MAX_FONTCONFIG_CJK_CANDIDATES {
                break;
            }
        }
    }
    out
}

#[cfg(not(target_os = "windows"))]
fn query_fontconfig_sorted(pattern: &str) -> Vec<(String, u32)> {
    use std::io::Read as _;
    let Ok(mut child) = std::process::Command::new("fc-match")
        .args(["-s", "-f", "%{file}\t%{index}\n", pattern])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    // Drain stdout on a worker thread so a large font list cannot deadlock the pipe buffer
    // while polling for exit under `FC_MATCH_TIMEOUT`.
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + FC_MATCH_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                tracing::warn!(
                    "fc-match -s timed out after {:?}; falling back to static CJK font paths",
                    FC_MATCH_TIMEOUT
                );
                break None;
            }
            Err(err) => {
                tracing::warn!("fc-match -s wait failed: {err}");
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let raw = reader.join().unwrap_or_default();
    let Some(status) = status else {
        return Vec::new();
    };
    if !status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&raw);
    parse_fc_match_output(&text)
}

#[cfg(not(target_os = "windows"))]
fn query_fontconfig_cjk_candidates() -> Vec<(String, u32)> {
    query_fontconfig_sorted("sans-serif:lang=zh-cn")
}

#[cfg(not(target_os = "windows"))]
fn query_fontconfig_symbol_candidates() -> Vec<(String, u32)> {
    query_fontconfig_sorted(":charset=2192")
}

fn try_load_cjk_font_bytes(bytes: Vec<u8>, index: u32) -> Option<FontData> {
    use ab_glyph::{Font as _, GlyphId};
    let font = ab_glyph::FontRef::try_from_slice_and_index(&bytes, index).ok()?;
    let gid_zh = font.glyph_id('中');
    let gid_she = font.glyph_id('设');
    if gid_zh == GlyphId(0) || gid_she == GlyphId(0) {
        return None;
    }
    // 校验字形确实能栅格化，避免选中空轮廓或仅位图字体
    font.outline_glyph(gid_zh.with_scale(16.0))?;
    let mut data = FontData::from_owned(bytes);
    data.index = index;
    Some(data)
}

fn try_load_cjk_font(path: &str, index: u32) -> Option<FontData> {
    let bytes = std::fs::read(path).ok()?;
    try_load_cjk_font_bytes(bytes, index)
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
fn try_load_symbol_font(path: &str, index: u32) -> Option<FontData> {
    use ab_glyph::{Font as _, GlyphId};
    let bytes = std::fs::read(path).ok()?;
    let font = ab_glyph::FontRef::try_from_slice_and_index(&bytes, index).ok()?;
    for ch in ['\u{2192}', '\u{2190}'] {
        let gid = font.glyph_id(ch);
        if gid == GlyphId(0) || font.outline_glyph(gid.with_scale(16.0)).is_none() {
            return None;
        }
    }
    let mut data = FontData::from_owned(bytes);
    data.index = index;
    Some(data)
}

fn install_fonts(ctx: &egui::Context) {
    #[cfg(target_os = "windows")]
    let candidates: Vec<(String, u32)> = {
        let mut list = vec![
            (r"C:\Windows\Fonts\MiSans-Regular.otf".to_string(), 0),
            (r"C:\Windows\Fonts\MiSans-Normal.otf".to_string(), 0),
            (r"C:\Windows\Fonts\MiSans-Regular.ttf".to_string(), 0),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            list.push((
                format!(r"{local}\Microsoft\Windows\Fonts\MiSans-Regular.otf"),
                0,
            ));
            list.push((
                format!(r"{local}\Microsoft\Windows\Fonts\MiSans-Regular.ttf"),
                0,
            ));
        }
        list.push((r"C:\Windows\Fonts\msyh.ttc".to_string(), 0));
        list.push((r"C:\Windows\Fonts\simhei.ttf".to_string(), 0));
        list
    };
    #[cfg(not(target_os = "windows"))]
    let candidates: Vec<(String, u32)> = {
        let mut list = vec![
            (
                "/usr/share/fonts/opentype/misans/MiSans-Regular.otf".to_string(),
                0,
            ),
            (
                "/usr/share/fonts/truetype/misans/MiSans-Regular.ttf".to_string(),
                0,
            ),
            ("/usr/share/fonts/misans/MiSans-Regular.otf".to_string(), 0),
            ("/usr/share/fonts/misans/MiSans-Regular.ttf".to_string(), 0),
        ];
        // 首选 fontconfig 解析结果，覆盖各发行版/Flatpak 的字体实际路径与 face index
        list.extend(query_fontconfig_cjk_candidates());
        for (path, index) in [
            // Noto Sans CJK 的 OTC 中 index 2 为简体中文（SC）字形
            ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
            ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
            ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 2),
            (
                "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
                2,
            ),
            (
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                2,
            ),
            (
                "/usr/share/fonts/adobe-source-han-sans/SourceHanSansCN-Regular.otf",
                0,
            ),
            (
                "/usr/share/fonts/adobe-source-han-sans/SourceHanSans.ttc",
                0,
            ),
            ("/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc", 0),
            (
                "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
                0,
            ),
            ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", 0),
            ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
            ("/System/Library/Fonts/PingFang.ttc", 0),
        ] {
            list.push((path.to_string(), index));
        }
        list
    };

    let mut fonts = FontDefinitions::default();
    let mut loaded = false;
    for (path, index) in &candidates {
        if let Some(data) = try_load_cjk_font(path, *index) {
            tracing::info!("loaded CJK font: {path} (index={index})");
            fonts.font_data.insert("cjk".into(), Arc::new(data));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk".into());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk".into());
            loaded = true;
            break;
        }
    }
    if !loaded {
        tracing::warn!("no usable CJK font found; Chinese text may render as tofu");
    }
    // egui's bundled fonts lack the arrows (U+2190/U+2192) used by wizard
    // labels; the CJK font picked above often lacks them too (e.g.
    // DroidSansFallbackFull). Append a system symbol font as a last resort.
    #[cfg(not(target_os = "windows"))]
    if loaded {
        for (path, index) in query_fontconfig_symbol_candidates() {
            if let Some(data) = try_load_symbol_font(&path, index) {
                tracing::info!("loaded symbol font: {path} (index={index})");
                fonts.font_data.insert("symbols".into(), Arc::new(data));
                fonts
                    .families
                    .entry(FontFamily::Proportional)
                    .or_default()
                    .push("symbols".into());
                fonts
                    .families
                    .entry(FontFamily::Monospace)
                    .or_default()
                    .push("symbols".into());
                break;
            }
        }
    }
    ctx.set_fonts(fonts);
}

fn read_file_capped(path: &std::path::Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(buf)
}

fn handle_send_dispatch_result(
    dispatch_ok: bool,
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) {
    if dispatch_ok {
        *send_awaiting_result = true;
        *send_awaiting_since = Some(now);
    } else {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        *send_result_overlay = Some((
            false,
            "发送请求未能送达后台服务，请稍后重试".into(),
            now + std::time::Duration::from_secs(2),
        ));
    }
}

fn handle_account_updated_send_state(
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
) {
    *send_awaiting_result = false;
    *send_awaiting_since = None;
}

fn handle_send_channel_disconnected(
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) -> bool {
    if *send_awaiting_result {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        *send_result_overlay = Some((
            false,
            "与后台服务连接已断开，请重试".into(),
            now + std::time::Duration::from_secs(2),
        ));
        true
    } else {
        *send_awaiting_since = None;
        false
    }
}

fn check_send_awaiting_timeout(
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    if *send_awaiting_result
        && send_awaiting_since
            .is_some_and(|since| now.saturating_duration_since(since) >= SEND_AWAITING_TIMEOUT)
    {
        // Do NOT falsely report failure or fake success (H-06 / M-15):
        // large file hashing or slow peer confirmation may still succeed in
        // daemon. Push the next reminder window without raising a terminal overlay.
        *send_awaiting_since = Some(now);
        true
    } else {
        false
    }
}

/// Remove exactly the files one send carried from the queue, keeping
/// anything appended while that send was in flight (FIX_PLAN 2.2).
/// Never an unconditional `clear()`.
fn remove_sent_files(send_queue: &mut Vec<PathBuf>, sending_files: &[PathBuf]) {
    send_queue.retain(|p| !sending_files.contains(p));
}

#[allow(clippy::too_many_arguments)]
fn handle_terminal_send_transfer(
    tr: &TransferSnapshot,
    on_send_screen: bool,
    send_awaiting_result: &mut bool,
    send_awaiting_since: &mut Option<std::time::Instant>,
    send_queue: &mut Vec<PathBuf>,
    sending_files: &mut Vec<PathBuf>,
    send_result_overlay: &mut Option<(bool, String, std::time::Instant)>,
    now: std::time::Instant,
) -> bool {
    if on_send_screen && *send_awaiting_result && tr.done && tr.direction.starts_with("发送") {
        *send_awaiting_result = false;
        *send_awaiting_since = None;
        let detail = if tr.failed {
            tr.status.clone()
        } else {
            tr.direction.clone()
        };
        *send_result_overlay = Some((!tr.failed, detail, now + std::time::Duration::from_secs(2)));
        if !tr.failed {
            // Only this send's snapshot leaves the queue; files added
            // during the send survive for the next one.
            remove_sent_files(send_queue, sending_files);
        }
        sending_files.clear();
        true
    } else {
        false
    }
}

/// Best-effort OS version string for the UI-size diagnostic log, resolved
/// once and cached (FIX_PLAN 2.6-5). Windows reads the registry via
/// `reg query` (no extra dependency); Linux reads `/etc/os-release`.
fn os_version_string() -> &'static str {
    static OS_VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    OS_VERSION.get_or_init(|| {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let output = std::process::Command::new("reg")
                .args([
                    "query",
                    r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if let Ok(output) = output {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut product = None;
                let mut display = None;
                let mut build = None;
                for line in text.lines() {
                    let mut parts = line.split_whitespace();
                    let (Some(name), Some(_kind)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    let value = parts.collect::<Vec<_>>().join(" ");
                    if value.is_empty() {
                        continue;
                    }
                    match name {
                        "ProductName" => product = Some(value),
                        "DisplayVersion" => display = Some(value),
                        "CurrentBuildNumber" => build = Some(value),
                        _ => {}
                    }
                }
                let mut segments = vec![product.unwrap_or_else(|| "Windows".into())];
                if let Some(display) = display {
                    segments.push(display);
                }
                if let Some(build) = build {
                    segments.push(format!("build {build}"));
                }
                return format!("{} ({})", segments.join(" "), std::env::consts::ARCH);
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Ok(text) = std::fs::read_to_string("/etc/os-release") {
                for line in text.lines() {
                    if let Some(name) = line.strip_prefix("PRETTY_NAME=") {
                        let name = name.trim().trim_matches('"');
                        if !name.is_empty() {
                            return format!("{name} ({})", std::env::consts::ARCH);
                        }
                    }
                }
            }
        }
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    })
}

/// Emit one UI-size diagnostic line at startup and whenever the window
/// geometry / DPI changes, de-duplicated by signature so identical frames
/// do not spam the log (FIX_PLAN 2.6-5, for the Win10 high-DPI reports).
fn log_ui_size_diag(ctx: &egui::Context, last: &mut Option<String>, window: &'static str) {
    let (outer_rect, inner_rect) = ctx.input(|i| {
        let viewport = i.viewport();
        (viewport.outer_rect, viewport.inner_rect)
    });
    let screen_rect = ctx.screen_rect();
    let inner_size = match inner_rect {
        Some(r) => r.size(),
        None => screen_rect.size(),
    };
    let pixels_per_point = ctx.pixels_per_point();
    // Rounded signature: sub-point jitter does not count as a change.
    let outer_sig = match outer_rect {
        Some(r) => format!("{:.0}x{:.0}", r.width(), r.height()),
        None => "none".to_string(),
    };
    let signature = format!(
        "ppp={pixels_per_point:.2} screen={:.0}x{:.0} outer={outer_sig} inner={:.0}x{:.0}",
        screen_rect.width(),
        screen_rect.height(),
        inner_size.x,
        inner_size.y,
    );
    if last.as_deref() == Some(signature.as_str()) {
        return;
    }
    tracing::info!(
        window,
        pixels_per_point,
        screen_rect = ?screen_rect,
        outer_rect = ?outer_rect,
        inner_size = ?inner_size,
        os_version = os_version_string(),
        "UI size diagnostic"
    );
    *last = Some(signature);
}

/// Tracks IME composition state for the custom device-name field across frames.
/// Returns `(next_is_composing, suppress_enter_commit)`: `suppress_enter_commit`
/// is `true` while IME preedit is active OR in the exact frame IME commits/ends
/// composition, so pressing Enter to confirm IME candidates never ends editing.
fn resolve_device_name_ime_state(was_composing: bool, events: &[egui::Event]) -> (bool, bool) {
    let mut composing = was_composing;
    let mut ime_transitioned = false;
    for ev in events {
        if let egui::Event::Ime(ime) = ev {
            match ime {
                egui::ImeEvent::Preedit(text) => {
                    composing = !text.is_empty();
                    ime_transitioned = true;
                }
                egui::ImeEvent::Commit(_) => {
                    composing = false;
                    ime_transitioned = true;
                }
                egui::ImeEvent::Disabled => {
                    composing = false;
                    ime_transitioned = true;
                }
                egui::ImeEvent::Enabled => {}
            }
        }
    }
    let suppress_enter = was_composing || composing || ime_transitioned;
    (composing, suppress_enter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_send_transfer(failed: bool) -> TransferSnapshot {
        TransferSnapshot {
            direction: "发送 → Xiaomi Pad".into(),
            filename: "report.pdf".into(),
            transferred: if failed { 10 } else { 100 },
            total: 100,
            status: if failed {
                "连接中断".into()
            } else {
                "已完成".into()
            },
            done: true,
            failed,
            show_popup: true,
        }
    }

    #[test]
    fn send_dispatch_failure_keeps_queue_and_sets_error_overlay() {
        let mut awaiting = false;
        let mut since = None;
        let queue = vec![PathBuf::from("keep.pdf")];
        let mut overlay = None;
        let now = std::time::Instant::now();

        handle_send_dispatch_result(false, &mut awaiting, &mut since, &mut overlay, now);
        assert!(!awaiting);
        assert!(since.is_none());
        assert_eq!(queue, vec![PathBuf::from("keep.pdf")]);
        let Some((ok, ref detail, _)) = overlay else {
            panic!("expected error overlay on try_send failure");
        };
        assert!(!ok);
        assert!(!detail.is_empty());

        handle_send_dispatch_result(true, &mut awaiting, &mut since, &mut overlay, now);
        assert!(awaiting);
        assert_eq!(since, Some(now));
        assert_eq!(queue, vec![PathBuf::from("keep.pdf")]);
    }

    #[test]
    fn send_awaiting_resets_on_timeout_and_disconnect_preserving_queue() {
        let queue = [PathBuf::from("report.pdf")];
        let t0 = std::time::Instant::now();
        let mut awaiting = true;
        let mut since = Some(t0);
        let mut overlay = None;

        assert!(!check_send_awaiting_timeout(
            &mut awaiting,
            &mut since,
            t0 + std::time::Duration::from_secs(59),
        ));
        assert!(awaiting);
        assert!(check_send_awaiting_timeout(
            &mut awaiting,
            &mut since,
            t0 + SEND_AWAITING_TIMEOUT,
        ));
        // H-06 / M-15: 60s timeout pushes the reminder window without falsely
        // reporting failure OR fake success (`overlay` stays `None`).
        assert!(awaiting);
        assert_eq!(since, Some(t0 + SEND_AWAITING_TIMEOUT));
        assert!(overlay.is_none());
        assert_eq!(queue.len(), 1);

        awaiting = true;
        since = Some(t0);
        overlay = None;
        assert!(handle_send_channel_disconnected(
            &mut awaiting,
            &mut since,
            &mut overlay,
            t0 + std::time::Duration::from_secs(1),
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert!(matches!(overlay, Some((false, _, _))));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn account_updated_resets_send_awaiting_result() {
        let mut awaiting = true;
        let mut since = Some(std::time::Instant::now());
        handle_account_updated_send_state(&mut awaiting, &mut since);
        assert!(!awaiting);
        assert!(since.is_none());
    }

    #[test]
    fn failed_send_transfer_preserves_queue_while_success_removes_sent_snapshot() {
        let mut awaiting = true;
        let mut since = Some(std::time::Instant::now());
        let mut queue = vec![PathBuf::from("a.pdf"), PathBuf::from("b.jpg")];
        let mut sending = queue.clone();
        let mut overlay = None;
        let now = std::time::Instant::now();

        assert!(handle_terminal_send_transfer(
            &sample_send_transfer(true),
            true,
            &mut awaiting,
            &mut since,
            &mut queue,
            &mut sending,
            &mut overlay,
            now,
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert_eq!(queue.len(), 2);
        assert!(sending.is_empty());
        assert!(matches!(overlay, Some((false, _, _))));

        awaiting = true;
        since = Some(now);
        sending = queue.clone();
        assert!(handle_terminal_send_transfer(
            &sample_send_transfer(false),
            true,
            &mut awaiting,
            &mut since,
            &mut queue,
            &mut sending,
            &mut overlay,
            now,
        ));
        assert!(!awaiting);
        assert!(since.is_none());
        assert!(queue.is_empty());
        assert!(sending.is_empty());
        assert!(matches!(overlay, Some((true, _, _))));
    }

    #[test]
    fn files_added_during_send_survive_success_terminal_state() {
        // FIX_PLAN 2.2: the send carried a.pdf + b.jpg; c.zip was appended
        // while it was in flight and must not be swallowed on success.
        let mut awaiting = true;
        let mut since = Some(std::time::Instant::now());
        let mut queue = vec![
            PathBuf::from("a.pdf"),
            PathBuf::from("b.jpg"),
            PathBuf::from("c.zip"),
        ];
        let mut sending = vec![PathBuf::from("a.pdf"), PathBuf::from("b.jpg")];
        let mut overlay = None;
        let now = std::time::Instant::now();

        assert!(handle_terminal_send_transfer(
            &sample_send_transfer(false),
            true,
            &mut awaiting,
            &mut since,
            &mut queue,
            &mut sending,
            &mut overlay,
            now,
        ));
        assert_eq!(queue, vec![PathBuf::from("c.zip")]);
        assert!(sending.is_empty());

        // The pure helper itself: retain-only, never clear.
        let mut queue = vec![PathBuf::from("x.pdf"), PathBuf::from("y.pdf")];
        remove_sent_files(&mut queue, &[PathBuf::from("x.pdf")]);
        assert_eq!(queue, vec![PathBuf::from("y.pdf")]);
        remove_sent_files(&mut queue, &[]);
        assert_eq!(queue, vec![PathBuf::from("y.pdf")]);
    }

    #[test]
    fn read_file_capped_enforces_size_limit() {
        let path = std::env::temp_dir().join(format!("mhc-cap-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(read_file_capped(&path, 10).unwrap(), b"0123456789");
        assert!(read_file_capped(&path, 9).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn transfer_and_account_windows_fit_their_own_content() {
        assert_eq!(
            [
                Screen::SendFiles.window_width(),
                Screen::SendFiles.window_height()
            ],
            [840.0, 500.0]
        );
        assert_eq!(
            [Screen::Login.window_width(), Screen::Login.window_height()],
            [480.0, 608.0]
        );
        assert!(Screen::Settings.window_height() <= 700.0);
        assert_eq!(
            clamped_window_size_for_work_area(
                [
                    Screen::SendFiles.window_width(),
                    Screen::SendFiles.window_height()
                ],
                Some([420.0, 400.0]),
                false
            ),
            [396.0, 384.0]
        );
    }

    #[test]
    fn clamped_window_size_adapts_across_dpi_work_areas() {
        // Unknown work area keeps desired size unchanged.
        assert_eq!(
            clamped_window_size_for_work_area([WIN_W, WIN_H_SETTINGS], None, false),
            [WIN_W, WIN_H_SETTINGS]
        );
        // 1080p @ 100% (work area ~1920x1040): fits without clamping.
        assert_eq!(
            clamped_window_size_for_work_area(
                [WIN_W, WIN_H_SETTINGS],
                Some([1920.0, 1040.0]),
                false
            ),
            [WIN_W, WIN_H_SETTINGS]
        );
        // 1080p @ 150% (work area ~1280x693): clamps height to work_h - 24 (or -64 with native titlebar).
        assert_eq!(
            clamped_window_size_for_work_area(
                [WIN_W, WIN_H_SETTINGS],
                Some([1280.0, 693.0]),
                false
            ),
            [WIN_W, 669.0]
        );
        assert_eq!(
            clamped_window_size_for_work_area([WIN_W, WIN_H_SETTINGS], Some([1280.0, 693.0]), true),
            [WIN_W, 629.0]
        );
        // 1080p @ 250% or tiny logical viewport (work area 420x400): clamps both axes.
        assert_eq!(
            clamped_window_size_for_work_area([WIN_W, WIN_H_LOGIN], Some([420.0, 400.0]), false),
            [396.0, 384.0]
        );
    }

    #[test]
    fn parse_fc_match_output_filters_invalid_and_deduplicates() {
        let raw = "\
/usr/share/fonts/SF-Pro/SF-Pro-Text-Regular.otf\t0
/usr/share/fonts/wenquanyi/wenquanyi_11pt.pcf\t0
/usr/share/fonts/wenquanyi/wenquanyi_11pt.pcf.gz\t0
malformed-line
/usr/share/fonts/PingFang/PingFang.ttc\tnotanumber
/usr/share/fonts/PingFang/PingFang.ttc\t2
/usr/share/fonts/PingFang/PingFang.ttc\t2
/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.TTC\t1
";
        let parsed = parse_fc_match_output(raw);
        assert_eq!(
            parsed,
            vec![
                ("/usr/share/fonts/SF-Pro/SF-Pro-Text-Regular.otf".into(), 0),
                ("/usr/share/fonts/PingFang/PingFang.ttc".into(), 2),
                (
                    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.TTC".into(),
                    1
                ),
            ]
        );

        let mut many = String::new();
        for i in 0..64u32 {
            many.push_str(&format!("/usr/share/fonts/font-{i}.ttf\t{i}\n"));
            // Duplicate immediately after to verify dedup runs before the cap.
            many.push_str(&format!("/usr/share/fonts/font-{i}.ttf\t{i}\n"));
        }
        let capped = parse_fc_match_output(&many);
        assert_eq!(capped.len(), MAX_FONTCONFIG_CJK_CANDIDATES);
        assert_eq!(capped[0], ("/usr/share/fonts/font-0.ttf".into(), 0));
        assert_eq!(
            capped[MAX_FONTCONFIG_CJK_CANDIDATES - 1],
            (
                format!(
                    "/usr/share/fonts/font-{}.ttf",
                    MAX_FONTCONFIG_CJK_CANDIDATES - 1
                ),
                (MAX_FONTCONFIG_CJK_CANDIDATES - 1) as u32
            )
        );
    }

    #[test]
    fn normalize_fc_index_strips_variable_font_instance_bits() {
        // Noto Sans CJK SC Regular: namedinstance 4, face 2 -> 262146.
        assert_eq!(normalize_fc_index(262146), 2);
        assert_eq!(normalize_fc_index(262144), 0);
        assert_eq!(normalize_fc_index(131073), 1);
        // Plain collection indices (no instance bits) pass through unchanged.
        assert_eq!(normalize_fc_index(2), 2);
        assert_eq!(normalize_fc_index(0), 0);
    }

    #[test]
    fn try_load_cjk_font_bytes_rejects_invalid_data() {
        assert!(try_load_cjk_font_bytes(Vec::new(), 0).is_none());
        assert!(try_load_cjk_font_bytes(b"not a font".to_vec(), 0).is_none());
    }

    #[test]
    fn device_name_ime_state_suppresses_enter_during_composition_and_commit() {
        // Plain Enter with no IME: commits immediately.
        assert_eq!(resolve_device_name_ime_state(false, &[]), (false, false));

        // Active IME preedit: stays composing and suppresses Enter.
        let (composing, suppress) = resolve_device_name_ime_state(
            false,
            &[egui::Event::Ime(egui::ImeEvent::Preedit("xiaomi".into()))],
        );
        assert!(composing);
        assert!(suppress);

        // Same-frame Commit + Enter: composition ends, but Enter is still suppressed
        // because it confirmed the IME text rather than finishing device-name edit.
        let (composing, suppress) = resolve_device_name_ime_state(
            composing,
            &[egui::Event::Ime(egui::ImeEvent::Commit("小米".into()))],
        );
        assert!(!composing);
        assert!(suppress);

        // Next frame after IME commit: Enter now finishes device-name editing.
        assert_eq!(
            resolve_device_name_ime_state(composing, &[]),
            (false, false)
        );
    }

    #[test]
    fn wrap_orb_name_two_lines_splits_long_cjk_and_ascii_cleanly() {
        assert_eq!(
            wrap_orb_name_two_lines("Xiaomi 14", 16),
            ("Xiaomi 14".into(), None)
        );
        let (l1, l2) = wrap_orb_name_two_lines("今川金的Xiaomi 17 Pro", 16);
        assert_eq!(l1, "今川金的Xiaomi");
        assert_eq!(l2.as_deref(), Some("17 Pro"));

        let (p1, p2) = wrap_orb_name_two_lines("皎月云间梦的平板7S Pro", 16);
        assert_eq!(p1, "皎月云间梦的平板");
        assert_eq!(p2.as_deref(), Some("7S Pro"));

        let (_, overflow) = wrap_orb_name_two_lines("这是一台非常非常非常非常长的设备名称测试", 16);
        assert!(overflow.unwrap().ends_with('…'));
    }
}
