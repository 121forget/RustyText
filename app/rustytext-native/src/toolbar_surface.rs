//! Software compositor for the native toolbar's per-pixel-alpha layered window.
//!
//! The toolbar used to clip a GDI-painted window with `SetWindowRgn`, which
//! produces hard, jagged rounded corners. Compositing into a premultiplied
//! BGRA buffer with analytic signed-distance coverage and presenting it via
//! `UpdateLayeredWindow` yields smooth corners, rounded hover highlights that
//! match the toolbar radius, and uniform opacity.

/// Premultiplied BGRA pixel surface. Pixels are stored as `0xAARRGGBB` in a
/// `u32`, which is byte order B, G, R, A on little-endian Windows: exactly the
/// layout expected by `UpdateLayeredWindow` with `AC_SRC_ALPHA`.
pub struct Surface {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u32>,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
        }
    }

    /// Composite a solid rounded rectangle (premultiplied source-over).
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        color: u32,
        alpha: u8,
    ) {
        if right <= left || bottom <= top || alpha == 0 {
            return;
        }
        let (cr, cg, cb) = split_rgb(color);
        let x0 = left.floor().max(0.0) as i32;
        let y0 = top.floor().max(0.0) as i32;
        let x1 = right.ceil().min(self.width as f32) as i32;
        let y1 = bottom.ceil().min(self.height as f32) as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                let coverage = rounded_rect_coverage(
                    x as f32 + 0.5,
                    y as f32 + 0.5,
                    left,
                    top,
                    right,
                    bottom,
                    radius,
                );
                if coverage <= 0.0 {
                    continue;
                }
                let a = (alpha as f32 * coverage).round().clamp(0.0, 255.0) as u8;
                if a == 0 {
                    continue;
                }
                let pr = ((cr as u32 * a as u32 + 127) / 255) as u8;
                let pg = ((cg as u32 * a as u32 + 127) / 255) as u8;
                let pb = ((cb as u32 * a as u32 + 127) / 255) as u8;
                self.blend_premultiplied(x, y, pr, pg, pb, a);
            }
        }
    }

    /// Composite a rounded-rectangle outline of the given stroke `width`.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        width: f32,
        color: u32,
        alpha: u8,
    ) {
        if right <= left || bottom <= top || width <= 0.0 || alpha == 0 {
            return;
        }
        let (cr, cg, cb) = split_rgb(color);
        let inner_radius = (radius - width).max(0.0);
        let x0 = left.floor().max(0.0) as i32;
        let y0 = top.floor().max(0.0) as i32;
        let x1 = right.ceil().min(self.width as f32) as i32;
        let y1 = bottom.ceil().min(self.height as f32) as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                let outer = rounded_rect_coverage(px, py, left, top, right, bottom, radius);
                let inner = rounded_rect_coverage(
                    px,
                    py,
                    left + width,
                    top + width,
                    right - width,
                    bottom - width,
                    inner_radius,
                );
                let coverage = (outer - inner).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let a = (alpha as f32 * coverage).round().clamp(0.0, 255.0) as u8;
                if a == 0 {
                    continue;
                }
                let pr = ((cr as u32 * a as u32 + 127) / 255) as u8;
                let pg = ((cg as u32 * a as u32 + 127) / 255) as u8;
                let pb = ((cb as u32 * a as u32 + 127) / 255) as u8;
                self.blend_premultiplied(x, y, pr, pg, pb, a);
            }
        }
    }

    /// Composite an 8-bit coverage mask tinted with `color`.
    #[allow(clippy::too_many_arguments)]
    pub fn blend_mask(
        &mut self,
        dest_x: i32,
        dest_y: i32,
        mask_width: i32,
        mask_height: i32,
        mask: &[u8],
        color: u32,
        alpha: u8,
    ) {
        if alpha == 0 || mask_width <= 0 || mask_height <= 0 {
            return;
        }
        let (cr, cg, cb) = split_rgb(color);
        let total = mask_width as usize * mask_height as usize;
        for row in 0..mask_height {
            let y = dest_y + row;
            if y < 0 || y >= self.height {
                continue;
            }
            for col in 0..mask_width {
                let index = row as usize * mask_width as usize + col as usize;
                if index >= total {
                    break;
                }
                let coverage = mask[index] as u32 * alpha as u32;
                if coverage == 0 {
                    continue;
                }
                let a = ((coverage + 127) / 255).min(255) as u8;
                let pr = ((cr as u32 * a as u32 + 127) / 255) as u8;
                let pg = ((cg as u32 * a as u32 + 127) / 255) as u8;
                let pb = ((cb as u32 * a as u32 + 127) / 255) as u8;
                self.blend_premultiplied(dest_x + col, y, pr, pg, pb, a);
            }
        }
    }

    /// Composite a premultiplied RGBA image, preserving its original colours.
    #[allow(clippy::too_many_arguments)]
    pub fn blend_rgba(
        &mut self,
        dest_x: i32,
        dest_y: i32,
        width: i32,
        height: i32,
        pixels: &[u8],
        alpha: u8,
    ) {
        if alpha == 0 || width <= 0 || height <= 0 {
            return;
        }
        let total = width as usize * height as usize;
        for row in 0..height {
            let y = dest_y + row;
            if y < 0 || y >= self.height {
                continue;
            }
            for col in 0..width {
                let index = row as usize * width as usize + col as usize;
                if index >= total || index * 4 + 3 >= pixels.len() {
                    break;
                }
                let source = index * 4;
                let a = pixels[source + 3];
                if a == 0 {
                    continue;
                }
                let scale = |value: u8| {
                    ((value as u32 * alpha as u32 + 127) / 255) as u8
                };
                self.blend_premultiplied(
                    dest_x + col,
                    y,
                    scale(pixels[source]),
                    scale(pixels[source + 1]),
                    scale(pixels[source + 2]),
                    scale(a),
                );
            }
        }
    }

    /// Multiply every channel (including alpha) by `percent / 100`. Because
    /// pixels are premultiplied this uniformly fades the composited toolbar.
    pub fn scale_alpha(&mut self, percent: u8) {
        let percent = percent.min(100) as u32;
        if percent == 100 {
            return;
        }
        for px in &mut self.pixels {
            let a = (*px >> 24) & 0xff;
            let r = (*px >> 16) & 0xff;
            let g = (*px >> 8) & 0xff;
            let b = *px & 0xff;
            let a = (a * percent + 50) / 100;
            let r = (r * percent + 50) / 100;
            let g = (g * percent + 50) / 100;
            let b = (b * percent + 50) / 100;
            *px = (a << 24) | (r << 16) | (g << 8) | b;
        }
    }

    #[inline]
    fn blend_premultiplied(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
        if x < 0 || x >= self.width || y < 0 || y >= self.height {
            return;
        }
        let index = y as usize * self.width as usize + x as usize;
        let dst = self.pixels[index];
        let inv = 255 - a as u32;
        let da = (dst >> 24) & 0xff;
        let dr = (dst >> 16) & 0xff;
        let dg = (dst >> 8) & 0xff;
        let db = dst & 0xff;
        let out_a = (a as u32 + (da * inv + 127) / 255).min(255);
        let out_r = (r as u32 + (dr * inv + 127) / 255).min(255);
        let out_g = (g as u32 + (dg * inv + 127) / 255).min(255);
        let out_b = (b as u32 + (db * inv + 127) / 255).min(255);
        self.pixels[index] = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
    }
}

/// Coverage of a pixel centre `(px, py)` inside a rounded rectangle, using
/// the signed distance to the shape. A 1-pixel transition produces
/// anti-aliased edges on every side and corner.
pub fn rounded_rect_coverage(
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> f32 {
    let center_x = (left + right) * 0.5;
    let center_y = (top + bottom) * 0.5;
    let half_w = (right - left) * 0.5;
    let half_h = (bottom - top) * 0.5;
    if half_w <= 0.0 || half_h <= 0.0 {
        return 0.0;
    }
    let radius = radius.clamp(0.0, half_w.min(half_h));
    let qx = (px - center_x).abs() - (half_w - radius);
    let qy = (py - center_y).abs() - (half_h - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    let distance = outside + inside - radius;
    (0.5 - distance).clamp(0.0, 1.0)
}

fn split_rgb(color: u32) -> (u8, u8, u8) {
    (
        (color & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        ((color >> 16) & 0xff) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(surface: &Surface, x: i32, y: i32) -> u8 {
        ((surface.pixels[y as usize * surface.width as usize + x as usize] >> 24) & 0xff) as u8
    }

    #[test]
    fn rounded_corners_are_antialiased_and_interior_is_solid() {
        let mut surface = Surface::new(80, 40);
        surface.fill_rounded_rect(0.0, 0.0, 80.0, 40.0, 12.0, 0x80ff00, 255);
        // The far corner pixel lies outside the rounded shape.
        assert_eq!(alpha_at(&surface, 0, 0), 0);
        assert_eq!(alpha_at(&surface, 79, 0), 0);
        assert_eq!(alpha_at(&surface, 0, 39), 0);
        // Interior is fully opaque.
        assert_eq!(alpha_at(&surface, 40, 20), 255);
        assert_eq!(alpha_at(&surface, 1, 20), 255);
        // Along the corner arc some pixel must be partially transparent.
        let mut saw_partial = false;
        for y in 0..12 {
            for x in 0..12 {
                let a = alpha_at(&surface, x, y);
                if a > 0 && a < 255 {
                    saw_partial = true;
                }
            }
        }
        assert!(saw_partial, "corner arc should contain anti-aliased pixels");
    }

    #[test]
    fn hover_radius_is_clamped_to_half_of_item_size() {
        let mut surface = Surface::new(40, 20);
        surface.fill_rounded_rect(2.0, 2.0, 38.0, 18.0, 10.0, 0x00ff00, 255);
        // Rounded ends: the extreme corner pixel stays transparent.
        assert_eq!(alpha_at(&surface, 2, 2), 0);
        assert_eq!(alpha_at(&surface, 20, 10), 255);
    }

    #[test]
    fn stroke_paints_only_the_border_ring() {
        let mut surface = Surface::new(60, 30);
        surface.stroke_rounded_rect(0.0, 0.0, 60.0, 30.0, 8.0, 1.5, 0xffffff, 255);
        assert_eq!(alpha_at(&surface, 30, 15), 0);
        assert!(alpha_at(&surface, 30, 0) > 0);
        assert_eq!(alpha_at(&surface, 0, 0), 0);
    }

    #[test]
    fn scale_alpha_fades_premultiplied_pixels_uniformly() {
        let mut surface = Surface::new(4, 4);
        surface.fill_rounded_rect(0.0, 0.0, 4.0, 4.0, 0.0, 0x336699, 255);
        surface.scale_alpha(50);
        let px = surface.pixels[0];
        assert_eq!((px >> 24) & 0xff, 128);
        let expected_r = (0x99u32 * 128 + 127) / 255;
        assert_eq!((px >> 16) & 0xff, expected_r);
    }

    #[test]
    fn blend_mask_composites_source_over() {
        let mut surface = Surface::new(2, 2);
        surface.fill_rounded_rect(0.0, 0.0, 2.0, 2.0, 0.0, 0x000000, 255);
        // Opaque white pixel in BGRA layout.
        surface.blend_mask(0, 0, 1, 1, &[255], 0xffffff, 255);
        assert_eq!(surface.pixels[0], 0xffff_ffff);
        // Half-transparent white over black.
        surface.blend_mask(1, 0, 1, 1, &[128], 0xffffff, 255);
        let px = surface.pixels[1];
        assert_eq!((px >> 24) & 0xff, 255);
        assert!((px & 0xff) >= 126 && (px & 0xff) <= 128);
    }

    #[test]
    fn blend_rgba_preserves_premultiplied_colours() {
        let mut surface = Surface::new(2, 1);
        // Opaque red plus half-transparent premultiplied green.
        let pixels = [255u8, 0, 0, 255, 0, 128, 0, 128];
        surface.blend_rgba(0, 0, 2, 1, &pixels, 255);
        let red = surface.pixels[0];
        assert_eq!((red >> 24) & 0xff, 255);
        assert_eq!((red >> 16) & 0xff, 255);
        let half = surface.pixels[1];
        let half_alpha = (half >> 24) & 0xff;
        assert!((126..=130).contains(&half_alpha));
        let green = (half >> 8) & 0xff;
        assert!((126..=130).contains(&green));
    }
}
