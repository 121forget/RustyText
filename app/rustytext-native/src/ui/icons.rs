//! Monochrome vector icons embedded from the workspace icon library (`图标/`).
//!
//! GPUI rasterises an SVG into an alpha mask and tints it with the element's
//! `text_color`, so each icon takes the colour of the control it sits in; the
//! source files keep their original `stroke="#333"` and only the alpha channel
//! is used. Adding an icon means copying the SVG into `assets/icons/` and
//! listing it in [`AppIcon`].

use gpui_kit::*;

/// Icons used by the settings window controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppIcon {
    Check,
    Circle,
    RadioChecked,
    Plus,
    ArrowUp,
    ArrowDown,
    ArrowRight,
    ChevronRight,
    ChevronDown,
    More,
    FoldUp,
    Trash,
    Logout,
    Save,
    Undo,
    Copy,
    Clear,
    FolderOpen,
    Export,
    Import,
    Close,
    Record,
    GitHub,
    Globe,
    Window,
    Sun,
    Moon,
}

impl AppIcon {
    /// Raw SVG bytes embedded at compile time.
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::Check => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/check.svg"
            )),
            Self::Circle => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/circle.svg"
            )),
            Self::RadioChecked => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/radio_checked.svg"
            )),
            Self::Plus => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/plus.svg"
            )),
            Self::ArrowUp => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/arrow_up.svg"
            )),
            Self::ArrowDown => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/arrow_down.svg"
            )),
            Self::ArrowRight => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/arrow_right.svg"
            )),
            Self::ChevronRight => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/chevron_right.svg"
            )),
            Self::ChevronDown => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/chevron_down.svg"
            )),
            Self::More => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/more.svg"
            )),
            Self::FoldUp => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/fold_up.svg"
            )),
            Self::Trash => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/trash.svg"
            )),
            Self::Logout => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/logout.svg"
            )),
            Self::Save => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/save.svg"
            )),
            Self::Undo => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/undo.svg"
            )),
            Self::Copy => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/copy.svg"
            )),
            Self::Clear => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/clear.svg"
            )),
            Self::FolderOpen => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/folder_open.svg"
            )),
            Self::Export => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/export.svg"
            )),
            Self::Import => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/import.svg"
            )),
            Self::Close => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/close.svg"
            )),
            Self::Record => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/record.svg"
            )),
            Self::GitHub => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/github.svg"
            )),
            Self::Globe => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/globe.svg"
            )),
            Self::Window => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/window.svg"
            )),
            Self::Sun => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/sun.svg"
            )),
            Self::Moon => include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/assets/icons/moon.svg"
            )),
        }
    }

    /// Render the icon at `size` logical pixels, tinted with `color`.
    pub fn svg(self, size: f32, color: impl Into<Hsla>) -> Svg {
        svg()
            .data(self.bytes())
            .size(px(size))
            .flex_shrink_0()
            .text_color(color)
    }
}
