mod peers;
use super::{
    AppConfig, MiApp, Screen, SendUiMode, SettingsSubPage, artwork, draw_default_avatar,
    draw_device_glyph, fit_line, paint_preset_button, paint_soft_button, paint_toggle_row,
    paint_tray_mode_row, palette, primary_button,
};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, Sense, Stroke, Ui, UiBuilder,
    Vec2, pos2, vec2,
};
use mi_core::{ClipboardSyncMode, config::Appearance};
use std::{path::PathBuf, time::Duration};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Connect,
    General,
    About,
}

fn heading(ui: &mut Ui, title: &str) {
    let colors = palette(ui);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    ui.painter().text(
        r.left_top() + vec2(4.0, 9.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        colors.secondary,
    );
}

fn group(ui: &mut Ui, height: f32) -> Rect {
    let colors = palette(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().rect_filled(rect, 12.0, colors.card);
    rect
}

fn options(ui: &mut Ui, items: &mut [(&str, &str, &mut bool, &str)]) -> bool {
    let colors = palette(ui);
    let mut dirty = false;
    let rect = group(ui, 50.0 * items.len() as f32);
    for (i, (title, hint, on, id)) in items.iter_mut().enumerate() {
        let row = Rect::from_min_size(
            rect.min + vec2(0.0, 50.0 * i as f32),
            vec2(rect.width(), 50.0),
        );
        if i > 0 {
            ui.painter().line_segment(
                [
                    row.left_top() + vec2(16.0, 0.0),
                    row.right_top() - vec2(16.0, 0.0),
                ],
                Stroke::new(1.0_f32, colors.divider),
            );
        }
        dirty |= paint_toggle_row(ui, row, 16.0, title, hint, on, id);
    }
    dirty
}

fn link(ui: &Ui, rect: Rect, title: &str, color: Color32) -> bool {
    let colors = palette(ui);
    let resp = ui
        .interact(rect, ui.id().with(title), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(rect, 9.0, colors.hover);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        title,
        FontId::proportional(13.0),
        color,
    );
    resp.clicked()
}

fn segments<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, items: &[(T, &str)]) -> bool {
    let colors = palette(ui);
    let track = group(ui, 44.0).shrink(4.0);
    let width = track.width() / items.len() as f32;
    let mut changed = false;
    for (index, &(mode, title)) in items.iter().enumerate() {
        let rect = Rect::from_min_size(
            track.min + vec2(width * index as f32, 0.0),
            vec2(width, track.height()),
        );
        let active = *value == mode;
        if active {
            ui.painter().rect_filled(rect, 9.0, colors.raised);
        }
        if link(
            ui,
            rect,
            title,
            if active {
                colors.link
            } else {
                colors.secondary
            },
        ) && !active
        {
            *value = mode;
            changed = true;
            ui.ctx().request_repaint();
        }
    }
    changed
}

fn nav_symbol(ui: &Ui, tab: Tab, r: Rect, fg: Color32) {
    let colors = palette(ui);
    let icon = match tab {
        Tab::Connect => "interconnect",
        Tab::General => "settings",
        Tab::About => "info",
    };
    if artwork::tinted(ui, icon, r, fg) {
        return;
    }
    let center = r.center();
    let line = Stroke::new(1.5_f32, fg);
    match tab {
        Tab::Connect => {
            for dx in [-3.0, 3.0] {
                ui.painter()
                    .circle_stroke(center + vec2(dx, -dx * 0.55), 5.5, line);
            }
        }
        Tab::General => {
            for i in 0..3 {
                let y = center.y - 5.5 + i as f32 * 5.5;
                let x = center.x + if i == 1 { -3.0 } else { 3.0 };
                ui.painter()
                    .line_segment([pos2(center.x - 8.0, y), pos2(center.x + 8.0, y)], line);
                ui.painter().circle(pos2(x, y), 2.0, colors.sidebar, line);
            }
        }
        Tab::About => {
            ui.painter().circle_stroke(center, 8.0, line);
            ui.painter().circle_filled(center - vec2(0.0, 3.5), 1.1, fg);
            ui.painter()
                .line_segment([center - vec2(0.0, 0.8), center + vec2(0.0, 4.2)], line);
        }
    }
}

impl MiApp {
    fn account_link(&mut self, ui: &Ui, rect: Rect) {
        let colors = palette(ui);
        let r = ui
            .interact(rect, ui.id().with("account_link"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if r.hovered() {
            ui.painter().rect_filled(rect, 12.0, colors.hover);
        }
        let avatar =
            Rect::from_center_size(rect.left_center() + vec2(26.0, 0.0), Vec2::splat(34.0));
        if let Some(tex) = &self.avatar_tex
            && self.account.is_some()
        {
            ui.painter().image(
                tex.id(),
                avatar,
                Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            draw_default_avatar(ui, avatar);
        }
        let label = self
            .account
            .as_ref()
            .map(|acc| acc.display_name())
            .unwrap_or_else(|| "登录小米账号".into());
        ui.painter().text(
            avatar.right_center() + vec2(10.0, -9.0),
            Align2::LEFT_CENTER,
            fit_line(ui, &label, rect.width() - 64.0, 13.0),
            FontId::proportional(13.0),
            colors.primary,
        );
        ui.painter().text(
            avatar.right_center() + vec2(10.0, 10.0),
            Align2::LEFT_CENTER,
            "账号与登录",
            FontId::proportional(11.0),
            colors.secondary,
        );
        if r.clicked() {
            self.navigate(ui.ctx(), Screen::Login, self.feature_hub_mode);
        }
    }

    fn send_window(&mut self, ctx: &egui::Context) {
        if self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc) {
            crate::ipc::spawn_send_window(&[]);
        } else {
            self.send_mode = SendUiMode::InApp;
            self.navigate(ctx, Screen::SendFiles, true);
        }
    }

    fn navigation(&mut self, ui: &Ui, side: Rect) {
        let colors = palette(ui);
        let top = side.left_top() + vec2(14.0, 76.0);
        let width = side.width() - 28.0;
        let row =
            |i: usize| Rect::from_min_size(top + vec2(0.0, i as f32 * 46.0), vec2(width, 40.0));
        for (i, (tab, title)) in [
            (Tab::Connect, "互联设置"),
            (Tab::General, "通用"),
            (Tab::About, "关于与帮助"),
        ]
        .into_iter()
        .enumerate()
        {
            let r = row(i);
            let resp = ui
                .interact(r, ui.id().with(("nav", i)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                self.settings_tab = tab;
                self.settings_sub_page = SettingsSubPage::Main;
            }
            let active = tab == self.settings_tab;
            if active || resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(
                    r,
                    10.0,
                    if active {
                        colors.selected
                    } else {
                        colors.hover
                    },
                );
            }
            let icon = Rect::from_center_size(r.left_center() + vec2(22.0, 0.0), Vec2::splat(20.0));
            nav_symbol(
                ui,
                tab,
                icon,
                if active {
                    colors.link
                } else {
                    colors.secondary
                },
            );
            ui.painter().text(
                r.left_center() + vec2(42.0, 0.0),
                Align2::LEFT_CENTER,
                title,
                FontId::proportional(14.0),
                colors.primary,
            );
        }
        if self.feature_hub_mode && side.height() >= 390.0 {
            let y = row(3).top() + 4.0;
            ui.painter().line_segment(
                [pos2(top.x + 10.0, y), pos2(side.right() - 24.0, y)],
                Stroke::new(1.0_f32, colors.divider),
            );
            let quick = row(3).translate(vec2(0.0, 18.0));
            let resp = ui
                .interact(quick, ui.id().with("quick_send"), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.hovered() {
                ui.painter().rect_filled(quick, 10.0, colors.hover);
            }
            let icon =
                Rect::from_center_size(quick.left_center() + vec2(22.0, 0.0), Vec2::splat(20.0));
            if !artwork::tinted(ui, "midrop", icon, colors.secondary)
                && !artwork::paint(ui, "badge", icon)
            {
                draw_device_glyph(ui, icon.center(), 1, colors.link, 0.9);
            }
            ui.painter().text(
                quick.left_center() + vec2(42.0, 0.0),
                Align2::LEFT_CENTER,
                "小米互传",
                FontId::proportional(14.0),
                colors.primary,
            );
            if resp.clicked() {
                self.send_window(ui.ctx());
            }
        }
        self.account_link(
            ui,
            Rect::from_min_size(side.left_bottom() + vec2(14.0, -76.0), vec2(width, 56.0)),
        );
    }

    fn connect_settings(&mut self, ui: &mut Ui) -> bool {
        heading(ui, "内容同步");
        let mut dirty = options(
            ui,
            &mut [(
                "跨设备剪贴板",
                "在电脑和已连接的小米设备间同步文字和图片",
                &mut self.config.clipboard_sync_enabled,
                "tg_clip",
            )],
        );
        ui.add_space(4.0);
        let scope = match self.config.clipboard_sync_mode {
            ClipboardSyncMode::All => "所有设备".to_owned(),
            ClipboardSyncMode::AllowList => {
                format!("已选 {} 台", self.config.clipboard_target_peers.len())
            }
        };
        let row = group(ui, 42.0);
        if peers::details(ui, row, "剪贴板同步范围", &scope) {
            self.settings_sub_page = SettingsSubPage::ClipboardSync;
            self.refresh_devices();
            ui.ctx().request_repaint();
        }
        ui.add_space(12.0);
        heading(ui, "小米互传");
        let confirmation = if cfg!(any(target_os = "windows", target_os = "linux")) {
            "关闭后，每次接收文件前都需要你确认"
        } else {
            "此平台没有确认窗口，关闭后将拒收文件"
        };
        dirty |= options(
            ui,
            &mut [
                (
                    "自动接收文件",
                    confirmation,
                    &mut self.config.auto_accept_incoming,
                    "tg_auto_acc",
                ),
                (
                    "高速传输",
                    "允许使用 Wi-Fi 直连，可能会短暂断开当前网络",
                    &mut self.config.high_speed_transfer,
                    "tg_high_speed",
                ),
                #[cfg(target_os = "windows")]
                (
                    "传输进度悬浮窗",
                    "发送或接收时显示进度卡片",
                    &mut self.config.show_transfer_popup,
                    "tg_popup",
                ),
                (
                    "接收完成后打开文件夹",
                    "传输完成时打开保存位置",
                    &mut self.config.auto_open_folder_on_receive,
                    "tg_open_dir",
                ),
            ],
        );
        ui.add_space(4.0);
        let row = group(ui, 42.0);
        let state = if self.config.lan_pc_transfer_enabled {
            "已开启"
        } else {
            "已关闭"
        };
        if peers::details(ui, row, "局域网电脑互传（实验性）", state) {
            self.settings_sub_page = SettingsSubPage::LanPcTransfer;
            ui.ctx().request_repaint();
        }
        ui.add_space(12.0);
        self.directory_settings(ui);
        dirty
    }

    fn general_settings(&mut self, ui: &mut Ui) -> bool {
        heading(ui, "外观");
        let mut dirty = segments(
            ui,
            &mut self.config.appearance,
            &[
                (Appearance::System, "跟随系统"),
                (Appearance::Light, "浅色"),
                (Appearance::Dark, "深色"),
            ],
        );
        if dirty {
            self.theme.select(ui.ctx(), self.config.appearance);
        }
        ui.add_space(14.0);
        heading(ui, "本机");
        self.device_settings(ui);
        ui.add_space(14.0);
        heading(ui, "启动与窗口");
        dirty |= options(
            ui,
            &mut [
                (
                    "开机自动启动",
                    "登录系统时在后台启动轻量版",
                    &mut self.config.auto_start,
                    "tg_autostart",
                ),
                (
                    "显示托盘图标",
                    "从系统托盘打开设置或发送文件",
                    &mut self.config.show_tray_icon,
                    "tg_tray",
                ),
                #[cfg(target_os = "windows")]
                (
                    "右键菜单和「发送到」",
                    "在文件资源管理器中添加发送入口",
                    &mut self.config.show_shell_menu,
                    "tg_shell_menu",
                ),
                (
                    "系统原生标题栏",
                    "重新打开窗口后生效",
                    &mut self.config.native_titlebar,
                    "tg_native_titlebar",
                ),
            ],
        );
        ui.add_space(10.0);
        let mode = group(ui, 52.0);
        dirty |= paint_tray_mode_row(ui, mode, 16.0, &mut self.config.tray_open_mode);
        #[cfg(windows)]
        self.firewall_settings(ui);
        dirty
    }

    #[cfg(windows)]
    fn firewall_settings(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        let busy = self.firewall_rx.is_some();
        let enabled = !self.preview_mode && !self.ipc_blocked && !busy;
        ui.add_space(14.0);
        heading(ui, "Windows 防火墙入站放行");
        egui::Frame::new()
            .fill(colors.card)
            .corner_radius(12)
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let hint = if self.preview_mode {
                    "预览模式不修改防火墙规则。"
                } else if busy {
                    "正在等待管理员授权并写入规则…"
                } else {
                    "仅允许本地子网通过 TCP/UDP 访问本程序。点击后需管理员授权。"
                };
                ui.label(egui::RichText::new(hint).size(12.0).color(colors.secondary));
                ui.add_space(8.0);
                let clicked = ui
                    .add_enabled_ui(enabled, |ui| {
                        let label = if busy { "配置中…" } else { "一键配置" };
                        super::soft_button(ui, label, vec2(92.0, 30.0)).clicked()
                    })
                    .inner;
                if enabled && clicked {
                    self.start_firewall_config(ui.ctx());
                }
                if let Some((ok, message)) = &self.firewall_status {
                    ui.add_space(8.0);
                    let color = if *ok { colors.success } else { colors.warning };
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(message.as_str())
                                .size(12.0)
                                .color(color),
                        )
                        .wrap(),
                    );
                }
            });
    }

    fn about_settings(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        let ctx = ui.ctx().clone();
        let w = ui.available_width();
        let area = group(ui, 86.0);
        let icon = Rect::from_center_size(area.left_center() + vec2(41.0, 0.0), Vec2::splat(54.0));
        if !artwork::paint(ui, "app", icon) {
            draw_device_glyph(ui, icon.center(), 4, colors.link, 1.5);
        }
        ui.painter().text(
            icon.right_center() + vec2(12.0, -11.0),
            Align2::LEFT_CENTER,
            "小米互联轻量版",
            FontId::proportional(16.0),
            colors.primary,
        );
        let version = format!(
            "v{}  ·  {}  ·  非官方客户端",
            env!("CARGO_PKG_VERSION"),
            option_env!("MI_HC_BUILD_SHA").unwrap_or("dev")
        );
        ui.painter().text(
            icon.right_center() + vec2(12.0, 13.0),
            Align2::LEFT_CENTER,
            fit_line(ui, &version, w - 94.0, 12.0),
            FontId::proportional(12.0),
            colors.secondary,
        );
        ui.add_space(12.0);
        self.render_check_update_footer(ui, &ctx, w);
        ui.add_space(24.0);
        heading(ui, "设备与诊断");
        for (i, label) in ["局域网设备", "日志诊断与反馈", "运行日志"]
            .into_iter()
            .enumerate()
        {
            let row = group(ui, 42.0);
            let resp = ui
                .interact(row, ui.id().with(("about", i)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            ui.painter().text(
                row.left_center() + vec2(16.0, 0.0),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(13.0),
                if resp.hovered() {
                    colors.link
                } else {
                    colors.primary
                },
            );
            artwork::glyph(
                ui,
                "chevron-right",
                row.right_center() - vec2(24.0, 0.0),
                16.0,
                colors.muted,
                "›",
            );
            if resp.clicked() {
                match i {
                    0 => {
                        self.show_devices_modal = true;
                        self.refresh_devices();
                    }
                    1 => {
                        self.start_diagnostics(&ctx);
                        self.show_diagnostics_modal = true;
                    }
                    _ => self.show_logs_modal = true,
                }
            }
            ui.add_space(5.0);
        }
        if self.feature_hub_mode {
            ui.add_space(20.0);
            let (quit, _) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
            if link(ui, quit, "退出程序", colors.error) {
                self.persist_window_pos_sync(&ctx);
                if let Some(d) = &self.daemon {
                    d.send_shutdown_and_flush(Duration::from_millis(800));
                }
                self.allow_quit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    pub(super) fn render_settings(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let colors = palette(ui);
                let rect = ui.max_rect();
                let radius = if self.native_titlebar { 0 } else { 22 };
                let wide = rect.width() >= 588.0;
                let sw = if wide {
                    (rect.width() * 0.27).clamp(168.0, 202.0)
                } else {
                    0.0
                };
                let (side, right) = rect.split_left_right_at_x(rect.left() + sw);
                ui.painter().rect_filled(rect, radius, colors.window);
                if wide {
                    ui.painter().rect_filled(
                        side,
                        CornerRadius {
                            nw: radius,
                            sw: radius,
                            ..Default::default()
                        },
                        colors.sidebar,
                    );
                    self.navigation(ui, side);
                }
                let top = Rect::from_min_size(
                    rect.left_top() + vec2(20.0, 13.0),
                    vec2(rect.width() - 40.0, 32.0),
                );
                if super::chrome(ui, frame, top, self.native_titlebar, "小米互联轻量版") {
                    self.close_or_hide(ctx);
                }
                let inner = right.shrink2(vec2(if wide { 28.0 } else { 14.0 }, 0.0));
                let mut content = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_max(
                    inner.left_top() + vec2(0.0, 56.0),
                    inner.right_bottom() - vec2(0.0, 14.0),
                )));
                content.spacing_mut().item_spacing.y = 0.0;
                let width = content.available_width();
                if !wide {
                    if let Some(idx) = super::centered_link_bar(
                        &mut content,
                        width,
                        &["互联", "通用", "关于", "账号"],
                    ) {
                        self.settings_sub_page = SettingsSubPage::Main;
                        match idx {
                            0 => self.settings_tab = Tab::Connect,
                            1 => self.settings_tab = Tab::General,
                            2 => self.settings_tab = Tab::About,
                            _ => self.navigate(ctx, Screen::Login, self.feature_hub_mode),
                        }
                    }
                    content.add_space(8.0);
                }
                let (title, _) = content.allocate_exact_size(vec2(width, 36.0), Sense::hover());
                let subpage = self.settings_sub_page;
                if subpage != SettingsSubPage::Main {
                    self.detail_header(&content, title);
                } else {
                    content.painter().text(
                        title.left_center(),
                        Align2::LEFT_CENTER,
                        match self.settings_tab {
                            Tab::Connect => "互联设置",
                            Tab::General => "通用",
                            Tab::About => "关于与帮助",
                        },
                        FontId::proportional(24.0),
                        colors.primary,
                    );
                    if self.feature_hub_mode {
                        let button = Rect::from_center_size(
                            title.right_center() - vec2(46.0, 0.0),
                            vec2(92.0, 30.0),
                        );
                        if link(&content, button, "发送文件", colors.link) {
                            self.send_window(ctx);
                        }
                    }
                }
                content.add_space(14.0);
                let footer = if self.feature_hub_mode { 60.0 } else { 66.0 };
                let height = (content.available_height() - footer).max(60.0);
                let dirty = egui::ScrollArea::vertical()
                    .id_salt(("settings", self.settings_tab as u8, subpage as u8))
                    .auto_shrink([false, false])
                    .max_height(height)
                    .show(&mut content, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        match self.settings_tab {
                            Tab::Connect => match subpage {
                                SettingsSubPage::Main => self.connect_settings(ui),
                                SettingsSubPage::ClipboardSync => self.clipboard_settings(ui),
                                SettingsSubPage::LanPcTransfer => self.pc_settings(ui),
                            },
                            Tab::General => self.general_settings(ui),
                            Tab::About => {
                                self.about_settings(ui);
                                false
                            }
                        }
                    })
                    .inner;
                if dirty {
                    self.save_config(ctx);
                }
                content.add_space(14.0);
                content.horizontal(|ui| {
                    let w = ui.available_width();
                    let bw = if self.feature_hub_mode || subpage != SettingsSubPage::Main {
                        96.0
                    } else {
                        128.0
                    };
                    let (back, _) =
                        ui.allocate_exact_size(vec2(w - bw - 10.0, 36.0), Sense::hover());
                    if self.feature_hub_mode || subpage != SettingsSubPage::Main {
                        ui.painter().text(
                            back.left_center(),
                            Align2::LEFT_CENTER,
                            format!("已连接 {} 台设备", self.connected_peers.len()),
                            FontId::proportional(12.0),
                            colors.secondary,
                        );
                    } else if link(
                        ui,
                        Rect::from_min_size(back.min, vec2(88.0, 36.0)),
                        "上一步",
                        colors.secondary,
                    ) {
                        self.navigate(ctx, Screen::Login, false);
                    }
                    if primary_button(
                        ui,
                        if subpage != SettingsSubPage::Main {
                            "返回"
                        } else if self.feature_hub_mode {
                            "完成"
                        } else {
                            "下一步"
                        },
                        bw,
                        36.0,
                    )
                    .clicked()
                    {
                        if subpage != SettingsSubPage::Main {
                            self.settings_sub_page = SettingsSubPage::Main;
                            ctx.request_repaint();
                            return;
                        }
                        self.save_config(ctx);
                        if self.feature_hub_mode {
                            self.close_or_hide(ctx);
                        } else {
                            self.navigate(ctx, Screen::Launch, false);
                        }
                    }
                });
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    Stroke::new(1.0_f32, colors.outline),
                    egui::StrokeKind::Inside,
                );
            });
    }
}

impl MiApp {
    fn device_settings(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        let context = ui.ctx().clone();
        let ctx = &context;
        let width = ui.available_width();
        let dc = group(ui, 94.0);
        let pad = 16.0_f32;
        let inner_w = width - pad * 2.0;
        ui.painter().text(
            Pos2::new(dc.left() + pad, dc.top() + 18.0),
            Align2::LEFT_CENTER,
            "本机设备名称",
            FontId::proportional(13.0),
            colors.primary,
        );
        let restore_w = 76.0_f32;
        let dev_input_w = inner_w - restore_w - 8.0;
        let dev_input_rect = Rect::from_min_size(
            Pos2::new(dc.left() + pad, dc.top() + 32.0),
            Vec2::new(dev_input_w, 30.0),
        );
        let mut dev_edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(dev_input_rect));
        let dev_te = egui::TextEdit::singleline(&mut self.device_name_text)
            .char_limit(64)
            .desired_width(dev_input_w)
            .font(FontId::proportional(12.0))
            .vertical_align(Align::Center)
            .margin(Margin::symmetric(10, 5));
        let dev_resp = dev_edit_ui.add_sized(Vec2::new(dev_input_w, 30.0), dev_te);
        let (enter_pressed, next_ime_composing, suppress_enter) = ui.input(|i| {
            let enter = i.key_pressed(egui::Key::Enter);
            let (composing, suppress) =
                super::resolve_device_name_ime_state(self.device_name_ime_composing, &i.events);
            (enter, composing, suppress)
        });
        if dev_resp.has_focus() || dev_resp.lost_focus() {
            self.device_name_ime_composing = next_ime_composing;
        } else {
            self.device_name_ime_composing = false;
        }
        // While an IME composition is active (or just committed in this frame),
        // pressing Enter confirms the IME candidate rather than finishing
        // device-name editing. Re-focus the TextEdit if egui blurred it on Enter.
        let ime_enter_consumed = enter_pressed && suppress_enter;
        if ime_enter_consumed && dev_resp.lost_focus() {
            dev_resp.request_focus();
        }
        let dev_enter =
            !suppress_enter && enter_pressed && (dev_resp.has_focus() || dev_resp.lost_focus());
        let dev_finished = (!ime_enter_consumed && dev_resp.lost_focus()) || dev_enter;
        // Resolve the restore button before the lost-focus save:
        // clicking it also makes the text field lose focus in the
        // same frame, and handling lost_focus first would save the
        // typed name (one refresh) only to overwrite it with the
        // hostname (a second save/refresh). The rects are disjoint,
        // so painting the button here changes nothing visually.
        let restore_rect = Rect::from_min_size(
            Pos2::new(dev_input_rect.right() + 8.0, dc.top() + 32.0),
            Vec2::new(restore_w, 30.0),
        );
        let restore_clicked =
            paint_soft_button(ui, restore_rect, "恢复主机名", "btn_restore_hostname").clicked();
        if restore_clicked {
            // Skip any same-frame lost_focus/Enter save; the final
            // (and only) saved value is the hostname.
            self.device_name_ime_composing = false;
            let host = AppConfig::default().device_name;
            self.device_name_text = host.clone();
            self.config.device_name = host;
            self.save_config(ctx);
        } else if dev_finished {
            self.device_name_ime_composing = false;
            if dev_enter && dev_resp.has_focus() {
                dev_resp.surrender_focus();
            }
            // Same rule as the daemon's `sanitize_updated_config`:
            // trim, then reject empty or control-character names
            // (rolling the text field back to the current config
            // value instead of saving a name the daemon would
            // silently revert), otherwise keep at most 64 chars.
            let trimmed_name = self.device_name_text.trim();
            if trimmed_name.is_empty() || trimmed_name.chars().any(char::is_control) {
                self.device_name_text = self.config.device_name.clone();
            } else {
                let trimmed: String = trimmed_name.chars().take(64).collect();
                self.device_name_text = trimmed.clone();
                if self.config.device_name != trimmed {
                    self.config.device_name = trimmed;
                    self.save_config(ctx);
                }
            }
        }
        ui.painter().text(
            Pos2::new(dc.left() + pad, dc.top() + 76.0),
            Align2::LEFT_CENTER,
            "下次连接或重新发现设备时生效",
            FontId::proportional(10.8),
            colors.muted,
        );
    }
    fn directory_settings(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        let context = ui.ctx().clone();
        let ctx = &context;
        let width = ui.available_width();
        let c1 = group(ui, 110.0);
        let pad = 16.0_f32;
        let inner_w = width - pad * 2.0;

        let mut title = c1.left_top() + vec2(pad, 18.0);
        let icon = Rect::from_center_size(title + vec2(10.0, 0.0), Vec2::splat(20.0));
        if artwork::paint(ui, "folder", icon) {
            title.x += 26.0;
        }
        let label = if self.dir_exists {
            "接收文件夹"
        } else {
            "接收文件夹（收到文件时创建）"
        };
        ui.painter().text(
            title,
            Align2::LEFT_CENTER,
            fit_line(ui, label, c1.right() - pad - 80.0 - title.x, 13.0),
            FontId::proportional(13.0),
            if self.dir_exists {
                colors.primary
            } else {
                colors.warning
            },
        );
        let open_rect = Rect::from_min_size(
            Pos2::new(c1.right() - pad - 72.0, c1.top() + 6.0),
            Vec2::new(72.0, 24.0),
        );
        let open_resp = ui
            .interact(open_rect, ui.id().with("open_dir_lnk"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        ui.painter().text(
            Pos2::new(open_rect.right(), open_rect.center().y),
            Align2::RIGHT_CENTER,
            "打开文件夹",
            FontId::proportional(12.0),
            if open_resp.hovered() {
                colors.link_hover
            } else {
                colors.link
            },
        );
        if open_resp.clicked() && !self.preview_mode {
            let _ = std::fs::create_dir_all(&self.config.receive_dir);
            let _ = open::that(&self.config.receive_dir);
        }

        let browse_w = 72.0_f32;
        let input_w = inner_w - browse_w - 8.0;
        let input_rect = Rect::from_min_size(
            Pos2::new(c1.left() + pad, c1.top() + 34.0),
            Vec2::new(input_w, 30.0),
        );
        let mut edit_ui = ui.new_child(egui::UiBuilder::new().max_rect(input_rect));
        let te = egui::TextEdit::singleline(&mut self.path_text)
            .desired_width(input_w)
            .font(FontId::proportional(12.0))
            .vertical_align(Align::Center)
            .margin(Margin::symmetric(10, 5));
        let te_resp = edit_ui.add_sized(Vec2::new(input_w, 30.0), te);
        if te_resp.changed() {
            // Do not mutate `self.config.receive_dir` until validated on
            // blur so invalid edits never leak into unrelated saves (M-14).
            self.schedule_dir_exists_check(ctx, 250);
        }
        if te_resp.lost_focus() {
            let trimmed = self.path_text.trim();
            let candidate = PathBuf::from(trimmed);
            if !trimmed.is_empty() && !trimmed.contains('\0') && candidate.is_absolute() {
                if self.config.receive_dir != candidate {
                    self.config.receive_dir = candidate;
                }
                self.save_config(ctx);
            } else {
                // Roll back the invalid draft to the last valid directory (M-14).
                self.path_text = self.config.receive_dir.display().to_string();
                self.logs
                    .push_back("接收目录无效（须为非空绝对路径），已恢复原目录。".into());
            }
        }

        let browse_rect = Rect::from_min_size(
            Pos2::new(input_rect.right() + 8.0, c1.top() + 34.0),
            Vec2::new(browse_w, 30.0),
        );
        if paint_soft_button(ui, browse_rect, "更改路径", "btn_browse_dir").clicked()
            && let Some(dir) = rfd::FileDialog::new().pick_folder()
        {
            self.path_text = dir.display().to_string();
            self.config.receive_dir = dir;
            self.save_config(ctx);
        }

        let presets = self.dir_presets.clone();
        let gap = 6.0_f32;
        let pw = (inner_w - gap * 3.0) / 4.0;
        for (i, (label, path)) in presets.into_iter().enumerate() {
            let pr = Rect::from_min_size(
                Pos2::new(c1.left() + pad + i as f32 * (pw + gap), c1.top() + 74.0),
                Vec2::new(pw, 24.0),
            );
            if paint_preset_button(ui, pr, label, ("preset_dir", i)).clicked() {
                self.path_text = path.display().to_string();
                self.config.receive_dir = path;
                self.save_config(ctx);
            }
        }
    }
}
