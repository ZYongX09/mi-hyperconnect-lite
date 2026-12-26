//! Linux receive confirmation. The daemon has no GUI event loop, and winit needs
//! the main thread, so each active request gets a short-lived window process.
use super::artwork::{self, FileKind};
use super::theme::{self, palette};
use crate::{daemon::format_bytes, popup_win32::OfferResponder};
use anyhow::{Context, Result, ensure};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2, ViewportCommand};
use mi_core::config::Appearance;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const ARM_DELAY: Duration = Duration::from_millis(500);
const MAX_INPUT: u64 = 4096;
const ACCEPT: &[u8] = b"accept\n";
const TITLE: &str = "接收文件 · 小米互联轻量版";
const SIZE: Vec2 = Vec2::new(328.0, 127.0);

#[derive(Serialize, Deserialize)]
struct Offer {
    peer: String,
    first_file: String,
    count: usize,
    kind: FileKind,
    bytes: u64,
    remaining_ms: u64,
    #[serde(default)]
    appearance: Appearance,
}

fn display_text(text: &str) -> String {
    // Names come from the peer. Never allow line breaks, bidi overrides or
    // an arbitrarily long prefix to displace the actual extension or actions.
    let clean = text.chars().map(|c| {
        if c.is_control() || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}') {
            ' '
        } else {
            c
        }
    });
    let mut value: String = clean.clone().take(120).collect();
    if clean.clone().nth(120).is_some() {
        value = clean.clone().take(95).collect();
        value.push('…');
        let tail: String = clean.rev().take(24).collect();
        value.extend(tail.chars().rev());
    }
    value.trim().to_owned()
}

fn show_offer(offer: Offer, deadline: Instant, reply: &OfferResponder) -> Result<bool> {
    let payload = serde_json::to_vec(&offer)?;
    ensure!(
        payload.len() <= MAX_INPUT as usize,
        "confirmation data too large"
    );
    // Keep filenames and device names out of argv, environment variables and files.
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--confirm-offer")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| -> Result<bool> {
        child
            .stdin
            .take()
            .context("missing dialog input")?
            .write_all(&payload)?;
        while !reply.is_closed() && Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "confirmation window exited with {status}");
                let mut answer = Vec::new();
                child
                    .stdout
                    .take()
                    .context("missing dialog response")?
                    .take(ACCEPT.len() as u64 + 1)
                    .read_to_end(&mut answer)?;
                return Ok(answer == ACCEPT && Instant::now() < deadline && !reply.is_closed());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(false)
    })();
    if !matches!(child.try_wait(), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub(crate) fn prompt(
    peer: String,
    file: String,
    count: usize,
    kind: FileKind,
    bytes: u64,
    appearance: Appearance,
    reply: &OfferResponder,
) {
    let deadline = reply.deadline;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if reply.is_closed() || remaining <= ARM_DELAY || count == 0 {
        reply.reply(false);
        return;
    }
    let offer = Offer {
        peer: display_text(&peer),
        first_file: display_text(&file),
        count,
        kind,
        bytes,
        remaining_ms: remaining.as_millis() as u64,
        appearance,
    };
    let accepted = show_offer(offer, deadline, reply).unwrap_or_else(|err| {
        tracing::warn!("cannot display Linux receive confirmation: {err}");
        false
    });
    reply.reply(accepted);
}

pub(crate) fn run_dialog() -> Result<()> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut input)?;
    ensure!(
        input.len() as u64 <= MAX_INPUT,
        "oversized confirmation request"
    );
    let offer: Offer = serde_json::from_slice(&input)?;
    ensure!(
        offer.count > 0 && (1..=60_000).contains(&offer.remaining_ms),
        "invalid confirmation request"
    );
    let deadline = Instant::now() + Duration::from_millis(offer.remaining_ms);
    let accepted = Arc::new(AtomicBool::new(false));
    let response = accepted.clone();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_app_id("mi-hyperconnect-receive")
            .with_inner_size(SIZE)
            .with_transparent(true)
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_icon(crate::icon::Role::Transfer.native()),
        centered: true,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            let theme = theme::WindowTheme::new(&cc.egui_ctx, offer.appearance);
            Ok(Box::new(Dialog {
                theme,
                offer,
                deadline,
                armed_at: None,
                accepted: response,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("receive confirmation: {e}"))?;
    if accepted.load(Ordering::Acquire) && Instant::now() < deadline {
        std::io::stdout().write_all(ACCEPT)?;
    }
    Ok(())
}

struct Dialog {
    theme: theme::WindowTheme,
    offer: Offer,
    deadline: Instant,
    armed_at: Option<Instant>,
    accepted: Arc<AtomicBool>,
}

fn receive_title(kind: FileKind, count: usize) -> String {
    let unit = match kind {
        FileKind::Picture => "张照片",
        FileKind::Video => "个视频",
        _ => "个文件",
    };
    format!("接收 {count} {unit}")
}

fn action(ui: &mut egui::Ui, origin: Pos2, label: &str, primary: bool, enabled: bool) -> bool {
    let rect = Rect::from_min_size(origin, Vec2::new(28.0, 22.0));
    let response = ui.interact(
        rect,
        ui.id().with(label),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let hovered = enabled && (response.hovered() || response.has_focus());
    let colors = palette(ui);
    let color = match (primary, hovered) {
        (true, true) => colors.link_hover,
        (true, false) => colors.link,
        (false, true) if ui.visuals().dark_mode => colors.primary,
        (false, false) if ui.visuals().dark_mode => colors.secondary,
        (false, true) => Color32::from_gray(89),
        (false, false) => Color32::from_gray(153),
    };
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(14.0),
        if enabled {
            color
        } else if ui.visuals().dark_mode {
            colors.link.gamma_multiply(0.5)
        } else {
            Color32::from_rgb(151, 192, 255)
        },
    );
    enabled && response.clicked()
}

impl eframe::App for Dialog {
    fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
        self.theme.input(raw);
    }

    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let now = Instant::now();
        if now >= self.deadline
            || ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let armed_at = *self.armed_at.get_or_insert(now + ARM_DELAY);
        let armed = now >= armed_at;
        ctx.request_repaint_after(if armed {
            self.deadline.duration_since(now)
        } else {
            armed_at.duration_since(now)
        });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let colors = palette(ui);
                let dark = ui.visuals().dark_mode;
                let surface = ui.visuals().window_fill;
                let area = ui.max_rect();
                let p = area.min;
                let pos = |x, y| p + Vec2::new(x, y);
                ui.painter().rect_filled(area, 16.0, surface);
                let icon = Rect::from_min_size(pos(16.0, 16.0), Vec2::splat(48.0));
                self.offer.kind.paint(ui, icon);
                let badge = Rect::from_min_size(pos(52.0, 52.0), Vec2::splat(16.0));
                if !artwork::paint(ui, "badge", badge) {
                    ui.painter()
                        .rect_filled(badge, 4.0, Color32::from_rgb(52, 130, 255));
                    ui.painter().text(
                        badge.center(),
                        Align2::CENTER_CENTER,
                        "↔",
                        FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                }
                let title = receive_title(self.offer.kind, self.offer.count);
                ui.painter().text(
                    pos(72.0, 27.0),
                    Align2::LEFT_CENTER,
                    title,
                    FontId::proportional(14.0),
                    if dark {
                        colors.primary
                    } else {
                        Color32::from_gray(51)
                    },
                );
                let sender = if self.offer.peer.is_empty() {
                    "来自其他设备".to_owned()
                } else {
                    format!(
                        "来自 {}",
                        super::fit_line(ui, &self.offer.peer, 183.0, 12.0)
                    )
                };
                ui.painter().text(
                    pos(72.0, 48.0),
                    Align2::LEFT_CENTER,
                    sender,
                    FontId::proportional(12.0),
                    if dark {
                        colors.secondary
                    } else {
                        Color32::from_gray(102)
                    },
                );
                let info = ui.interact(
                    Rect::from_min_max(p, pos(288.0, 76.0)),
                    ui.id().with("details"),
                    Sense::drag(),
                );
                if info.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
                info.on_hover_ui(|ui| {
                    ui.set_max_width(256.0);
                    let seconds = self
                        .deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .div_ceil(1000);
                    ui.label(&self.offer.peer);
                    ui.label(&self.offer.first_file);
                    ui.label(format!(
                        "共 {} 个文件 · {} · {seconds} 秒后拒绝",
                        self.offer.count,
                        format_bytes(self.offer.bytes)
                    ));
                    ctx.request_repaint_after(Duration::from_millis(250));
                });
                ui.painter().rect_filled(
                    Rect::from_min_size(pos(0.0, 76.0), Vec2::new(area.width(), 1.0)),
                    0.0,
                    colors.track,
                );
                let accept = action(ui, pos(80.0, 89.0), "接收", true, armed);
                let reject = action(ui, pos(120.0, 89.0), "拒绝", false, true);
                let hovered =
                    ctx.input(|i| i.pointer.hover_pos().is_some_and(|v| area.contains(v)));
                let fade = ctx.animate_bool_with_time(ui.id().with("hover"), hovered, 0.15);
                let center = pos(308.0, SIZE.y * 0.5);
                let close = ui
                    .interact(
                        Rect::from_center_size(center, Vec2::splat(16.0)),
                        ui.id().with("close"),
                        Sense::click(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if fade > 0.0 || close.has_focus() {
                    let strip = Rect::from_min_max(pos(288.0, 76.0), pos(328.0, 77.0));
                    ui.painter()
                        .rect_filled(strip, 0.0, surface.gamma_multiply(fade));
                    let alpha = if close.has_focus() { 1.0 } else { fade };
                    let ink = if close.is_pointer_button_down_on() {
                        Color32::from_rgb(255, 51, 65)
                    } else if dark {
                        colors.secondary
                    } else {
                        Color32::from_gray(102)
                    };
                    if !artwork::tinted(
                        ui,
                        "card-close",
                        Rect::from_center_size(center, Vec2::new(17.0, 16.0)),
                        ink.gamma_multiply(alpha),
                    ) {
                        for dy in [-4.33, 4.33] {
                            let d = Vec2::new(4.33, dy);
                            ui.painter().line_segment(
                                [center - d, center + d],
                                Stroke::new(1.33_f32, ink.gamma_multiply(alpha * 0.6)),
                            );
                        }
                    }
                }
                if reject || close.clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                } else if accept && Instant::now() < self.deadline {
                    self.accepted.store(true, Ordering::Release);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            });
    }
}

pub(crate) fn preview() -> Result<()> {
    let ask = crate::popup_win32::make_confirm_offer_fn(crate::popup_win32::spawn_popup_thread(
        theme::preview_appearance(),
    ));
    let files = ["旅行照片.jpg", "行程.pdf"].map(|name| mi_core::mishare::FileInfo {
        name: name.into(),
        size: 1_310_720,
        id: String::new(),
        hash: String::new(),
        mime_type: String::new(),
    });
    let accepted = ask("示例手机（仅预览）".into(), &files).blocking_recv()?;
    println!("预览结果：{}", if accepted { "接收" } else { "拒绝" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_text_is_one_line_and_keeps_the_extension() {
        let name = format!("\n{}\u{202e}gpj\r\n.exe", "长文件名".repeat(150));
        let clean = display_text(&name);
        assert!(clean.chars().count() <= 120);
        assert!(clean.ends_with(".exe"));
        assert!(!clean.contains(['\u{202e}', '\r', '\n']));
        assert_eq!(display_text("报价单 2026.pdf"), "报价单 2026.pdf");
    }

    #[test]
    fn mixed_offers_never_look_like_a_batch_of_photos() {
        let mut files = ["a.JPG", "b.heic"].map(|name| mi_core::mishare::FileInfo {
            name: name.into(),
            size: 10,
            id: String::new(),
            hash: String::new(),
            mime_type: "image/jpeg".into(),
        });
        assert_eq!(
            receive_title(FileKind::for_offer(&files), 2),
            "接收 2 张照片"
        );
        files[1].name = "b.jpg.exe".into();
        assert_eq!(FileKind::for_offer(&files), FileKind::Unknown);
        assert_eq!(
            receive_title(FileKind::for_offer(&files), 2),
            "接收 2 个文件"
        );
        assert_eq!(
            receive_title(FileKind::for_name("clip.MP4"), 1),
            "接收 1 个视频"
        );
        assert_eq!(FileKind::for_name("archive.tar.gz"), FileKind::Zip);
    }

    #[test]
    fn expired_or_abandoned_offers_cannot_open_or_accept_a_dialog() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut reply = OfferResponder::new(tx);
        reply.deadline = Instant::now();
        prompt(
            "Phone".into(),
            "photo.jpg".into(),
            1,
            FileKind::Picture,
            1024,
            Appearance::Dark,
            &reply,
        );
        reply.reply(true);
        assert!(!rx.blocking_recv().unwrap());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let reply = OfferResponder::new(tx);
        drop(rx);
        assert!(reply.is_closed());
        prompt(
            "Phone".into(),
            "photo.jpg".into(),
            1,
            FileKind::Picture,
            1024,
            Appearance::System,
            &reply,
        );
        assert!(reply.is_closed());
    }
}
