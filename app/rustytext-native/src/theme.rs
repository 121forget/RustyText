//! Resolved appearance for the tray-owned Win32 surfaces. GPUI observes the
//! same Windows app appearance but previews its own unsaved preference.
use std::sync::atomic::{AtomicBool, Ordering};

use rustytext_core::model::AppearanceMode;
use windows::UI::ViewManagement::{UIColorType, UISettings};

static NATIVE_DARK: AtomicBool = AtomicBool::new(false);

pub(crate) const DARK_CANVAS: u32 = 0x181818;
pub(crate) const DARK_SURFACE: u32 = 0x1b1c1e;
pub(crate) const DARK_TEXT: u32 = 0xededed;
pub(crate) const DARK_ACCENT: u32 = 0xd4d4d4;

pub(crate) fn native_is_dark() -> bool {
    NATIVE_DARK.load(Ordering::Relaxed)
}

/// Query only on startup, preference changes, and Windows appearance messages.
/// Match GPUI's Windows backend: a light system foreground means dark mode.
fn system_is_dark() -> Option<bool> {
    let color = UISettings::new()
        .ok()?
        .GetColorValue(UIColorType::Foreground)
        .ok()?;
    Some((5 * u32::from(color.G) + 2 * u32::from(color.R) + u32::from(color.B)) > 8 * 128)
}

pub(crate) fn apply_native(mode: AppearanceMode) -> bool {
    let dark = match mode {
        AppearanceMode::System => system_is_dark().unwrap_or(false),
        explicit => explicit.is_dark(false),
    };
    NATIVE_DARK.swap(dark, Ordering::Relaxed) != dark
}

/// Convert authored 0xRRGGBB colors to Win32 COLORREF (0x00BBGGRR).
pub(crate) const fn colorref(rgb: u32) -> u32 {
    ((rgb & 0xff) << 16) | (rgb & 0xff00) | ((rgb >> 16) & 0xff)
}

pub(crate) const fn border(dark: bool) -> u32 {
    if dark {
        0x363636
    } else {
        0xe5e7eb
    }
}

pub(crate) fn apply_window_frame(hwnd: windows_sys::Win32::Foundation::HWND, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };

    let border = colorref(border(dark));
    for (attribute, value) in [
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32),
        (DWMWA_BORDER_COLOR, border),
    ] {
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&value as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
    }
}

/// Keep the native settings caption aligned even with an explicit override.
pub(crate) fn apply_titlebar(hwnd: windows_sys::Win32::Foundation::HWND, dark: bool) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    apply_window_frame(hwnd, dark);
    let enabled = i32::from(dark);
    // Explicit caption colors also apply when the system has the opposite mode.
    let caption = colorref(if dark { DARK_SURFACE } else { 0xffffff });
    let text = colorref(if dark { DARK_TEXT } else { 0x111827 });
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&enabled as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        // These attributes are optional on older Windows versions.
        for (attribute, color) in [(DWMWA_CAPTION_COLOR, caption), (DWMWA_TEXT_COLOR, text)] {
            let _ = DwmSetWindowAttribute(
                hwnd,
                attribute as u32,
                (&color as *const u32).cast(),
                size_of::<u32>() as u32,
            );
        }
    }
}
