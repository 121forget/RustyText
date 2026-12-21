//! SVG rasterisation cache for the native Win32 toolbar.
//!
//! The toolbar is plain GDI (no GPUI runtime), so vector icons are decoded
//! once per (icon, pixel size) with `resvg`. Cache coverage only so theme
//! changes can tint the same mask without re-rasterising the SVG.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::action_icons::ActionIcon;

/// An 8-bit coverage mask for a monochrome icon, top-down.
#[derive(Clone)]
pub struct RasterIcon {
    pub width: i32,
    pub height: i32,
    pub coverage: Arc<[u8]>,
}

static CACHE: Mutex<Option<HashMap<(ActionIcon, i32), RasterIcon>>> = Mutex::new(None);

/// Rasterise `icon` at `size` logical pixels (already DPI-scaled by caller).
/// Returns `None` only when the SVG cannot be parsed or the size is invalid.
pub fn raster(icon: ActionIcon, size: i32) -> Option<RasterIcon> {
    if size <= 0 || size > 256 {
        return None;
    }
    let mut guard = CACHE.lock().ok()?;
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(hit) = cache.get(&(icon, size)) {
        return Some(hit.clone());
    }

    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(icon.bytes(), &options).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size as u32, size as u32)?;
    let scale = size as f32 / tree.size().width().max(tree.size().height()).max(1.0);
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let raster = RasterIcon {
        width: size,
        height: size,
        coverage: pixmap.data().chunks_exact(4).map(|rgba| rgba[3]).collect(),
    };
    cache.insert((icon, size), raster.clone());
    Some(raster)
}

#[cfg(test)]
mod tests {
    use super::raster;
    use crate::action_icons::ActionIcon;

    #[test]
    fn all_selectable_icons_rasterize() {
        for icon in ActionIcon::ALL {
            let raster = raster(*icon, 22)
                .unwrap_or_else(|| panic!("failed to rasterise icon: {}", icon.id()));
            assert_eq!(raster.width, 22);
            assert_eq!(raster.height, 22);
            assert_eq!(raster.coverage.len(), 22 * 22);
            assert!(raster.coverage.iter().any(|&value| value > 0));
        }
    }

    #[test]
    fn more_trigger_icon_rasterizes() {
        let raster = raster(ActionIcon::More, 22).expect("more icon rasterises");
        assert_eq!(raster.width, 22);
        assert_eq!(raster.height, 22);
    }
}
