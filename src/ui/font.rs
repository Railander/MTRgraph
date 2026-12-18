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
const FALLBACK_GLYPH_INDEX: usize = (b'?' - FIRST_CHAR) as usize;

/// Minimum user-configurable pixel font height.
pub const MIN_FONT_PX: u32 = 8;

/// Maximum user-configurable pixel font height.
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

/// Whether a printable glyph (ASCII or a supported Latin letter) is embedded.
pub fn has_glyph(ch: char) -> bool {
    glyph_index(ch).is_some()
}

/// Zero-based atlas slot for a non-ASCII character, or `None` if unsupported.
#[inline]
fn latin_glyph_index(code: u32) -> Option<usize> {
    let code = u16::try_from(code).ok()?;
    LATIN_GLYPHS
        .binary_search_by_key(&code, |entry| entry.0)
        .ok()
        .map(|index| GLYPH_COUNT + index)
}

/// Zero-based atlas slot for `ch`, or `None` when only `?` can be drawn.
#[inline]
fn glyph_index(ch: char) -> Option<usize> {
    let code = ch as u32;
    if (u32::from(FIRST_CHAR)..=u32::from(LAST_CHAR)).contains(&code) {
        return Some((code - u32::from(FIRST_CHAR)) as usize);
    }
    latin_glyph_index(code)
}

/// Single-lookup atlas slot to draw for `ch`, or `None` for control characters
/// (unsupported printable characters map directly to `?`).
#[inline]
fn display_glyph_index(ch: char) -> Option<usize> {
    let code = ch as u32;
    if code < 128 {
        if (u32::from(FIRST_CHAR)..=u32::from(LAST_CHAR)).contains(&code) {
            Some((code - u32::from(FIRST_CHAR)) as usize)
        } else {
            None
        }
    } else if ch.is_control() {
        None
    } else {
        Some(latin_glyph_index(code).unwrap_or(FALLBACK_GLYPH_INDEX))
    }
}

/// The character actually drawn for `ch`, or `None` for a control character.
#[inline]
fn display_char(ch: char) -> Option<char> {
    if ch.is_ascii() {
        if (FIRST_CHAR..=LAST_CHAR).contains(&(ch as u8)) {
            Some(ch)
        } else {
            None
        }
    } else if ch.is_control() {
        None
    } else if latin_glyph_index(ch as u32).is_some() {
        Some(ch)
    } else {
        Some('?')
    }
}

/// Number of display cells in `text` (controls skipped, unsupported is `?`).
#[inline]
fn display_cells(text: &str) -> u32 {
    if text.is_ascii() {
        text.bytes()
            .filter(|b| (FIRST_CHAR..=LAST_CHAR).contains(b))
            .count() as u32
    } else {
        text.chars()
            .filter(|ch| !ch.is_control() && (*ch as u32 >= u32::from(FIRST_CHAR)))
            .count() as u32
    }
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
/// printable ASCII / supported Latin-1 are drawn as `?`.
pub fn draw_text(canvas: &mut Canvas, x: i32, y: i32, text: &str, color: u32, scale: u32) -> u32 {
    draw_text_alpha(canvas, x, y, text, color, scale, 255)
}

#[inline]
const fn atlas_vertical_metrics(px: u32) -> (u32, u32) {
    // Uppercase Portuguese accents (e.g. Ã, Á, Â) reach 1898 font units;
    // `div_ceil(8) + 1` keeps their top rows inside the atlas at all
    // supported pixel heights (8..=32) even after auto-hinting.
    let pad_top = {
        let p = px.div_ceil(8) + 1;
        if p < 2 { 2 } else { p }
    };
    let pad_bottom = {
        let p = px / 14;
        if p < 2 { 2 } else { p }
    };
    (
        pad_top,
        px.saturating_add(pad_top).saturating_add(pad_bottom),
    )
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
    if opacity == 0 || text.is_empty() {
        return 0;
    }
    let px = pixel_height(scale);
    if px == 0 {
        return 0;
    }
    let adv = cell_advance(scale);
    if adv == 0 {
        return 0;
    }
    let clip = canvas.clip_rect();
    let (pad_top, h) = atlas_vertical_metrics(px);
    let blit_y = y.saturating_sub(pad_top as i32);
    if clip.is_empty()
        || x >= clip.right()
        || blit_y >= clip.bottom()
        || blit_y.saturating_add(h as i32) <= clip.y
    {
        return display_cells(text).saturating_mul(adv);
    }

    let clip_left = clip.x;
    let clip_right = clip.right();
    let adv_i32 = adv as i32;
    let adv_usize = adv as usize;
    let mut cursor = x;
    let mut cells = 0_u32;

    GLYPH_CACHE.with(|cell| {
        let mut cell = cell.borrow_mut();
        let cache = cell.ensure(adv, px);
        let stride = adv_usize * cache.h as usize;

        if text.is_ascii() {
            for &b in text.as_bytes() {
                if !(FIRST_CHAR..=LAST_CHAR).contains(&b) {
                    continue;
                }
                cells = cells.saturating_add(1);
                if cursor < clip_right && cursor.saturating_add(adv_i32) > clip_left {
                    let index = (b - FIRST_CHAR) as usize;
                    let (y_min, y_max) = cache.y_bounds[index];
                    if y_min < y_max {
                        let start = index * stride + usize::from(y_min) * adv_usize;
                        let end = index * stride + usize::from(y_max) * adv_usize;
                        canvas.blit_coverage_alpha(
                            cursor,
                            blit_y.saturating_add(i32::from(y_min)),
                            adv,
                            u32::from(y_max - y_min),
                            &cache.alpha[start..end],
                            color,
                            opacity,
                        );
                    }
                }
                cursor = cursor.saturating_add(adv_i32);
            }
        } else {
            for ch in text.chars() {
                let Some(index) = display_glyph_index(ch) else {
                    continue;
                };
                cells = cells.saturating_add(1);
                if cursor < clip_right && cursor.saturating_add(adv_i32) > clip_left {
                    let (y_min, y_max) = cache.y_bounds[index];
                    if y_min < y_max {
                        let start = index * stride + usize::from(y_min) * adv_usize;
                        let end = index * stride + usize::from(y_max) * adv_usize;
                        canvas.blit_coverage_alpha(
                            cursor,
                            blit_y.saturating_add(i32::from(y_min)),
                            adv,
                            u32::from(y_max - y_min),
                            &cache.alpha[start..end],
                            color,
                            opacity,
                        );
                    }
                }
                cursor = cursor.saturating_add(adv_i32);
            }
        }
        adv.saturating_mul(cells)
    })
}

struct GlyphAtlas {
    w: u32,
    px: u32,
    /// Atlas row height: the requested line height plus top/bottom padding for
    /// accents and cedillas.
    h: u32,
    /// Per-pixel coverage bytes (`OUTLINE_COUNT * w * h`).
    alpha: Vec<u8>,
    /// Tight non-zero `[y_min, y_max)` row range for each glyph (`(0, 0)` when
    /// blank, e.g. space), skipping transparent accent/padding rows on every blit.
    y_bounds: [(u16, u16); OUTLINE_COUNT],
}

impl GlyphAtlas {
    const fn new() -> Self {
        Self {
            w: 0,
            px: 0,
            h: 0,
            alpha: Vec::new(),
            y_bounds: [(0, 0); OUTLINE_COUNT],
        }
    }

    #[inline]
    fn matches(&self, w: u32, px: u32) -> bool {
        self.w == w && self.px == px
    }

    /// Rebuild this atlas for a new cell width and requested line height.
    ///
    /// Monaspace's ascender and cedilla extend beyond a tight 13 px line box.
    /// A few transparent rows above and below keep accented letters intact
    /// without moving the baseline of unaccented text.
    fn build(&mut self, w: u32, px: u32) {
        let (pad_top, h) = atlas_vertical_metrics(px);
        self.w = w;
        self.px = px;
        self.h = h;
        let stride = (w as usize).saturating_mul(h as usize);
        self.alpha.clear();
        self.alpha.resize(OUTLINE_COUNT.saturating_mul(stride), 0);
        let mut points = Vec::<(f32, f32)>::with_capacity(256);
        let mut ranges = Vec::<(usize, usize)>::with_capacity(8);
        let mut edges = Vec::<Edge>::with_capacity(256);
        let mut hits = Vec::<(f32, i8)>::with_capacity(64);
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
                &mut points,
                &mut ranges,
                &mut edges,
                &mut hits,
                &mut cov,
            );
            let dst = &mut self.alpha[index * stride..(index + 1) * stride];
            self.y_bounds[index] = store_coverage(dst, &cov, w as usize, h as usize);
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
                &mut points,
                &mut ranges,
                &mut edges,
                &mut hits,
                &mut cov,
            );
            let index = GLYPH_COUNT + offset;
            let dst = &mut self.alpha[index * stride..(index + 1) * stride];
            self.y_bounds[index] = store_coverage(dst, &cov, w as usize, h as usize);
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
        if self.slots[0].matches(w, px) {
            return &self.slots[0];
        }
        if let Some(pos) = self.slots[1..].iter().position(|slot| slot.matches(w, px)) {
            self.slots[..=pos + 1].rotate_right(1);
            return &self.slots[0];
        }
        let last = GLYPH_CACHE_SLOTS - 1;
        self.slots[last].build(w, px);
        self.slots.rotate_right(1);
        &self.slots[0]
    }
}

/// Convert floating-point coverage into stored 8-bit atlas values and return
/// the tight non-zero `[y_min, y_max)` row bounds.
fn store_coverage(dst: &mut [u8], cov: &[f32], w: usize, h: usize) -> (u16, u16) {
    let mut y_min = h;
    let mut y_max = 0_usize;
    for row in 0..h {
        let start = row * w;
        let end = start + w;
        let mut any = false;
        for (out, &c) in dst[start..end].iter_mut().zip(&cov[start..end]) {
            let v = if c <= 0.004 {
                0
            } else if c >= 0.90 {
                255
            } else {
                ((c / 0.90) * 255.0 + 0.5).clamp(0.0, 255.0) as u8
            };
            *out = v;
            any |= v != 0;
        }
        if any {
            if y_min == h {
                y_min = row;
            }
            y_max = row + 1;
        }
    }
    if y_min < y_max {
        (y_min as u16, y_max as u16)
    } else {
        (0, 0)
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
    points: &mut Vec<(f32, f32)>,
    ranges: &mut Vec<(usize, usize)>,
    edges: &mut Vec<Edge>,
    hits: &mut Vec<(f32, i8)>,
    cov: &mut [f32],
) {
    points.clear();
    ranges.clear();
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

    // 1. Decode contours into flat reusable polyline storage (zero per-contour allocs).
    for &op in &ops[op_start as usize..op_end as usize] {
        match op {
            OP_MOVE => {
                cur_x = map_x(coords[ci]);
                cur_y = map_y(coords[ci + 1]);
                ci += 2;
                let start = points.len();
                points.push((cur_x, cur_y));
                ranges.push((start, start + 1));
            }
            OP_LINE => {
                let nx = map_x(coords[ci]);
                let ny = map_y(coords[ci + 1]);
                ci += 2;
                if let Some(last) = ranges.last_mut() {
                    points.push((nx, ny));
                    last.1 = points.len();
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
                if let Some(last) = ranges.last_mut() {
                    for step in 1..=STEPS {
                        let t = step as f32 / STEPS as f32;
                        let mt = 1.0 - t;
                        let qx = mt * mt * cur_x + 2.0 * mt * t * cx + t * t * nx;
                        let qy = mt * mt * cur_y + 2.0 * mt * t * cy + t * t * ny;
                        points.push((qx, qy));
                    }
                    last.1 = points.len();
                }
                cur_x = nx;
                cur_y = ny;
            }
            OP_CLOSE => {}
            _ => {}
        }
    }

    if ranges.is_empty() {
        return;
    }

    // 2. Auto-hinting pass: find optimal whole-glyph subpixel (dx, dy) shifts
    //    that align dominant vertical and horizontal stems to integer pixel
    //    boundaries without distorting proportions or collapsing thin stems.
    let mut v_stems: [(f32, f32); 32] = [(0.0, 0.0); 32];
    let mut v_count = 0_usize;
    let mut h_stems: [(f32, f32); 32] = [(0.0, 0.0); 32];
    let mut h_count = 0_usize;
    for &(start, end) in ranges.iter() {
        let poly = &points[start..end];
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
        for pt in points.iter_mut() {
            pt.0 += dx_hint;
            pt.1 += dy_hint;
        }
    }

    // 3. Emit directed edges from hinted contours.
    for &(start, end) in ranges.iter() {
        let poly = &points[start..end];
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

    for row in 0..h as usize {
        let row_cov = &mut cov[row * w_usize..(row + 1) * w_usize];
        for sub in 0..OVERSAMPLE {
            let sy = row as f32 + (sub as f32 + 0.5) * inv_os;
            hits.clear();
            for edge in edges.iter() {
                if sy >= edge.y0 && sy < edge.y1 {
                    let t = (sy - edge.y0) / (edge.y1 - edge.y0);
                    let ix = edge.x0 + t * (edge.x1 - edge.x0);
                    hits.push((ix, edge.dir));
                }
            }
            let n = hits.len();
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
    if opacity == 0 || text.is_empty() {
        return 0;
    }
    let char_advance = cell_advance(scale);
    if char_advance == 0 {
        return 0;
    }
    // Fast bound: `display_cells(text) <= text.len()`, so if the raw byte count
    // already fits in `max_width`, skip the Pass-1 width scan altogether.
    if (text.len() as u64).saturating_mul(u64::from(char_advance)) <= u64::from(max_width)
        || advance(text, scale) <= max_width
    {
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
    if text.is_ascii() {
        for (index, &b) in text.as_bytes().iter().enumerate() {
            let width = if (FIRST_CHAR..=LAST_CHAR).contains(&b) {
                char_advance
            } else {
                0
            };
            if used.saturating_add(width) > budget {
                break;
            }
            used = used.saturating_add(width);
            prefix_end = index + 1;
        }
    } else {
        for (index, ch) in text.char_indices() {
            let width = if display_glyph_index(ch).is_some() {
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

/// Byte slice `(start, end)` of `text` fitting inside `max_width` that keeps
/// byte position `cursor` (clamped to a char boundary) visible.
pub(crate) fn visible_slice_for_cursor(
    text: &str,
    cursor: usize,
    max_width: u32,
    scale: u32,
) -> (usize, usize) {
    let char_advance = cell_advance(scale);
    if char_advance == 0 || text.is_empty() {
        return (0, 0);
    }
    let max_cells = (max_width / char_advance) as usize;
    if max_cells == 0 {
        return (0, 0);
    }
    let cursor = cursor.min(text.len());
    if text.is_ascii() {
        let len = text.len();
        if len <= max_cells {
            return (0, len);
        }
        // Keep the caret at or inside the visible window; prefer showing trailing
        // context when moving left from the end.
        let end = cursor.max(max_cells).min(len);
        let start = end.saturating_sub(max_cells);
        return (start, end);
    }
    let mut boundaries = [0_usize; 260];
    let mut count = 0_usize;
    for (idx, _) in text.char_indices() {
        if count + 1 < boundaries.len() {
            boundaries[count] = idx;
            count += 1;
        }
    }
    boundaries[count] = text.len();
    if count <= max_cells {
        return (0, text.len());
    }
    let cursor_cell = boundaries[..=count]
        .partition_point(|&b| b < cursor)
        .min(count);
    let end_cell = cursor_cell.max(max_cells).min(count);
    let start_cell = end_cell.saturating_sub(max_cells);
    (boundaries[start_cell], boundaries[end_cell])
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
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// The formatted value as a string (empty if formatting overflowed).
    #[inline]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    /// Format an unsigned integer.
    pub fn u64(&mut self, value: u64) -> &str {
        self.clear();
        self.push_u64(value);
        self.as_str()
    }

    /// Format a percentage-like float with one decimal, or `--` when invalid.
    pub fn one_decimal(&mut self, value: f32) -> &str {
        self.clear();
        if value.is_finite() {
            self.push_one_decimal_f64(f64::from(value));
        } else {
            self.push_str("--");
        }
        self.as_str()
    }

    /// Format an optional unsigned value, using `--` for `None`.
    pub fn optional_u16(&mut self, value: Option<u16>) -> &str {
        self.clear();
        match value {
            Some(value) => self.push_u64(u64::from(value)),
            None => self.push_str("--"),
        }
        self.as_str()
    }

    /// Format an optional float with one decimal, using `--` for invalid data.
    pub fn optional_one_decimal(&mut self, value: Option<f32>) -> &str {
        self.clear();
        match value.filter(|value| value.is_finite()) {
            Some(value) => self.push_one_decimal_f64(f64::from(value)),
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
            self.push_one_decimal_f64(bytes as f64 / GIB as f64);
            self.push_str(" GB");
        } else if bytes >= MIB {
            self.push_one_decimal_f64(bytes as f64 / MIB as f64);
            self.push_str(" MB");
        } else if bytes >= KIB {
            self.push_one_decimal_f64(bytes as f64 / KIB as f64);
            self.push_str(" KB");
        } else {
            self.push_u64(bytes);
            self.push_str(" B");
        }
        self.as_str()
    }

    /// Format a sampling interval (`250 ms`, `1.0 s`).
    pub fn interval_ms(&mut self, millis: u64) -> &str {
        self.clear();
        if millis < 1000 {
            self.push_u64(millis);
            self.push_str(" ms");
        } else {
            self.push_one_decimal_f64(millis as f64 / 1000.0);
            self.push_str(" s");
        }
        self.as_str()
    }

    /// Format a Unix timestamp as local `HH:MM:SS`.
    pub fn clock(&mut self, unix_ms: u64) -> &str {
        self.civil_clock(crate::platform::local_civil(unix_ms))
    }

    /// Format a Unix timestamp as local `MM-DD HH:MM` for multi-day spans.
    pub fn date_clock(&mut self, unix_ms: u64) -> &str {
        let civil = crate::platform::local_civil(unix_ms);
        self.clear();
        self.push_two_digits(civil.month);
        self.push_byte(b'-');
        self.push_two_digits(civil.day);
        self.push_byte(b' ');
        self.push_two_digits(civil.hour);
        self.push_byte(b':');
        self.push_two_digits(civil.minute);
        self.as_str()
    }

    /// Format an explicit civil time as `HH:MM:SS`.
    fn civil_clock(&mut self, civil: crate::timefmt::CivilTime) -> &str {
        self.clear();
        self.push_two_digits(civil.hour);
        self.push_byte(b':');
        self.push_two_digits(civil.minute);
        self.push_byte(b':');
        self.push_two_digits(civil.second);
        self.as_str()
    }

    /// Format a duration as `HH:MM:SS`.
    pub fn duration(&mut self, millis: u64) -> &str {
        self.clear();
        let seconds = millis / 1000;
        let hours = seconds / 3600;
        let minutes = ((seconds % 3600) / 60) as u32;
        let secs = (seconds % 60) as u32;
        if hours < 10 {
            self.push_byte(b'0');
        }
        self.push_u64(hours);
        self.push_byte(b':');
        self.push_two_digits(minutes);
        self.push_byte(b':');
        self.push_two_digits(secs);
        self.as_str()
    }

    #[inline]
    fn push_byte(&mut self, byte: u8) {
        if self.len < N {
            self.bytes[self.len] = byte;
            self.len += 1;
        }
    }

    #[inline]
    fn push_two_digits(&mut self, value: u32) {
        let v = value.min(99) as u8;
        self.push_byte(b'0' + (v / 10));
        self.push_byte(b'0' + (v % 10));
    }

    #[inline]
    fn push_u64(&mut self, mut value: u64) {
        let mut digits = [0_u8; 20];
        let mut pos = digits.len();
        loop {
            pos -= 1;
            digits[pos] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        let slice = &digits[pos..];
        let take = slice.len().min(N.saturating_sub(self.len));
        self.bytes[self.len..self.len + take].copy_from_slice(&slice[..take]);
        self.len += take;
    }

    /// Format a finite `f64` to 1 decimal place matching `{value:.1}`
    /// (IEEE round-half-to-even), avoiding `core::fmt`/Ryu on hot render paths.
    #[inline]
    fn push_one_decimal_f64(&mut self, value: f64) {
        let abs = value.abs();
        if abs >= 1e14 {
            let _ = write!(self, "{value:.1}");
            return;
        }
        if value.is_sign_negative() {
            self.push_byte(b'-');
        }
        let tenths = (abs * 10.0).round_ties_even() as u64;
        self.push_u64(tenths / 10);
        self.push_byte(b'.');
        self.push_byte(b'0' + (tenths % 10) as u8);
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
        // Space must have empty tight bounds so it skips blitting completely.
        assert_eq!(cache.ensure(8, 13).y_bounds[0], (0, 0));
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
        assert_eq!(display_glyph_index('\u{20ac}'), Some(FALLBACK_GLYPH_INDEX));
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
    fn visible_slice_keeps_cursor_in_view() {
        assert_eq!(visible_slice_for_cursor("abcdef", 6, 24, 1), (3, 6));
        assert_eq!(visible_slice_for_cursor("abcdef", 0, 24, 1), (0, 3));
        assert_eq!(visible_slice_for_cursor("abcdef", 2, 24, 1), (0, 3));
        assert_eq!(visible_slice_for_cursor("abcdef", 4, 24, 1), (1, 4));
        assert_eq!(visible_slice_for_cursor("abc", 3, 100, 1), (0, 3));
        assert_eq!(visible_slice_for_cursor("abcdef", 6, 0, 1), (0, 0));
        assert_eq!(visible_slice_for_cursor("", 0, 5, 1), (0, 0));
        assert_eq!(visible_slice_for_cursor("aébc", 5, 16, 1), (3, 5));
        assert_eq!(visible_slice_for_cursor("abc", 3, 100, 0), (0, 0));
        for max in 0..=64 {
            let text = "host.example.com";
            for cursor in 0..=text.len() {
                let (start, end) = visible_slice_for_cursor(text, cursor, max, 1);
                assert!(start <= end && end <= text.len());
                assert!(advance(&text[start..end], 1) <= max, "max {max}");
            }
        }
    }

    #[test]
    fn text_buf_formats_without_allocation() {
        let mut buffer = TextBuf::<64>::new();
        assert_eq!(buffer.u64(0), "0");
        assert_eq!(buffer.u64(1234), "1234");
        assert_eq!(buffer.u64(u64::MAX), "18446744073709551615");
        assert_eq!(buffer.optional_u16(None), "--");
        assert_eq!(buffer.optional_u16(Some(7)), "7");
        assert_eq!(buffer.optional_one_decimal(Some(3.25)), "3.2");
        assert_eq!(buffer.one_decimal(f32::NAN), "--");
        assert_eq!(buffer.bytes(1536), "1.5 KB");
        assert_eq!(buffer.interval_ms(250), "250 ms");
        assert_eq!(buffer.interval_ms(1500), "1.5 s");
        assert_eq!(buffer.duration(3_661_000), "01:01:01");
        assert_eq!(buffer.duration(360_000_000), "100:00:00");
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

        // Fast decimal formatter must match Rust `{:.1}` across rounding edge cases.
        for &v in &[
            0.0_f32, -0.0, -0.04, -0.05, -0.06, 0.05, 0.15, 0.25, 1.15, 3.25, 3.35, 99.95, 100.0,
            12345.67, 1e16,
        ] {
            assert_eq!(buffer.one_decimal(v), format!("{v:.1}"), "value={v:?}");
        }
    }

    #[test]
    fn text_buf_overflow_is_safe() {
        let mut buffer = TextBuf::<4>::new();
        let _ = write!(buffer, "abcdef");
        assert_eq!(buffer.as_str(), "abcd");
    }
}
