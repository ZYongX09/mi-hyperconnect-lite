//! Native window, tray and menu icons with an independent vector fallback.
use crate::ui::artwork::load_png;
use image::{RgbaImage, imageops};

#[derive(Clone, Copy)]
pub enum Role {
    App,
    Transfer,
    Tray,
}

impl Role {
    fn sources(self) -> &'static [&'static str] {
        match self {
            Self::App => &["launcher", "app"],
            Self::Transfer => &["transfer", "badge", "launcher", "app"],
            Self::Tray => &["tray", "launcher", "app"],
        }
    }

    fn pixels(
        self,
        size: u32,
        mut load: impl FnMut(&'static str) -> Option<RgbaImage>,
    ) -> Option<Vec<u8>> {
        let raw = self.sources().iter().find_map(|name| {
            load(name).filter(|img| img.width() == img.height() && img.pixels().any(|p| p[3] != 0))
        })?;
        if raw.width() == size {
            return Some(raw.into_raw());
        }
        Some(imageops::resize(&raw, size, size, imageops::FilterType::Lanczos3).into_raw())
    }

    pub fn native(self) -> egui::IconData {
        let size = match self {
            Self::Tray => 48,
            _ => 64,
        };
        let rgba = self
            .pixels(size, load_png)
            .unwrap_or_else(|| build_brand_rgba(size));
        egui::IconData {
            rgba,
            width: size,
            height: size,
        }
    }

    #[cfg(target_os = "linux")]
    pub fn menu_png(self) -> Option<Vec<u8>> {
        use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(
                &self.pixels(16, load_png)?,
                16,
                16,
                ExtendedColorType::Rgba8,
            )
            .ok()?;
        Some(bytes)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn menu(self) -> Option<tray_icon::menu::Icon> {
        tray_icon::menu::Icon::from_rgba(self.pixels(16, load_png)?, 16, 16).ok()
    }
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 0.0 {
        (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// Renders the exact 128x128 viewBox from `docs/images/logo.svg` at any square size.
fn build_brand_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let scale = 128.0 / size as f32;
    let half = 58.0_f32;
    let r = 30.0_f32;
    let stroke_half = 4.6_f32;

    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 + 0.5) * scale;
            let py = (y as f32 + 0.5) * scale;

            // Rounded rect centered at (64, 64), width/height 116, rx 30
            let qx = (px - 64.0).abs() - (half - r);
            let qy = (py - 64.0).abs() - (half - r);
            let sdf_bg =
                (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let bg_alpha = (0.8 - sdf_bg / scale).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }

            // Linear gradient #3B82F6 (59,130,246) -> #2563EB (37,99,235)
            let t = ((px + py - 12.0) / 232.0).clamp(0.0, 1.0);
            let mut cr = 59.0 + (37.0 - 59.0) * t;
            let mut cg = 130.0 + (99.0 - 130.0) * t;
            let mut cb = 246.0 + (235.0 - 246.0) * t;

            // Top glossy overlay matching logo.svg
            if py < 66.0 {
                let g = (1.0 - ((py - 6.0) / 60.0)).clamp(0.0, 1.0) * 0.22;
                cr = cr + (255.0 - cr) * g;
                cg = cg + (255.0 - cg) * g;
                cb = cb + (255.0 - cb) * g;
            }

            // White bidirectional arrows:
            // Upper: M34 50 H90 L74 34
            // Lower: M94 78 H38 L54 94
            let d1 = dist_to_segment(px, py, 34.0, 50.0, 90.0, 50.0);
            let d2 = dist_to_segment(px, py, 90.0, 50.0, 74.0, 34.0);
            let d3 = dist_to_segment(px, py, 94.0, 78.0, 38.0, 78.0);
            let d4 = dist_to_segment(px, py, 38.0, 78.0, 54.0, 94.0);
            let d_arrow = d1.min(d2).min(d3).min(d4) - stroke_half;
            let arrow_alpha = (0.8 - d_arrow / scale).clamp(0.0, 1.0);

            cr = cr + (255.0 - cr) * arrow_alpha;
            cg = cg + (255.0 - cg) * arrow_alpha;
            cb = cb + (255.0 - cb) * arrow_alpha;

            let idx = ((y * size + x) * 4) as usize;
            rgba[idx] = cr.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = cg.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = cb.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (bg_alpha * 255.0).round() as u8;
        }
    }

    rgba
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn tray_and_windows_select_distinct_local_art() {
        let load = |name: &str| {
            let red = match name {
                "tray" => 1,
                "launcher" => 2,
                "transfer" => 3,
                _ => 0,
            };
            Some(RgbaImage::from_pixel(4, 4, Rgba([red, 0, 0, 255])))
        };
        for (role, expected) in [(Role::Tray, 1), (Role::App, 2), (Role::Transfer, 3)] {
            let data = role.pixels(4, load).unwrap();
            assert_eq!(data.len(), 64);
            assert_eq!(data[0], expected);
        }
    }

    #[test]
    fn missing_or_unusable_assets_do_not_hide_the_tray() {
        let prev = Role::Tray
            .pixels(16, |name| match name {
                "tray" => Some(RgbaImage::new(5, 5)),
                "launcher" => Some(RgbaImage::from_pixel(8, 4, Rgba([0, 0, 0, 255]))),
                "app" => Some(RgbaImage::from_pixel(8, 8, Rgba([4, 5, 6, 255]))),
                _ => None,
            })
            .unwrap();
        assert_eq!(prev.len(), 16 * 16 * 4);
        assert_eq!(&prev[..4], &[4, 5, 6, 255]);
        assert!(Role::Tray.pixels(48, |_| None).is_none());
        assert!(
            build_brand_rgba(48)
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] != 0)
        );
    }
}
