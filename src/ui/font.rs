//! Embedded monospace vector font and text drawing.
//!
//! The glyph outlines are a development-time outline trace of MonaspiceNe Nerd
//! Font Mono (`MonaspiceNeNerdFontMono-Medium.otf`, Monaspace Neon 1.200,
//! Medium) plus the Brazilian Portuguese accented letters from Monaspace Neon
//! 1.200 (variable font, weight 500). ASCII covers 32..=126; the translated UI
//! adds the Latin-1 letters it needs. See `assets/fonts/NOTICE.md` and
//! `assets/fonts/LICENSE-Monaspace.txt` for provenance and licensing.
//!
//! Rasterization happens once per requested pixel height and is cached in a
//! thread-local coverage atlas; recently used heights stay resident so a frame
//! can mix the UI font with compact axis digits without rebuilding the whole
//! alphabet.
//!
//! Control characters are skipped and unsupported characters are displayed as
//! `?`, so arbitrary display strings cannot draw unexpected glyphs. Text is
//! rendered at integer scale 1, 2, or an explicit pixel height in `8..=32`.

use std::cell::RefCell;
use std::fmt::{self, Write as _};

use crate::ui::canvas::Canvas;
use crate::ui::font_outlines::{
    ADVANCE_FU, COORDS, EXTRA_COORDS, EXTRA_OPS, GLYPH_RANGES, LATIN_GLYPHS, OP_CLOSE, OP_LINE,
    OP_MOVE, OP_QUAD, OPS, UNITS_PER_EM,
};

/// Cell width of one ASCII glyph at scale 1.
pub const GLYPH_WIDTH: u32 = 8;

/// Cell height of one ASCII glyph at scale 1.
pub const GLYPH_HEIGHT: u32 = 13;

/// Horizontal advance per character at scale 1.
pub const ADVANCE: u32 = GLYPH_WIDTH;

/// Baseline-to-baseline distance at scale 1.
pub const LINE_HEIGHT: u32 = GLYPH_HEIGHT;

/// First printable ASCII glyph.
pub const FIRST_CHAR: u8 = 32;

/// Last printable ASCII glyph.
pub const LAST_CHAR: u8 = 126;

/// Number of embedded ASCII glyphs.
pub const GLYPH_COUNT: usize = (LAST_CHAR - FIRST_CHAR + 1) as usize;

/// Number of additional (translated) Latin glyphs.
pub const LATIN_GLYPH_COUNT: usize = LATIN_GLYPHS.len();

/// Total number of cached glyph atlases.
pub const OUTLINE_COUNT: usize = GLYPH_COUNT + LATIN_GLYPH_COUNT;

const ELLIPSIS: &str = "...";

/// Normalize a requested text scale to 0, 1, or 2.
/// Minimum and maximum user-configurable pixel font heights.
pub const MIN_FONT_PX: u32 = 8;
pub const MAX_FONT_PX: u32 = 32;

/// Convert a `scale` argument into a pixel height:
/// - `0` => `0` (disabled)
/// - `1` => `13` (native 1x)
/// - `2..=7` => `26` (native 2x, preserving existing `scale >= 2` behavior)
/// - `>= 8` => explicit pixel height clamped to `MIN_FONT_PX..=MAX_FONT_PX`
pub const fn pixel_height(scale: u32) -> u32 {
    if scale == 0 {
        0
    } else if scale == 1 {
        LINE_HEIGHT
    } else if scale < MIN_FONT_PX {
        LINE_HEIGHT * 2
    } else if scale > MAX_FONT_PX {
        MAX_FONT_PX
    } else {
        scale
    }
}

/// Layout multiplier for a UI scale or an explicit font pixel height.
///
/// This is the shared convention for paddings, strokes, and marker sizes:
/// the legacy `2` scale and the documented 2x pixel heights (`>= 22`) use the
/// doubled geometry, and every other value uses 1x. It deliberately leaves the
/// `3..=7` font-only legacy behavior to [`pixel_height`].
pub(crate) const fn ui_scale(scale: u32) -> i32 {
    if scale == 2 || scale >= 22 { 2 } else { 1 }
}

/// Horizontal advance per character cell for a given `scale` or pixel height.
pub const fn cell_advance(scale: u32) -> u32 {
    let px = pixel_height(scale);
    if px == 0 {
        0
    } else if px == LINE_HEIGHT {
        ADVANCE
    } else if px == LINE_HEIGHT * 2 {
        ADVANCE * 2
    } else {
        // Tight monospace kerning matched to Monaspace's 0.60 em advance.
        let adv = (px * 56 + 50) / 100;
        if adv < 4 { 4 } else { adv }
    }
}

/// Convert a legacy integer scale (1 or 2) into its canonical pixel height.
pub const fn scale_to_px(scale: u32) -> u32 {
    if scale == 2 {
        LINE_HEIGHT * 2
    } else {
        LINE_HEIGHT
    }
}

/// The character actually drawn for `ch`, or `None` for a control character.
fn display_char(ch: char) -> Option<char> {
    if ch.is_ascii() {
        if (FIRST_CHAR..=LAST_CHAR).contains(&(ch as u8)) {
            Some(ch)
        } else {
            None
        }
    } else if ch.is_control() {
        None
    } else if glyph_index(ch).is_some() {
        Some(ch)
    } else {
        Some('?')
    }
}

/// Whether a printable glyph (ASCII or a supported Latin letter) is embedded.
pub fn has_glyph(ch: char) -> bool {
    glyph_index(ch).is_some()
}

/// Zero-based atlas slot for `ch`, or `None` when only `?` can be drawn.
fn glyph_index(ch: char) -> Option<usize> {
    let code = ch as u32;
    if (u32::from(FIRST_CHAR)..=u32::from(LAST_CHAR)).contains(&code) {
        return usize::try_from(code - u32::from(FIRST_CHAR)).ok();
    }
    let code = u16::try_from(code).ok()?;
    LATIN_GLYPHS
        .binary_search_by_key(&code, |entry| entry.0)
        .ok()
        .map(|index| GLYPH_COUNT + index)
}

/// Number of display cells in `text` (controls skipped, unsupported is `?`).
fn display_cells(text: &str) -> u32 {
    text.chars()
        .filter(|ch| display_char(*ch).is_some())
        .count() as u32
}

/// Advance for `text` at an integer scale or explicit pixel height.
pub fn advance(text: &str, scale: u32) -> u32 {
    let char_adv = cell_advance(scale);
    if char_adv == 0 {
        return 0;
    }
    display_cells(text).saturating_mul(char_adv)
}

/// Alias for [`advance`] with a measurement-oriented name.
pub fn text_width(text: &str, scale: u32) -> u32 {
    advance(text, scale)
}

/// Line height at an integer scale or explicit pixel height.
pub fn line_height(scale: u32) -> u32 {
    pixel_height(scale)
}

/// Draw `text` at `x`, `y` (top-left of the glyph cell), returning the advance.
///
/// Control characters are never drawn and do not advance. Characters outside
/// printable ASCII are drawn as `?`.
pub fn draw_text(canvas: &mut Canvas, x: i32, y: i32, text: &str, color: u32, scale: u32) -> u32 {
    draw_text_alpha(canvas, x, y, text, color, scale, 255)
}

/// Draw `text` at `x`, `y` with overall opacity `opacity` (`0..=255`).
pub fn draw_text_alpha(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    text: &str,
    color: u32,
    scale: u32,
    opacity: u8,
) -> u32 {
    if opacity == 0 {
        return 0;
    }
    let px = pixel_height(scale);
    if px == 0 {
        return 0;
    }
    let advance = cell_advance(scale);
    if advance == 0 {
        return 0;
    }
    let mut cursor = x;
    let canvas_width = canvas.width() as i32;
    let canvas_height = canvas.height() as i32;

    GLYPH_CACHE.with(|cell| {
        let mut cell = cell.borrow_mut();
        let cache = cell.ensure(advance, px);
        let h = cache.h;
        let stride = (advance * h) as usize;
        let blit_y = y.saturating_sub(cache.pad_top as i32);
        let mut cells = 0_u32;
        for ch in text.chars() {
            let Some(ch) = display_char(ch) else {
                continue;
            };
            cells = cells.saturating_add(1);
            if cursor < canvas_width
                && cursor.saturating_add(advance as i32) > 0
                && blit_y < canvas_height
                && blit_y.saturating_add(h as i32) > 0
            {
                let index = glyph_index(ch).unwrap_or(0);
                let start = index * stride;
                if let Some(alpha) = cache.alpha.get(start..start + stride) {
                    canvas.blit_coverage_alpha(cursor, blit_y, advance, h, alpha, color, opacity);
                }
            }
            cursor = cursor.saturating_add(advance as i32);
        }
        advance.saturating_mul(cells)
    })
}

struct GlyphAtlas {
    w: u32,
    /// Atlas row height: the requested line height plus top/bottom padding for
    /// accents and cedillas.
    h: u32,
    /// Extra rows above the line box; drawing starts this many pixels higher.
    pad_top: u32,
    /// Per-pixel coverage bytes (`OUTLINE_COUNT * w * h`).
    alpha: Vec<u8>,
}

impl GlyphAtlas {
    const fn new() -> Self {
        Self {
            w: 0,
            h: 0,
            pad_top: 0,
            alpha: Vec::new(),
        }
    }

    fn matches(&self, w: u32, h: u32, pad_top: u32) -> bool {
        self.w == w && self.h == h && self.pad_top == pad_top
    }

    /// Rebuild this atlas for a new cell width and requested line height.
    ///
    /// Monaspace's ascender and cedilla extend beyond a tight 13 px line box.
    /// A few transparent rows above and below keep accented letters intact
    /// without moving the baseline of unaccented text.
    fn build(&mut self, w: u32, px: u32, h: u32, pad_top: u32) {
        self.w = w;
        self.h = h;
        self.pad_top = pad_top;
        let stride = (w as usize).saturating_mul(h as usize);
        self.alpha.clear();
        self.alpha.resize(OUTLINE_COUNT.saturating_mul(stride), 0);
        let mut contours = Vec::<Vec<(f32, f32)>>::with_capacity(8);
        let mut edges = Vec::<Edge>::with_capacity(256);
        let mut cov = vec![0.0_f32; stride];

        for index in 0..GLYPH_COUNT {
            rasterize_glyph_hinted(
                GLYPH_RANGES[index],
                w,
                h,
                pad_top,
                px,
                &OPS,
                &COORDS,
                &mut contours,
                &mut edges,
                &mut cov,
            );
            let dst = &mut self.alpha[index * stride..(index + 1) * stride];
            store_coverage(dst, &cov);
        }
        for (offset, &(_, op_start, op_end, coord_start)) in LATIN_GLYPHS.iter().enumerate() {
            rasterize_glyph_hinted(
                (op_start, op_end, coord_start),
                w,
                h,
                pad_top,
                px,
                &EXTRA_OPS,
                &EXTRA_COORDS,
                &mut contours,
                &mut edges,
                &mut cov,
            );
            let index = GLYPH_COUNT + offset;
            let dst = &mut self.alpha[index * stride..(index + 1) * stride];
            store_coverage(dst, &cov);
        }
    }
}

/// Fixed-size LRU glyph cache.
///
/// The UI mixes the main UI font with compact lane/axis digits across the main
/// and zoomed graphs. Keeping six recently used pixel heights resident avoids
/// rebuilding and allocating rasterized atlases on steady-state frames.
const GLYPH_CACHE_SLOTS: usize = 6;

struct GlyphCache {
    slots: [GlyphAtlas; GLYPH_CACHE_SLOTS],
}

impl GlyphCache {
    const fn new() -> Self {
        Self {
            slots: [
                GlyphAtlas::new(),
                GlyphAtlas::new(),
                GlyphAtlas::new(),
                GlyphAtlas::new(),
                GlyphAtlas::new(),
                GlyphAtlas::new(),
            ],
        }
    }

    /// Return the atlas for `w`/`px`, promoting hits to the front so the least
    /// recently used slot is evicted on a miss.
    fn ensure(&mut self, w: u32, px: u32) -> &GlyphAtlas {
        // Uppercase Portuguese accents (e.g. Ã, Á, Â) reach 1898 font units;
        // `div_ceil(8) + 1` keeps their top rows inside the atlas at all
        // supported pixel heights (8..=32) even after auto-hinting.
        let pad_top = (px.div_ceil(8) + 1).max(2);
        let pad_bottom = (px / 14).max(2);
        let h = px.saturating_add(pad_top).saturating_add(pad_bottom);
        if let Some(pos) = self
            .slots
            .iter()
            .position(|slot| slot.matches(w, h, pad_top))
        {
            if pos > 0 {
                self.slots[..=pos].rotate_right(1);
            }
            return &self.slots[0];
        }
        let last = GLYPH_CACHE_SLOTS - 1;
        self.slots[last].build(w, px, h, pad_top);
        self.slots.rotate_right(1);
        &self.slots[0]
    }
}

/// Convert floating-point coverage into the stored 8-bit atlas values.
fn store_coverage(dst: &mut [u8], cov: &[f32]) {
    for (out, &c) in dst.iter_mut().zip(cov.iter()) {
        if c <= 0.004 {
            *out = 0;
        } else if c >= 0.90 {
            *out = 255;
        } else {
            *out = ((c / 0.90) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
}

thread_local! {
    static GLYPH_CACHE: RefCell<GlyphCache> = const { RefCell::new(GlyphCache::new()) };
}

#[derive(Clone, Copy)]
struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    dir: i8,
}

fn push_edge(edges: &mut Vec<Edge>, x0: f32, y0: f32, x1: f32, y1: f32) {
    if (y0 - y1).abs() < 1e-6 {
        return;
    }
    if y0 < y1 {
        edges.push(Edge {
            x0,
            y0,
            x1,
            y1,
            dir: 1,
        });
    } else {
        edges.push(Edge {
            x0: x1,
            y0: y1,
            x1: x0,
            y1: y0,
            dir: -1,
        });
    }
}

/// Auto-hinted analytic vector glyph rasterizer.
///
/// Scales continuously with the requested line height so every pixel size
/// (`8..=32`) is distinct, aligns the baseline and horizontal/vertical straight
/// stems to the integer pixel grid so strokes never smear across adjacent
/// pixels, and integrates exact analytic coverage across 8 vertical scanlines
/// per pixel row. `h` includes the accent/cedilla padding rows; `px` is the
/// caller's line height and keeps glyph proportions independent of padding.
#[allow(clippy::too_many_arguments)]
fn rasterize_glyph_hinted(
    range: (u16, u16, u16),
    w: u32,
    h: u32,
    pad_top: u32,
    px: u32,
    ops: &[u8],
    coords: &[i16],
    contours: &mut Vec<Vec<(f32, f32)>>,
    edges: &mut Vec<Edge>,
    cov: &mut [f32],
) {
    contours.clear();
    edges.clear();
    cov.fill(0.0);
    let (op_start, op_end, coord_start) = range;
    if op_start == op_end || w == 0 || h == 0 {
        return;
    }

    // Continuous scaling with the requested line height: every integer pixel
    // height (12, 13, 14, 15, 16...) produces a strictly larger, distinct
    // glyph. The padding rows do not change glyph size.
    let em_px = (px as f32) * (12.0 / 13.0);
    let scale = em_px / UNITS_PER_EM;
    let x_off = ((w as f32) - ADVANCE_FU * scale) * 0.5;
    let baseline = pad_top as f32 + ((px as f32) * (10.0 / 13.0)).round();
    let map_x = |fx: i16| x_off + (fx as f32) * scale;
    let map_y = |fy: i16| baseline - (fy as f32) * scale;

    let mut cur_x = 0.0_f32;
    let mut cur_y = 0.0_f32;
    let mut ci = coord_start as usize;

    // 1. Decode contours into flattened polylines.
    for &op in &ops[op_start as usize..op_end as usize] {
        match op {
            OP_MOVE => {
                cur_x = map_x(coords[ci]);
                cur_y = map_y(coords[ci + 1]);
                ci += 2;
                contours.push(vec![(cur_x, cur_y)]);
            }
            OP_LINE => {
                let nx = map_x(coords[ci]);
                let ny = map_y(coords[ci + 1]);
                ci += 2;
                if let Some(poly) = contours.last_mut() {
                    poly.push((nx, ny));
                }
                cur_x = nx;
                cur_y = ny;
            }
            OP_QUAD => {
                let cx = map_x(coords[ci]);
                let cy = map_y(coords[ci + 1]);
                let nx = map_x(coords[ci + 2]);
                let ny = map_y(coords[ci + 3]);
                ci += 4;
                const STEPS: usize = 8;
                if let Some(poly) = contours.last_mut() {
                    for step in 1..=STEPS {
                        let t = step as f32 / STEPS as f32;
                        let mt = 1.0 - t;
                        let qx = mt * mt * cur_x + 2.0 * mt * t * cx + t * t * nx;
                        let qy = mt * mt * cur_y + 2.0 * mt * t * cy + t * t * ny;
                        poly.push((qx, qy));
                    }
                }
                cur_x = nx;
                cur_y = ny;
            }
            OP_CLOSE => {}
            _ => {}
        }
    }

    if contours.is_empty() {
        return;
    }

    // 2. Auto-hinting pass: find optimal whole-glyph subpixel (dx, dy) shifts
    //    that align dominant vertical and horizontal stems to integer pixel
    //    boundaries without distorting proportions or collapsing thin stems.
    let mut v_stems: [(f32, f32); 32] = [(0.0, 0.0); 32];
    let mut v_count = 0_usize;
    let mut h_stems: [(f32, f32); 32] = [(0.0, 0.0); 32];
    let mut h_count = 0_usize;
    for poly in contours.iter() {
        let len = poly.len();
        if len < 2 {
            continue;
        }
        for i in 0..len {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % len];
            let dx = (x1 - x0).abs();
            let dy = (y1 - y0).abs();
            if dx < 0.05 && dy >= 1.2 && v_count < v_stems.len() {
                v_stems[v_count] = ((x0 + x1) * 0.5, dy);
                v_count += 1;
            } else if dy < 0.05 && dx >= 1.0 && h_count < h_stems.len() {
                h_stems[h_count] = ((y0 + y1) * 0.5, dx);
                h_count += 1;
            }
        }
    }
    let best_shift = |stems: &[(f32, f32)]| -> f32 {
        if stems.is_empty() {
            return 0.0;
        }
        let mut best_d = 0.0_f32;
        let mut best_err = f32::MAX;
        for step in -10..=10 {
            let d = step as f32 * 0.05;
            let mut err = 0.0_f32;
            for &(pos, weight) in stems {
                let shifted = pos + d;
                let diff = shifted - shifted.round();
                err += diff * diff * weight;
            }
            if err < best_err {
                best_err = err;
                best_d = d;
            }
        }
        best_d
    };
    let dx_hint = best_shift(&v_stems[..v_count]);
    // Keep baseline-anchored glyphs stable by limiting Y shift to +-0.35 px.
    let dy_hint = best_shift(&h_stems[..h_count]).clamp(-0.35, 0.35);
    if dx_hint != 0.0 || dy_hint != 0.0 {
        for poly in contours.iter_mut() {
            for pt in poly.iter_mut() {
                pt.0 += dx_hint;
                pt.1 += dy_hint;
            }
        }
    }

    // 3. Emit directed edges from hinted contours.
    for poly in contours.iter() {
        let len = poly.len();
        if len < 2 {
            continue;
        }
        for i in 0..len {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % len];
            push_edge(edges, x0, y0, x1, y1);
        }
    }

    if edges.is_empty() {
        return;
    }

    // 4. Analytic scanline integration (8x vertical oversampling, exact
    //    horizontal span coverage, non-zero winding rule).
    const OVERSAMPLE: usize = 8;
    let inv_os = 1.0 / OVERSAMPLE as f32;
    let w_usize = w as usize;
    let w_f = w as f32;
    let mut hits: [(f32, i8); 64] = [(0.0, 0); 64];

    for row in 0..h as usize {
        let row_cov = &mut cov[row * w_usize..(row + 1) * w_usize];
        for sub in 0..OVERSAMPLE {
            let sy = row as f32 + (sub as f32 + 0.5) * inv_os;
            let mut n = 0_usize;
            for edge in edges.iter() {
                if sy >= edge.y0 && sy < edge.y1 && n < hits.len() {
                    let t = (sy - edge.y0) / (edge.y1 - edge.y0);
                    let ix = edge.x0 + t * (edge.x1 - edge.x0);
                    hits[n] = (ix, edge.dir);
                    n += 1;
                }
            }
            if n < 2 {
                continue;
            }
            for i in 1..n {
                let key = hits[i];
                let mut j = i;
                while j > 0 && hits[j - 1].0 > key.0 {
                    hits[j] = hits[j - 1];
                    j -= 1;
                }
                hits[j] = key;
            }
            let mut winding = 0_i32;
            for i in 0..n - 1 {
                winding += i32::from(hits[i].1);
                if winding != 0 {
                    let x0 = hits[i].0.clamp(0.0, w_f);
                    let x1 = hits[i + 1].0.clamp(0.0, w_f);
                    if x1 <= x0 {
                        continue;
                    }
                    let c0 = (x0.floor() as usize).min(w_usize - 1);
                    let c1 = ((x1.ceil() as usize).saturating_sub(1)).min(w_usize - 1);
                    for (col, cell) in row_cov.iter_mut().enumerate().take(c1 + 1).skip(c0) {
                        let left = x0.max(col as f32);
                        let right = x1.min((col + 1) as f32);
                        if right > left {
                            *cell += (right - left) * inv_os;
                        }
                    }
                }
            }
        }
    }
}

/// Truncate `text` with a trailing ellipsis so it fits in `max_width`.
///
/// The returned string contains no control characters. When not even an
/// ellipsis fits, the string is empty.
pub fn fit_text(text: &str, max_width: u32, scale: u32) -> String {
    let char_advance = cell_advance(scale);
    if char_advance == 0 {
        return String::new();
    }
    let full_width = advance(text, scale);
    if full_width <= max_width {
        let mut out = String::with_capacity(text.len());
        for ch in text.chars() {
            if let Some(ch) = display_char(ch) {
                out.push(ch);
            }
        }
        return out;
    }

    let ellipsis_width = char_advance.saturating_mul(3);
    if max_width < ellipsis_width {
        let count = usize::try_from(max_width / char_advance).unwrap_or(0);
        let mut out = String::new();
        for ch in text.chars().filter_map(display_char).take(count) {
            out.push(ch);
        }
        return out;
    }

    let budget = max_width - ellipsis_width;
    let mut used = 0_u32;
    let mut out = String::new();
    for ch in text.chars() {
        let Some(ch) = display_char(ch) else {
            continue;
        };
        if used.saturating_add(char_advance) > budget {
            break;
        }
        used = used.saturating_add(char_advance);
        out.push(ch);
    }
    out.push_str(ELLIPSIS);
    out
}

/// Draw `text`, truncating with an ellipsis when it exceeds `max_width`.
///
/// This is the allocation-free drawing variant used by the renderer; it
/// returns the number of pixels consumed.
pub fn draw_text_fit(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    text: &str,
    color: u32,
    scale: u32,
    max_width: u32,
) -> u32 {
    draw_text_fit_alpha(canvas, x, y, text, color, scale, max_width, 255)
}

/// Draw fitted `text` with overall opacity `opacity` (`0..=255`).
#[allow(clippy::too_many_arguments)]
pub fn draw_text_fit_alpha(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    text: &str,
    color: u32,
    scale: u32,
    max_width: u32,
    opacity: u8,
) -> u32 {
    if opacity == 0 {
        return 0;
    }
    let char_advance = cell_advance(scale);
    if char_advance == 0 {
        return 0;
    }
    let full_width = advance(text, scale);
    if full_width <= max_width {
        return draw_text_alpha(canvas, x, y, text, color, scale, opacity);
    }

    let ellipsis_width = char_advance.saturating_mul(3);
    let (budget, with_ellipsis) = if max_width >= ellipsis_width {
        (max_width - ellipsis_width, true)
    } else {
        (max_width, false)
    };

    let mut used = 0_u32;
    let mut prefix_end = 0_usize;
    for (index, ch) in text.char_indices() {
        let width = if display_char(ch).is_some() {
            char_advance
        } else {
            0
        };
        if used.saturating_add(width) > budget {
            break;
        }
        used = used.saturating_add(width);
        prefix_end = index + ch.len_utf8();
    }

    let drawn = draw_text_alpha(canvas, x, y, &text[..prefix_end], color, scale, opacity);
    if with_ellipsis {
        draw_text_alpha(
            canvas,
            x.saturating_add(drawn as i32),
            y,
            ELLIPSIS,
            color,
            scale,
            opacity,
        );
        drawn.saturating_add(ellipsis_width)
    } else {
        drawn
    }
}

/// Start index of the longest suffix of `text` whose rendered width fits in
/// `max_width`.
///
/// Control characters are zero-width, matching [`draw_text`]. The host field
/// uses this to keep the caret and the most recently typed characters visible
/// in one backward pass instead of re-measuring every candidate suffix.
pub(crate) fn visible_tail_start(text: &str, max_width: u32, scale: u32) -> usize {
    let char_advance = cell_advance(scale);
    if char_advance == 0 {
        return text.len();
    }
    let mut width = 0_u32;
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
        let advance = if display_char(ch).is_some() {
            char_advance
        } else {
            0
        };
        if width.saturating_add(advance) > max_width {
            break;
        }
        width = width.saturating_add(advance);
        start = index;
    }
    start
}

/// A small, allocation-free text scratch buffer for numbers and labels.
///
/// The buffer is fixed-size; overflow truncates the formatted value instead of
/// growing the heap. This is intended for the render path.
#[derive(Clone, Copy)]
pub struct TextBuf<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for TextBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> TextBuf<N> {
    /// An empty buffer.
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    /// Empty the buffer.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// The formatted value as a string (empty if formatting overflowed).
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    /// Format an unsigned integer.
    pub fn u64(&mut self, value: u64) -> &str {
        self.clear();
        let _ = write!(self, "{value}");
        self.as_str()
    }

    /// Format a signed integer.
    pub fn i64(&mut self, value: i64) -> &str {
        self.clear();
        let _ = write!(self, "{value}");
        self.as_str()
    }

    /// Format a percentage-like float with one decimal, or `--` when invalid.
    pub fn one_decimal(&mut self, value: f32) -> &str {
        self.clear();
        if value.is_finite() {
            let _ = write!(self, "{value:.1}");
        } else {
            self.push_str("--");
        }
        self.as_str()
    }

    /// Format an optional unsigned value, using `--` for `None`.
    pub fn optional_u16(&mut self, value: Option<u16>) -> &str {
        self.clear();
        match value {
            Some(value) => {
                let _ = write!(self, "{value}");
            }
            None => self.push_str("--"),
        }
        self.as_str()
    }

    /// Format an optional float with one decimal, using `--` for invalid data.
    pub fn optional_one_decimal(&mut self, value: Option<f32>) -> &str {
        self.clear();
        match value.filter(|value| value.is_finite()) {
            Some(value) => {
                let _ = write!(self, "{value:.1}");
            }
            None => self.push_str("--"),
        }
        self.as_str()
    }

    /// Format a byte count with binary units.
    pub fn bytes(&mut self, bytes: u64) -> &str {
        self.clear();
        const KIB: u64 = 1024;
        const MIB: u64 = 1024 * KIB;
        const GIB: u64 = 1024 * MIB;
        if bytes >= GIB {
            let _ = write!(self, "{:.1} GB", bytes as f64 / GIB as f64);
        } else if bytes >= MIB {
            let _ = write!(self, "{:.1} MB", bytes as f64 / MIB as f64);
        } else if bytes >= KIB {
            let _ = write!(self, "{:.1} KB", bytes as f64 / KIB as f64);
        } else {
            let _ = write!(self, "{bytes} B");
        }
        self.as_str()
    }

    /// Format a sampling interval (`250 ms`, `1.0 s`).
    pub fn interval_ms(&mut self, millis: u64) -> &str {
        self.clear();
        if millis < 1000 {
            let _ = write!(self, "{millis} ms");
        } else {
            let _ = write!(self, "{:.1} s", millis as f64 / 1000.0);
        }
        self.as_str()
    }

    /// Format a Unix timestamp as local `HH:MM:SS`.
    pub fn clock(&mut self, unix_ms: u64) -> &str {
        self.civil_clock(crate::platform::local_civil(unix_ms))
    }

    /// Format an explicit civil time as `HH:MM:SS`.
    fn civil_clock(&mut self, civil: crate::timefmt::CivilTime) -> &str {
        self.clear();
        let _ = write!(
            self,
            "{:02}:{:02}:{:02}",
            civil.hour, civil.minute, civil.second
        );
        self.as_str()
    }

    /// Format a duration as `HH:MM:SS`.
    pub fn duration(&mut self, millis: u64) -> &str {
        self.clear();
        let seconds = millis / 1000;
        let _ = write!(
            self,
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            (seconds % 3600) / 60,
            seconds % 60
        );
        self.as_str()
    }

    fn push_str(&mut self, text: &str) {
        let _ = self.write_str(text);
    }
}

impl<const N: usize> fmt::Write for TextBuf<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let available = N.saturating_sub(self.len);
        let mut take = text.len().min(available);
        while take > 0 && !text.is_char_boundary(take) {
            take -= 1;
        }
        self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
        self.len += take;
        if take == text.len() {
            Ok(())
        } else {
            Err(fmt::Error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_scale_by_integers() {
        assert_eq!(advance("abc", 1), 24);
        assert_eq!(advance("abc", 2), 48);
        assert_eq!(advance("", 2), 0);
        assert_eq!(advance("abc", 0), 0);
        assert_eq!(advance("abc", 3), 48);
        assert_eq!(line_height(1), 13);
        assert_eq!(line_height(2), 26);
        assert_eq!(line_height(0), 0);
        assert_eq!(GLYPH_WIDTH, ADVANCE);
        assert_eq!(GLYPH_HEIGHT, LINE_HEIGHT);
    }

    #[test]
    fn glyph_cache_keeps_the_previous_size_resident() {
        let mut cache = GlyphCache::new();
        let (small_len, small_ptr) = {
            let atlas = cache.ensure(4, 8);
            (atlas.alpha.len(), atlas.alpha.as_ptr())
        };
        let (large_len, large_ptr) = {
            let atlas = cache.ensure(8, 13);
            (atlas.alpha.len(), atlas.alpha.as_ptr())
        };
        assert!(small_len > 0 && large_len > small_len);
        // Alternating UI and compact axis text must reuse both atlases instead
        // of re-rasterizing the alphabet on every switch.
        let (again_len, again_ptr) = {
            let atlas = cache.ensure(4, 8);
            (atlas.alpha.len(), atlas.alpha.as_ptr())
        };
        assert_eq!(again_len, small_len);
        assert_eq!(again_ptr, small_ptr);
        let (again_large_len, again_large_ptr) = {
            let atlas = cache.ensure(8, 13);
            (atlas.alpha.len(), atlas.alpha.as_ptr())
        };
        assert_eq!(again_large_len, large_len);
        assert_eq!(again_large_ptr, large_ptr);
    }

    #[test]
    fn every_printable_glyph_is_present() {
        for code in FIRST_CHAR..=LAST_CHAR {
            let ch = char::from(code);
            assert!(has_glyph(ch), "missing glyph for {ch:?}");
        }
        for ch in "ÁÂÃÀÇÉÊÍÓÔÕÚÜáâãàçéêíóôõúü".chars() {
            assert!(has_glyph(ch), "missing translated glyph for {ch:?}");
        }
        assert_eq!(OUTLINE_COUNT, GLYPH_COUNT + 26);
        assert!(!has_glyph('\n'));
        assert!(!has_glyph('\u{7f}'));
        assert!(!has_glyph('\u{20ac}'), "unsupported glyphs must fall back");
        assert_eq!(display_char('\u{20ac}'), Some('?'));
    }

    #[test]
    fn latin_outline_data_covers_every_op_and_coord() {
        assert_eq!(LATIN_GLYPH_COUNT, LATIN_GLYPHS.len());
        for &(code, op_start, op_end, coord_start) in LATIN_GLYPHS.iter() {
            assert!(char::from_u32(u32::from(code)).is_some(), "bad code {code}");
            assert!(op_start < op_end, "empty outline for {code:04x}");
            assert!((op_end as usize) <= EXTRA_OPS.len(), "ops overflow");
            let mut coords_used = 0_usize;
            for &op in &EXTRA_OPS[op_start as usize..op_end as usize] {
                match op {
                    OP_MOVE | OP_LINE => coords_used += 2,
                    OP_QUAD => coords_used += 4,
                    OP_CLOSE => {}
                    other => panic!("unexpected opcode {other} for {code:04x}"),
                }
            }
            assert!(
                (coord_start as usize) + coords_used <= EXTRA_COORDS.len(),
                "coord overflow for {code:04x}"
            );
        }
        // Code points are sorted for the binary search in `glyph_index`.
        assert!(LATIN_GLYPHS.windows(2).all(|pair| pair[0].0 < pair[1].0));
    }

    #[test]
    fn drawing_renders_text_pixels_and_skips_controls() {
        let mut canvas = Canvas::new(40, 20);
        assert_eq!(draw_text(&mut canvas, 0, 0, "Hi", 0x00FF_FFFF, 1), 16);
        assert!(canvas.pixels().contains(&0x00FF_FFFF));
        let mut control = Canvas::new(40, 20);
        draw_text(&mut control, 0, 0, "a\n\tb\u{7f}", 0x00FF_FFFF, 1);
        let mut plain = Canvas::new(40, 20);
        draw_text(&mut plain, 0, 0, "ab", 0x00FF_FFFF, 1);
        assert_eq!(control.pixels(), plain.pixels());
        assert_eq!(advance("a\nb", 1), 16);
        assert_eq!(advance("aé", 1), 16);
    }

    #[test]
    fn accented_text_renders_at_both_scales() {
        for scale in [1, 2, 14, 26] {
            let mut canvas = Canvas::new(240, 60);
            let drawn = draw_text(&mut canvas, 2, 4, "Configurações", 0x00FF_FFFF, scale);
            assert!(drawn > 0);
            assert!(
                canvas.pixels().iter().any(|pixel| *pixel != 0),
                "accented text left a blank canvas at scale {scale}"
            );
        }
    }

    #[test]
    fn ui_scale_uses_the_documented_integer_convention() {
        assert_eq!(ui_scale(1), 1);
        assert_eq!(ui_scale(2), 2);
        assert_eq!(ui_scale(13), 1);
        assert_eq!(ui_scale(21), 1);
        assert_eq!(ui_scale(22), 2);
        assert_eq!(ui_scale(28), 2);
        assert_eq!(ui_scale(32), 2);
    }

    #[test]
    fn scale_two_renders_smooth_vector_glyphs() {
        let mut one = Canvas::new(20, 30);
        let mut two = Canvas::new(40, 60);
        draw_text(&mut one, 0, 0, "W", 0x00FF_FFFF, 1);
        draw_text(&mut two, 0, 0, "W", 0x00FF_FFFF, 2);
        let inked = |canvas: &Canvas| canvas.pixels().iter().filter(|pixel| **pixel != 0).count();
        let antialiased = |canvas: &Canvas| {
            canvas
                .pixels()
                .iter()
                .filter(|pixel| **pixel != 0 && **pixel != 0x00FF_FFFF)
                .count()
        };
        assert!(inked(&one) > 10);
        assert!(inked(&two) > inked(&one) * 2);
        assert!(antialiased(&two) > 0, "vector rasterizer should anti-alias");

        // Adjacent pixel sizes (13, 14, 15, 16) must all produce distinct bitmaps.
        let render = |px: u32| {
            let mut c = Canvas::new(120, 40);
            draw_text(&mut c, 2, 2, "192.168.1.1", 0x00FF_FFFF, px);
            c.pixels().to_vec()
        };
        let p13 = render(13);
        let p14 = render(14);
        let p15 = render(15);
        let p16 = render(16);
        assert_ne!(p13, p14, "13px and 14px must differ");
        assert_ne!(p14, p15, "14px and 15px must differ");
        assert_ne!(p15, p16, "15px and 16px must differ");
    }

    #[test]
    fn fit_text_truncates_with_an_ellipsis_and_sanitizes() {
        assert_eq!(fit_text("abc", 24, 1), "abc");
        assert_eq!(fit_text("abcdef", 40, 1), "ab...");
        assert_eq!(fit_text("abcdef", 24, 1), "...");
        assert_eq!(fit_text("abcdef", 16, 1), "ab");
        assert_eq!(fit_text("a\nb\tc", 24, 1), "abc");
        assert_eq!(fit_text("aé", 100, 1), "aé");
        assert_eq!(fit_text("", 10, 1), "");
        assert_eq!(fit_text("abc", 10, 0), "");
        for max in 0..=80 {
            let fitted = fit_text("A long target.example.com", max, 1);
            assert!(advance(&fitted, 1) <= max);
        }
    }

    #[test]
    fn draw_text_fit_matches_fit_text_width() {
        let mut canvas = Canvas::new(100, 20);
        for max in 0..=80 {
            let drawn = draw_text_fit(&mut canvas, 0, 0, "abcdef", 0x00FF_FFFF, 1, max);
            let fitted = fit_text("abcdef", max, 1);
            assert_eq!(drawn, advance(&fitted, 1), "max {max}");
        }
    }

    #[test]
    fn visible_tail_keeps_the_newest_characters() {
        assert_eq!(visible_tail_start("abcdef", 24, 1), 3);
        assert_eq!(visible_tail_start("abc", 100, 1), 0);
        assert_eq!(visible_tail_start("a\nb\tc", 24, 1), 0);
        // Zero-width controls do not consume room, but are kept in the tail.
        assert_eq!(visible_tail_start("x\ny", 8, 1), 1);
        assert_eq!(visible_tail_start("abcdef", 0, 1), 6);
        assert_eq!(visible_tail_start("", 5, 1), 0);
        // A multi-byte accented character is measured as one display cell.
        assert_eq!(visible_tail_start("aébc", 16, 1), 3);
        assert_eq!(visible_tail_start("aébc", 8, 1), 4);
        assert_eq!(visible_tail_start("abc", 100, 0), 3);
        // The chosen suffix always fits, and one more character never does.
        for max in 0..=64 {
            let text = "host.example.com";
            let start = visible_tail_start(text, max, 1);
            assert!(advance(&text[start..], 1) <= max, "max {max}");
            if start > 0 {
                assert!(advance(&text[start - 1..], 1) > max, "max {max}");
            }
        }
    }

    #[test]
    fn text_buf_formats_without_allocation() {
        let mut buffer = TextBuf::<64>::new();
        assert_eq!(buffer.u64(1234), "1234");
        assert_eq!(buffer.optional_u16(None), "--");
        assert_eq!(buffer.optional_u16(Some(7)), "7");
        assert_eq!(buffer.optional_one_decimal(Some(3.25)), "3.2");
        assert_eq!(buffer.one_decimal(f32::NAN), "--");
        assert_eq!(buffer.bytes(1536), "1.5 KB");
        assert_eq!(buffer.interval_ms(250), "250 ms");
        assert_eq!(buffer.interval_ms(1500), "1.5 s");
        assert_eq!(buffer.duration(3_661_000), "01:01:01");
        let civil = crate::timefmt::CivilTime {
            year: 2024,
            month: 2,
            day: 29,
            hour: 13,
            minute: 4,
            second: 9,
            weekday: 4,
        };
        let mut clock = TextBuf::<16>::new();
        assert_eq!(clock.civil_clock(civil), "13:04:09");
        // `clock` applies the host's local offset, so derive the expected text
        // through the independent formatter instead of assuming UTC.
        let expected = crate::timefmt::format_clock(crate::platform::local_civil(0));
        assert_eq!(buffer.clock(0), expected);
        assert_eq!(buffer.clock(0).len(), 8);
    }

    #[test]
    fn text_buf_overflow_is_safe() {
        let mut buffer = TextBuf::<4>::new();
        let _ = write!(buffer, "abcdef");
        assert_eq!(buffer.as_str(), "abcd");
    }
}
