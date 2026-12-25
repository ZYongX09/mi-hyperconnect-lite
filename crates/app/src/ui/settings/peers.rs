use super::{
    BLUE, CARD_BG, DIVIDER, MiApp, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, artwork, fit_line,
    group, heading, link, options,
};
use crate::ui::SettingsSubPage;
use egui::{Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, vec2};
use mi_core::{
    ClipboardSyncMode,
    config::{clipboard_peer_target_key, is_pc_device_type},
    discovery::DeviceEndpoint,
};

struct Target {
    key: String,
    name: String,
    device_type: u32,
    connected: bool,
}

impl Target {
    fn matches(&self, entry: &str) -> bool {
        let entry = entry.trim();
        !entry.is_empty()
            && (entry.eq_ignore_ascii_case(&self.key)
                || entry.eq_ignore_ascii_case(self.name.trim()))
    }

    fn set_selected(&self, selected: &mut Vec<String>, on: bool) {
        if !on {
            selected.retain(|s| !self.matches(s));
        } else if !self.key.is_empty() && !selected.iter().any(|s| self.matches(s)) {
            selected.push(self.key.clone());
        }
    }
}

fn targets(
    devices: &[DeviceEndpoint],
    connected: &[(std::net::Ipv4Addr, u16)],
    saved: &[String],
) -> Vec<Target> {
    let mut entries: Vec<Target> = Vec::new();
    for ep in devices {
        let key = clipboard_peer_target_key(&ep.instance, &ep.name);
        if key.is_empty() {
            continue;
        }
        let online = connected.contains(&(ep.ip, ep.port));
        if let Some(prev) = entries
            .iter_mut()
            .find(|t| t.key.eq_ignore_ascii_case(&key))
        {
            prev.connected |= online;
            continue;
        }
        entries.push(Target {
            key,
            name: ep.name.clone(),
            device_type: ep.device_type,
            connected: online,
        });
    }
    for entry in saved {
        let key = entry.trim();
        if !key.is_empty() && !entries.iter().any(|t| t.matches(key)) {
            entries.push(Target {
                key: key.into(),
                name: key.into(),
                device_type: 0,
                connected: false,
            });
        }
    }
    entries
}

pub(super) fn details(ui: &Ui, row: Rect, title: &str, value: &str) -> bool {
    let resp = ui
        .interact(row, ui.id().with(title), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() || resp.has_focus() {
        ui.painter()
            .rect_filled(row, 10.0, Color32::from_black_alpha(9));
    }
    ui.painter().text(
        row.left_center() + vec2(16.0, 0.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(13.0),
        TEXT_PRIMARY,
    );
    ui.painter().text(
        row.right_center() - vec2(38.0, 0.0),
        Align2::RIGHT_CENTER,
        fit_line(ui, value, (row.width() - 166.0).max(44.0), 12.0),
        FontId::proportional(12.0),
        TEXT_SECONDARY,
    );
    artwork::glyph(
        ui,
        "chevron-right",
        row.right_center() - vec2(22.0, 0.0),
        16.0,
        TEXT_MUTED,
        "›",
    );
    resp.clicked()
}

impl MiApp {
    pub(super) fn detail_header(&mut self, ui: &Ui, rect: Rect) {
        let title = match self.settings_sub_page {
            SettingsSubPage::ClipboardSync => "剪贴板同步范围",
            SettingsSubPage::LanPcTransfer => "局域网电脑互传",
            SettingsSubPage::Main => return,
        };
        let back = Rect::from_center_size(rect.left_center() + vec2(14.0, 0.0), Vec2::splat(30.0));
        let response = ui
            .interact(back, ui.id().with("back_to_connect"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("返回互联设置");
        if response.hovered() {
            ui.painter().circle_filled(back.center(), 15.0, CARD_BG);
        }
        artwork::glyph(ui, "chevron-left", back.center(), 20.0, TEXT_PRIMARY, "‹");
        ui.painter().text(
            rect.left_center() + vec2(38.0, 0.0),
            Align2::LEFT_CENTER,
            title,
            FontId::proportional(22.0),
            TEXT_PRIMARY,
        );
        if response.clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.settings_sub_page = SettingsSubPage::Main;
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn clipboard_settings(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = options(
            ui,
            &mut [
                (
                    "跨设备剪贴板",
                    "关闭后，所有设备都停止收发剪贴板内容",
                    &mut self.config.clipboard_sync_enabled,
                    "sub_clip",
                ),
                #[cfg(target_os = "windows")]
                (
                    "剪贴板同步提示",
                    "同步时显示通知",
                    &mut self.config.show_clipboard_popup,
                    "sub_clip_popup",
                ),
            ],
        );
        ui.add_space(18.0);
        heading(ui, "同步范围");
        let card = group(ui, 44.0).shrink(4.0);
        let (all, selected) = card.split_left_right_at_fraction(0.5);
        for (r, mode, title) in [
            (all, ClipboardSyncMode::All, "所有设备"),
            (selected, ClipboardSyncMode::AllowList, "仅指定设备"),
        ] {
            let active = self.config.clipboard_sync_mode == mode;
            if active {
                ui.painter().rect_filled(r, 9.0, Color32::WHITE);
            }
            if link(ui, r, title, if active { BLUE } else { TEXT_SECONDARY }) && !active {
                self.config.clipboard_sync_mode = mode;
                dirty = true;
            }
        }
        ui.add_space(8.0);
        let restricted = self.config.clipboard_sync_mode == ClipboardSyncMode::AllowList;
        let tip = if !restricted {
            "与所有已连接的同账号设备双向同步。"
        } else if self.config.clipboard_target_peers.is_empty() {
            "尚未选择设备，当前不会同步任何剪贴板内容。"
        } else {
            "只与勾选的设备双向同步。离线设备可取消选择。"
        };
        ui.label(egui::RichText::new(tip).size(12.0).color(TEXT_SECONDARY));
        if !restricted {
            return dirty;
        }
        ui.add_space(18.0);
        let entries = targets(
            &self.devices,
            &self.connected_peers,
            &self.config.clipboard_target_peers,
        );
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
        ui.painter().text(
            bar.left_center() + vec2(4.0, 0.0),
            Align2::LEFT_CENTER,
            format!("已选 {} 台", self.config.clipboard_target_peers.len()),
            FontId::proportional(13.0),
            TEXT_SECONDARY,
        );
        let action =
            |dx, w| Rect::from_center_size(bar.right_center() - vec2(dx, 0.0), vec2(w, 26.0));
        if link(ui, action(108.0, 76.0), "全选在线", BLUE) {
            for entry in entries.iter().filter(|t| t.connected) {
                entry.set_selected(&mut self.config.clipboard_target_peers, true);
            }
            dirty = true;
        }
        if link(ui, action(36.0, 58.0), "清空", BLUE) {
            self.config.clipboard_target_peers.clear();
            dirty = true;
        }
        if entries.is_empty() {
            let r = group(ui, 64.0);
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                "尚未发现设备，请检查局域网连接",
                FontId::proportional(13.0),
                TEXT_SECONDARY,
            );
        }
        for entry in entries {
            let row = group(ui, 52.0);
            let on = self
                .config
                .clipboard_target_peers
                .iter()
                .any(|key| entry.matches(key));
            let resp = ui
                .interact(
                    row,
                    ui.id().with(("clipboard_peer", &entry.key)),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(&entry.name);
            let center = row.left_center() + vec2(28.0, 0.0);
            let icon = match entry.device_type {
                1 => "phone",
                2 => "pad",
                4 | 21 => "pc",
                _ => "interconnect",
            };
            if !artwork::tinted(
                ui,
                icon,
                Rect::from_center_size(center, Vec2::splat(30.0)),
                if entry.device_type == 0 {
                    TEXT_SECONDARY
                } else {
                    Color32::WHITE
                },
            ) {
                crate::ui::draw_device_glyph(ui, center, entry.device_type, TEXT_SECONDARY, 1.0);
            }
            let pos = row.left_center() + vec2(56.0, 0.0);
            ui.painter().text(
                pos - vec2(0.0, 9.0),
                Align2::LEFT_CENTER,
                fit_line(ui, &entry.name, row.width() - 102.0, 13.0),
                FontId::proportional(13.0),
                TEXT_PRIMARY,
            );
            let status = if entry.connected {
                "已连接"
            } else if entry.device_type == 0 {
                "已保存 · 离线"
            } else {
                "已发现"
            };
            ui.painter().text(
                pos + vec2(0.0, 9.0),
                Align2::LEFT_CENTER,
                status,
                FontId::proportional(11.0),
                TEXT_MUTED,
            );
            let marker =
                Rect::from_center_size(row.right_center() - vec2(24.0, 0.0), Vec2::splat(20.0));
            if on {
                ui.painter().circle_filled(marker.center(), 10.0, BLUE);
                artwork::glyph(ui, "check", marker.center(), 15.0, Color32::WHITE, "✓");
            } else {
                ui.painter().rect_stroke(
                    marker,
                    10.0,
                    Stroke::new(
                        1.5_f32,
                        if resp.hovered() {
                            BLUE
                        } else {
                            Color32::from_gray(184)
                        },
                    ),
                    StrokeKind::Inside,
                );
            }
            if resp.clicked() {
                entry.set_selected(&mut self.config.clipboard_target_peers, !on);
                dirty = true;
            }
            ui.add_space(4.0);
        }
        if dirty {
            ui.ctx().request_repaint();
        }
        dirty
    }

    pub(super) fn pc_settings(&mut self, ui: &mut Ui) -> bool {
        heading(ui, "实验性功能");
        let dirty = options(
            ui,
            &mut [(
                "允许局域网电脑互传",
                "仅在信任的网络使用，两台电脑均需开启",
                &mut self.config.lan_pc_transfer_enabled,
                "sub_pc_lan",
            )],
        );
        ui.add_space(18.0);
        heading(ui, "运行状态");
        let enabled = self.config.lan_pc_transfer_enabled;
        let listen = if !enabled {
            "已关闭".into()
        } else if self.preview_mode {
            "预览模式 · 不监听".into()
        } else if let Some(port) = self.lan_pc_listening_port {
            format!("UDP {port}")
        } else if self.account.is_none() {
            "等待登录".into()
        } else {
            "尚未监听".into()
        };
        let broadcast = if enabled && !self.preview_mode && self.lan_pc_advertising {
            "已请求广播"
        } else {
            "未广播"
        };
        let count = self
            .devices
            .iter()
            .filter(|d| is_pc_device_type(d.device_type))
            .count();
        let card = group(ui, 132.0);
        for (i, (title, value)) in [
            ("入站监听", listen),
            ("mDNS 设备发现广播", broadcast.into()),
            ("附近电脑", format!("{count} 台")),
        ]
        .into_iter()
        .enumerate()
        {
            let row = Rect::from_min_size(
                card.min + vec2(0.0, i as f32 * 44.0),
                vec2(card.width(), 44.0),
            )
            .shrink2(vec2(16.0, 0.0));
            if i > 0 {
                ui.painter().line_segment(
                    [row.left_top(), row.right_top()],
                    Stroke::new(1.0_f32, DIVIDER),
                );
            }
            ui.painter().text(
                row.left_center(),
                Align2::LEFT_CENTER,
                title,
                FontId::proportional(13.0),
                TEXT_PRIMARY,
            );
            ui.painter().text(
                row.right_center(),
                Align2::RIGHT_CENTER,
                value,
                FontId::proportional(12.0),
                TEXT_SECONDARY,
            );
        }
        ui.add_space(18.0);
        ui.label(egui::RichText::new("两台电脑登录同一小米账号并接入同一局域网后，可在发送窗口选择对方。电脑之间只走局域网，不切换 Wi-Fi。关闭会停止电脑监听和广播，断开电脑会话，不关闭手机互传。").size(13.0).color(TEXT_SECONDARY));
        dirty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn online_selection_excludes_discovery_only_and_retains_offline_choices() {
        let mut phone =
            DeviceEndpoint::new(Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 1, 8), 4321);
        phone.instance = "Phone-A".into();
        phone.name = "手机".into();
        let mut pad = phone.clone();
        pad.ip = Ipv4Addr::new(192, 168, 1, 9);
        pad.instance = "Pad-B".into();
        pad.name = "平板".into();
        let mut saved = vec!["older-pc".to_string()];
        let entries = targets(
            &[phone.clone(), pad, phone.clone()],
            &[(phone.ip, phone.port)],
            &saved,
        );
        assert_eq!(entries.len(), 3);
        for entry in entries.iter().filter(|target| target.connected) {
            entry.set_selected(&mut saved, true);
        }
        assert_eq!(saved, ["older-pc", "phone-a"]);
        entries[2].set_selected(&mut saved, false);
        assert_eq!(saved, ["phone-a"]);
    }
}
