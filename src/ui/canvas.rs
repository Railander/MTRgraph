//! Software framebuffer with unconditional clipping.
//!
//! Pixels are `0x00RRGGBB`. The canvas owns `width * height` pixels with a
//! stride equal to the width, and every primitive clips against the pre-clamped
//! `clip_rect` so widgets can draw with off-screen coordinates without
//! panicking or spinning over invisible pixels.
//!
//! Sizes are capped to keep a hostile resize event from allocating without
//! bound: at most 8192 pixels per side and 16 Mi pixels total (64 MiB).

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
    #[inline]
    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// Intersection of two rectangles, possibly empty.
    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= x || bottom <= y {
            Self::EMPTY
        } else {
            Self::new(x, y, right - x, bottom - y)
        }
    }
}

/// Effective light-ink alpha for each coverage byte (`a^1.5` curve) to
/// suppress halation on dark backgrounds without runtime table initialization.
const LIGHT_ON_DARK: [u8; 256] = [
    0, 0, 0, 0, 1, 1, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10,
    11, 11, 12, 12, 13, 14, 14, 15, 15, 16, 16, 17, 18, 18, 19, 20, 20, 21, 21, 22, 23, 23, 24, 25,
    26, 26, 27, 28, 28, 29, 30, 31, 31, 32, 33, 34, 34, 35, 36, 37, 37, 38, 39, 40, 41, 41, 42, 43,
    44, 45, 46, 46, 47, 48, 49, 50, 51, 52, 53, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65,
    65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86, 88, 89,
    90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 102, 103, 104, 105, 106, 107, 108, 109, 110, 112,
    113, 114, 115, 116, 117, 119, 120, 121, 122, 123, 124, 126, 127, 128, 129, 130, 132, 133, 134,
    135, 136, 138, 139, 140, 141, 142, 144, 145, 146, 147, 149, 150, 151, 152, 154, 155, 156, 158,
    159, 160, 161, 163, 164, 165, 167, 168, 169, 171, 172, 173, 174, 176, 177, 178, 180, 181, 182,
    184, 185, 187, 188, 189, 191, 192, 193, 195, 196, 197, 199, 200, 202, 203, 204, 206, 207, 209,
    210, 211, 213, 214, 216, 217, 218, 220, 221, 223, 224, 226, 227, 228, 230, 231, 233, 234, 236,
    237, 239, 240, 242, 243, 245, 246, 248, 249, 251, 252, 254, 255,
];

/// A 32-bit software framebuffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    /// Effective draw clip rectangle, always pre-clamped inside `[0..width, 0..height]`.
    clip_rect: Rect,
}

impl Canvas {
    /// Allocate a canvas, clamping oversized requests.
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = clamp_dimensions(width, height);
        let pixels = vec![0; pixel_count(width, height)];
        Self {
            width,
            height,
            pixels,
            clip_rect: full_rect(width, height),
        }
    }

    /// Restrict all subsequent drawing to `rect`, or clear the clip with `None`.
    pub fn set_clip(&mut self, rect: Option<Rect>) {
        let full = full_rect(self.width, self.height);
        self.clip_rect = match rect {
            Some(r) => full.intersect(r),
            None => full,
        };
    }

    /// Active draw clip rectangle, already clamped to canvas bounds.
    #[inline]
    pub(crate) fn clip_rect(&self) -> Rect {
        self.clip_rect
    }

    /// Resize, discarding pixels when the dimensions change.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = clamp_dimensions(width, height);
        self.clip_rect = full_rect(width, height);
        if width == self.width && height == self.height {
            return;
        }
        self.width = width;
        self.height = height;
        self.pixels.clear();
        self.pixels.resize(pixel_count(width, height), 0);
    }

    /// Canvas width in pixels.
    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Canvas height in pixels.
    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Whether the canvas has no pixels.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pixels.is_empty()
    }

    /// Borrow the raw `0x00RRGGBB` pixels, row-major.
    #[inline]
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Get one pixel, or `None` when out of canvas bounds.
    #[inline]
    pub fn get_pixel(&self, x: i32, y: i32) -> Option<u32> {
        if x >= 0 && y >= 0 && x < self.width as i32 && y < self.height as i32 {
            Some(self.pixels[y as usize * self.width as usize + x as usize])
        } else {
            None
        }
    }

    /// Write one pixel if it is inside the active clip rect.
    #[inline]
    pub fn pixel(&mut self, x: i32, y: i32, color: u32) {
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = color;
        }
    }

    /// Blit one coverage mask (`w * h` alpha bytes, row-major) in `color`,
    /// scaled by `opacity` (`0..=255`).
    ///
    /// Dark-on-light text uses gamma-2.0 linear-light blending (which tightens
    /// anti-aliased fringes into sharp strokes). Light-on-dark text uses the
    /// perceptual `a^1.5` curve in sRGB space (`LIGHT_ON_DARK`) so dark-mode
    /// strokes stay just as razor-sharp without halation.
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
        if opacity == 0 || w == 0 || h == 0 {
            return;
        }
        let w_usize = w as usize;
        if alpha.len() < w_usize.saturating_mul(h as usize) {
            return;
        }
        let Some((left, top, right, bottom)) = self.clip_bounds(x, y, w as i32, h as i32) else {
            return;
        };

        let stride = self.width as usize;
        let src_x = (left as i64 - i64::from(x)) as usize;
        let columns = right - left;
        let sr = (color >> 16) & 0xFF;
        let sg = (color >> 8) & 0xFF;
        let sb = color & 0xFF;
        let sr2 = sr * sr;
        let sg2 = sg * sg;
        let sb2 = sb * sb;
        let fg_luma = 2 * sr + 5 * sg + sb;
        let src_rb_base = color & 0x00FF_00FF;

        if opacity == 255 {
            for py in top..bottom {
                let src_y = (py as i64 - i64::from(y)) as usize;
                let src_start = src_y * w_usize + src_x;
                let dst_start = py * stride + left;
                let src = &alpha[src_start..src_start + columns];
                let dst = &mut self.pixels[dst_start..dst_start + columns];
                for (pixel, &a) in dst.iter_mut().zip(src) {
                    if a == 0 {
                        continue;
                    }
                    if a == 255 {
                        *pixel = color;
                    } else {
                        *pixel =
                            blend_text_pixel(src_rb_base, sg, sr2, sg2, sb2, fg_luma, *pixel, a);
                    }
                }
            }
        } else {
            let op = u16::from(opacity);
            for py in top..bottom {
                let src_y = (py as i64 - i64::from(y)) as usize;
                let src_start = src_y * w_usize + src_x;
                let dst_start = py * stride + left;
                let src = &alpha[src_start..src_start + columns];
                let dst = &mut self.pixels[dst_start..dst_start + columns];
                for (pixel, &raw_a) in dst.iter_mut().zip(src) {
                    if raw_a == 0 {
                        continue;
                    }
                    let a = ((u16::from(raw_a) * op + 127) / 255) as u8;
                    if a == 0 {
                        continue;
                    }
                    if a == 255 {
                        *pixel = color;
                    } else {
                        *pixel =
                            blend_text_pixel(src_rb_base, sg, sr2, sg2, sb2, fg_luma, *pixel, a);
                    }
                }
            }
        }
    }

    /// Fill the whole canvas (ignoring any active clip rect).
    pub fn clear(&mut self, color: u32) {
        self.pixels.fill(color);
    }

    /// Fill a clipped rectangle; negative or zero sizes are ignored.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        let Some((left, top, right, bottom)) = self.clip_bounds(x, y, width, height) else {
            return;
        };
        let stride = self.width as usize;
        let run = right - left;
        for row in top..bottom {
            let start = row * stride + left;
            self.pixels[start..start + run].fill(color);
        }
    }

    /// Fill a clipped horizontal run.
    #[inline]
    pub fn hline(&mut self, x: i32, y: i32, length: i32, color: u32) {
        self.fill_rect(x, y, length, 1, color);
    }

    /// Fill a clipped vertical run.
    pub fn vline(&mut self, x: i32, y: i32, length: i32, color: u32) {
        if length <= 0 || self.clip_rect.is_empty() {
            return;
        }
        let c = self.clip_rect;
        if x < c.x || x >= c.right() {
            return;
        }
        let top = i64::from(y).max(i64::from(c.y));
        let bottom = (i64::from(y) + i64::from(length)).min(i64::from(c.bottom()));
        if top >= bottom {
            return;
        }
        let stride = self.width as usize;
        let mut idx = top as usize * stride + x as usize;
        for _ in top..bottom {
            self.pixels[idx] = color;
            idx += stride;
        }
    }

    /// Draw a clipped Bresenham line.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        let c = self.clip_rect;
        if c.is_empty() {
            return;
        }
        let clipped = if c.contains(x0, y0) && c.contains(x1, y1) {
            Some((x0, y0, x1, y1))
        } else {
            clip_line(x0, y0, x1, y1, c)
        };
        let Some((mut x, mut y, end_x, end_y)) = clipped else {
            return;
        };

        let delta_x = (end_x - x).abs();
        let delta_y = (end_y - y).abs();
        let step_x = if x < end_x { 1 } else { -1 };
        let step_y = if y < end_y { 1 } else { -1 };
        let mut error = delta_x - delta_y;
        let stride = self.width as usize;

        loop {
            self.pixels[y as usize * stride + x as usize] = color;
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

    /// Draw text through the embedded vector font.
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
    #[inline]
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
        let Some(index) = self.index(x, y) else {
            return;
        };
        if alpha == 255 {
            self.pixels[index] = color;
        } else {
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
        if alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.fill_rect(x, y, width, height, color);
            return;
        }
        let Some((left, top, right, bottom)) = self.clip_bounds(x, y, width, height) else {
            return;
        };
        let stride = self.width as usize;
        let run = right - left;
        let a = u32::from(alpha);
        let inv = 255 - a;
        let src_rb = (color & 0x00FF_00FF) * a;
        let src_g = ((color >> 8) & 0xFF) * a;
        for row in top..bottom {
            let start = row * stride + left;
            for dst in &mut self.pixels[start..start + run] {
                *dst = blend_rgb_premul(src_rb, src_g, *dst, inv);
            }
        }
    }

    /// Fill a clipped dotted horizontal line, preserving dot phase across the clip edge.
    pub fn dotted_hline(&mut self, x: i32, y: i32, length: i32, step: i32, color: u32) {
        let c = self.clip_rect;
        if length <= 0 || step <= 0 || c.is_empty() || y < c.y || y >= c.bottom() {
            return;
        }
        let end = (i64::from(x) + i64::from(length)).min(i64::from(c.right()));
        let start = if i64::from(x) >= i64::from(c.x) {
            i64::from(x)
        } else {
            let skip = i64::from(c.x) - i64::from(x);
            let step64 = i64::from(step);
            let rem = skip % step64;
            if rem == 0 {
                i64::from(c.x)
            } else {
                i64::from(c.x) + (step64 - rem)
            }
        };
        if start >= end {
            return;
        }
        let row = &mut self.pixels[y as usize * self.width as usize..][..self.width as usize];
        let mut px = start;
        let step64 = i64::from(step);
        while px < end {
            row[px as usize] = color;
            px += step64;
        }
    }

    /// Fill a clipped rectangle with smooth SDF anti-aliased rounded corners.
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: i32, color: u32) {
        self.fill_rounded_rect_alpha(rect, radius, color, 255);
    }

    /// Fill a clipped rounded rectangle blended at `alpha` (`0..=255`) with
    /// smooth SDF anti-aliased corners.
    pub fn fill_rounded_rect_alpha(&mut self, rect: Rect, radius: i32, color: u32, alpha: u8) {
        if rect.is_empty() || alpha == 0 || rect.intersect(self.clip_rect).is_empty() {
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

        // Compute SDF once for a single corner quadrant and mirror to all four
        // symmetric corners (valid for both even and odd widths/heights).
        let c = self.clip_rect;
        let Some((dy_start, dy_end)) =
            quadrant_bounds(rect.y, rect.bottom(), r_int, c.y, c.bottom())
        else {
            return;
        };
        let Some((dx_start, dx_end)) = quadrant_bounds(rect.x, rect.right(), r_int, c.x, c.right())
        else {
            return;
        };
        let rf = r_int as f32;
        let a_scale = f32::from(alpha);
        let x_right_edge = rect.right() - 1;
        let y_bot_edge = rect.bottom() - 1;
        let stride = self.width as usize;

        for dy in dy_start..dy_end {
            let y_top = rect.y + dy;
            let y_bot = y_bot_edge - dy;
            let top_vis = y_top >= c.y && y_top < c.bottom();
            let bot_vis = y_bot >= c.y && y_bot < c.bottom();
            if !top_vis && !bot_vis {
                continue;
            }
            let qy = rf - dy as f32 - 0.5;
            let qy_pos = qy.max(0.0);
            let qy_sq = qy_pos * qy_pos;
            let top_row = y_top as usize * stride;
            let bot_row = y_bot as usize * stride;

            for dx in dx_start..dx_end {
                let x_left = rect.x + dx;
                let x_right = x_right_edge - dx;
                let left_vis = x_left >= c.x && x_left < c.right();
                let right_vis = x_right >= c.x && x_right < c.right();
                if !left_vis && !right_vis {
                    continue;
                }
                let qx = rf - dx as f32 - 0.5;
                let qx_pos = qx.max(0.0);
                let dist = (qx_pos * qx_pos + qy_sq).sqrt() + qx.max(qy).min(0.0) - rf;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * a_scale + 0.5) as u8;
                if a == 0 {
                    continue;
                }
                if a == 255 {
                    if top_vis {
                        if left_vis {
                            self.pixels[top_row + x_left as usize] = color;
                        }
                        if right_vis {
                            self.pixels[top_row + x_right as usize] = color;
                        }
                    }
                    if bot_vis {
                        if left_vis {
                            self.pixels[bot_row + x_left as usize] = color;
                        }
                        if right_vis {
                            self.pixels[bot_row + x_right as usize] = color;
                        }
                    }
                } else {
                    if top_vis {
                        if left_vis {
                            let idx = top_row + x_left as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                        if right_vis {
                            let idx = top_row + x_right as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                    }
                    if bot_vis {
                        if left_vis {
                            let idx = bot_row + x_left as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                        if right_vis {
                            let idx = bot_row + x_right as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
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
        if rect.is_empty() || alpha == 0 || rect.intersect(self.clip_rect).is_empty() {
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

        let c = self.clip_rect;
        let Some((dy_start, dy_end)) =
            quadrant_bounds(rect.y, rect.bottom(), corner, c.y, c.bottom())
        else {
            return;
        };
        let Some((dx_start, dx_end)) =
            quadrant_bounds(rect.x, rect.right(), corner, c.x, c.right())
        else {
            return;
        };
        let rf = r_int as f32;
        let a_scale = f32::from(alpha);
        let x_right_edge = rect.right() - 1;
        let y_bot_edge = rect.bottom() - 1;
        let stride = self.width as usize;

        for dy in dy_start..dy_end {
            let y_top = rect.y + dy;
            let y_bot = y_bot_edge - dy;
            let top_vis = y_top >= c.y && y_top < c.bottom();
            let bot_vis = y_bot >= c.y && y_bot < c.bottom();
            if !top_vis && !bot_vis {
                continue;
            }
            let qy = rf - dy as f32 - 0.5;
            let qy_pos = qy.max(0.0);
            let qy_sq = qy_pos * qy_pos;
            let top_row = y_top as usize * stride;
            let bot_row = y_bot as usize * stride;

            for dx in dx_start..dx_end {
                let x_left = rect.x + dx;
                let x_right = x_right_edge - dx;
                let left_vis = x_left >= c.x && x_left < c.right();
                let right_vis = x_right >= c.x && x_right < c.right();
                if !left_vis && !right_vis {
                    continue;
                }
                let qx = rf - dx as f32 - 0.5;
                let qx_pos = qx.max(0.0);
                let dist = (qx_pos * qx_pos + qy_sq).sqrt() + qx.max(qy).min(0.0) - rf;
                let stroke_dist = (dist + 0.5).abs();
                let cov = (1.0 - stroke_dist).clamp(0.0, 1.0);
                let a = (cov * a_scale + 0.5) as u8;
                if a == 0 {
                    continue;
                }
                if a == 255 {
                    if top_vis {
                        if left_vis {
                            self.pixels[top_row + x_left as usize] = color;
                        }
                        if right_vis {
                            self.pixels[top_row + x_right as usize] = color;
                        }
                    }
                    if bot_vis {
                        if left_vis {
                            self.pixels[bot_row + x_left as usize] = color;
                        }
                        if right_vis {
                            self.pixels[bot_row + x_right as usize] = color;
                        }
                    }
                } else {
                    if top_vis {
                        if left_vis {
                            let idx = top_row + x_left as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                        if right_vis {
                            let idx = top_row + x_right as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                    }
                    if bot_vis {
                        if left_vis {
                            let idx = bot_row + x_left as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                        if right_vis {
                            let idx = bot_row + x_right as usize;
                            self.pixels[idx] = blend_rgb(color, self.pixels[idx], a);
                        }
                    }
                }
            }
        }
    }

    /// Draw a smooth SDF anti-aliased filled circle centered at `(cx, cy)`.
    pub fn fill_circle_f(&mut self, cx: f32, cy: f32, radius: f32, color: u32) {
        let c = self.clip_rect;
        if radius <= 0.0
            || !radius.is_finite()
            || !cx.is_finite()
            || !cy.is_finite()
            || c.is_empty()
        {
            return;
        }
        let min_x = ((cx - radius - 1.0).floor() as i32).max(c.x);
        let max_x = ((cx + radius + 1.0).ceil() as i32).min(c.right() - 1);
        let min_y = ((cy - radius - 1.0).floor() as i32).max(c.y);
        let max_y = ((cy + radius + 1.0).ceil() as i32).min(c.bottom() - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let stride = self.width as usize;
        for py in min_y..=max_y {
            let dy = py as f32 + 0.5 - cy;
            let dy_sq = dy * dy;
            let row = &mut self.pixels[py as usize * stride..];
            for px in min_x..=max_x {
                let dx = px as f32 + 0.5 - cx;
                let dist = (dx * dx + dy_sq).sqrt() - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0 + 0.5) as u8;
                if a == 255 {
                    row[px as usize] = color;
                } else if a > 0 {
                    let dst = &mut row[px as usize];
                    *dst = blend_rgb(color, *dst, a);
                }
            }
        }
    }

    /// Draw a smooth SDF anti-aliased rounded line segment (capsule).
    pub fn aa_capsule(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, color: u32) {
        let c = self.clip_rect;
        if radius <= 0.0
            || !radius.is_finite()
            || !x0.is_finite()
            || !y0.is_finite()
            || !x1.is_finite()
            || !y1.is_finite()
            || c.is_empty()
        {
            return;
        }
        let min_x = ((x0.min(x1) - radius - 1.0).floor() as i32).max(c.x);
        let max_x = ((x0.max(x1) + radius + 1.0).ceil() as i32).min(c.right() - 1);
        let min_y = ((y0.min(y1) - radius - 1.0).floor() as i32).max(c.y);
        let max_y = ((y0.max(y1) + radius + 1.0).ceil() as i32).min(c.bottom() - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;
        let inv_len_sq = if len_sq > 1e-6 { 1.0 / len_sq } else { 0.0 };
        let stride = self.width as usize;

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5 - y0;
            let row = &mut self.pixels[py as usize * stride..];
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5 - x0;
                let t = ((fx * vx + fy * vy) * inv_len_sq).clamp(0.0, 1.0);
                let ex = fx - vx * t;
                let ey = fy - vy * t;
                let dist = (ex * ex + ey * ey).sqrt() - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0 + 0.5) as u8;
                if a == 255 {
                    row[px as usize] = color;
                } else if a > 0 {
                    let dst = &mut row[px as usize];
                    *dst = blend_rgb(color, *dst, a);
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
        let c = self.clip_rect;
        if r_outer <= 0.0
            || !r_outer.is_finite()
            || !cx.is_finite()
            || !cy.is_finite()
            || c.is_empty()
        {
            return;
        }
        let min_x = ((cx - r_outer - 1.0).floor() as i32).max(c.x);
        let max_x = ((cx + r_outer + 1.0).ceil() as i32).min(c.right() - 1);
        let min_y = ((cy - r_outer - 1.0).floor() as i32).max(c.y);
        let max_y = ((cy + r_outer + 1.0).ceil() as i32).min(c.bottom() - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }
        let cut_x = cx + cut_dx;
        let cut_y = cy + cut_dy;
        let stride = self.width as usize;

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let dy_o = fy - cy;
            let dy_o_sq = dy_o * dy_o;
            let dy_c = fy - cut_y;
            let dy_c_sq = dy_c * dy_c;
            let row = &mut self.pixels[py as usize * stride..];
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let dx_o = fx - cx;
                let dx_c = fx - cut_x;
                let d_outer = (dx_o * dx_o + dy_o_sq).sqrt() - r_outer;
                let d_cut = (dx_c * dx_c + dy_c_sq).sqrt() - r_cut;
                let dist = d_outer.max(-d_cut);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                let a = (cov * 255.0 + 0.5) as u8;
                if a == 255 {
                    row[px as usize] = color;
                } else if a > 0 {
                    let dst = &mut row[px as usize];
                    *dst = blend_rgb(color, *dst, a);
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
        let c = self.clip_rect;
        if c.is_empty() {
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
        let clipped = if c.contains(x0, y0) && c.contains(x1, y1) {
            Some((x0, y0, x1, y1))
        } else {
            clip_line(x0, y0, x1, y1, c)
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
        let stride = self.width as usize;

        if steep {
            let x_min = c.x;
            let x_max = c.right();
            for y in ax..=bx {
                let x = (inter >> 16) as i32;
                let frac = ((inter >> 8) & 0xFF) as u8;
                let row = y as usize * stride;
                if x >= x_min && x < x_max {
                    let idx = row + x as usize;
                    if frac == 0 {
                        self.pixels[idx] = color;
                    } else {
                        self.pixels[idx] = blend_rgb(color, self.pixels[idx], 255 - frac);
                    }
                }
                if frac > 0 && x + 1 >= x_min && x + 1 < x_max {
                    let idx = row + (x + 1) as usize;
                    self.pixels[idx] = blend_rgb(color, self.pixels[idx], frac);
                }
                inter += grad;
            }
        } else {
            let y_min = c.y;
            let y_max = c.bottom();
            for x in ax..=bx {
                let y = (inter >> 16) as i32;
                let frac = ((inter >> 8) & 0xFF) as u8;
                if y >= y_min && y < y_max {
                    let idx = y as usize * stride + x as usize;
                    if frac == 0 {
                        self.pixels[idx] = color;
                    } else {
                        self.pixels[idx] = blend_rgb(color, self.pixels[idx], 255 - frac);
                    }
                }
                if frac > 0 && y + 1 >= y_min && y + 1 < y_max {
                    let idx = (y + 1) as usize * stride + x as usize;
                    self.pixels[idx] = blend_rgb(color, self.pixels[idx], frac);
                }
                inter += grad;
            }
        }
    }

    #[inline]
    fn clip_bounds(
        &self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> Option<(usize, usize, usize, usize)> {
        let c = self.clip_rect;
        if width <= 0 || height <= 0 || c.is_empty() {
            return None;
        }
        let left = i64::from(x).max(i64::from(c.x));
        let top = i64::from(y).max(i64::from(c.y));
        let right = (i64::from(x) + i64::from(width)).min(i64::from(c.right()));
        let bottom = (i64::from(y) + i64::from(height)).min(i64::from(c.bottom()));
        if left >= right || top >= bottom {
            return None;
        }
        Some((left as usize, top as usize, right as usize, bottom as usize))
    }

    #[inline]
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if self.clip_rect.contains(x, y) {
            Some(y as usize * self.width as usize + x as usize)
        } else {
            None
        }
    }
}

#[inline]
const fn full_rect(width: u32, height: u32) -> Rect {
    Rect::new(0, 0, width as i32, height as i32)
}

/// Tight `d_start..d_end` range within `0..corner` covering every offset `d`
/// where either `origin + d` or `end - 1 - d` falls inside `[clip_min, clip_max)`.
#[inline]
fn quadrant_bounds(
    origin: i32,
    end: i32,
    corner: i32,
    clip_min: i32,
    clip_max: i32,
) -> Option<(i32, i32)> {
    let a0 = (clip_min.saturating_sub(origin)).max(0);
    let a1 = (clip_max.saturating_sub(origin)).min(corner);
    let b0 = (end.saturating_sub(clip_max)).max(0);
    let b1 = (end.saturating_sub(clip_min)).min(corner);
    match (a0 < a1, b0 < b1) {
        (true, true) => Some((a0.min(b0), a1.max(b1))),
        (true, false) => Some((a0, a1)),
        (false, true) => Some((b0, b1)),
        (false, false) => None,
    }
}

/// Exact rounded alpha blend of `src` over `dst` (`(s * a + d * (255 - a) + 127) / 255`)
/// using 2-lane SWAR arithmetic for R/B and scalar for G.
#[inline]
fn blend_rgb(src: u32, dst: u32, alpha: u8) -> u32 {
    let a = u32::from(alpha);
    let inv = 255 - a;
    let src_rb = (src & 0x00FF_00FF) * a;
    let src_g = ((src >> 8) & 0xFF) * a;
    blend_rgb_premul(src_rb, src_g, dst, inv)
}

/// Exact rounded alpha blend using pre-multiplied `src_rb = (src & 0x00FF00FF) * a`
/// and `src_g = ((src >> 8) & 0xFF) * a`, with `inv = 255 - a`.
#[inline]
fn blend_rgb_premul(src_rb: u32, src_g: u32, dst: u32, inv: u32) -> u32 {
    let rb = src_rb + (dst & 0x00FF_00FF) * inv + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let g = src_g + ((dst >> 8) & 0xFF) * inv + 0x80;
    let g = (g + (g >> 8)) >> 8;
    rb | (g << 8)
}

/// Per-pixel anti-aliased text blend with source components hoisted outside the
/// glyph loop. Light-on-dark uses the perceptual `a^1.5` sRGB curve via SWAR;
/// dark-on-light uses hardware `sqrt` gamma-2.0 linear-light blending (no 64 KiB LUT).
#[inline]
#[allow(clippy::too_many_arguments)]
fn blend_text_pixel(
    src_rb_base: u32,
    sg: u32,
    sr2: u32,
    sg2: u32,
    sb2: u32,
    fg_luma: u32,
    dst: u32,
    alpha: u8,
) -> u32 {
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let bg_luma = 2 * dr + 5 * dg + db;

    if fg_luma > bg_luma {
        let eff = u32::from(LIGHT_ON_DARK[alpha as usize]);
        let inv = 255 - eff;
        blend_rgb_premul(src_rb_base * eff, sg * eff, dst, inv)
    } else {
        let a = u32::from(alpha);
        let inv = 255 - a;
        let lin_r = (sr2 * a + dr * dr * inv + 127) / 255;
        let lin_g = (sg2 * a + dg * dg * inv + 127) / 255;
        let lin_b = (sb2 * a + db * db * inv + 127) / 255;
        let r = ((lin_r as f32).sqrt() + 0.5) as u32;
        let g = ((lin_g as f32).sqrt() + 0.5) as u32;
        let b = ((lin_b as f32).sqrt() + 0.5) as u32;
        (r << 16) | (g << 8) | b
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

fn clip_line(x0: i32, y0: i32, x1: i32, y1: i32, clip: Rect) -> Option<(i32, i32, i32, i32)> {
    let min_x = f64::from(clip.x);
    let max_x = f64::from(clip.right() - 1);
    let min_y = f64::from(clip.y);
    let max_y = f64::from(clip.bottom() - 1);
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let dx = f64::from(x1) - f64::from(x0);
    let dy = f64::from(y1) - f64::from(y0);
    let checks = [
        (-dx, f64::from(x0) - min_x),
        (dx, max_x - f64::from(x0)),
        (-dy, f64::from(y0) - min_y),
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

    let clamp_x = |value: f64| value.round().clamp(min_x, max_x) as i32;
    let clamp_y = |value: f64| value.round().clamp(min_y, max_y) as i32;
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

    fn reference_blend_text(src: u32, dst: u32, alpha: u8) -> u32 {
        let sr = (src >> 16) & 0xFF;
        let sg = (src >> 8) & 0xFF;
        let sb = src & 0xFF;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let fg_luma = 2 * sr + 5 * sg + sb;
        let bg_luma = 2 * dr + 5 * dg + db;
        if fg_luma > bg_luma {
            let af = f32::from(alpha) * (1.0 / 255.0);
            let eff = u32::from((af * af.sqrt() * 255.0 + 0.5) as u8);
            let inv = 255 - eff;
            let r = (sr * eff + dr * inv + 127) / 255;
            let g = (sg * eff + dg * inv + 127) / 255;
            let b = (sb * eff + db * inv + 127) / 255;
            (r << 16) | (g << 8) | b
        } else {
            let a = u32::from(alpha);
            let inv = 255 - a;
            let channel = |s: u32, d: u32| -> u32 {
                let lin = (s * s * a + d * d * inv + 127) / 255;
                (lin as f32).sqrt().round().min(255.0) as u32
            };
            (channel(sr, dr) << 16) | (channel(sg, dg) << 8) | channel(sb, db)
        }
    }

    #[test]
    fn clear_and_pixel_respect_bounds() {
        let mut canvas = Canvas::new(4, 3);
        assert_eq!(canvas.width(), 4);
        assert_eq!(canvas.height(), 3);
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
    fn dotted_hline_preserves_phase_and_respects_clip() {
        let mut unclipped = Canvas::new(30, 5);
        unclipped.dotted_hline(-3, 2, 30, 4, 0x00FF_0000);
        // Dots land at -3, 1, 5, 9, 13, 17, 21, 25
        let mut clipped = Canvas::new(30, 5);
        clipped.set_clip(Some(Rect::new(4, 1, 16, 3)));
        clipped.dotted_hline(-3, 2, 30, 4, 0x00FF_0000);
        for x in 0..30 {
            let expected = if (4..20).contains(&x) {
                unclipped.get_pixel(x, 2)
            } else {
                Some(0)
            };
            assert_eq!(clipped.get_pixel(x, 2), expected, "x={x}");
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
    fn blend_rgb_swar_matches_exact_div_255() {
        let samples = [0x00_u32, 0x01, 0x40, 0x7F, 0x80, 0xFE, 0xFF];
        for alpha in 0..=255_u8 {
            let a = u32::from(alpha);
            let inv = 255 - a;
            for &s in &samples {
                let src = (s << 16) | ((s ^ 0x55) << 8) | (255 - s);
                for &d in &samples {
                    let dst = ((255 - d) << 16) | (d << 8) | (d ^ 0xAA);
                    let expected =
                        (((((src >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * inv + 127) / 255)
                            << 16)
                            | (((((src >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * inv + 127) / 255)
                                << 8)
                            | (((src & 0xFF) * a + (dst & 0xFF) * inv + 127) / 255);
                    assert_eq!(blend_rgb(src, dst, alpha), expected);
                }
            }
        }
    }

    #[test]
    fn text_blend_tables_and_sqrt_match_reference_exactly() {
        for lin in 0..=65_025_u32 {
            let fast = ((lin as f32).sqrt() + 0.5) as u32;
            let expected = (lin as f32).sqrt().round().min(255.0) as u32;
            assert_eq!(fast, expected, "lin={lin}");
        }
        for (alpha, &actual) in LIGHT_ON_DARK.iter().enumerate() {
            let af = alpha as f32 * (1.0 / 255.0);
            let expected = (af * af.sqrt() * 255.0 + 0.5) as u8;
            assert_eq!(actual, expected, "alpha={alpha}");
        }
    }

    #[test]
    fn coverage_blit_matches_reference_text_blending() {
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
                let px = x + col as i32;
                let py = y + row as i32;
                if a == 255 {
                    expected.pixel(px, py, color);
                } else if a > 0 {
                    let dst = expected.get_pixel(px, py).expect("in bounds");
                    expected.pixel(px, py, reference_blend_text(color, dst, a));
                }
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
                let raw_a = alpha[(row * w + col) as usize];
                let a = ((u16::from(raw_a) * 180 + 127) / 255) as u8;
                let px = x - 4 + col as i32;
                let py = y - 3 + row as i32;
                if clip.contains(px, py) {
                    if a == 255 {
                        expected.pixel(px, py, color);
                    } else if a > 0 {
                        let dst = expected.get_pixel(px, py).expect("in bounds");
                        expected.pixel(px, py, reference_blend_text(color, dst, a));
                    }
                }
            }
        }
        actual.blit_coverage_alpha(x - 4, y - 3, w, h, &alpha, color, 180);
        assert_eq!(actual.pixels(), expected.pixels());
    }

    #[test]
    fn rounded_rect_and_sdf_primitives_clip_and_stay_in_bounds() {
        let mut canvas = Canvas::new(40, 30);
        canvas.clear(0x0000_0000);
        // Test both even and odd widths/heights for symmetry.
        for r in [Rect::new(4, 4, 20, 12), Rect::new(5, 5, 21, 13)] {
            canvas.clear(0);
            canvas.fill_rounded_rect(r, 3, 0x0022_4466);
            assert_eq!(canvas.get_pixel(r.x, r.y), Some(0x0000_0000));
            assert_eq!(canvas.get_pixel(r.right() - 1, r.y), Some(0x0000_0000));
            assert_eq!(canvas.get_pixel(r.x, r.bottom() - 1), Some(0x0000_0000));
            assert_eq!(
                canvas.get_pixel(r.right() - 1, r.bottom() - 1),
                Some(0x0000_0000)
            );
            assert_eq!(canvas.get_pixel(r.x + 6, r.y + 6), Some(0x0022_4466));
            canvas.outline_rounded_rect(r, 3, 0x00AA_BBCC);
            assert_eq!(canvas.get_pixel(r.x + 6, r.y), Some(0x00AA_BBCC));
        }

        // Huge off-screen SDF primitives must clip cleanly in O(visible).
        canvas.fill_circle_f(50_000.0, 50_000.0, 40_000.0, 0x00FF_FFFF);
        canvas.aa_capsule(
            -50_000.0,
            -50_000.0,
            -40_000.0,
            -40_000.0,
            100.0,
            0x00FF_FFFF,
        );
        canvas.fill_crescent_f(50_000.0, 50_000.0, 10_000.0, 1.0, 1.0, 5_000.0, 0x00FF_FFFF);
        canvas.fill_rounded_rect(
            Rect::new(-100_000, -100_000, 200_000, 200_000),
            50_000,
            0x0011_2233,
        );

        canvas.fill_rect_alpha(8, 8, 8, 4, 0x00FF_FFFF, 128);
        assert_ne!(canvas.get_pixel(10, 10), Some(0x0011_2233));

        canvas.aa_line(-10, 2, 50, 25, 0x00FF_0000);
        canvas.circle_dot(20, 15, 2, 0x0000_FF00);
        assert_eq!(canvas.get_pixel(20, 15), Some(0x0000_FF00));
        canvas.dotted_hline(0, 29, 40, 4, 0x0022_3344);
        assert_eq!(canvas.get_pixel(0, 29), Some(0x0022_3344));
        assert_eq!(canvas.get_pixel(1, 29), Some(0x0011_2233));
    }
}
