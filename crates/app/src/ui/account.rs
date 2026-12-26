use super::{
    DaemonCommand, MiApp, Screen, artwork, centered_link_bar, draw_default_avatar, draw_demo_qr,
    fit_line, palette, primary_button, soft_button,
};
use egui::{Align, Align2, Color32, FontId, Layout, Rect, Sense, Ui, Vec2, pos2, vec2};

fn line(ui: &mut Ui, text: &str, font: f32, height: f32, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    ui.painter().text(
        r.center(),
        Align2::CENTER_CENTER,
        fit_line(ui, text, r.width(), font),
        FontId::proportional(font),
        color,
    );
}

impl MiApp {
    fn request_qr(&mut self) {
        self.show_qr_panel = true;
        if let Some(d) = &self.daemon {
            if d.tx.try_send(DaemonCommand::StartQrLogin).is_ok() {
                self.qr_tex = None;
                self.qr_status = "正在获取二维码…".into();
            } else {
                self.qr_status = "无法获取二维码，请稍后重试".into();
            }
        }
    }

    pub(super) fn render_login(&mut self, ui: &mut Ui, ctx: &egui::Context, width: f32) {
        let colors = palette(ui);
        let account = self.account.as_ref().filter(|_| !self.show_qr_panel);
        let body_w = width.min(400.0);
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(12.0);
            if let Some(acc) = account {
                let (icon, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
                if !artwork::paint(ui, "app", icon) {
                    super::draw_device_glyph(ui, icon.center(), 4, colors.link, 2.0);
                }
                ui.add_space(10.0);
                line(ui, "小米账号", 20.0, 28.0, colors.primary);
                ui.add_space(28.0);
                let (r, _) = ui.allocate_exact_size(vec2(body_w, 204.0), Sense::hover());
                ui.painter().rect_filled(r, 20.0, ui.visuals().window_fill);
                let avatar =
                    Rect::from_center_size(r.center_top() + vec2(0.0, 54.0), Vec2::splat(68.0));
                if let Some(tex) = &self.avatar_tex {
                    ui.painter().image(
                        tex.id(),
                        avatar,
                        Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    draw_default_avatar(ui, avatar);
                }
                let state = format!(
                    "已连接 {} 台设备  ·  剪贴板{}",
                    self.connected_peers.len(),
                    if self.config.clipboard_sync_enabled {
                        "已开启"
                    } else {
                        "已关闭"
                    }
                );
                for (text, y, size, color) in [
                    (acc.display_name(), 114.0, 18.0, colors.primary),
                    (
                        format!("小米账号 ID：{}", acc.user_id),
                        141.0,
                        13.0,
                        colors.secondary,
                    ),
                    (state, 175.0, 13.0, colors.link),
                ] {
                    ui.painter().text(
                        r.center_top() + vec2(0.0, y),
                        Align2::CENTER_CENTER,
                        fit_line(ui, &text, r.width() - 24.0, size),
                        FontId::proportional(size),
                        color,
                    );
                }
            } else {
                line(ui, "扫码登录", 20.0, 30.0, colors.primary);
                ui.add_space(12.0);
                line(
                    ui,
                    "请在小米手机或平板的「设置」中",
                    14.0,
                    19.0,
                    colors.secondary,
                );
                line(ui, "打开「小米账号」并扫一扫", 14.0, 19.0, colors.secondary);
                ui.add_space(20.0);
                let side = width.min(220.0);
                if let Some(tex) = &self.qr_tex {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
                    ui.painter().rect_filled(r.expand(5.0), 8.0, Color32::WHITE);
                    ui.painter().image(
                        tex.id(),
                        r,
                        Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else if self.preview_mode {
                    draw_demo_qr(ui, side);
                } else {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
                    ui.painter().rect_filled(r, 12.0, ui.visuals().window_fill);
                    let mark =
                        Rect::from_center_size(r.center() - vec2(0.0, 12.0), Vec2::splat(64.0));
                    if !artwork::paint(ui, "app", mark) {
                        super::draw_device_glyph(ui, mark.center(), 1, colors.link, 2.0);
                    }
                    ui.painter().text(
                        r.center() + vec2(0.0, 42.0),
                        Align2::CENTER_CENTER,
                        "点击下方按钮获取二维码",
                        FontId::proportional(13.0),
                        colors.secondary,
                    );
                }
                ui.add_space(10.0);
                let status = if self.preview_mode {
                    "示例二维码 · 仅供预览"
                } else {
                    &self.qr_status
                };
                line(ui, status, 12.0, 20.0, colors.secondary);
            }
        });
        ui.add_space(16.0);
        if self.account.is_some() && !self.show_qr_panel {
            match centered_link_bar(ui, width, &["切换账号", "退出登录", "刷新"]) {
                Some(0) => self.request_qr(),
                Some(1) => {
                    self.avatar_tex = None;
                    self.avatar_loaded_path = None;
                    self.show_qr_panel = false;
                    if let Some(d) = &self.daemon {
                        let _ = d.tx.try_send(DaemonCommand::Logout);
                    } else if self.preview_mode {
                        self.account = None;
                    }
                }
                Some(2) => self.refresh_devices(),
                _ => {}
            }
        } else {
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                if soft_button(
                    ui,
                    if self.qr_tex.is_some() || self.preview_mode {
                        "刷新二维码"
                    } else {
                        "获取二维码"
                    },
                    vec2(148.0, 32.0),
                )
                .clicked()
                {
                    self.request_qr();
                }
            });
            if self.account.is_some() && centered_link_bar(ui, width, &["返回当前账号"]).is_some()
            {
                self.show_qr_panel = false;
            }
        }
        ui.add_space(if self.show_qr_panel { 10.0 } else { 24.0 });
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            if primary_button(
                ui,
                if self.feature_hub_mode {
                    "返回设置"
                } else {
                    "下一步"
                },
                body_w.min(336.0),
                40.0,
            )
            .clicked()
            {
                self.navigate(ctx, Screen::Settings, self.feature_hub_mode);
            }
            ui.add_space(12.0);
            line(
                ui,
                "轻量版仅使用扫码登录，凭据保存在本机",
                12.0,
                20.0,
                colors.secondary,
            );
        });
    }

    pub(super) fn render_launch(&mut self, ui: &mut Ui, ctx: &egui::Context, width: f32) {
        let colors = palette(ui);
        let (hero, _) = ui.allocate_exact_size(vec2(width, 146.0), Sense::hover());
        let image = Rect::from_center_size(hero.center(), vec2(276.0, 144.6));
        if !artwork::paint(ui, "intro", image) {
            super::draw_device_glyph(ui, image.center(), 4, colors.link, 3.6);
        }
        line(ui, "准备就绪", 22.0, 34.0, colors.primary);
        line(
            ui,
            "窗口关闭后，互联服务将在后台运行",
            13.0,
            24.0,
            colors.secondary,
        );
        ui.add_space(22.0);
        let rows = [
            (
                "小米账号",
                self.account
                    .as_ref()
                    .map(|acc| acc.display_name())
                    .unwrap_or_else(|| "未登录".into()),
            ),
            ("接收文件夹", self.config.receive_dir.display().to_string()),
            (
                "跨设备剪贴板",
                if self.config.clipboard_sync_enabled {
                    "已开启"
                } else {
                    "已关闭"
                }
                .to_owned(),
            ),
            (
                "后台运行",
                format!(
                    "{} · {}",
                    if self.config.auto_start {
                        "开机启动"
                    } else {
                        "手动启动"
                    },
                    if self.config.show_tray_icon {
                        "显示托盘"
                    } else {
                        "隐藏托盘"
                    }
                ),
            ),
        ];
        let (card, _) = ui.allocate_exact_size(vec2(width, 168.0), Sense::hover());
        ui.painter().rect_filled(card, 12.0, colors.card);
        for (i, (k, v)) in rows.into_iter().enumerate() {
            let r = Rect::from_min_size(card.min + vec2(0.0, i as f32 * 42.0), vec2(width, 42.0))
                .shrink2(vec2(16.0, 0.0));
            if i > 0 {
                ui.painter().line_segment(
                    [r.left_top(), r.right_top()],
                    egui::Stroke::new(1.0_f32, colors.divider),
                );
            }
            ui.painter().text(
                r.left_center(),
                Align2::LEFT_CENTER,
                k,
                FontId::proportional(13.0),
                colors.primary,
            );
            ui.painter().text(
                r.right_center(),
                Align2::RIGHT_CENTER,
                fit_line(ui, &v, r.width() - 100.0, 13.0),
                FontId::proportional(13.0),
                colors.secondary,
            );
            ui.interact(r, ui.id().with(("summary", i)), Sense::hover())
                .on_hover_text(v);
        }
        ui.add_space(24.0);
        if primary_button(ui, "启动互联服务", width, 40.0).clicked() {
            self.config.setup_completed = true;
            self.save_config(ctx);
            if let Some(d) = &self.daemon
                && !d.send_reliable(
                    DaemonCommand::StartService,
                    std::time::Duration::from_millis(250),
                )
            {
                self.push_log("启动服务指令未能入队，请重试。".into());
                return;
            }
            self.feature_hub_mode = true;
            self.screen = Screen::Settings;
            self.close_or_hide(ctx);
        }
        ui.add_space(10.0);
        if centered_link_bar(ui, width, &["返回设置"]).is_some() {
            self.navigate(ctx, Screen::Settings, false);
        }
    }
}
