use egui::{Color32, FontId, Pos2, Rect, TextureHandle, Ui, Vec2};
use serde::{Deserialize, Serialize};

pub(crate) fn load_png(name: &'static str) -> Option<image::RgbaImage> {
    let path = mi_core::paths::try_data_dir()
        .ok()?
        .join("artwork/hc644")
        .join(format!("{name}.png"));
    if !path.is_file() {
        return None;
    }
    let bytes = super::read_file_capped(&path, 1024 * 1024).ok()?;
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    Some(reader.decode().ok()?.into_rgba8())
}

fn load(ctx: &egui::Context, name: &'static str) -> Option<TextureHandle> {
    let img = load_png(name)?;
    let size = [img.width() as usize, img.height() as usize];
    let pixels = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture(name, pixels, egui::TextureOptions::LINEAR))
}

pub(super) fn paint(ui: &Ui, name: &'static str, rect: Rect) -> bool {
    tinted(ui, name, rect, Color32::WHITE)
}

pub(super) fn tinted(ui: &Ui, name: &'static str, rect: Rect, tint: Color32) -> bool {
    let key = egui::Id::new(("artwork", name));
    let texture = ui
        .ctx()
        .data(|d| d.get_temp::<Option<TextureHandle>>(key))
        .unwrap_or_else(|| {
            let value = load(ui.ctx(), name);
            ui.ctx().data_mut(|d| d.insert_temp(key, value.clone()));
            value
        });
    if let Some(texture) = texture {
        ui.painter().image(
            texture.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            tint,
        );
        true
    } else {
        false
    }
}

pub(super) fn glyph(
    ui: &Ui,
    name: &'static str,
    center: Pos2,
    side: f32,
    tint: Color32,
    fallback: &str,
) {
    if !tinted(
        ui,
        name,
        Rect::from_center_size(center, Vec2::splat(side)),
        tint,
    ) {
        ui.painter().text(
            center,
            egui::Align2::CENTER_CENTER,
            fallback,
            FontId::proportional(side),
            tint,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FileKind {
    Folder,
    Picture,
    Video,
    Music,
    Pdf,
    Word,
    Excel,
    Ppt,
    Zip,
    Txt,
    #[default]
    Unknown,
}

impl FileKind {
    pub(super) fn for_name(name: &str) -> Self {
        let Some((_, ext)) = name.rsplit_once('.') else {
            return Self::Unknown;
        };
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "ico" | "tiff" | "tif"
            | "svg" => Self::Picture,
            "mp4" | "mov" | "avi" | "mkv" | "flv" | "wmv" | "webm" | "m4v" => Self::Video,
            "doc" | "docx" => Self::Word,
            "xls" | "xlsx" | "csv" => Self::Excel,
            "ppt" | "pptx" => Self::Ppt,
            "pdf" => Self::Pdf,
            "mp3" | "m4a" | "wav" | "flac" | "ogg" | "aac" | "wma" => Self::Music,
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" => Self::Zip,
            "txt" | "md" => Self::Txt,
            _ => Self::Unknown,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn for_offer(files: &[mi_core::mishare::FileInfo]) -> Self {
        let Some((first, rest)) = files.split_first() else {
            return Self::Unknown;
        };
        let kind = Self::for_name(&first.name);
        if rest.is_empty()
            || (matches!(kind, Self::Picture | Self::Video)
                && rest.iter().all(|f| Self::for_name(&f.name) == kind))
        {
            kind
        } else {
            Self::Unknown
        }
    }

    pub(super) fn paint(self, ui: &Ui, rect: Rect) {
        let (name, label, color) = match self {
            Self::Folder => ("folder", "DIR", [255, 181, 43]),
            Self::Picture => ("picture", "IMG", [132, 130, 255]),
            Self::Video => ("video", "▶", [132, 130, 255]),
            Self::Music => ("music", "♪", [48, 205, 144]),
            Self::Word => ("word", "W", [77, 145, 255]),
            Self::Excel => ("excel", "X", [48, 205, 144]),
            Self::Ppt => ("ppt", "P", [255, 106, 5]),
            Self::Pdf => ("pdf", "PDF", [255, 87, 88]),
            Self::Txt => ("txt", "TXT", [153, 169, 188]),
            Self::Zip => ("zip", "ZIP", [77, 145, 255]),
            Self::Unknown => ("unknown", "?", [183, 197, 214]),
        };
        if !paint(ui, name, rect) {
            let side = rect.width();
            ui.painter().rect_filled(
                rect.shrink2(Vec2::new(side * 0.1, 0.0)),
                side * 0.12,
                Color32::from_rgb(color[0], color[1], color[2]),
            );
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                FontId::proportional(side * 0.24),
                Color32::WHITE,
            );
        }
    }
}
