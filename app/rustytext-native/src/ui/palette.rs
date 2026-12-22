//! Semantic colors for the custom GPUI settings controls. Kit widgets are
//! switched alongside these using the same resolved light/dark mode.
use std::rc::Rc;

use gpui_kit::{
    component::{Theme, ThemeMode},
    px, App, Pixels, SharedString,
};

use crate::theme::{DARK_ACCENT, DARK_CANVAS, DARK_SURFACE, DARK_TEXT};

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub bg: u32,
    pub surface: u32,
    pub inset: u32,
    pub border: u32,
    /// Effective corner radius for the settings window's own surfaces.
    pub surface_radius: Option<Pixels>,
    pub divider: u32,
    pub text: u32,
    pub text_soft: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_soft: u32,
    pub on_accent: u32,
    pub track_off: u32,
    pub thumb_off: u32,
    pub nav_dot: u32,
    pub error: u32,
    pub error_bg: u32,
    pub error_border: u32,
    pub success: u32,
    pub success_bg: u32,
    pub success_border: u32,
    pub warning: u32,
    pub warning_bg: u32,
}

impl Palette {
    pub(super) const fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                surface_radius: None,
                bg: DARK_CANVAS,
                surface: DARK_SURFACE,
                inset: 0x212121,
                border: crate::theme::border(true),
                divider: 0x303030,
                text: DARK_TEXT,
                text_soft: 0xcdcdcd,
                muted: 0xa6a6a6,
                accent: DARK_ACCENT,
                accent_soft: 0x303030,
                on_accent: DARK_CANVAS,
                track_off: 0x626262,
                thumb_off: 0xd6d6d6,
                nav_dot: 0x5d5d5d,
                error: 0xffb4ac,
                error_bg: 0x40252b,
                error_border: 0x71404a,
                success: 0xa2e5b7,
                success_bg: 0x20382e,
                success_border: 0x365a49,
                warning: 0xfbd68d,
                warning_bg: 0x433522,
            }
        } else {
            Self {
                surface_radius: None,
                bg: 0xf3f4f6,
                surface: 0xffffff,
                inset: 0xf9fafb,
                border: crate::theme::border(false),
                divider: 0xf0f1f4,
                text: 0x111827,
                text_soft: 0x374151,
                muted: 0x6b7280,
                accent: 0x1f2544,
                accent_soft: 0xeef1f8,
                on_accent: 0xffffff,
                track_off: 0xd1d5db,
                thumb_off: 0xffffff,
                nav_dot: 0xcbd5e1,
                error: 0xb91c1c,
                error_bg: 0xfef2f2,
                error_border: 0xfecaca,
                success: 0x166534,
                success_bg: 0xf0fdf4,
                success_border: 0xbbf7d0,
                warning: 0x92400e,
                warning_bg: 0xfef3c7,
            }
        }
    }
}

/// Apply the same base to both appearances without modifying the registered themes.
/// Smaller controls use the medium tier; full-size custom surfaces use `radius`.
pub(super) fn set_kit_corner_radius(cx: &mut App, radius: Option<Pixels>) {
    let (medium, large) = if let Some(radius) = radius {
        (radius / 2., radius)
    } else {
        let theme = Theme::global(cx);
        let config = if theme.is_dark() {
            &theme.dark_theme
        } else {
            &theme.light_theme
        };
        let defaults = Theme::default();
        (
            config.radius.map_or(defaults.radius, |r| px(r as f32)),
            config
                .radius_lg
                .map_or(defaults.radius_lg, |r| px(r as f32)),
        )
    };
    let theme = Theme::global(cx);
    if (theme.radius, theme.radius_lg) != (medium, large) {
        Theme::update(cx, |theme| {
            theme.radius = medium;
            theme.radius_lg = large;
        });
    }
}

/// Register the dark variant before resolving the appearance. Kit then loads
/// both component colors and semantic tokens through `Theme::change`, without
/// touching the built-in light variant or status colors.
pub(super) fn install_kit_dark_palette(cx: &mut App) {
    const NAME: &str = "RustyText Graphite";
    if Theme::global(cx).dark_theme.name.as_ref() == NAME {
        return;
    }

    fn hex(color: u32) -> Option<SharedString> {
        Some(format!("#{color:06x}").into())
    }

    let palette = Palette::for_mode(true);
    let theme = Theme::global_mut(cx);
    let config = Rc::make_mut(&mut theme.dark_theme);
    config.name = NAME.into();
    let colors = &mut config.colors;
    colors.background = hex(palette.surface);
    colors.foreground = hex(palette.text);
    colors.muted_foreground = hex(palette.muted);
    colors.border = hex(palette.border);
    colors.input = hex(palette.track_off);
    colors.ring = hex(palette.muted);
    colors.caret = hex(palette.text);
    colors.selection = hex(0x505050);
    colors.accent = hex(palette.accent_soft);
    colors.accent_foreground = hex(palette.text);
    colors.primary = hex(palette.accent);
    colors.primary_foreground = hex(palette.on_accent);
    colors.primary_hover = hex(0xe4e4e4);
    colors.primary_active = hex(0xbdbdbd);
    colors.secondary = hex(palette.surface);
    colors.secondary_foreground = hex(palette.text_soft);
    colors.secondary_hover = hex(palette.accent_soft);
    colors.secondary_active = hex(0x3c3c3c);
    colors.popover = hex(palette.inset);
    colors.popover_foreground = hex(palette.text);
    colors.list = hex(palette.inset);
    colors.list_active = hex(0x3c3c3c);
    colors.list_active_border = hex(palette.track_off);
    colors.list_hover = hex(palette.accent_soft);
    colors.list_highlight_foreground = hex(palette.accent);
    colors.slider_bar = hex(palette.accent);
    colors.slider_thumb = hex(palette.surface);
    colors.drag_border = hex(palette.muted);
    colors.drop_target = Some("#d4d4d426".into());

    if theme.is_dark() {
        Theme::change(ThemeMode::Dark, None, cx);
    }
}
