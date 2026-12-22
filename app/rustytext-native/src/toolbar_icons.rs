//! SVG rasterisation cache for the native Win32 toolbar.
//!
//! The toolbar is plain GDI (no GPUI runtime), so vector icons are decoded
//! once per (icon, pixel size) with `resvg`. Cache coverage only so theme
//! changes can tint the same mask without re-rasterising the SVG.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use crate::action_icons::ActionIcon;

/// An 8-bit coverage mask for a monochrome icon, top-down.
#[derive(Clone)]
pub struct RasterIcon {
    pub width: i32,
    pub height: i32,
    pub coverage: Arc<[u8]>,
}

/// A full-colour icon in premultiplied RGBA, top-down.
#[derive(Clone)]
pub struct ColorIcon {
    pub width: i32,
    pub height: i32,
    pub pixels: Arc<[u8]>,
}

const CUSTOM_ICON_BYTES_MAX: u64 = 8 * 1024 * 1024;

static CACHE: Mutex<Option<HashMap<(ActionIcon, i32), RasterIcon>>> = Mutex::new(None);
type CustomKey = (String, i32, u64, u128);
static CUSTOM_CACHE: Mutex<Option<HashMap<CustomKey, ColorIcon>>> = Mutex::new(None);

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

/// Decode a user-uploaded icon file (SVG, PNG or ICO) at `size` logical
/// pixels. The returned premultiplied RGBA keeps the file's original colours.
pub fn raster_custom(path: &str, size: i32) -> Option<ColorIcon> {
    if size <= 0 || size > 256 {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > CUSTOM_ICON_BYTES_MAX {
        return None;
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let key = (path.to_string(), size, metadata.len(), modified);
    if let Ok(guard) = CUSTOM_CACHE.lock() {
        if let Some(hit) = guard
            .as_ref()
            .and_then(|cache| cache.get(&key))
        {
            return Some(hit.clone());
        }
    }

    let bytes = std::fs::read(path).ok()?;
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let icon = match extension.as_str() {
        "svg" => raster_svg_color(&bytes, size)?,
        "png" | "ico" => raster_bitmap_color(&bytes, size)?,
        _ => return None,
    };

    if let Ok(mut guard) = CUSTOM_CACHE.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(key, icon.clone());
    }
    Some(icon)
}

fn raster_svg_color(bytes: &[u8], size: i32) -> Option<ColorIcon> {
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size as u32, size as u32)?;
    let tree_width = tree.size().width();
    let tree_height = tree.size().height();
    let scale = size as f32 / tree_width.max(tree_height).max(1.0);
    let offset_x = (size as f32 - tree_width * scale) * 0.5;
    let offset_y = (size as f32 - tree_height * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale)
        .post_translate(offset_x, offset_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(ColorIcon {
        width: size,
        height: size,
        pixels: pixmap.data().to_vec().into(),
    })
}

fn raster_bitmap_color(bytes: &[u8], size: i32) -> Option<ColorIcon> {
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (source_width, source_height) = image.dimensions();
    if source_width == 0 || source_height == 0 {
        return None;
    }
    let scale = size as f32 / source_width.max(source_height) as f32;
    let target_width = ((source_width as f32 * scale).round() as u32).clamp(1, size as u32);
    let target_height = ((source_height as f32 * scale).round() as u32).clamp(1, size as u32);
    let resized = if (source_width, source_height) == (target_width, target_height) {
        image
    } else {
        image::imageops::resize(
            &image,
            target_width,
            target_height,
            image::imageops::FilterType::Triangle,
        )
    };
    let offset_x = ((size - target_width as i32) / 2).max(0);
    let offset_y = ((size - target_height as i32) / 2).max(0);
    let row_bytes = size as usize * 4;
    let mut pixels = vec![0u8; row_bytes * size as usize];
    for (x, y, pixel) in resized.enumerate_pixels() {
        let alpha = pixel[3] as u32;
        if alpha == 0 {
            continue;
        }
        let destination = (offset_y as usize + y as usize) * row_bytes
            + (offset_x as usize + x as usize) * 4;
        if destination + 3 >= pixels.len() {
            continue;
        }
        // tiny-skia / the toolbar surface expect premultiplied RGBA.
        pixels[destination] = ((pixel[0] as u32 * alpha + 127) / 255) as u8;
        pixels[destination + 1] = ((pixel[1] as u32 * alpha + 127) / 255) as u8;
        pixels[destination + 2] = ((pixel[2] as u32 * alpha + 127) / 255) as u8;
        pixels[destination + 3] = alpha as u8;
    }
    Some(ColorIcon {
        width: size,
        height: size,
        pixels: pixels.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::{raster, raster_custom};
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

    fn temp_icon(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "rustytext-icon-test-{}-{unique}-{name}",
            std::process::id()
        ));
        std::fs::write(&path, bytes).expect("write temp icon");
        path
    }

    #[test]
    fn custom_svg_icon_keeps_colour_and_caches() {
        let path = temp_icon(
            "star.svg",
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><rect x="2" y="2" width="20" height="20" fill="#ff0000"/></svg>"##,
        );
        let path_text = path.to_string_lossy().into_owned();
        let icon = raster_custom(&path_text, 20).expect("custom svg rasterises");
        assert_eq!(icon.width, 20);
        assert_eq!(icon.height, 20);
        assert_eq!(icon.pixels.len(), 20 * 20 * 4);
        let centre = (10 * 20 + 10) * 4;
        assert!(icon.pixels[centre + 3] > 200);
        assert!(icon.pixels[centre] > 150);
        assert!(icon.pixels[centre + 1] < 40);
        let again = raster_custom(&path_text, 20).expect("cached svg rasterises");
        assert_eq!(again.pixels.as_ref(), icon.pixels.as_ref());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn custom_icon_missing_or_unsupported_returns_none() {
        assert!(raster_custom("Z:\\definitely-missing\\icon.svg", 20).is_none());
        let path = temp_icon("icon.txt", b"not an icon");
        assert!(raster_custom(&path.to_string_lossy(), 20).is_none());
        let _ = std::fs::remove_file(&path);
    }
}
