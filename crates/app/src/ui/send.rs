use super::{
    DaemonCommand, DeviceEndpoint, MiApp, Screen, SendUiMode,
    artwork::{self, FileKind},
    draw_device_glyph, handle_send_dispatch_result, palette, remove_sent_files,
};
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, UiBuilder,
    Vec2, pos2, vec2,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CELL_WIDTH: f32 = 112.0;
const CELL_HEIGHT: f32 = 138.0;
const GAP: f32 = 32.0;

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .replace(['\n', '\r'], " ")
}

fn size_text(size: u64) -> String {
    match size {
        0 => String::new(),
        1..1024 => format!("{size} B"),
        1024..1_048_576 => format!("{} KB", (size + 512) / 1024),
        1_048_576..10_485_760 => format!(
            "{:.1} MB",
            (size as f64 * 10.0 / 1_048_576.0).round() / 10.0
        ),
        _ => format!("{:.0} MB", (size as f64 / 1_048_576.0).round()),
    }
}

fn label(ui: &Ui, point: Pos2, align: Align2, text: &str, size: f32, color: Color32) {
    ui.painter()
        .text(point, align, text, FontId::proportional(size), color);
}

fn text_button(ui: &Ui, rect: Rect, title: &str, pill: bool) -> bool {
    let colors = palette(ui);
    let resp = ui
        .interact(rect, ui.id().with(title), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = resp.hovered() || resp.has_focus();
    let color = if pill {
        ui.painter().rect_filled(
            rect,
            16.0,
            if hot { colors.soft_hover } else { colors.soft },
        );
        colors.primary
    } else if hot {
        colors.link_hover
    } else {
        colors.link
    };
    label(
        ui,
        rect.center(),
        Align2::CENTER_CENTER,
        title,
        if pill { 13.0 } else { 12.0 },
        color,
    );
    resp.clicked()
}

fn summary(ui: &Ui, side: Rect, files: &[PathBuf], preview: bool) {
    let colors = palette(ui);
    let Some(path) = files.first() else { return };
    let file = name(path);
    let meta = if preview { None } else { path.metadata().ok() };
    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
    let detail = if files.len() > 1 {
        format!("{} 个文件", files.len())
    } else if preview {
        size_text(1_310_720)
    } else {
        match meta {
            Some(m) if m.is_dir() => "文件夹".into(),
            Some(m) => size_text(m.len()),
            None => "文件不可用".into(),
        }
    };
    let width = (side.width() - 48.0).max(66.0);
    let mut job = egui::text::LayoutJob::simple(
        file.clone(),
        FontId::proportional(15.0),
        colors.primary,
        width,
    );
    job.halign = egui::Align::Center;
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = 3;
    job.sections[0].format.line_height = Some(20.0);
    let mut galley = ui.painter().layout_job(job.clone());
    if galley.elided {
        let chars = file.chars().count();
        let ext = path
            .extension()
            .map_or(0, |e| e.to_string_lossy().chars().count() + 1);
        let tail = ext.clamp(8, 12).min(chars);
        let mut n = (width / 15.0 * 3.0) as usize;
        while n > 0 {
            job.text = format!(
                "{}…{}",
                file.chars().take(n.min(chars - tail)).collect::<String>(),
                file.chars().skip(chars - tail).collect::<String>()
            );
            job.sections[0].byte_range = 0..job.text.len();
            galley = ui.painter().layout_job(job.clone());
            if !galley.elided {
                break;
            }
            n -= 1;
        }
    }
    let center = side.center();
    let top =
        center.y - (128.0 + galley.size().y + if detail.is_empty() { 0.0 } else { 22.0 }) * 0.5;
    let rect = Rect::from_center_size(pos2(center.x, top + 60.0), Vec2::splat(88.0));
    let kind = if is_dir {
        FileKind::Folder
    } else {
        FileKind::for_name(&file)
    };
    kind.paint(ui, rect);
    let line_bottom = top + 128.0 + galley.size().y;
    ui.painter()
        .galley(pos2(center.x, top + 128.0), galley, colors.primary);
    label(
        ui,
        pos2(center.x, line_bottom + 12.0),
        Align2::CENTER_CENTER,
        &detail,
        13.0,
        colors.secondary,
    );
    ui.interact(side, ui.id().with("send_overview"), Sense::hover())
        .on_hover_ui(|ui| {
            ui.set_max_width(320.0);
            for path in files.iter().take(8) {
                ui.label(name(path));
            }
            if files.len() > 8 {
                ui.label(format!("共 {} 项", files.len()));
            }
        });
}

fn target_still_present(devices: &[DeviceEndpoint], selected: &DeviceEndpoint) -> bool {
    if selected.instance.starts_with("ble:") {
        devices.iter().any(|ep| ep.instance == selected.instance)
    } else {
        devices.contains(selected)
    }
}

fn device_grid(
    ui: &mut Ui,
    area: Rect,
    devices: &[DeviceEndpoint],
    connected: &[(std::net::Ipv4Addr, u16)],
    busy: bool,
) -> Option<DeviceEndpoint> {
    let colors = palette(ui);
    let mut child = ui.new_child(UiBuilder::new().max_rect(area));
    child.set_clip_rect(ui.clip_rect().intersect(area));
    let cols = (((area.width() + GAP) / (CELL_WIDTH + GAP)) as usize).clamp(1, 4);
    let rows = devices.len().div_ceil(cols);
    let height = rows as f32 * (CELL_HEIGHT + GAP) - GAP;
    let mut selected = None;
    egui::ScrollArea::vertical()
        .id_salt("send_orb_scroll")
        .auto_shrink([false, false])
        .max_height(area.height())
        .show(&mut child, |ui| {
            let (grid, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), height.max(area.height())),
                Sense::hover(),
            );
            for (row, chunk) in devices.chunks(cols).enumerate() {
                let y = grid.center().y - height * 0.5 + row as f32 * (CELL_HEIGHT + GAP);
                let left = grid.center().x - (chunk.len() as f32 * (CELL_WIDTH + GAP) - GAP) * 0.5;
                for (i, ep) in chunk.iter().enumerate() {
                    let cell = Rect::from_min_size(
                        pos2(left + i as f32 * (CELL_WIDTH + GAP), y),
                        vec2(CELL_WIDTH, CELL_HEIGHT),
                    );
                    if !ui.is_rect_visible(cell) {
                        continue;
                    }
                    // BLE candidates share the placeholder LAN endpoint; only the instance identifies them.
                    let ble = ep.instance.strip_prefix("ble:");
                    let online = ble.is_none() && connected.contains(&(ep.ip, ep.port));
                    let id = ui.id().with(("send_orb", ep.ip, ep.port, &ep.instance));
                    let resp = ui
                        .interact(cell, id, if busy { Sense::hover() } else { Sense::click() })
                        .on_hover_cursor(if busy {
                            egui::CursorIcon::Wait
                        } else {
                            egui::CursorIcon::PointingHand
                        })
                        .on_hover_text(match ble {
                            Some(address) => format!(
                                "{}（蓝牙发现 · {address}）\n点击后尝试建立直连并发送文件",
                                ep.name
                            ),
                            None => format!("{} ({})", ep.name, ep.ip),
                        });
                    if (resp.hovered() || resp.has_focus()) && !busy {
                        ui.painter().rect_filled(cell, 18.0, colors.hover);
                    }
                    let ctr = cell.center_top() + vec2(0.0, 45.0);
                    let kind = match ep.device_type {
                        2 => "pad",
                        4 | 21 => "pc",
                        _ => "phone",
                    };
                    if !artwork::paint(ui, kind, Rect::from_center_size(ctr, Vec2::splat(64.0))) {
                        ui.painter()
                            .circle_filled(ctr, 32.0, Color32::from_rgb(160, 164, 171));
                        draw_device_glyph(ui, ctr, ep.device_type, Color32::WHITE, 1.8);
                    }
                    let name = ep.name.replace(['\n', '\r'], " ");
                    let (first, second) = super::wrap_orb_name_two_lines(&name, 16);
                    if let Some(second) = second {
                        for (line, y) in [(first, 88.0), (second, 105.0)] {
                            label(
                                ui,
                                cell.center_top() + vec2(0.0, y),
                                Align2::CENTER_CENTER,
                                &super::fit_line(ui, &line, 106.0, 12.5),
                                12.5,
                                colors.primary,
                            );
                        }
                    } else {
                        label(
                            ui,
                            cell.center_top() + vec2(0.0, 100.0),
                            Align2::CENTER_CENTER,
                            &super::fit_line(ui, &first, 104.0, 15.0),
                            15.0,
                            colors.primary,
                        );
                    }
                    label(
                        ui,
                        cell.center_top() + vec2(0.0, 123.0),
                        Align2::CENTER_CENTER,
                        if ble.is_some() {
                            "蓝牙发现"
                        } else if online {
                            "已连接"
                        } else {
                            "已发现"
                        },
                        13.0,
                        if ble.is_some() {
                            colors.link
                        } else {
                            colors.secondary
                        },
                    );
                    if !busy && resp.clicked() {
                        selected = Some(ep.clone());
                    }
                }
            }
        });
    selected
}

fn searching(ui: &Ui, area: Rect, refreshing: bool) {
    let colors = palette(ui);
    let center = area.center();
    let painter = ui.painter_at(area);
    for radius in [60.0, 100.0, 146.0, 198.0] {
        painter.circle_stroke(center, radius, Stroke::new(1.0_f32, colors.divider));
    }
    label(
        ui,
        center - vec2(0.0, 12.0),
        Align2::CENTER_CENTER,
        if refreshing {
            "正在搜索设备"
        } else {
            "暂未发现设备"
        },
        14.0,
        colors.secondary,
    );
    let tip = if area.width() < 250.0 {
        "请打开互传并连接相同网络"
    } else {
        "请小米手机、平板打开互传，并连接相同网络"
    };
    label(
        ui,
        center + vec2(0.0, 12.0),
        Align2::CENTER_CENTER,
        tip,
        13.0,
        colors.muted,
    );
}

impl MiApp {
    fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for p in paths {
            if !self.send_queue.contains(&p) {
                self.send_queue.push(p);
            }
        }
    }

    fn pick_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().pick_files() {
            self.add_paths(files);
        }
    }

    fn send_to(&mut self, ctx: &egui::Context, ep: DeviceEndpoint) {
        if self.send_awaiting_result {
            return;
        }
        if self.send_queue.is_empty() {
            let Some(picked) = rfd::FileDialog::new().pick_files() else {
                return;
            };
            if picked.is_empty() {
                return;
            }
            // Device discovery can change while the native picker owns the event loop.
            self.drain_events(ctx);
            let appended = !self.send_queue.is_empty();
            self.add_paths(picked);
            if self.ipc_blocked || appended || !target_still_present(&self.devices, &ep) {
                return;
            }
        }
        let snapshot = self.send_queue.clone();
        if let Some(d) = &self.daemon {
            let ok =
                d.tx.try_send(DaemonCommand::SendFiles(ep, snapshot.clone()))
                    .is_ok();
            self.sending_files = if ok { snapshot } else { Vec::new() };
            handle_send_dispatch_result(
                ok,
                &mut self.send_awaiting_result,
                &mut self.send_awaiting_since,
                &mut self.send_result_overlay,
                Instant::now(),
            );
        } else if self.preview_mode {
            self.send_result_overlay = Some((
                true,
                format!("发送至 {}", ep.name),
                Instant::now() + Duration::from_secs(2),
            ));
            remove_sent_files(&mut self.send_queue, &snapshot);
            self.sending_files.clear();
        }
        ctx.request_repaint();
    }

    fn file_sidebar(&mut self, ui: &mut Ui, side: Rect) {
        let colors = palette(ui);
        let ctx = ui.ctx().clone();
        let inner = side.shrink2(vec2(16.0, 0.0));
        let width = inner.width();
        if width >= 170.0 {
            let icon = Rect::from_min_size(inner.left_top() + vec2(0.0, 16.0), Vec2::splat(32.0));
            if !artwork::paint(ui, "app", icon) {
                draw_device_glyph(ui, icon.center(), 4, colors.link, 1.15);
            }
            label(
                ui,
                icon.right_center() + vec2(6.0, 0.0),
                Align2::LEFT_CENTER,
                "小米互联轻量版",
                15.0,
                colors.primary,
            );
        } else {
            label(
                ui,
                inner.left_top() + vec2(0.0, 32.0),
                Align2::LEFT_CENTER,
                "轻量版",
                15.0,
                colors.primary,
            );
        }
        let n = self.send_queue.len();
        let title = if n == 0 {
            "待发送".to_owned()
        } else {
            format!("待发送 · {n}")
        };
        label(
            ui,
            inner.left_top() + vec2(0.0, 80.0),
            Align2::LEFT_CENTER,
            &title,
            13.0,
            colors.secondary,
        );
        let busy = self.send_awaiting_result;
        if n > 0
            && !busy
            && text_button(
                ui,
                Rect::from_min_size(inner.right_top() + vec2(-36.0, 68.0), vec2(36.0, 24.0)),
                "清空",
                false,
            )
        {
            self.send_queue.clear();
        }
        let list = Rect::from_min_max(
            inner.left_top() + vec2(0.0, 100.0),
            inner.right_bottom() - vec2(0.0, 132.0),
        );
        if self.send_queue.is_empty() {
            let w = width.min(208.0);
            let picture =
                Rect::from_center_size(list.center() - vec2(0.0, 16.0), vec2(w, w * 0.524));
            if list.height() > 136.0 && !artwork::paint(ui, "intro", picture) {
                FileKind::Unknown.paint(
                    ui,
                    Rect::from_center_size(picture.center(), Vec2::splat(56.0)),
                );
            }
            let center = if list.height() > 136.0 {
                list.center() + vec2(0.0, 50.0)
            } else {
                list.center()
            };
            label(
                ui,
                center,
                Align2::CENTER_CENTER,
                "拖拽文件到这里",
                12.0,
                colors.secondary,
            );
        } else {
            let mut child = ui.new_child(UiBuilder::new().max_rect(list));
            child.set_clip_rect(ui.clip_rect().intersect(list));
            child.spacing_mut().item_spacing.y = 0.0;
            let mut remove = None;
            egui::ScrollArea::vertical()
                .id_salt("send_queue_scroll")
                .max_height(list.height())
                .show_rows(&mut child, 52.0, self.send_queue.len(), |ui, range| {
                    for i in range {
                        let path = &self.send_queue[i];
                        let file = name(path);
                        let (row, info) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
                        info.on_hover_text(path.display().to_string());
                        let icon = Rect::from_center_size(
                            row.left_center() + vec2(15.0, 0.0),
                            Vec2::splat(30.0),
                        );
                        let mut kind = FileKind::for_name(&file);
                        let meta = if self.preview_mode {
                            size_text(if file.ends_with(".pdf") {
                                1_310_720
                            } else {
                                3_245_670
                            })
                        } else {
                            match path.metadata() {
                                Ok(m) if m.is_dir() => {
                                    kind = FileKind::Folder;
                                    "文件夹".into()
                                }
                                Ok(m) => crate::daemon::format_bytes(m.len()),
                                Err(_) => "文件不可用".into(),
                            }
                        };
                        kind.paint(ui, icon);
                        let text = super::fit_line(ui, &file, row.width() - 62.0, 13.0);
                        label(
                            ui,
                            icon.right_center() + vec2(8.0, -9.0),
                            Align2::LEFT_CENTER,
                            &text,
                            13.0,
                            colors.primary,
                        );
                        label(
                            ui,
                            icon.right_center() + vec2(8.0, 10.0),
                            Align2::LEFT_CENTER,
                            &meta,
                            11.0,
                            colors.secondary,
                        );
                        if !busy {
                            let rect = Rect::from_center_size(
                                row.right_center() - vec2(10.0, 0.0),
                                Vec2::splat(20.0),
                            );
                            let x = ui
                                .interact(rect, ui.id().with(("remove", path)), Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            artwork::glyph(
                                ui,
                                "x",
                                rect.center(),
                                16.0,
                                if x.hovered() {
                                    colors.error
                                } else {
                                    colors.secondary
                                },
                                "×",
                            );
                            if x.clicked() {
                                remove = Some(i);
                            }
                        }
                    }
                });
            if let Some(i) = remove {
                self.send_queue.remove(i);
            }
        }
        if busy {
            label(
                ui,
                inner.center_bottom() - vec2(0.0, 86.0),
                Align2::CENTER_CENTER,
                "正在发送…",
                13.0,
                colors.secondary,
            );
        } else {
            for (i, title) in ["添加文件", "添加文件夹"].iter().enumerate() {
                let rect = Rect::from_min_size(
                    inner.left_bottom() + vec2(0.0, -118.0 + i as f32 * 36.0),
                    vec2(width, 30.0),
                );
                if text_button(ui, rect, title, true) {
                    if i == 0 {
                        self.pick_files();
                    } else if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.add_paths([dir]);
                    }
                }
            }
        }
        let (a, b) = inner.split_left_right_at_fraction(0.5);
        let link = |area: Rect| {
            Rect::from_center_size(
                area.center_bottom() - vec2(0.0, 25.0),
                vec2(area.width(), 24.0),
            )
        };
        if text_button(ui, link(a), "设置", false) {
            if self.daemon.as_ref().is_some_and(|d| d.is_remote_ipc) {
                crate::ipc::spawn_settings_window();
            } else {
                self.navigate(&ctx, Screen::Settings, true);
            }
        }
        if text_button(ui, link(b), "诊断", false) {
            self.start_diagnostics(&ctx);
            self.show_diagnostics_modal = true;
        }
    }

    fn send_content(&mut self, ui: &mut Ui, area: Rect) {
        let colors = palette(ui);
        let ctx = ui.ctx().clone();
        if let Some((success, detail, until)) = &self.send_result_overlay {
            let now = Instant::now();
            if now < *until {
                ctx.request_repaint_after(until.duration_since(now));
                let center = area.center() - vec2(0.0, 24.0);
                ui.painter().circle_filled(
                    center,
                    32.0,
                    if *success {
                        colors.accent
                    } else {
                        Color32::from_rgb(221, 55, 61)
                    },
                );
                artwork::glyph(
                    ui,
                    if *success { "check" } else { "x" },
                    center,
                    36.0,
                    Color32::WHITE,
                    if *success { "✓" } else { "×" },
                );
                label(
                    ui,
                    center + vec2(0.0, 56.0),
                    Align2::CENTER_CENTER,
                    if *success {
                        "发送完成"
                    } else {
                        "发送失败"
                    },
                    15.0,
                    colors.primary,
                );
                let detail = super::fit_line(ui, detail, area.width() - 18.0, 13.0);
                label(
                    ui,
                    center + vec2(0.0, 78.0),
                    Align2::CENTER_CENTER,
                    &detail,
                    13.0,
                    colors.secondary,
                );
                return;
            }
            self.send_result_overlay = None;
            self.transfer = None;
            self.send_mode = SendUiMode::InApp;
            ctx.request_repaint();
        }
        let mut grid = area;
        if let Some(tr) = self
            .transfer
            .as_ref()
            .filter(|tr| !tr.done && tr.direction.starts_with("发送"))
        {
            let ratio = (tr.transferred as f32 / tr.total.max(1) as f32).clamp(0.0, 1.0);
            let bar = Rect::from_min_size(
                area.left_bottom() + vec2(20.0, -12.0),
                vec2(area.width() - 40.0, 4.0),
            );
            ui.painter().rect_filled(bar, 2.0, colors.track);
            if ratio > 0.0 {
                ui.painter().rect_filled(
                    bar.split_left_right_at_fraction(ratio).0,
                    2.0,
                    colors.link,
                );
            }
            let progress = format!("{} · {:.0}%", tr.status, ratio * 100.0);
            label(
                ui,
                bar.center_top() - vec2(0.0, 16.0),
                Align2::CENTER_CENTER,
                &super::fit_line(ui, &progress, bar.width(), 12.0),
                12.0,
                colors.secondary,
            );
            grid.max.y -= 48.0;
        } else if self.send_awaiting_result {
            label(
                ui,
                grid.center_bottom() - vec2(0.0, 15.0),
                Align2::CENTER_CENTER,
                "等待对方接收",
                13.0,
                colors.secondary,
            );
            grid.max.y -= 30.0;
        }
        if self.devices.is_empty() {
            searching(ui, grid, self.refreshing);
        } else if let Some(ep) = device_grid(
            ui,
            grid,
            &self.devices,
            &self.connected_peers,
            self.send_awaiting_result,
        ) {
            self.send_to(&ctx, ep);
        }
    }

    pub(super) fn render_send_files(&mut self, ctx: &egui::Context, _frame: &eframe::Frame) {
        let compact = self.send_mode == SendUiMode::ContextMenu;
        let can_edit = !compact
            && !self.send_awaiting_result
            && self.send_result_overlay.is_none()
            && !self.show_star_prompt
            && !self.show_diagnostics_modal;
        if can_edit {
            let dropped = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect::<Vec<_>>()
            });
            self.add_paths(dropped);
        }
        let hovering = can_edit && ctx.input(|i| !i.raw.hovered_files.is_empty());
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let colors = palette(ui);
                let rect = ui.max_rect();
                let radius = if self.native_titlebar { 0 } else { 26 };
                ui.painter().rect_filled(rect, radius, colors.window);
                let side_width = (rect.width() - 212.0).clamp(126.0, 240.0);
                let (side, right) = rect.split_left_right_at_x(rect.left() + side_width);
                ui.painter().rect_filled(
                    side,
                    CornerRadius {
                        nw: radius,
                        sw: radius,
                        ..Default::default()
                    },
                    if hovering {
                        colors.drop_target
                    } else {
                        colors.sidebar
                    },
                );
                let (mut area, footer) = right.split_top_bottom_at_y(right.bottom() - 58.0);
                let close = Rect::from_center_size(
                    right.right_top() + vec2(-26.0, 25.0),
                    Vec2::splat(28.0),
                );
                if !self.native_titlebar {
                    let mut drag = Rect::from_min_size(rect.min, vec2(rect.width(), 46.0));
                    if !compact {
                        drag.max.x = close.left();
                    }
                    if ui
                        .interact(drag, ui.id().with("transfer_drag"), Sense::drag())
                        .drag_started()
                    {
                        #[cfg(target_os = "windows")]
                        crate::win32_window::begin_drag(_frame);
                        #[cfg(not(target_os = "windows"))]
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                }
                if compact {
                    summary(ui, side, &self.send_queue, self.preview_mode);
                    area = area.shrink2(vec2(12.0, 12.0));
                    area.max.x -= 6.0;
                } else {
                    self.file_sidebar(ui, side);
                    label(
                        ui,
                        right.left_top() + vec2(26.0, 69.0),
                        Align2::LEFT_CENTER,
                        "小米互传",
                        28.0,
                        colors.primary,
                    );
                    let tip = if hovering {
                        "松开以添加文件"
                    } else if self.send_queue.is_empty() {
                        "点击设备球选择文件，或拖拽文件到窗口"
                    } else {
                        "点击设备球发送所选文件"
                    };
                    label(
                        ui,
                        right.left_top() + vec2(26.0, 102.0),
                        Align2::LEFT_CENTER,
                        &super::fit_line(ui, tip, right.width() - 40.0, 14.0),
                        14.0,
                        colors.secondary,
                    );
                    area.min.y += 120.0;
                    area = area.shrink2(vec2(12.0, 0.0));
                    if !self.native_titlebar {
                        let resp = ui
                            .interact(close, ui.id().with("send_close"), Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.hovered() {
                            ui.painter()
                                .circle_filled(close.center(), 14.0, colors.track);
                        }
                        artwork::glyph(ui, "x", close.center(), 18.0, colors.secondary, "×");
                        if resp.clicked() {
                            self.close_or_hide(ctx);
                        }
                    }
                }
                self.send_content(ui, area);
                if compact {
                    ui.painter().line_segment(
                        [footer.left_top(), footer.right_top()],
                        Stroke::new(1.0_f32, colors.track),
                    );
                }
                let button = Rect::from_center_size(
                    footer.right_center() - vec2(62.0, 0.0),
                    vec2(84.0, 28.0),
                );
                let device = format!("本机名称：{}", self.config.device_name);
                let mut left = footer.left_center() + vec2(20.0, 0.0);
                if !compact
                    && footer.width() > 310.0
                    && artwork::tinted(
                        ui,
                        "monitor",
                        Rect::from_center_size(left + vec2(8.0, 0.0), Vec2::splat(16.0)),
                        colors.secondary,
                    )
                {
                    left.x += 22.0;
                }
                let shown = super::fit_line(ui, &device, button.left() - left.x - 8.0, 12.0);
                label(ui, left, Align2::LEFT_CENTER, &shown, 12.0, colors.muted);
                if compact {
                    if text_button(ui, button, "完成", true) {
                        self.close_or_hide(ctx);
                    }
                } else if text_button(
                    ui,
                    button,
                    if self.refreshing {
                        "扫描中…"
                    } else {
                        "刷新设备"
                    },
                    false,
                ) {
                    self.refresh_devices();
                }
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    Stroke::new(1.0_f32, colors.outline),
                    StrokeKind::Inside,
                );
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ble_target_must_still_match_the_clicked_instance_after_file_picker() {
        use std::net::Ipv4Addr;
        let mut selected = DeviceEndpoint::new(Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED, 0);
        selected.name = "Phone".into();
        selected.instance = "ble:AA".into();
        let mut other = selected.clone();
        other.instance = "ble:BB".into();
        assert!(!target_still_present(
            std::slice::from_ref(&other),
            &selected
        ));
        let mut refreshed = selected.clone();
        refreshed.name = "Phone Pro".into();
        assert!(target_still_present(&[other, refreshed], &selected));
    }

    #[test]
    fn standalone_file_size_precision() {
        assert_eq!(size_text(0), "");
        assert_eq!(size_text(1023), "1023 B");
        assert_eq!(size_text(1536), "2 KB");
        assert_eq!(size_text(1_310_720), "1.3 MB");
        assert_eq!(size_text(10_485_760), "10 MB");
    }
}
