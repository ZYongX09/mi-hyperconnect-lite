#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod autostart;
mod daemon;
mod diagnostics;
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod firewall;
mod icon;
mod ipc;
mod popup_win32;
mod shell_menu;
mod single_instance;
mod tray;
mod ui;
mod win32_window;

use anyhow::Result;
use clap::Parser;
use daemon::{DaemonCommand, DaemonEvent};
use mi_core::{AccountStore, AppConfig, discovery, paths};
use std::{path::PathBuf, sync::Arc, time::Duration};
use ui::{MiApp, Screen, SendUiMode};

#[derive(Parser, Debug)]
#[command(
    name = "mi-hyperconnect",
    version,
    about = "Mi HyperConnect Lite (Rust Edition)"
)]
struct Cli {
    /// Run lightweight background host (daemon + tray + native popups, ~22 MB RAM).
    #[arg(long)]
    daemon: bool,

    /// Open Settings / Feature Hub GUI attached to the running background daemon.
    #[arg(long)]
    settings: bool,

    /// Open the Send Files window, optionally preloaded with files/folders.
    #[arg(long, num_args = 0..)]
    send_ui: Option<Vec<PathBuf>>,

    /// Print status, active account, and discovered LAN Xiaomi devices.
    #[arg(long)]
    status: bool,

    /// Run a temporary Linux daemon without takeover, autostart registration or a screen request.
    #[cfg(target_os = "linux")]
    #[arg(long, exclusive = true)]
    desktop_trial: bool,

    /// Experimental Xiaomi main screen. Use status to query the current session only.
    #[cfg(target_os = "linux")]
    #[arg(long, exclusive = true, value_enum)]
    desktop_check: Option<ipc::desktop::Check>,

    /// Scan nearby Xiaomi Lyra BLE devices for SECS seconds (non-LAN discovery test).
    #[cfg(windows)]
    #[arg(long, exclusive = true, value_name = "SECS")]
    ble_scan: Option<u64>,

    /// Send one or more files directly to the first discovered Xiaomi device (headless CLI).
    #[arg(long, num_args = 1..)]
    send: Vec<PathBuf>,

    /// Open the standalone Update window (spawned when a newer release is found).
    #[arg(long)]
    update_ui: bool,

    /// Internal path to a transient release payload JSON inside the app data directory.
    #[arg(long)]
    update_payload: Option<PathBuf>,

    #[cfg(target_os = "linux")]
    #[arg(long, hide = true)]
    confirm_offer: bool,

    /// Print detailed version including short Git commit SHA.
    #[arg(long)]
    version_verbose: bool,

    /// Preview with demo data (6 = standalone Send UI, 7 = update, 8 = Linux receive or Windows Star, 9 = Star, 10 = settings hub, 11 = QR, 12 = general, 13 = about, 14 = clipboard, 15 = LAN PC transfer).
    #[arg(long, exclusive = true)]
    preview_step: Option<u8>,

    /// Internal elevated helper: write local-subnet Windows Firewall inbound rules via COM API and exit.
    #[cfg(windows)]
    #[arg(long, hide = true, conflicts_with_all = ["daemon", "settings", "send_ui", "status", "send", "update_ui", "update_payload", "version_verbose"])]
    configure_firewall: bool,

    /// Internal elevated helper: pre-created UTF-8 file path to record COM failure details.
    #[cfg(windows)]
    #[arg(long, hide = true, requires = "configure_firewall")]
    configure_firewall_err: Option<PathBuf>,
}

#[test]
fn preview_cannot_dispatch_a_real_operation() {
    for step in 1..=15 {
        assert!(
            Cli::try_parse_from(["mi-hyperconnect", "--preview-step", &step.to_string()]).is_ok()
        );
    }
    for action in [
        "--daemon",
        "--send-ui",
        "--status",
        "--settings",
        "--update-ui",
        #[cfg(target_os = "linux")]
        "--confirm-offer",
        #[cfg(windows)]
        "--configure-firewall",
    ] {
        assert!(Cli::try_parse_from(["mi-hyperconnect", "--preview-step", "10", action]).is_err());
    }
    assert!(
        Cli::try_parse_from([
            "mi-hyperconnect",
            "--preview-step",
            "5",
            "--send",
            "demo.pdf"
        ])
        .is_err()
    );
}

#[cfg(all(target_os = "linux", test))]
#[test]
fn desktop_checks_are_explicit_and_cannot_run_in_preview() {
    for action in [
        "status",
        "probe",
        "inspect",
        "view",
        "listen",
        "receive",
        "inspect-group",
        "listen-direct",
        "receive-direct",
        "relay-direct",
        "main-direct",
    ] {
        assert!(Cli::try_parse_from(["mi-hyperconnect", "--desktop-check", action]).is_ok());
        for other in [
            "--status",
            "--daemon",
            "--settings",
            "--preview-step=8",
            "--send-ui",
        ] {
            assert!(
                Cli::try_parse_from(["mi-hyperconnect", "--desktop-check", action, other]).is_err()
            );
        }
    }
    assert!(Cli::try_parse_from(["mi-hyperconnect", "--desktop-check"]).is_err());
}

#[test]
fn desktop_trial_is_linux_only_and_cannot_request_a_screen() {
    let trial = ["mi-hyperconnect", "--desktop-trial"];
    assert_eq!(
        Cli::try_parse_from(trial).is_ok(),
        cfg!(target_os = "linux")
    );
    for other in [
        "--daemon",
        "--settings",
        "--send-ui",
        "--status",
        "--preview-step=8",
        "--desktop-check=status",
        "--desktop-check=probe",
        "--desktop-check=inspect",
        "--desktop-check=view",
        "--desktop-check=listen",
        "--desktop-check=receive",
        "--desktop-check=inspect-group",
        "--desktop-check=listen-direct",
        "--desktop-check=receive-direct",
        "--desktop-check=relay-direct",
        "--desktop-check=main-direct",
    ] {
        assert!(Cli::try_parse_from(trial.into_iter().chain([other])).is_err());
    }
}

#[test]
fn windows_actions_are_platform_specific_and_exclude_preview() {
    for args in [
        &["--ble-scan", "2"][..],
        &[
            "--configure-firewall",
            "--configure-firewall-err",
            "error.txt",
        ][..],
    ] {
        assert_eq!(
            Cli::try_parse_from(["mi-hyperconnect"].into_iter().chain(args.iter().copied()))
                .is_ok(),
            cfg!(windows)
        );
        assert!(
            Cli::try_parse_from(
                ["mi-hyperconnect", "--preview-step", "12"]
                    .into_iter()
                    .chain(args.iter().copied())
            )
            .is_err()
        );
    }
}

fn main() -> Result<()> {
    win32_window::enable_dpi_awareness();
    let cli = Cli::parse();
    #[cfg(target_os = "linux")]
    if cli.confirm_offer {
        return ui::receive_confirm::run_dialog();
    } else if cli.preview_step == Some(8) {
        return ui::receive_confirm::preview();
    }
    #[cfg(target_os = "linux")]
    if let Some(check) = cli.desktop_check {
        return ipc::desktop::run(check);
    } else if cli.desktop_trial {
        paths::ensure_trusted_app_dirs()?;
        let guard = single_instance::acquire_daemon().ok_or_else(|| {
            anyhow::anyhow!("无法取得后台锁。请先结束传输并从托盘退出原后台；未接管或修改自启动。")
        })?;
        mi_core::common::logging::init_logging_for("daemon", "info");
        println!(
            "临时互联后台已取得单实例锁，不修改自启动，不自动申请主屏。请在另一终端运行同目录的 --desktop-check status；结束传输后按 Ctrl+C 退出。"
        );
        return run_daemon_host(AppConfig::load(), daemon::Startup::DesktopTrial, guard);
    }
    #[cfg(windows)]
    if cli.configure_firewall {
        match firewall::apply_firewall_rules_elevated() {
            Ok(()) => std::process::exit(0),
            Err(err) => {
                if let Some(ref path) = cli.configure_firewall_err {
                    firewall::write_elevated_error_file(path, &err);
                }
                eprintln!("{err}");
                std::process::exit(1);
            }
        }
    }
    // Attach parent console ONLY for CLI commands in Windows Release builds (fixes AUDIT 3.3).
    let is_cli = cli.status || !cli.send.is_empty() || cli.version_verbose;
    #[cfg(windows)]
    let is_cli = is_cli || cli.ble_scan.is_some();
    if is_cli {
        win32_window::attach_parent_console();
    }
    if cli.version_verbose {
        let sha = option_env!("MI_HC_BUILD_SHA").unwrap_or("unknown");
        println!("mi-hyperconnect {} ({sha})", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // Use distinct log files per GUI window mode so concurrent Settings,
    // SendFiles, and Update windows never contend on `ui.log` rotation (M-22).
    let log_role = if is_cli {
        "cli"
    } else if cli.daemon {
        "daemon"
    } else if cli.send_ui.is_some() {
        "ui-send"
    } else if cli.update_ui {
        "ui-update"
    } else {
        "ui"
    };
    let config = if cli.preview_step.is_none() {
        paths::ensure_trusted_app_dirs()?;
        mi_core::common::logging::init_logging_for(log_role, "info");
        AppConfig::load()
    } else {
        AppConfig {
            appearance: ui::theme::preview_appearance(),
            ..Default::default()
        }
    };

    #[cfg(windows)]
    if let Some(secs) = cli.ble_scan {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(async move {
            let store = AccountStore::default_store();
            let uid = store
                .active_record()
                .ok()
                .flatten()
                .map(|a| a.user_id)
                .unwrap_or_default();
            let dur = Duration::from_secs(secs.clamp(2, 60));
            println!(
                "Scanning nearby Xiaomi Lyra BLE devices for {}s (account filter={})...",
                dur.as_secs(),
                if uid.is_empty() { "none" } else { "active" }
            );
            let (watcher, mut rx) = mi_core::ble::BleWatcher::start(&uid)?;
            let mut seen = std::collections::BTreeMap::<String, mi_core::ble::BleDevice>::new();
            let deadline = tokio::time::Instant::now() + dur;
            let mut diag_tick = tokio::time::interval(Duration::from_secs(2));
            diag_tick.tick().await;
            let mut cycled = false;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => break,
                    _ = diag_tick.tick() => {
                        let st = watcher.stats();
                        println!(
                            "  [tick] status={:?} ext={} stopped={} raw_ads={} lyra_ads={} restarts={}",
                            st.status_code, st.allow_extended, st.stopped, st.raw_ads, st.lyra_ads, st.restarts
                        );
                        if !cycled && st.raw_ads == 0 {
                            cycled = true;
                            println!("  [tick] raw_ads=0, cycling watcher with ext toggle...");
                            if let Err(err) = watcher.restart(true) {
                                println!("  [tick] restart error: {err:#}");
                            }
                        }
                    }
                    ev = rx.recv() => match ev {
                        Some(mi_core::ble::BleEvent::Upsert(dev)) => {
                            let is_new = !seen.contains_key(&dev.address);
                            if is_new {
                                println!(
                                    "  + {} ({}) uuid=0x{:04X} type={} rssi={:?} same_account={:?}",
                                    dev.name,
                                    dev.address,
                                    dev.service_uuid,
                                    dev.advertisement.device_type,
                                    dev.rssi,
                                    dev.advertisement.same_account
                                );
                            }
                            seen.insert(dev.address.clone(), dev);
                        }
                        Some(mi_core::ble::BleEvent::Removed { .. }) => {}
                        None => break,
                    }
                }
            }
            let st = watcher.stats();
            println!(
                "BLE summary: status={:?} ext={} raw_ads={} lyra_ads={} restarts={} found={}",
                st.status_code, st.allow_extended, st.raw_ads, st.lyra_ads, st.restarts, seen.len()
            );
            Ok::<(), anyhow::Error>(())
        })?;
        return Ok(());
    }

    if cli.status {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(async move {
            let store = AccountStore::default_store();
            let active = store.active_record().ok().flatten();
            println!("Config file : {}", paths::config_file().display());
            println!("Receive dir : {}", config.receive_dir.display());
            println!("Clipboard   : {}", config.clipboard_sync_enabled);
            println!("Clip Popup  : {}", config.show_clipboard_popup);
            println!("Shell Menu  : {}", config.show_shell_menu);
            println!(
                "Account     : {}",
                active
                    .as_ref()
                    .map(|a| format!("{} ({})", a.display_name(), a.profile.label()))
                    .unwrap_or_else(|| "not logged in".into())
            );
            let daemon = tokio::task::spawn_blocking(move || {
                active.and_then(|account| ipc::connected_count(&account.id))
            });
            let found = discovery::discover_all(Duration::from_secs(3))
                .await
                .unwrap_or_default();
            match daemon.await.ok().flatten() {
                Some(count) => println!("Daemon peers: {count}"),
                None => println!("Daemon peers: unavailable"),
            }
            println!("LAN devices : {}", found.len());
            for ep in found {
                println!("  - {} ({}:{})", ep.name, ep.ip, ep.port);
            }
        });
        return Ok(());
    }

    if !cli.send.is_empty() {
        let rt = tokio::runtime::Runtime::new()?;
        let files = daemon::expand_send_paths(cli.send);
        rt.block_on(async move {
            anyhow::ensure!(!files.is_empty(), "未找到可发送的常规文件");
            let store = AccountStore::default_store();
            let Some((_, account)) = store.load_active().await? else {
                anyhow::bail!("请先登录小米账号（运行 GUI 完成扫码登录）");
            };
            let found = discovery::discover_all(Duration::from_secs(4)).await?;
            let Some(ep) = found.into_iter().find(|ep| {
                config.lan_pc_transfer_enabled
                    || !mi_core::config::is_pc_device_type(ep.device_type)
            }) else {
                anyhow::bail!("未在局域网发现小米设备");
            };
            let cli_device_name = config.device_name.clone();
            let sess = mi_core::Session::connect(
                &account,
                &ep,
                mi_core::ConnectOptions {
                    device_name: config.device_name,
                    prefer_p2p_upgrade: config.high_speed_transfer
                        && !mi_core::config::is_pc_device_type(ep.device_type),
                    ..Default::default()
                },
            )
            .await?;
            let mishare = mi_core::mishare::MiShare::new(sess.clone(), cli_device_name);
            let task = mishare.send_files(files);
            let summary = task.wait().await?;
            let _ = sess.close().await;
            println!(
                "Sent {} files ({} bytes)",
                summary.files.len(),
                summary.bytes
            );
            Ok::<_, anyhow::Error>(())
        })?;
        return Ok(());
    }

    if cli.daemon {
        let _ = ipc::takeover_older_daemon_if_needed();
        if let Some(guard) = single_instance::acquire_daemon() {
            shell_menu::ensure_registered(config.show_shell_menu);
            run_daemon_host(config, daemon::Startup::Primary, guard)?;
        } else {
            tracing::info!("daemon already running; exiting duplicate instance");
        }
        return Ok(());
    }

    // Dedicated Send Files window (Explorer right-click / SendTo / tray).
    if let Some(files) = cli.send_ui {
        let Some(_send_guard) = single_instance::acquire_send() else {
            // Coalesce multi-select Explorer invocations into the single open Send Window.
            let _ = win32_window::focus_existing_window_by_title("发送文件 · 小米互联轻量版");
            let _ = ipc::ping_existing_send(&files);
            return Ok(());
        };
        let send_mode = if files.is_empty() {
            SendUiMode::InApp
        } else {
            SendUiMode::ContextMenu
        };
        return open_gui(
            config,
            Screen::SendFiles,
            None,
            files,
            send_mode,
            _send_guard,
        );
    }

    if cli.update_ui {
        let Some(_update_guard) = single_instance::acquire_update() else {
            let _ = win32_window::focus_existing_window_by_title("发现新版本 · 小米互联轻量版");
            return Ok(());
        };
        let info = cli
            .update_payload
            .as_deref()
            .and_then(ui::load_update_payload)
            .or_else(|| {
                let rt = tokio::runtime::Runtime::new().ok()?;
                match rt.block_on(mi_core::updater::check_for_updates(
                    env!("CARGO_PKG_VERSION"),
                    config.update_source,
                )) {
                    Ok(mi_core::updater::CheckOutcome::UpdateAvailable(found)) => Some(found),
                    _ => None,
                }
            });
        let Some(info) = info else {
            tracing::info!("no update payload or newer release available; exiting --update-ui");
            return Ok(());
        };
        return open_update_gui(config, info, false);
    }

    if cli.preview_step == Some(7) {
        return open_update_gui(config, ui::demo_release_info(), true);
    }

    // Normal launch / --settings: single settings window instance.
    if cli.preview_step.is_none() {
        // Take over the tray before acquiring the settings lock.
        let _ = ipc::takeover_older_daemon_if_needed();
        let Some(_settings_guard) = single_instance::acquire_settings() else {
            let _ = win32_window::focus_existing_window_by_title("小米互联轻量版");
            let _ = ipc::ping_existing_show();
            return Ok(());
        };
        let initial_screen = if cli.settings || config.setup_completed {
            Screen::Settings
        } else {
            Screen::Login
        };
        open_gui(
            config,
            initial_screen,
            None,
            Vec::new(),
            SendUiMode::InApp,
            _settings_guard,
        )
    } else {
        let initial_screen = match cli.preview_step {
            Some(1 | 11) => Screen::Login,
            Some(2) | Some(4) | Some(7) => Screen::Settings,
            Some(3) => Screen::Launch,
            Some(5 | 6 | 8 | 9) => Screen::SendFiles,
            _ => Screen::Settings,
        };
        let demo_files = match cli.preview_step {
            Some(5) => vec![PathBuf::from("报告文档.pdf"), PathBuf::from("照片合影.jpg")],
            Some(6) => vec![PathBuf::from("报告文档.pdf")],
            _ => Vec::new(),
        };
        let mode = if cli.preview_step == Some(6) {
            SendUiMode::ContextMenu
        } else {
            SendUiMode::InApp
        };
        open_gui(
            config,
            initial_screen,
            cli.preview_step,
            demo_files,
            mode,
            (),
        )
    }
}

fn open_gui(
    config: AppConfig,
    initial_screen: Screen,
    preview_step: Option<u8>,
    initial_send_files: Vec<PathBuf>,
    send_mode: SendUiMode,
    _guard: impl Send + 'static,
) -> Result<()> {
    let title = if initial_screen == Screen::SendFiles {
        "发送文件 · 小米互联轻量版"
    } else {
        "小米互联轻量版"
    };
    let native_titlebar = ui::should_use_native_titlebar(&config);
    let [win_w, win_h] = ui::clamped_window_size(
        [
            initial_screen.window_width(),
            initial_screen.window_height(),
        ],
        native_titlebar,
    );
    let saved_pos = if initial_screen == Screen::SendFiles {
        config.send_window_pos
    } else {
        config.settings_window_pos
    };
    let valid_pos =
        saved_pos.and_then(|p| win32_window::clamp_pos_to_virtual_screen(p, win_w, win_h));
    let role = if initial_screen == Screen::SendFiles {
        icon::Role::Transfer
    } else {
        icon::Role::App
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([win_w, win_h])
        .with_resizable(false)
        .with_decorations(native_titlebar)
        .with_app_id(if initial_screen == Screen::SendFiles {
            "mi-hyperconnect-send"
        } else {
            "mi-hyperconnect"
        })
        .with_drag_and_drop(true)
        .with_icon(role.native())
        .with_title(title);
    if !native_titlebar {
        // Transparent borderless viewport avoids winit 0.30's Win10 WM_NCCALCSIZE
        // rendering/cursor offset on affected GPU drivers (#5).
        viewport = viewport.with_transparent(true);
    }
    if let Some([x, y]) = valid_pos {
        viewport = viewport.with_position([x, y]);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            Ok(Box::new(MiApp::new(
                cc,
                config,
                initial_screen,
                preview_step,
                initial_send_files,
                send_mode,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;
    Ok(())
}

fn open_update_gui(
    config: AppConfig,
    info: mi_core::updater::ReleaseInfo,
    preview_mode: bool,
) -> Result<()> {
    let title = "发现新版本 · 小米互联轻量版";
    let native_titlebar = ui::should_use_native_titlebar(&config);
    let [win_w, win_h] =
        ui::clamped_window_size([ui::UPDATE_WIN_W, ui::UPDATE_WIN_H], native_titlebar);
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([win_w, win_h])
        .with_resizable(false)
        .with_decorations(native_titlebar)
        .with_app_id("mi-hyperconnect-update")
        .with_icon(icon::Role::App.native())
        .with_title(title);
    if !native_titlebar {
        viewport = viewport.with_transparent(true);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            Ok(Box::new(ui::UpdateWindowApp::new(
                cc,
                config,
                info,
                preview_mode,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe update window error: {e}"))?;
    Ok(())
}

/// True lightweight background host (~22 MB RAM):
/// single-instance mutex + multi-device Tokio daemon + IPC server + Win32 tray + crisp rounded popups.
fn run_daemon_host(
    config: AppConfig,
    startup: daemon::Startup,
    _daemon_guard: single_instance::InstanceGuard,
) -> Result<()> {
    let initial_auto_start = config.auto_start;
    let initial_show_tray = config.show_tray_icon;
    let initial_tray_mode = config.tray_open_mode;
    let popup_tx = popup_win32::spawn_popup_thread(config.appearance);
    let (tray_state_tx, tray_state_rx) =
        std::sync::mpsc::channel::<(bool, mi_core::config::TrayOpenMode)>();
    let (ipc_bcast_tx, _) = tokio::sync::broadcast::channel::<DaemonEvent>(128);
    let snapshot = Arc::new(std::sync::Mutex::new(ipc::DaemonSnapshot {
        appearance: config.appearance,
        ..Default::default()
    }));
    let shutdown_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let bcast_ev = ipc_bcast_tx.clone();
    let snap_ev = snapshot.clone();
    let popup_ev = popup_tx.clone();
    let popup_confirm = popup_tx.clone();
    let tray_state_ev = tray_state_tx.clone();

    let confirm_fn = popup_win32::make_confirm_offer_fn(popup_confirm);

    let handle = daemon::spawn_daemon_with_sink(
        config.clone(),
        startup,
        move |ev: &DaemonEvent| {
            {
                let mut g = snap_ev.lock().unwrap_or_else(|e| e.into_inner());
                g.apply(ev);
            }
            let _ = bcast_ev.send(ev.clone());
            match ev {
                DaemonEvent::AppearanceChanged(mode) => popup_ev.set_appearance(*mode),
                DaemonEvent::TransferUpdated(snap) => {
                    if snap.as_ref().is_none_or(|s| s.show_popup) {
                        let _ = popup_ev.send(popup_win32::PopupUpdate::Transfer(snap.clone()));
                    }
                }
                DaemonEvent::ClipboardToast {
                    direction,
                    preview,
                    kind,
                    meta,
                    thumb_path,
                } => {
                    let _ = popup_ev.send(popup_win32::PopupUpdate::Clipboard(
                        popup_win32::ClipboardToastPayload {
                            direction: direction.clone(),
                            preview: preview.clone(),
                            kind: kind.clone(),
                            meta: meta.clone(),
                            thumb_path: thumb_path.clone(),
                        },
                    ));
                }
                _ => {}
            }
        },
        None,
        Some(confirm_fn),
    );

    // Intercept UpdateConfig (for live tray updates) and Shutdown (to exit tray + IPC cleanly).
    let (proxy_cmd_tx, mut proxy_cmd_rx) = tokio::sync::mpsc::channel::<DaemonCommand>(64);
    let inner_tx = handle.tx.clone();
    let ipc_server_tx = proxy_cmd_tx.clone();
    let ipc_bcast_srv = ipc_bcast_tx.clone();
    let snap_srv = snapshot.clone();
    let shutdown_flag_ipc = shutdown_flag.clone();

    let ipc_host = std::thread::Builder::new()
        .name("daemon-ipc-host".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("ipc runtime");
            rt.block_on(async move {
                let (ipc_stop_tx, ipc_stop_rx) = tokio::sync::watch::channel(false);
                #[cfg(target_os = "linux")]
                {
                    let tx = ipc_server_tx.clone();
                    tokio::spawn(async move {
                        use tokio::signal::unix::{SignalKind, signal};
                        match signal(SignalKind::terminate()) {
                            Ok(mut term) => tokio::select! {
                                _ = term.recv() => {},
                                _ = tokio::signal::ctrl_c() => {},
                            },
                            Err(err) => tracing::warn!("无法监听退出信号，将退出：{err}"),
                        }
                        let _ = tx.send(DaemonCommand::Shutdown).await;
                    });
                }
                let events = ipc_bcast_srv.clone();
                #[cfg(target_os = "linux")]
                let stopping = shutdown_flag_ipc.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(cmd) = proxy_cmd_rx.recv().await {
                        let is_shutdown = matches!(cmd, DaemonCommand::Shutdown);
                        if let DaemonCommand::UpdateConfig(ref c) = cmd {
                            if !startup.permits_config(initial_auto_start, c) {
                                let _ = events.send(DaemonEvent::Log(
                                    "临时后台不修改开机自启，本次设置未保存。请在日常后台中更改。"
                                        .into(),
                                ));
                                continue;
                            }
                            let _ = tray_state_ev.send((c.show_tray_icon, c.tray_open_mode));
                            tray::wake_daemon_tray_loop();
                        }
                        let _ = inner_tx.send(cmd).await;
                        if is_shutdown {
                            shutdown_flag_ipc.store(true, std::sync::atomic::Ordering::Release);
                            let _ = ipc_stop_tx.send(true);
                            tray::wake_daemon_tray_loop();
                            break;
                        }
                    }
                });
                let server = ipc::run_server(
                    ipc_server_tx,
                    ipc_bcast_srv,
                    snap_srv,
                    ipc_stop_rx,
                    ipc::spawn_settings_window,
                    ipc::focus_or_spawn_send_window,
                )
                .await;
                if let Err(err) = &server {
                    tracing::warn!("daemon IPC server stopped with error: {err}");
                    #[cfg(target_os = "linux")]
                    if startup == daemon::Startup::DesktopTrial {
                        stopping.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
                fwd.abort();
                if let Err(err) = fwd.await
                    && !err.is_cancelled()
                {
                    tracing::error!("IPC config forwarder exited abnormally: {err}");
                }
                server
            })
        })
        .expect("spawn ipc host");

    let _ = proxy_cmd_tx.blocking_send(DaemonCommand::StartService);

    let shutdown_tx = proxy_cmd_tx.clone();
    let shutdown_flag_tray = shutdown_flag.clone();
    tray::run_daemon_tray_loop(
        initial_show_tray,
        initial_tray_mode,
        tray_state_rx,
        shutdown_flag_tray,
        || {
            ipc::focus_or_spawn_send_window(&[]);
        },
        || {
            ipc::spawn_settings_window();
        },
        move || {
            let _ = shutdown_tx.blocking_send(DaemonCommand::Shutdown);
        },
    );

    // Ensure shutdown is signaled if tray loop exited directly, then clean up IPC and popup threads.
    shutdown_flag.store(true, std::sync::atomic::Ordering::Release);
    #[cfg(target_os = "linux")]
    let _ = proxy_cmd_tx.blocking_send(DaemonCommand::Shutdown);
    #[cfg(not(target_os = "linux"))]
    let _ = proxy_cmd_tx.try_send(DaemonCommand::Shutdown);
    drop(popup_tx);
    let ipc_ok = matches!(ipc_host.join(), Ok(Ok(())));
    if ipc_ok {
        ipc::remove_endpoint();
    }
    #[cfg(target_os = "linux")]
    {
        if !ipc_ok {
            let _ = handle.tx.blocking_send(DaemonCommand::Shutdown);
        }
        // Keep the instance lock until the runtime has released the temporary network.
        if let Some(thread) = handle.runtime_thread {
            anyhow::ensure!(
                thread.join().is_ok(),
                "互联后台异常退出，请检查 Wi-Fi 和投屏状态"
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let wait_deadline = std::time::Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < wait_deadline {
            match handle.rx.recv_timeout(Duration::from_millis(80)) {
                Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    drop(handle.rx);
    #[cfg(target_os = "linux")]
    if startup == daemon::Startup::DesktopTrial {
        anyhow::ensure!(
            ipc_ok,
            "临时后台 IPC 启动失败。请检查应用数据目录和本机回环网络。"
        );
    }
    Ok(())
}
