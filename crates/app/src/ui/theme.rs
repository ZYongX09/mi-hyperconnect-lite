use egui::{Color32, Context, CornerRadius, Stroke, Theme, ThemePreference, Ui};
use mi_core::config::Appearance;

#[cfg(target_os = "linux")]
mod portal;

pub(crate) fn preview_appearance() -> Appearance {
    match std::env::var("MI_HC_PREVIEW_THEME").as_deref() {
        Ok("light") => Appearance::Light,
        Ok("dark") => Appearance::Dark,
        _ => Appearance::System,
    }
}

pub(super) struct Palette {
    pub window: Color32,
    pub sidebar: Color32,
    pub login: Color32,
    pub card: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub border: Color32,
    pub outline: Color32,
    pub divider: Color32,
    pub track: Color32,
    pub primary: Color32,
    pub secondary: Color32,
    pub muted: Color32,
    pub link: Color32,
    pub link_hover: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_pressed: Color32,
    pub soft: Color32,
    pub soft_hover: Color32,
    pub toggle_on: Color32,
    pub toggle_off: Color32,
    pub drop_target: Color32,
    pub success: Color32,
    pub success_bg: Color32,
    pub success_border: Color32,
    pub warning: Color32,
    pub warning_bg: Color32,
    pub warning_border: Color32,
    pub error: Color32,
    pub error_bg: Color32,
    pub error_border: Color32,
    pub scrim: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const LIGHT: Palette = Palette {
    window: Color32::WHITE,
    sidebar: rgb(0xf7f7f7),
    login: rgb(0xf3f3f3),
    card: rgb(0xf5f5f5),
    raised: Color32::WHITE,
    hover: Color32::from_black_alpha(9),
    selected: rgb(0xe8e8e8),
    border: rgb(0xececec),
    outline: Color32::from_black_alpha(20),
    divider: Color32::from_black_alpha(13),
    track: rgb(0xebebeb),
    primary: rgb(0x1c1f28),
    secondary: rgb(0x636878),
    muted: rgb(0x747474),
    link: rgb(0x3482ff),
    link_hover: rgb(0x1f6fe5),
    accent: rgb(0x3482ff),
    accent_hover: rgb(0x2977f1),
    accent_pressed: rgb(0x1f6fe5),
    soft: rgb(0xf0f0f0),
    soft_hover: rgb(0xe7e7e7),
    toggle_on: rgb(0x0d6fff),
    toggle_off: rgb(0xe7e7e7),
    drop_target: rgb(0xe8f2ff),
    success: rgb(0x15803d),
    success_bg: rgb(0xe6f7ed),
    success_border: rgb(0xbbe6cc),
    warning: rgb(0xb45309),
    warning_bg: rgb(0xfffbeb),
    warning_border: rgb(0xfde68a),
    error: rgb(0xfa382e),
    error_bg: rgb(0xfef2f2),
    error_border: rgb(0xfecaca),
    scrim: Color32::from_black_alpha(51),
};

const DARK: Palette = Palette {
    window: rgb(0x16171b),
    sidebar: rgb(0x1e1f24),
    login: rgb(0x16171b),
    card: rgb(0x232429),
    raised: rgb(0x34363d),
    hover: Color32::from_rgba_premultiplied(12, 12, 12, 12),
    selected: rgb(0x30343e),
    border: rgb(0x404149),
    outline: rgb(0x383941),
    divider: rgb(0x36373e),
    track: rgb(0x36383f),
    primary: rgb(0xf3f4f8),
    secondary: rgb(0xbec1cd),
    muted: rgb(0xa3a7b4),
    link: rgb(0x82b5ff),
    link_hover: rgb(0xaacfff),
    accent: rgb(0x2467dc),
    accent_hover: rgb(0x296de1),
    accent_pressed: rgb(0x1b58be),
    soft: rgb(0x32343b),
    soft_hover: rgb(0x43454e),
    toggle_on: rgb(0x387ff5),
    toggle_off: rgb(0x52555f),
    drop_target: rgb(0x1b3152),
    success: rgb(0x6fdda1),
    success_bg: rgb(0x162f25),
    success_border: rgb(0x2c5643),
    warning: rgb(0xffc16d),
    warning_bg: rgb(0x362a1c),
    warning_border: rgb(0x5f4729),
    error: rgb(0xff8d8d),
    error_bg: rgb(0x382125),
    error_border: rgb(0x643539),
    scrim: Color32::from_black_alpha(120),
};

pub(super) fn colors_for(theme: Theme) -> &'static Palette {
    match theme {
        Theme::Light => &LIGHT,
        Theme::Dark => &DARK,
    }
}

pub(super) fn palette(ui: &Ui) -> &'static Palette {
    colors_for(Theme::from_dark_mode(ui.visuals().dark_mode))
}

fn install_styles(ctx: &Context) {
    ctx.options_mut(|options| options.fallback_theme = Theme::Light);
    for theme in [Theme::Light, Theme::Dark] {
        let colors = colors_for(theme);
        let mut visuals = theme.default_visuals();
        visuals.window_fill = colors.window;
        visuals.panel_fill = colors.window;
        visuals.window_stroke = Stroke::new(1.0_f32, colors.outline);
        visuals.window_corner_radius = CornerRadius::same(18);
        visuals.window_shadow = egui::Shadow {
            offset: [0, 4],
            blur: 30,
            spread: 0,
            color: Color32::from_black_alpha(if visuals.dark_mode { 100 } else { 22 }),
        };
        visuals.extreme_bg_color = colors.window;
        visuals.hyperlink_color = colors.link;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, colors.border);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, colors.link);
        visuals.widgets.noninteractive.bg_fill = colors.card;
        visuals.widgets.inactive.corner_radius = CornerRadius::same(9);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(9);
        visuals.widgets.active.corner_radius = CornerRadius::same(9);
        visuals.selection.bg_fill = if visuals.dark_mode {
            rgb(0x2c5081)
        } else {
            rgb(0xbfdbfe)
        };
        if visuals.dark_mode {
            visuals.window_fill = rgb(0x202126);
            visuals.widgets.noninteractive.fg_stroke.color = colors.primary;
            visuals.widgets.inactive.fg_stroke.color = colors.primary;
            visuals.widgets.noninteractive.bg_stroke.color = colors.border;
            visuals.widgets.inactive.weak_bg_fill = colors.soft;
            visuals.widgets.hovered.weak_bg_fill = colors.soft_hover;
            visuals.selection.stroke.color = colors.link;
            visuals.warn_fg_color = colors.warning;
            visuals.error_fg_color = colors.error;
        }
        ctx.set_visuals_of(theme, visuals);
    }
    ctx.all_styles_mut(|style| style.animation_time = 0.15);
}

pub(super) struct WindowTheme {
    applied: Option<Theme>,
    #[cfg(target_os = "linux")]
    desktop: Option<tokio::sync::watch::Receiver<Option<Theme>>>,
}

impl WindowTheme {
    pub fn new(ctx: &Context, mode: Appearance) -> Self {
        install_styles(ctx);
        let mut state = Self {
            applied: None,
            #[cfg(target_os = "linux")]
            desktop: None,
        };
        state.select(ctx, mode);
        super::install_fonts(ctx);
        state
    }

    pub fn select(&mut self, ctx: &Context, mode: Appearance) {
        ctx.set_theme(match mode {
            Appearance::Light => ThemePreference::Light,
            Appearance::Dark => ThemePreference::Dark,
            Appearance::System => ThemePreference::System,
        });
        #[cfg(target_os = "linux")]
        if mode == Appearance::System {
            self.desktop
                .get_or_insert_with(|| portal::watch(ctx.clone()));
        } else {
            self.desktop = None;
        }
        ctx.request_repaint();
    }

    #[cfg(target_os = "linux")]
    pub fn input(&self, raw: &mut egui::RawInput) {
        if let Some(desktop) = &self.desktop {
            raw.system_theme = raw.system_theme.or(*desktop.borrow());
        }
    }

    pub fn frame(&mut self, ctx: &Context, frame: &eframe::Frame, native_titlebar: bool) {
        let theme = ctx.theme();
        if self.applied != Some(theme) {
            crate::win32_window::apply_window_theme(frame, native_titlebar, theme == Theme::Dark);
            self.applied = Some(theme);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_changes_use_the_custom_styles_without_overriding_manual_choices() {
        let ctx = Context::default();
        install_styles(&ctx);
        for (choice, system, expected) in [
            (ThemePreference::System, None, Theme::Light),
            (ThemePreference::System, Some(Theme::Dark), Theme::Dark),
            (ThemePreference::Light, Some(Theme::Dark), Theme::Light),
            (ThemePreference::Dark, Some(Theme::Light), Theme::Dark),
            (ThemePreference::System, Some(Theme::Light), Theme::Light),
        ] {
            ctx.set_theme(choice);
            let input = egui::RawInput {
                system_theme: system,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                assert_eq!(ctx.theme(), expected);
                let colors = colors_for(expected);
                let style = ctx.style();
                assert_eq!(style.visuals.panel_fill, colors.window);
                assert_eq!(style.visuals.hyperlink_color, colors.link);
                assert_eq!(style.visuals.extreme_bg_color, colors.window);
            });
        }
    }

    #[test]
    fn dark_text_stays_legible_on_selected_and_hovered_surfaces() {
        fn luminance(color: Color32) -> f32 {
            let [r, g, b, _] = egui::Rgba::from(color).to_array();
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        for (fg, bg) in [
            (DARK.primary, DARK.selected),
            (DARK.secondary, DARK.soft_hover),
            (DARK.muted, DARK.card),
            (DARK.link, DARK.raised.blend(DARK.hover)),
            (DARK.error, DARK.error_bg),
            (DARK.success, DARK.success_bg),
            (DARK.warning, DARK.warning_bg),
            (Color32::WHITE, DARK.accent),
            (Color32::WHITE, DARK.accent_hover),
        ] {
            let contrast = (luminance(fg) + 0.05) / (luminance(bg) + 0.05);
            assert!(contrast >= 4.5, "{fg:?} on {bg:?}: {contrast}");
        }
    }
}
