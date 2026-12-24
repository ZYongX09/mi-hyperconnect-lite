//! Linux receive confirmation. The daemon has no GUI event loop, and winit needs
//! the main thread, so each active request gets a short-lived window process.
use super::{
    BLUE, CARD_BG, CARD_BORDER, OUTER_BORDER, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, WIN_BG,
};
use crate::{daemon::format_bytes, popup_win32::OfferResponder};
use anyhow::{Context, Result, ensure};
use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, ViewportCommand};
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
const SIZE: Vec2 = Vec2::new(416.0, 228.0);

#[derive(Serialize, Deserialize)]
struct Offer {
    peer: String,
    first_file: String,
    count: usize,
    bytes: u64,
    remaining_ms: u64,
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
    bytes: u64,
    deadline: Instant,
    reply: &OfferResponder,
) {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if reply.is_closed() || remaining <= ARM_DELAY || count == 0 {
        reply.reply(false);
        return;
    }
    let offer = Offer {
        peer: display_text(&peer),
        first_file: display_text(&file),
        count,
        bytes,
        remaining_ms: remaining.as_millis() as u64,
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
    let (rgba, width, height) = crate::icon::build_brand_rgba(64);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_app_id("mi-hyperconnect-receive")
            .with_inner_size(SIZE)
            .with_decorations(false)
            .with_resizable(false)
            .with_always_on_top()
            .with_icon(egui::IconData {
                rgba,
                width,
                height,
            }),
        centered: true,
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |cc| {
            super::install_light_theme_and_fonts(&cc.egui_ctx);
            Ok(Box::new(Dialog {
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
    offer: Offer,
    deadline: Instant,
    armed_at: Option<Instant>,
    accepted: Arc<AtomicBool>,
}

fn fit_name(ui: &egui::Ui, text: &str, width: f32, size: f32) -> String {
    let fits = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_owned(), FontId::proportional(size), TEXT_PRIMARY)
            .size()
            .x
            <= width
    };
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<_> = text.chars().collect();
    let mut len = chars.len().min(54);
    while len > 0 {
        let suffix = (len / 2).min(12);
        let value = format!(
            "{}…{}",
            chars[..len - suffix].iter().collect::<String>(),
            chars[chars.len() - suffix..].iter().collect::<String>()
        );
        if fits(&value) {
            return value;
        }
        len -= 1;
    }
    "…".to_owned()
}

impl eframe::App for Dialog {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let now = Instant::now();
        if now >= self.deadline
            || ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let armed = now >= *self.armed_at.get_or_insert(now + ARM_DELAY);
        let seconds = self.deadline.duration_since(now).as_millis().div_ceil(1000);
        ctx.request_repaint_after(Duration::from_millis(if armed { 250 } else { 80 }));
        let frame = egui::Frame::new()
            .fill(WIN_BG)
            .stroke(Stroke::new(1.0_f32, OUTER_BORDER))
            .inner_margin(19);
        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            let area = ui.max_rect();
            let width = area.width();
            ui.spacing_mut().item_spacing.y = 0.0;
            let (top, _) = ui.allocate_exact_size(Vec2::new(width, 44.0), Sense::hover());
            let icon = Rect::from_min_size(top.left_top(), Vec2::splat(42.0));
            ui.painter()
                .rect_filled(icon, 12.0, Color32::from_rgb(230, 241, 255));
            super::draw_device_glyph(ui, icon.center(), 1, BLUE, 1.0);
            let text_left = top.left() + 54.0;
            ui.painter().text(
                Pos2::new(text_left, top.top()),
                Align2::LEFT_TOP,
                "接收文件",
                FontId::proportional(18.0),
                TEXT_PRIMARY,
            );
            let sender = fit_name(ui, &self.offer.peer, width - 118.0, 13.0);
            ui.painter().text(
                Pos2::new(text_left, top.bottom() - 1.0),
                Align2::LEFT_BOTTOM,
                format!("来自 {sender}"),
                FontId::proportional(13.0),
                TEXT_SECONDARY,
            );
            let close =
                Rect::from_min_size(top.right_top() - Vec2::new(28.0, 0.0), Vec2::splat(28.0));
            let drag = Rect::from_min_max(top.min, Pos2::new(close.left(), top.bottom()));
            if ui
                .interact(drag, ui.id().with("drag"), Sense::drag())
                .drag_started()
            {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
            }
            let x = ui
                .interact(close, ui.id().with("close"), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if x.hovered() {
                ui.painter().rect_filled(close, 7.0, super::BTN_SOFT_BG);
            }
            for d in [Vec2::new(5.0, 5.0), Vec2::new(5.0, -5.0)] {
                ui.painter().line_segment(
                    [close.center() - d, close.center() + d],
                    Stroke::new(1.6_f32, TEXT_MUTED),
                );
            }
            if x.clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            ui.add_space(14.0);
            let (card, hover) = ui.allocate_exact_size(Vec2::new(width, 74.0), Sense::hover());
            ui.painter().rect_filled(card, 12.0, CARD_BG);
            ui.painter().rect_stroke(
                card,
                12.0,
                Stroke::new(1.0_f32, CARD_BORDER),
                StrokeKind::Inside,
            );
            let file = &self.offer.first_file;
            let label = fit_name(ui, file, width - 28.0, 15.0);
            if &label != file {
                hover.on_hover_text(file);
            }
            ui.painter().text(
                card.left_top() + Vec2::new(14.0, 13.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(15.0),
                TEXT_PRIMARY,
            );
            ui.painter().text(
                card.left_bottom() + Vec2::new(14.0, -13.0),
                Align2::LEFT_BOTTOM,
                format!(
                    "共 {} 个文件  ·  {}",
                    self.offer.count,
                    format_bytes(self.offer.bytes)
                ),
                FontId::proportional(13.0),
                TEXT_MUTED,
            );
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let btn_width = ((width - 142.0) / 2.0).clamp(64.0, 104.0);
                let gap = ui.spacing().item_spacing.x;
                let (timer, _) = ui.allocate_exact_size(
                    Vec2::new((width - 2.0 * (btn_width + gap)).max(0.0), 40.0),
                    Sense::hover(),
                );
                ui.painter().text(
                    timer.left_center(),
                    Align2::LEFT_CENTER,
                    format!("{seconds} 秒后自动拒绝"),
                    FontId::proportional(12.0),
                    TEXT_MUTED,
                );
                if super::soft_button(ui, "拒绝", Vec2::new(btn_width, 40.0)).clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                let yes = ui
                    .add_enabled_ui(armed, |ui| {
                        super::primary_button(ui, "接收", btn_width, 40.0)
                    })
                    .inner;
                if armed && yes.clicked() {
                    self.accepted.store(true, Ordering::Release);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            });
        });
    }
}

pub(crate) fn preview() -> Result<()> {
    let ask = crate::popup_win32::make_confirm_offer_fn(crate::popup_win32::spawn_popup_thread());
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
    fn expired_or_abandoned_offers_cannot_open_or_accept_a_dialog() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let reply = OfferResponder::new(tx);
        prompt(
            "Phone".into(),
            "photo.jpg".into(),
            1,
            1024,
            Instant::now(),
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
            1024,
            Instant::now() + Duration::from_secs(60),
            &reply,
        );
        assert!(reply.is_closed());
    }
}
