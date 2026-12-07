//! Software framebuffer with unconditional clipping.
//!
//! Pixels are `0x00RRGGBB`. The canvas owns `width * height` pixels with a
//! stride equal to the width, and every primitive clips against the canvas so
//! widgets can draw with off-screen coordinates without panicking.
//!
//! Sizes are capped to keep a hostile resize event from allocating without
//! bound: at most 8192 pixels per side and 16 Mi pixels total (64 MiB).

use std::sync::OnceLock;

use crate::ui::font;

/// Largest accepted canvas dimension per side.
pub const MAX_DIMENSION: u32 = 8192;

/// Largest accepted pixel count (16 Mi pixels, 64 MiB).
pub const MAX_PIXELS: usize = 16 * 1024 * 1024;

/// A half-open rectangle in physical pixels.
///
/// Negative coordinates are allowed: every drawing primitive clips. The
/// rectangle is empty when either dimension is non-positive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

impl Rect {
    /// An empty rectangle at the origin.
    pub const EMPTY: Self = Self {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    /// Construct a rectangle.
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Exclusive right edge.
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    /// Exclusive bottom edge.
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    /// Whether the rectangle has positive area.
    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    /// Whether a point lies inside the half-open rectangle.
    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// Intersection of two rectangles, possibly empty.
    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Self::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
    }
}

/// A 32-bit software framebuffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canvas {
    width: u32,
    height: u32,
    stride: u32,
    pixels: Vec<u32>,
    clip: Option<Rect>,
}

impl Canvas {
    /// Allocate a canvas, clamping oversized requests.
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = clamp_dimensions(width, height);
        let pixels = vec![0; pixel_count(width, height)];
        Self {
            width,
            height,
            stride: width,
            pixels,
            clip: None,
        }
    }

    /// Restrict all subsequent drawing to `rect`, or clear the clip with `None`.
    pub fn set_clip(&mut self, rect: Option<Rect>) {
        self.clip = rect;
    }

    /// Resize, discarding pixels when the dimensions change.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.clip = None;
        let (width, height) = clamp_dimensions(width, height);
        if width == self.width && height == self.height {
            return;
        }
        self.width = width;
        self.height = height;
        self.stride = width;
        self.pixels.clear();
        self.pixels.resize(pixel_count(width, height), 0);
    }

    /// Canvas width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Canvas height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Row stride in pixels (always equal to the width).
    pub fn stride(&self) -> u32 {
        self.stride
    }

    /// Whether the canvas has no pixels.
    pub fn is_empty(&self) -> bool {
        self.pixels.is_empty()
    }

    /// Borrow the raw `0x00RRGGBB` pixels, row-major.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Get one pixel, or `None` when out of bounds.
    pub fn get_pixel(&self, x: i32, y: i32) -> Option<u32> {
        self.index(x, y).map(|index| self.pixels[index])
    }

    /// Write one pixel if it is in bounds.
    #[inline]
    pub fn pixel(&mut self, x: i32, y: i32, color: u32) {
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = color;
        }
    }

    /// Blend `color` into `(x, y)` for crisp, full-contrast anti-aliased vector
    /// text on both dark and light backgrounds.
    ///
    /// Dark-on-light text uses gamma-2.0 linear-light blending (which tightens
    /// anti-aliased fringes into sharp strokes). Light-on-dark text would suffer
    /// halation/bloom under gamma-2.0 (`sqrt(0.5) = 0.71`), so it uses a
    /// symmetric perceptual alpha curve (`a^1.55`) in sRGB space that keeps dark
    /// mode text just as razor-sharp as light mode.
    #[inline]
    pub fn blend_pixel_linear(&mut self, x: i32, y: i32, color: u32, alpha: u8) {
        if alpha == 0 {
            return;
        }
        let Some(index) = self.index(x, y) else {
            return;
        };
        if alpha == 255 {
            self.pixels[index] = color;
            return;
        }
        self.pixels[index] = blend_rgb_linear(color, self.pixels[index], alpha, blend_tables());
    }

    /// Blit one coverage mask (`w * h` alpha bytes, row-major) in `color`,
    /// scaled by `opacity` (`0..=255`).
    ///
    /// This is the text fast path: the destination rectangle is clipped once
    /// against the canvas and the optional clip rect, then rows are blended
    /// through direct slice access. Output is pixel-identical to calling
    /// [`Self::blend_pixel_linear`] for every non-zero mask byte.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn blit_coverage_alpha(
        &mut self,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        alpha: &[u8],
        color: u32,
        opacity: u8,
    ) {
        if opacity == 0 || w == 0 || h == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let w_usize = w as usize;
        let needed = w_usize.saturating_mul(h as usize);
        if alpha.len() < needed {
            return;
        }
        let mut left = i64::from(x).max(0);
        let mut top = i64::from(y).max(0);
        let mut right = (i64::from(x) + i64::from(w)).min(i64::from(self.width));
        let mut bottom = (i64::from(y) + i64::from(h)).min(i64::from(self.height));
        if let Some(c) = self.clip {
            left = left.max(i64::from(c.x));
            top = top.max(i64::from(c.y));
            right = right.min(i64::from(c.right()));
            bottom = bottom.min(i64::from(c.bottom()));
        }
        if left >= right || top >= bottom {
            return;
        }
        let tables = blend_tables();
        let stride = self.stride as usize;
        let src_x = (left - i64::from(x)) as usize;
        let columns = (right - left) as usize;
        for py in top..bottom {
            let src_y = (py - i64::from(y)) as usize;
            let src_start = src_y * w_usize + src_x;
            let dst_start = py as usize * stride + left as usize;
            let src = &alpha[src_start..src_start + columns];
            let dst = &mut self.pixels[dst_start..dst_start + columns];
            for (pixel, &raw_a) in dst.iter_mut().zip(src) {
                if raw_a == 0 {
                    continue;
                }
                let a = if opacity == 255 {
                    raw_a
                } else {
                    ((u16::from(raw_a) * u16::from(opacity) + 127) / 255) as u8
                };
                if a == 0 {
                    continue;
                }
                if a == 255 {
                    *pixel = color;
                } else {
                    *pixel = blend_rgb_linear(color, *pixel, a, tables);
                }
            }
        }
    }

    /// Fill the whole canvas.
    pub fn clear(&mut self, color: u32) {
        self.pixels.fill(color);
    }

    /// Fill a clipped rectangle; negative or zero sizes are ignored.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        if width <= 0 || height <= 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let mut left = i64::from(x).max(0);
        let mut top = i64::from(y).max(0);
        let mut right = (i64::from(x) + i64::from(width)).min(i64::from(self.width));
        let mut bottom = (i64::from(y) + i64::from(height)).min(i64::from(self.height));
        if let Some(c) = self.clip {
            left = left.max(i64::from(c.x));
            top = top.max(i64::from(c.y));
            right = right.min(i64::from(c.right()));
            bottom = bottom.min(i64::from(c.bottom()));
        }
        if left >= right || top >= bottom {
            return;
        }

        let left = left as usize;
        let right = right as usize;
        let top = top as usize;
        let bottom = bottom as usize;
        let stride = self.stride as usize;
        for row in top..bottom {
            let start = row * stride + left;
            self.pixels[start..start + (right - left)].fill(color);
        }
    }

    /// Fill a clipped horizontal run.
    pub fn hline(&mut self, x: i32, y: i32, length: i32, color: u32) {
        self.fill_rect(x, y, length, 1, color);
    }

    /// Fill a clipped vertical run.
    pub fn vline(&mut self, x: i32, y: i32, length: i32, color: u32) {
        if length <= 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let x = i64::from(x);
        if x < 0 || x >= i64::from(self.width) {
            return;
        }
        let mut top = i64::from(y).max(0);
        let mut bottom = (i64::from(y) + i64::from(length)).min(i64::from(self.height));
        if let Some(c) = self.clip {
            if x < i64::from(c.x) || x >= i64::from(c.right()) {
                return;
            }
            top = top.max(i64::from(c.y));
            bottom = bottom.min(i64::from(c.bottom()));
        }
        if top >= bottom {
            return;
        }
        let x = x as usize;
        let stride = self.stride as usize;
        for row in top as usize..bottom as usize {
            self.pixels[row * stride + x] = color;
        }
    }

    /// Draw a clipped Bresenham line.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let clipped = if self.contains_point(x0, y0) && self.contains_point(x1, y1) {
            Some((x0, y0, x1, y1))
        } else {
            let max_x = f64::from(self.width - 1);
            let max_y = f64::from(self.height - 1);
            clip_line(x0, y0, x1, y1, max_x, max_y)
        };
        let Some((mut x, mut y, end_x, end_y)) = clipped else {
            return;
        };

        let delta_x = (end_x - x).abs();
        let delta_y = (end_y - y).abs();
        let step_x = if x < end_x { 1 } else { -1 };
        let step_y = if y < end_y { 1 } else { -1 };
        let mut error = delta_x - delta_y;

        loop {
            self.pixel(x, y, color);
            if x == end_x && y == end_y {
                break;
            }
            let doubled = 2 * error;
            if doubled > -delta_y {
                error -= delta_y;
                x += step_x;
            }
            if doubled < delta_x {
                error += delta_x;
                y += step_y;
            }
        }
    }

    /// Draw text through the embedded bitmap font.
    pub fn text(&mut self, x: i32, y: i32, text: &str, color: u32, scale: u32) -> u32 {
        font::draw_text(self, x, y, text, color, scale)
    }

    /// Draw text truncated with an ellipsis when it exceeds `max_width`.
    pub fn text_fit(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        color: u32,
        scale: u32,
        max_width: u32,
    ) -> u32 {
        font::draw_text_fit(self, x, y, text, color, scale, max_width)
    }

    /// Draw fitted text with overall opacity (`0..=255`).
    #[allow(clippy::too_many_arguments)]
    pub fn text_fit_alpha(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        color: u32,
        scale: u32,
        max_width: u32,
        opacity: u8,
    ) -> u32 {
        font::draw_text_fit_alpha(self, x, y, text, color, scale, max_width, opacity)
    }

    /// Fill a [`Rect`].
    pub fn fill(&mut self, rect: Rect, color: u32) {
        self.fill_rect(rect.x, rect.y, rect.width, rect.height, color);
    }

    /// Fill a [`Rect`] with a one-pixel border and leave the inside untouched.
    pub fn outline(&mut self, rect: Rect, color: u32) {
        if rect.is_empty() {
            return;
        }
        self.hline(rect.x, rect.y, rect.width, color);
        self.hline(rect.x, rect.bottom().saturating_sub(1), rect.width, color);
        self.vline(rect.x, rect.y, rect.height, color);
        self.vline(rect.right().saturating_sub(1), rect.y, rect.height, color);
    }

    /// Alpha-blend one pixel (`alpha` in `0..=255`) into the existing canvas pixel.
    #[inline]
    pub fn blend_pixel(&mut self, x: i32, y: i32, color: u32, alpha: u8) {
        if alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.pixel(x, y, color);
            return;
        }
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = blend_rgb(color, self.pixels[index], alpha);
        }
    }

    /// Fill a clipped rectangle blended over existing pixels (`alpha` in `0..=255`).
    pub fn fill_rect_alpha(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        color: u32,
        alpha: u8,
    ) {
        if alpha == 0 || width <= 0 || height <= 0 || self.width == 0 || self.height == 0 {
            return;
        }
        if alpha == 255 {
            self.fill_rect(x, y, width, height, color);
            return;
        }
        let mut left = i64::from(x).max(0);
        let mut top = i64::from(y).max(0);
        let mut right = (i64::from(x) + i64::from(width)).min(i64::from(self.width));
        let mut bottom = (i64::from(y) + i64::from(height)).min(i64::from(self.height));
        if let Some(c) = self.clip {
            left = left.max(i64::from(c.x));
            top = top.max(i64::from(c.y));
            right = right.min(i64::from(c.right()));
            bottom = bottom.min(i64::from(c.bottom()));
        }
        if left >= right || top >= bottom {
            return;
        }
        let left = left as usize;
        let right = right as usize;
        let top = top as usize;
        let bottom = bottom as usize;
        let stride = self.stride as usize;
        if color == 0 {
            // Overlay scrims dim toward black; two 16-bit lane multiplies
            // replace six per-channel multiplies and three `min` checks with
            // the identical rounded result.
            let inv = 255 - u32::from(alpha);
            for row in top..bottom {
                let start = row * stride + left;
                for dst in &mut self.pixels[start..start + (right - left)] {
                    *dst = dim_zero(*dst, inv);
                }
            }
            return;
        }
        let a = u32::from(alpha);
        let inv = 255 - a;
        let sr = (color >> 16) & 0xFF;
        let sg = (color >> 8) & 0xFF;
        let sb = color & 0xFF;
        for row in top..bottom {
            let start = row * stride + left;
            for dst in &mut self.pixels[start..start + (right - left)] {
                let dr = (*dst >> 16) & 0xFF;
                let dg = (*dst >> 8) & 0xFF;
                let db = *dst & 0xFF;
                let r = ((sr * a + dr * inv + 128) >> 8).min(255);
                let g = ((sg * a + dg * inv + 128) >> 8).min(255);
                let b = ((sb * a + db * inv + 128) >> 8).min(255);
                *dst = (r << 16) | (g << 8) | b;
            }
        }
    }

    /// Fill a clipped dotted horizontal line.
    pub fn dotted_hline(&mut self, x: i32, y: i32, length: i32, step: i32, color: u32) {
        if length <= 0 || step <= 0 || y < 0 || y >= self.height as i32 {
            return;
        }
        let start = x.max(0);
        let end = x.saturating_add(length).min(self.width as i32);
        let mut px = start;
        while px < end {
            self.pixel(px, y, color);
            px = px.saturating_add(step);
        }
    }

    /// Fill a clipped rectangle with smooth SDF anti-aliased rounded corners.
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: i32, color: u32) {
        self.fill_rounded_rect_alpha(rect, radius, color, 255);
    }

    /// Fill a clipped rounded rectangle blended at `alpha` (`0..=255`) with
    /// smooth SDF anti-aliased corners.
    pub fn fill_rounded_rect_alpha(&mut self, rect: Rect, radius: i32, color: u32, alpha: u8) {
        if rect.is_empty() || alpha == 0 {
            return;
        }
        let max_r = (rect.width / 2).min(rect.height / 2);
        let r_int = radius.clamp(0, max_r);
        if r_int <= 0 {
            self.fill_rect_alpha(rect.x, rect.y, rect.width, rect.height, color, alpha);
            return;
        }
        // Fast opaque/alpha spans for the non-corner interior bands.
        let mid_h = rect.height - 2 * r_int;
        if mid_h > 0 {
            self.fill_rect_alpha(rect.x, rect.y + r_int, rect.width, mid_h, color, alpha);
        }
        let mid_w = rect.width - 2 * r_int;
        if mid_w > 0 {
            self.fill_rect_alpha(rect.x + r_int, rect.y, mid_w, r_int, color, alpha);
            self.fill_rect_alpha(
                rect.x + r_int,
                rect.bottom() - r_int,
                mid_w,
                r_int,
                color,
                alpha,
            );
        }

        // Smooth SDF anti-aliasing on the four r_int x r_int corner quadrants.
        let cx = rect.x as f32 + rect.width as f32 * 0.5;
        let cy = rect.y as f32 + rect.height as f32 * 0.5;
        let hx = rect.width as f32 * 0.5;
        let hy = rect.height as f32 * 0.5;
        let rf = r_int as f32;
        let bx = (hx - rf).max(0.0);
        let by = (hy - rf).max(0.0);
        let a_scale = f32::from(alpha);

        let y_ranges = [
            (rect.y, rect.y + r_int),
            (rect.bottom() - r_int, rect.bottom()),
        ];
        let x_ranges = [
            (rect.x, rect.x + r_int),
            (rect.right() - r_int, rect.right()),
        ];
        for (y0, y1) in y_ranges {
            for py in y0..y1 {
                let qy = (py as f32 + 0.5 - cy).abs() - by;
                for (x0, x1) in x_ranges {
                    for px in x0..x1 {
                        let qx = (px as f32 + 0.5 - cx).abs() - bx;
                        let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rf;
                        let cov = (0.5 - dist).clamp(0.0, 1.0);
                        let a = (cov * a_scale + 0.5) as u8;
                        if a == 255 {
                            self.pixel(px, py, color);
                        } else if a > 0 {
                            self.blend_pixel(px, py, color, a);
                        }
                    }
                }
            }
        }
    }

    /// Draw a 1-pixel SDF anti-aliased rounded border around `rect`.
    pub fn outline_rounded_rect(&mut self, rect: Rect, radius: i32, color: u32) {
        self.outline_rounded_rect_alpha(rect, radius, color, 255);
    }

    /// Draw a 1-pixel SDF anti-aliased rounded border around `rect` with opacity `alpha`.
    pub fn outline_rounded_rect_alpha(&mut self, rect: Rect, radius: i32, color: u32, alpha: u8) {
        if rect.is_empty() || alpha == 0 {
            return;
        }
        let max_r = (rect.width / 2).min(rect.height / 2);
        let r_int = radius.clamp(0, max_r);
        if r_int <= 0 {
            if alpha == 255 {
                self.outline(rect, color);
            } else {
                self.fill_rect_alpha(rect.x, rect.y, rect.width, 1, color, alpha);
                if rect.height > 1 {
                    self.fill_rect_alpha(
                        rect.x,
                        rect.bottom().saturating_sub(1),
                        rect.width,
                        1,
                        color,
                        alpha,
                    );
                }
                if rect.height > 2 {
                    self.fill_rect_alpha(rect.x, rect.y + 1, 1, rect.height - 2, color, alpha);
                    if rect.width > 1 {
                        self.fill_rect_alpha(
                            rect.right().saturating_sub(1),
                            rect.y + 1,
                            1,
                            rect.height - 2,
                            color,
                            alpha,
                        );
                    }
                }
            }
            return;
        }
        let corner = (r_int + 1).min(max_r);
        let mid_w = rect.width - 2 * corner;
        if mid_w > 0 {
            self.fill_rect_alpha(rect.x + corner, rect.y, mid_w, 1, color, alpha);
            self.fill_rect_alpha(
                rect.x + corner,
                rect.bottom().saturating_sub(1),
                mid_w,
                1,
                color,
                alpha,
            );
        }
        let mid_h = rect.height - 2 * corner;
        if mid_h > 0 {
            self.fill_rect_alpha(rect.x, rect.y + corner, 1, mid_h, color, alpha);
            self.fill_rect_alpha(
                rect.right().saturating_sub(1),
                rect.y + corner,
                1,
                mid_h,
                color,
                alpha,
            );
        }

        let cx = rect.x as f32 + rect.width as f32 * 0.5;
        let cy = rect.y as f32 + rect.height as f32 * 0.5;
        let hx = rect.width as f32 * 0.5;
        let hy = rect.height as f32 * 0.5;
        let rf = r_int as f32;
        let bx = (hx - rf).max(0.0);
        let by = (hy - rf).max(0.0);
        let a_scale = f32::from(alpha);

        let y_ranges = [
            (rect.y, rect.y + corner),
            (rect.bottom() - corner, rect.bottom()),
        ];
        let x_ranges = [
            (rect.x, rect.x + corner),
            (rect.right() - corner, rect.right()),
        ];
        for (y0, y1) in y_ranges {
            for py in y0..y1 {
                let qy = (py as f32 + 0.5 - cy).abs() - by;
                for (x0, x1) in x_ranges {
                    for px in x0..x1 {
                        let qx = (px as f32 + 0.5 - cx).abs() - bx;
                        let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rf;
                        let stroke_dist = (dist + 0.5).abs();
                        let cov = (1.0 - stroke_dist).clamp(0.0, 1.0);
                        let a = (cov * a_scale + 0.5) as u8;
                        if a == 255 {
                            self.pixel(px, py, color);
                        } else if a > 0 {
                            self.blend_pixel(px, py, color, a);
                        }
                    }
                }
            }
        }
    }

    /// Draw a smooth SDF anti-aliased filled circle centered at `(cx, cy)`.
    pub fn fill_circle_f(&mut self, cx: f32, cy: f32, radius: f32, color: u32) {
        if radius <= 0.0 {
            return;
        }
        let min_x = (cx - radius - 1.0).floor() as i32;
        let max_x = (cx + radius + 1.0).ceil() as i32;
        let min_y = (cy - radius - 1.0).floor() as i32;
        let max_y = (cy + radius + 1.0).ceil() as i32;
        for py in min_y..=max_y {
            let dy = py as f32 + 0.5 - cy;
            for px in min_x..=max_x {
                let dx = px as f32 + 0.5 - cx;
                let dist = dx.hypot(dy) - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0 + 0.5) as u8;
                if a == 255 {
                    self.pixel(px, py, color);
                } else if a > 0 {
                    self.blend_pixel(px, py, color, a);
                }
            }
        }
    }

    /// Draw a smooth SDF anti-aliased rounded line segment (capsule).
    pub fn aa_capsule(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, color: u32) {
        if radius <= 0.0 {
            return;
        }
        let min_x = (x0.min(x1) - radius - 1.0).floor() as i32;
        let max_x = (x0.max(x1) + radius + 1.0).ceil() as i32;
        let min_y = (y0.min(y1) - radius - 1.0).floor() as i32;
        let max_y = (y0.max(y1) + radius + 1.0).ceil() as i32;
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5 - y0;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5 - x0;
                let t = if len_sq > 1e-6 {
                    ((fx * vx + fy * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dist = (fx - vx * t).hypot(fy - vy * t) - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0 + 0.5) as u8;
                if a == 255 {
                    self.pixel(px, py, color);
                } else if a > 0 {
                    self.blend_pixel(px, py, color, a);
                }
            }
        }
    }

    /// Draw a smooth SDF anti-aliased crescent (outer circle minus offset cutout).
    #[allow(clippy::too_many_arguments)]
    pub fn fill_crescent_f(
        &mut self,
        cx: f32,
        cy: f32,
        r_outer: f32,
        cut_dx: f32,
        cut_dy: f32,
        r_cut: f32,
        color: u32,
    ) {
        if r_outer <= 0.0 {
            return;
        }
        let min_x = (cx - r_outer - 1.0).floor() as i32;
        let max_x = (cx + r_outer + 1.0).ceil() as i32;
        let min_y = (cy - r_outer - 1.0).floor() as i32;
        let max_y = (cy + r_outer + 1.0).ceil() as i32;
        let cut_x = cx + cut_dx;
        let cut_y = cy + cut_dy;
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let d_outer = (fx - cx).hypot(fy - cy) - r_outer;
                let d_cut = (fx - cut_x).hypot(fy - cut_y) - r_cut;
                let dist = d_outer.max(-d_cut);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0 + 0.5) as u8;
                if a == 255 {
                    self.pixel(px, py, color);
                } else if a > 0 {
                    self.blend_pixel(px, py, color, a);
                }
            }
        }
    }

    /// Draw a small filled circular indicator dot centered at `(cx, cy)`.
    pub fn circle_dot(&mut self, cx: i32, cy: i32, radius: i32, color: u32) {
        if radius <= 0 {
            self.pixel(cx, cy, color);
            return;
        }
        self.fill_circle_f(cx as f32 + 0.5, cy as f32 + 0.5, radius as f32, color);
    }

    /// Draw a clipped Xiaolin Wu anti-aliased line for crisp, precise waveforms.
    pub fn aa_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        if x0 == x1 {
            let top = y0.min(y1);
            let len = (i64::from(y0) - i64::from(y1))
                .abs()
                .saturating_add(1)
                .min(i64::from(i32::MAX)) as i32;
            self.vline(x0, top, len, color);
            return;
        }
        if y0 == y1 {
            let left = x0.min(x1);
            let len = (i64::from(x0) - i64::from(x1))
                .abs()
                .saturating_add(1)
                .min(i64::from(i32::MAX)) as i32;
            self.hline(left, y0, len, color);
            return;
        }
        let clipped = if self.contains_point(x0, y0) && self.contains_point(x1, y1) {
            Some((x0, y0, x1, y1))
        } else {
            let max_x = f64::from(self.width - 1);
            let max_y = f64::from(self.height - 1);
            clip_line(x0, y0, x1, y1, max_x, max_y)
        };
        let Some((x0, y0, x1, y1)) = clipped else {
            return;
        };
        let steep = (y1 - y0).abs() > (x1 - x0).abs();
        let (mut ax, mut ay, mut bx, mut by) = if steep {
            (y0, x0, y1, x1)
        } else {
            (x0, y0, x1, y1)
        };
        if ax > bx {
            std::mem::swap(&mut ax, &mut bx);
            std::mem::swap(&mut ay, &mut by);
        }
        let dx = bx - ax;
        if dx == 0 {
            if steep {
                self.pixel(ay, ax, color);
            } else {
                self.pixel(ax, ay, color);
            }
            return;
        }
        // 16.16 fixed-point slope along the major axis.
        let grad = ((i64::from(by - ay)) << 16) / i64::from(dx);
        let mut inter = i64::from(ay) << 16;
        for major in ax..=bx {
            let minor = (inter >> 16) as i32;
            let frac = ((inter >> 8) & 0xFF) as u8;
            let inv = 255 - frac;
            if steep {
                self.blend_pixel(minor, major, color, inv);
                if frac > 0 {
                    self.blend_pixel(minor + 1, major, color, frac);
                }
            } else {
                self.blend_pixel(major, minor, color, inv);
                if frac > 0 {
                    self.blend_pixel(major, minor + 1, color, frac);
                }
            }
            inter += grad;
        }
    }

    /// Copy the pixels out as the native-endian bytes of each `0x00RRGGBB`
    /// word (on little-endian targets that is BGRA with a zero high byte).
    ///
    /// This intentionally returns an owned buffer: reinterpreting a `Vec<u32>`
    /// as bytes would require `unsafe`, which the crate forbids. Platform blit
    /// code should reuse its own byte buffer or copy once per frame.
    pub fn as_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len().saturating_mul(4));
        for pixel in &self.pixels {
            bytes.extend_from_slice(&pixel.to_ne_bytes());
        }
        bytes
    }

    /// Whether `(x, y)` lies inside the canvas, ignoring the clip rect.
    ///
    /// Dimensions are capped at [`MAX_DIMENSION`], so the `u32` to `i32`
    /// conversion is lossless.
    #[inline]
    fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && x < self.width as i32 && y < self.height as i32
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 {
            return None;
        }
        if let Some(c) = self.clip {
            if !c.contains(x, y) {
                return None;
            }
        }
        let x = usize::try_from(x).ok()?;
        let y = usize::try_from(y).ok()?;
        if x >= self.width as usize || y >= self.height as usize {
            return None;
        }
        Some(y * self.stride as usize + x)
    }
}

fn blend_rgb(src: u32, dst: u32, alpha: u8) -> u32 {
    let a = u32::from(alpha);
    let inv = 255 - a;
    let r = ((((src >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * inv + 128) >> 8).min(255);
    let g = ((((src >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * inv + 128) >> 8).min(255);
    let b = (((src & 0xFF) * a + (dst & 0xFF) * inv + 128) >> 8).min(255);
    (r << 16) | (g << 8) | b
}

/// Multiply each channel of `dst` by `inv / 255`, rounding like
/// [`blend_rgb`] with a black source. `inv` is at most 254.
#[inline]
fn dim_zero(dst: u32, inv: u32) -> u32 {
    let rb = (dst & 0x00FF_00FF) * inv + 0x0080_0080;
    let g = (dst & 0x0000_FF00) * inv + 0x0000_8000;
    ((rb >> 8) & 0x00FF_00FF) | ((g >> 8) & 0x0000_FF00)
}

/// Precomputed curve tables for anti-aliased text blending.
///
/// Building them once keeps the per-pixel path free of `f32` square roots.
/// Both tables are generated with the exact expressions the scalar path used,
/// so every channel result is bit-identical.
struct BlendTables {
    /// `round(sqrt(lin))` for the linear-light channel sum `0..=65025`.
    ///
    /// Boxed so the 64 KiB table lives on the heap after first use instead of
    /// becoming zero-filled bytes in the executable image.
    dark_on_light: Box<[u8]>,
    /// Effective light-ink alpha for each coverage byte (`a^1.5` curve).
    light_on_dark: [u8; 256],
}

fn blend_tables() -> &'static BlendTables {
    static TABLES: OnceLock<BlendTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut dark_on_light = vec![0_u8; 65_026];
        for (lin, slot) in dark_on_light.iter_mut().enumerate() {
            *slot = (lin as f32).sqrt().round().min(255.0) as u8;
        }
        let mut light_on_dark = [0_u8; 256];
        for (alpha, slot) in light_on_dark.iter_mut().enumerate() {
            let af = alpha as f32 * (1.0 / 255.0);
            *slot = (af * af.sqrt() * 255.0 + 0.5) as u8;
        }
        BlendTables {
            dark_on_light: dark_on_light.into_boxed_slice(),
            light_on_dark,
        }
    })
}

/// Scalar equivalent of the anti-aliased text blend, with table lookups.
#[inline]
fn blend_rgb_linear(src: u32, dst: u32, alpha: u8, tables: &BlendTables) -> u32 {
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let fg_luma = 2 * sr + 5 * sg + sb;
    let bg_luma = 2 * dr + 5 * dg + db;

    if fg_luma > bg_luma {
        // Light ink on dark background: suppress edge halation.
        let eff = u32::from(tables.light_on_dark[alpha as usize]);
        let inv = 255 - eff;
        let r = (sr * eff + dr * inv + 127) / 255;
        let g = (sg * eff + dg * inv + 127) / 255;
        let b = (sb * eff + db * inv + 127) / 255;
        (r << 16) | (g << 8) | b
    } else {
        // Dark ink on light background: linear-light gamma-2.0 blend.
        let a = u32::from(alpha);
        let inv = 255 - a;
        let channel = |s: u32, d: u32| -> u32 {
            let lin = (s * s * a + d * d * inv + 127) / 255;
            u32::from(tables.dark_on_light[lin as usize])
        };
        (channel(sr, dr) << 16) | (channel(sg, dg) << 8) | channel(sb, db)
    }
}

fn clamp_dimensions(width: u32, height: u32) -> (u32, u32) {
    let width = width.min(MAX_DIMENSION);
    let height = height.min(MAX_DIMENSION);
    if width == 0 || height == 0 {
        return (width, height);
    }
    let max_height = u32::try_from(MAX_PIXELS as u64 / u64::from(width)).unwrap_or(1);
    (width, height.min(max_height.max(1)))
}

fn pixel_count(width: u32, height: u32) -> usize {
    let pixels = u64::from(width) * u64::from(height);
    usize::try_from(pixels).unwrap_or(0)
}

fn clip_line(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    max_x: f64,
    max_y: f64,
) -> Option<(i32, i32, i32, i32)> {
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let dx = f64::from(x1) - f64::from(x0);
    let dy = f64::from(y1) - f64::from(y0);
    let checks = [
        (-dx, f64::from(x0)),
        (dx, max_x - f64::from(x0)),
        (-dy, f64::from(y0)),
        (dy, max_y - f64::from(y0)),
    ];

    for (p, q) in checks {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let ratio = q / p;
            if p < 0.0 {
                if ratio > t1 {
                    return None;
                }
                if ratio > t0 {
                    t0 = ratio;
                }
            } else {
                if ratio < t0 {
                    return None;
                }
                if ratio < t1 {
                    t1 = ratio;
                }
            }
        }
    }

    if t0 > t1 {
        return None;
    }

    let clamp_x = |value: f64| value.round().clamp(0.0, max_x) as i32;
    let clamp_y = |value: f64| value.round().clamp(0.0, max_y) as i32;
    Some((
        clamp_x(f64::from(x0) + t0 * dx),
        clamp_y(f64::from(y0) + t0 * dy),
        clamp_x(f64::from(x0) + t1 * dx),
        clamp_y(f64::from(y0) + t1 * dy),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_and_pixel_respect_bounds() {
        let mut canvas = Canvas::new(4, 3);
        assert_eq!(canvas.width(), 4);
        assert_eq!(canvas.height(), 3);
        assert_eq!(canvas.stride(), 4);
        assert!(!canvas.is_empty());
        canvas.clear(0x0011_2233);
        assert_eq!(canvas.get_pixel(0, 0), Some(0x0011_2233));
        assert_eq!(canvas.get_pixel(3, 2), Some(0x0011_2233));
        assert_eq!(canvas.get_pixel(4, 0), None);
        assert_eq!(canvas.get_pixel(0, 3), None);
        assert_eq!(canvas.get_pixel(-1, 0), None);

        canvas.pixel(1, 1, 0x00FF_0000);
        assert_eq!(canvas.get_pixel(1, 1), Some(0x00FF_0000));
        canvas.pixel(-1, 1, 0x00FF_0000);
        canvas.pixel(99, 99, 0x00FF_0000);
    }

    #[test]
    fn rectangles_and_lines_are_clipped() {
        let mut canvas = Canvas::new(20, 20);
        canvas.clear(0);
        canvas.fill_rect(-5, -5, 10, 10, 0x0000_00FF);
        assert_eq!(canvas.get_pixel(0, 0), Some(0x0000_00FF));
        assert_eq!(canvas.get_pixel(4, 4), Some(0x0000_00FF));
        assert_eq!(canvas.get_pixel(5, 5), Some(0));

        canvas.fill_rect(18, 18, 100, 100, 0x0000_FF00);
        assert_eq!(canvas.get_pixel(19, 19), Some(0x0000_FF00));

        canvas.hline(-10, 19, 100, 0x00FF_0000);
        assert_eq!(canvas.get_pixel(0, 19), Some(0x00FF_0000));
        canvas.vline(19, -10, 100, 0x00FF_FFFF);
        assert_eq!(canvas.get_pixel(19, 0), Some(0x00FF_FFFF));

        canvas.line(-100, -100, 100, 100, 0x00AA_AA00);
        assert_eq!(canvas.get_pixel(0, 0), Some(0x00AA_AA00));
        assert_eq!(canvas.get_pixel(19, 19), Some(0x00AA_AA00));

        // Extreme coordinates must be clipped before the pixel loop.
        canvas.line(i32::MIN, i32::MAX, i32::MAX, i32::MIN, 0x0012_3456);
        canvas.line(10, 10, 10, 10, 0x0065_4321);
        assert_eq!(canvas.get_pixel(10, 10), Some(0x0065_4321));
    }

    #[test]
    fn vline_matches_fill_rect_pixel_for_pixel() {
        let cases = [
            (5, 2, 6),
            (0, 0, 13),
            (16, 0, 13),
            (5, -3, 5),
            (5, 10, 10),
            (-1, 0, 5),
            (17, 0, 5),
            (5, 5, 0),
            (5, 5, -2),
            (5, i32::MIN, i32::MAX),
            (5, i32::MAX, i32::MAX),
            (i32::MIN, 0, 5),
            (i32::MAX, 0, 5),
            (3, 2, 12),
        ];
        let clips = [
            None,
            Some(Rect::new(3, 2, 5, 6)),
            Some(Rect::new(-4, -4, 10, 10)),
            Some(Rect::new(20, 20, 5, 5)),
            Some(Rect::new(0, 0, 0, 0)),
        ];
        for clip in clips {
            for &(x, y, length) in &cases {
                let mut fast = Canvas::new(17, 13);
                let mut reference = Canvas::new(17, 13);
                fast.clear(0x0012_3456);
                reference.clear(0x0012_3456);
                fast.set_clip(clip);
                reference.set_clip(clip);
                fast.vline(x, y, length, 0x00AB_CDEF);
                reference.fill_rect(x, y, 1, length, 0x00AB_CDEF);
                assert_eq!(
                    fast, reference,
                    "vline {x},{y},{length} with clip {clip:?} diverged"
                );
            }
        }
    }

    #[test]
    fn resize_clamps_and_resets() {
        let mut canvas = Canvas::new(4, 4);
        canvas.pixel(0, 0, 0x00FF_FFFF);
        canvas.resize(4, 4);
        assert_eq!(canvas.get_pixel(0, 0), Some(0x00FF_FFFF));

        canvas.resize(8, 2);
        assert_eq!((canvas.width(), canvas.height()), (8, 2));
        assert_eq!(canvas.pixels().len(), 16);
        assert_eq!(canvas.get_pixel(0, 0), Some(0));

        canvas.resize(u32::MAX, 0);
        assert_eq!((canvas.width(), canvas.height()), (MAX_DIMENSION, 0));
        assert!(canvas.is_empty());
    }

    #[test]
    fn pixel_budget_is_enforced() {
        let canvas = Canvas::new(MAX_DIMENSION, MAX_DIMENSION);
        assert_eq!(canvas.width(), MAX_DIMENSION);
        assert_eq!(
            canvas.height() as usize,
            MAX_PIXELS / MAX_DIMENSION as usize
        );
        assert_eq!(canvas.pixels().len(), MAX_PIXELS);
    }

    #[test]
    fn as_bytes_matches_native_pixel_order() {
        let mut canvas = Canvas::new(2, 1);
        canvas.pixel(0, 0, 0x0011_2233);
        canvas.pixel(1, 0, 0x0044_5566);
        let bytes = canvas.as_bytes();
        assert_eq!(bytes.len(), 8);
        assert_eq!(&bytes[0..4], &0x0011_2233_u32.to_ne_bytes());
        assert_eq!(&bytes[4..8], &0x0044_5566_u32.to_ne_bytes());
    }

    #[test]
    fn text_delegates_to_the_font() {
        let mut canvas = Canvas::new(40, 10);
        assert_eq!(canvas.text(0, 0, "x", 0x00FF_FFFF, 1), 8);
        assert!(canvas.pixels().contains(&0x00FF_FFFF));
        assert_eq!(canvas.text_fit(0, 0, "xxxx", 0x00FF_FFFF, 1, 16), 16);
    }

    #[test]
    fn rectangles_clip_and_intersect() {
        let rect = Rect::new(-2, 3, 10, 4);
        assert_eq!(rect.right(), 8);
        assert_eq!(rect.bottom(), 7);
        assert!(rect.contains(0, 3));
        assert!(!rect.contains(8, 3));
        assert!(!rect.contains(0, 7));
        assert!(Rect::EMPTY.is_empty());
        let other = Rect::new(4, 0, 10, 10);
        assert_eq!(rect.intersect(other), Rect::new(4, 3, 4, 4));
        assert!(rect.intersect(Rect::new(100, 100, 1, 1)).is_empty());
    }

    #[test]
    fn blend_tables_match_the_direct_float_formula() {
        let tables = blend_tables();
        for (lin, &actual) in tables.dark_on_light.iter().enumerate() {
            let expected = (lin as f32).sqrt().round().min(255.0) as u8;
            assert_eq!(actual, expected, "lin={lin}");
        }
        for (alpha, &actual) in tables.light_on_dark.iter().enumerate() {
            let af = alpha as f32 * (1.0 / 255.0);
            let expected = (af * af.sqrt() * 255.0 + 0.5) as u8;
            assert_eq!(actual, expected, "alpha={alpha}");
        }
    }

    #[test]
    fn coverage_blit_matches_per_pixel_linear_blending() {
        let mut expected = Canvas::new(24, 18);
        let mut actual = Canvas::new(24, 18);
        for y in 0..18 {
            for x in 0..24 {
                let color = ((x * 37 + y * 11) as u32 * 0x01_0305) & 0x00FF_FFFF;
                expected.pixel(x, y, color);
                actual.pixel(x, y, color);
            }
        }
        let (x, y, w, h) = (3_i32, 2_i32, 10_u32, 12_u32);
        let alpha: Vec<u8> = (0..(w * h) as usize)
            .map(|index| ((index * 73 + 19) % 256) as u8)
            .collect();
        let color = 0x00C8_5A32;
        for row in 0..h {
            for col in 0..w {
                let a = alpha[(row * w + col) as usize];
                expected.blend_pixel_linear(x + col as i32, y + row as i32, color, a);
            }
        }
        actual.blit_coverage_alpha(x, y, w, h, &alpha, color, 255);
        assert_eq!(actual.pixels(), expected.pixels());

        // Off-canvas origin plus a clip rect exercises the bulk clipping.
        let mut expected = Canvas::new(24, 18);
        let mut actual = Canvas::new(24, 18);
        for y in 0..18 {
            for x in 0..24 {
                let color = ((x * 19 + y * 7) as u32 * 0x00_0503) & 0x00FF_FFFF;
                expected.pixel(x, y, color);
                actual.pixel(x, y, color);
            }
        }
        let clip = Rect::new(2, 1, 13, 10);
        expected.set_clip(Some(clip));
        actual.set_clip(Some(clip));
        for row in 0..h {
            for col in 0..w {
                let a = alpha[(row * w + col) as usize];
                expected.blend_pixel_linear(x - 4 + col as i32, y - 3 + row as i32, color, a);
            }
        }
        actual.blit_coverage_alpha(x - 4, y - 3, w, h, &alpha, color, 255);
        assert_eq!(actual.pixels(), expected.pixels());
    }

    #[test]
    fn zero_scrim_matches_the_generic_blend_formula() {
        let colors = [
            0x0000_0000,
            0x0000_0001,
            0x0012_3456,
            0x00FF_FFFF,
            0x00FF_00FF,
            0x0000_FF00,
            0x0000_0080,
            0x0080_7F01,
        ];
        for alpha in 0..=255_u32 {
            let inv = 255 - alpha;
            for dst in colors {
                assert_eq!(
                    dim_zero(dst, inv),
                    blend_rgb(0, dst, alpha as u8),
                    "alpha={alpha} dst={dst:#08x}"
                );
            }
        }
    }

    #[test]
    fn rounded_rect_alpha_and_aa_line_stay_in_bounds() {
        let mut canvas = Canvas::new(40, 30);
        canvas.clear(0x0000_0000);
        let r = Rect::new(4, 4, 20, 12);
        canvas.fill_rounded_rect(r, 3, 0x0022_4466);
        assert_eq!(
            canvas.get_pixel(4, 4),
            Some(0x0000_0000),
            "top-left corner cut"
        );
        assert_eq!(
            canvas.get_pixel(10, 10),
            Some(0x0022_4466),
            "interior filled"
        );
        canvas.outline_rounded_rect(r, 3, 0x00AA_BBCC);
        assert_eq!(
            canvas.get_pixel(10, 4),
            Some(0x00AA_BBCC),
            "top edge outlined"
        );

        canvas.fill_rect_alpha(8, 8, 8, 4, 0x00FF_FFFF, 128);
        assert_ne!(canvas.get_pixel(10, 10), Some(0x0022_4466));

        canvas.aa_line(-10, 2, 50, 25, 0x00FF_0000);
        canvas.circle_dot(20, 15, 2, 0x0000_FF00);
        assert_eq!(canvas.get_pixel(20, 15), Some(0x0000_FF00));
        canvas.dotted_hline(0, 29, 40, 4, 0x0011_2233);
        assert_eq!(canvas.get_pixel(0, 29), Some(0x0011_2233));
        assert_eq!(canvas.get_pixel(1, 29), Some(0x0000_0000));
    }
}
