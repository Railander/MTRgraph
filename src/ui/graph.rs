//! Graph lanes, shared axes, loss fills, route markers, and hover tooltip.
//!
//! The renderer consumes immutable [`Snapshot`] and [`ViewData`] values; it
//! performs no I/O and no heap allocation in the per-frame path. Loss is drawn
//! as a red fill between the surrounding successful replies, never as a
//! zero-latency sample. Route changes come
//! from `Snapshot::route_events` and are drawn as dashed vertical markers.

use crate::i18n::{self, Lang};
use crate::model::{RouteEvent, SampleAgg, Snapshot, ViewData};
use crate::stats::{nice_ceiling, nice_ceiling_tenths};
use crate::ui::Layout;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};

/// Result of one graph pass, used to clamp UI scroll state.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GraphOutcome {
    /// Clamped index of the first visible hop.
    pub(crate) hop_offset: usize,
    /// Number of hops visible in the current band layout.
    pub(crate) visible_hops: usize,
}

/// One graph sub-viewport (used for both the main graph and the zoomed graph).
#[derive(Clone, Copy, Debug)]
pub(crate) struct GraphRegion {
    pub(crate) panel: Rect,
    pub(crate) plot: Rect,
    pub(crate) data: Rect,
    pub(crate) axis: Rect,
}

/// Draw the main graph plot, time axis, zoom selection bracket, and hover overlay.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_graph(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    snapshot: &Snapshot,
    view: Option<&ViewData>,
    hop_offset: usize,
    selected_hop: Option<usize>,
    hover: Option<(i32, i32)>,
    zoom_highlight: Option<(u64, u64)>,
    lang: Lang,
) -> GraphOutcome {
    let region = GraphRegion {
        panel: layout.graph,
        plot: layout.plot,
        data: layout.data,
        axis: layout.axis,
    };
    draw_graph_region(
        canvas,
        theme,
        region,
        layout.metrics.margin,
        layout.metrics.min_band_h,
        scale,
        snapshot,
        view,
        hop_offset,
        selected_hop,
        hover,
        zoom_highlight,
        lang,
    )
}

/// Draw the bottom-right zoomed graph header and plot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_zoom_graph(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    snapshot: &Snapshot,
    view: Option<&ViewData>,
    hop_offset: usize,
    selected_hop: Option<usize>,
    hover: Option<(i32, i32)>,
    zoom_t0: u64,
    zoom_t1: u64,
    lang: Lang,
) {
    let panel = layout.zoom_graph;
    if panel.is_empty() {
        return;
    }
    // The app clears the whole canvas to the theme background first; the panel
    // does not need a second identical fill.

    // Compact zoom header bar.
    let header = layout.zoom_header;
    if !header.is_empty() {
        let s = font::ui_scale(scale);
        let pad = layout.metrics.margin;
        let line_h = font::line_height(scale) as i32;
        canvas.fill(header, theme.panel);
        canvas.hline(
            header.x,
            header.bottom().saturating_sub(1),
            header.width,
            theme.grid,
        );

        let text_y = header.y + (header.height - line_h) / 2;
        let mut x = header.x + pad;

        // "ZOOM" pill.
        let badge = i18n::ZOOM_BADGE.get(lang);
        let badge_w = font::text_width(badge, scale) as i32 + 10 * s;
        let badge_h = (line_h + 2 * s)
            .min(header.height.saturating_sub(2 * s))
            .max(1);
        let badge_rect = Rect::new(
            x,
            header.y + (header.height - badge_h) / 2,
            badge_w,
            badge_h,
        );
        canvas.fill_rounded_rect(badge_rect, 2 * s, blend(theme.accent, theme.panel, 2));
        canvas.text(x + 5 * s, text_y, badge, theme.accent, scale);
        x += badge_w + pad;

        let info_right = if !layout.zoom_reset.is_empty() {
            let r = layout.zoom_reset;
            let hovered = hover.is_some_and(|(hx, hy)| r.contains(hx, hy));
            canvas.fill_rounded_rect(
                r,
                2 * s,
                if hovered {
                    theme.row_hover
                } else {
                    theme.panel_alt
                },
            );
            canvas.outline_rounded_rect(r, 2 * s, if hovered { theme.accent } else { theme.grid });
            let label = i18n::RESET.get(lang);
            let lw = font::text_width(label, scale) as i32;
            canvas.text(
                r.x + (r.width - lw) / 2,
                r.y + (r.height - line_h) / 2,
                label,
                if hovered { theme.text } else { theme.muted },
                scale,
            );
            r.x - pad
        } else {
            header.right() - pad
        };

        let avail = (info_right - x).max(0) as u32;
        if avail > 0 {
            let mut t0_buf = TextBuf::<16>::new();
            let mut t1_buf = TextBuf::<16>::new();
            let mut info = TextBuf::<96>::new();
            let span_s = zoom_t1.saturating_sub(zoom_t0) / 1000;
            use std::fmt::Write as _;
            let t0_str = t0_buf.clock(zoom_t0);
            let t1_str = t1_buf.clock(zoom_t1);
            if span_s >= 60 {
                let _ = write!(
                    info,
                    "{t0_str} - {t1_str}  ({}m{}s)",
                    span_s / 60,
                    span_s % 60
                );
            } else {
                let _ = write!(info, "{t0_str} - {t1_str}  ({span_s}s)");
            }
            canvas.text_fit(x, text_y, info.as_str(), theme.muted, scale, avail);
        }
    }

    let region = GraphRegion {
        panel: layout.zoom_graph_body,
        plot: layout.zoom_plot,
        data: layout.zoom_data,
        axis: layout.zoom_axis,
    };
    let _ = draw_graph_region(
        canvas,
        theme,
        region,
        layout.metrics.margin,
        layout.metrics.min_band_h,
        scale,
        snapshot,
        view,
        hop_offset,
        selected_hop,
        hover,
        None,
        lang,
    );
}

/// Draw the draggable vertical and horizontal pane dividers with subtle grips.
pub(crate) fn draw_dividers(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    hover: Option<(i32, i32)>,
    dragging_v: bool,
    dragging_h: bool,
) {
    let s = font::ui_scale(scale);
    let v_hot = dragging_v || hover.is_some_and(|(x, y)| layout.hit_v_divider(x, y));
    let h_hot = dragging_h || hover.is_some_and(|(x, y)| layout.hit_h_divider(x, y));

    // Vertical divider between the main graph and the zoomed graph. At 2x the
    // graphs sit side by side below the full-width table, so the divider starts
    // at the graph's top rather than the body top.
    let vx = layout.v_divider_x;
    let hy = layout.h_divider_y;
    let v_top = layout.graph.y;
    let v_height = (layout.body.bottom() - v_top).max(0);
    if vx > 0 && v_height > 0 {
        if v_hot {
            canvas.fill_rect(
                vx - 2 * s,
                v_top,
                4 * s,
                v_height,
                blend(theme.accent, theme.background, 3),
            );
        }
        let color = if v_hot { theme.accent } else { theme.grid };
        canvas.vline(vx, v_top, v_height, color);
    }

    // Horizontal divider between the MTR table and the graph row.
    if layout.stats.width > 0 && hy > layout.stats.y && hy < layout.body.bottom() {
        if h_hot {
            canvas.fill_rect(
                layout.stats.x,
                hy - 2 * s,
                layout.stats.width,
                4 * s,
                blend(theme.accent, theme.background, 3),
            );
        }
        let color = if h_hot { theme.accent } else { theme.grid };
        canvas.hline(layout.stats.x, hy, layout.stats.width, color);
    }

    // Draw the 3-dot grip handles ON TOP of both divider highlights.
    if vx > 0 && v_height > 0 {
        let mid_y = v_top + v_height / 2;
        let grip = if v_hot { theme.text } else { theme.muted };
        for offset in [-6 * s, 0, 6 * s] {
            canvas.fill_rect(vx - s, mid_y + offset - s, 2 * s, 2 * s, grip);
        }
    }
    if layout.stats.width > 0 && hy > layout.stats.y && hy < layout.body.bottom() {
        let mid_x = layout.stats.x + layout.stats.width / 2;
        let grip = if h_hot { theme.text } else { theme.muted };
        for offset in [-6 * s, 0, 6 * s] {
            canvas.fill_rect(mid_x + offset - s, hy - s, 2 * s, 2 * s, grip);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_graph_region(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    pad: i32,
    min_band_h: i32,
    scale: u32,
    snapshot: &Snapshot,
    view: Option<&ViewData>,
    hop_offset: usize,
    selected_hop: Option<usize>,
    hover: Option<(i32, i32)>,
    zoom_highlight: Option<(u64, u64)>,
    lang: Lang,
) -> GraphOutcome {
    // The app clears the whole canvas to `theme.background` before painting;
    // repainting the graph panel here would store the same color twice.
    let hop_total = snapshot.hops.len();
    let y_max = nice_ceiling(view.map_or(10, |view| view.y_max_ms).max(1));

    if hop_total == 0 {
        draw_y_grid(canvas, theme, region, scale, y_max);
        draw_empty_state(canvas, theme, region, pad, scale, snapshot, view, lang);
        return GraphOutcome::default();
    }

    let data = region.data;
    if data.is_empty() {
        return GraphOutcome {
            hop_offset: 0,
            visible_hops: 0,
        };
    }
    let min_band = min_band_h.max(1);
    let capacity = (data.height / min_band).max(1) as usize;
    let visible = hop_total.min(capacity).max(1);
    let max_offset = hop_total.saturating_sub(visible);
    let offset = hop_offset.min(max_offset);
    let band = (data.height / visible as i32).max(1);

    let (t0, t1) = view.map_or((0, 1), |view| (view.t0_ms, view.t1_ms));
    let span = t1.saturating_sub(t0).max(1);
    let view_columns = view.map_or(data.width.max(1) as u32, |view| view.width.max(1));
    // Short unmeasured gaps (a paused probe, a scheduling stall, or a hop that
    // briefly left the route) are interpolated instead of looking like a
    // corrupt hole. The budget is 10% of the window, capped at one minute;
    // measured loss always stays a red band.
    let max_gap_px = (u64::from(view_columns) * (span / 10).min(60_000) / span)
        .max(1)
        .min(i32::MAX as u64) as i32;

    let target_index = snapshot.target_index();
    let selected_hop = selected_hop.filter(|idx| *idx < hop_total);
    let hover_lane = hover.and_then(|(x, y)| {
        if data.contains(x, y) {
            Some((((y - data.y) / band) as usize).min(visible.saturating_sub(1)))
        } else {
            None
        }
    });

    if let Some(sel_idx) = selected_hop {
        let is_target = target_index == Some(sel_idx);
        let bg = if is_target {
            theme.target_bg
        } else {
            theme.background
        };
        // The canvas clear already painted this lane's background; only the
        // target tint needs a second fill.
        if bg != theme.background {
            canvas.fill(data, bg);
        }

        let hop_max_tenths = view
            .and_then(|v| v.lanes.get(sel_idx))
            .map(|lane| {
                lane.iter()
                    .filter(|agg| agg.replies > 0)
                    .map(|agg| agg.max_tenths)
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0);
        let single_y_max = if hop_max_tenths > 0 {
            nice_ceiling_tenths(hop_max_tenths)
        } else {
            nice_ceiling(y_max.max(10))
        }
        .min(9999);

        draw_time_axis(
            canvas,
            theme,
            region,
            scale,
            t0,
            t1,
            true,
            hover_lane.is_some(),
        );
        draw_y_unit(canvas, theme, region, scale);
        draw_single_hop_y_axis(canvas, theme, region, scale, single_y_max);

        let color = if is_target {
            theme.target
        } else {
            snapshot
                .hops
                .get(sel_idx)
                .map_or(theme.accent, |hop| theme.hop_color(hop.ttl))
        };
        if let Some(lane_data) = view.and_then(|view| view.lanes.get(sel_idx)) {
            draw_lane(
                canvas,
                theme,
                data,
                lane_data,
                color,
                bg,
                single_y_max,
                true,
                scale,
                max_gap_px,
            );
        }

        draw_route_events(
            canvas,
            theme,
            region,
            scale,
            snapshot,
            t0,
            t1,
            sel_idx,
            1,
            data.height,
        );

        if let Some((zt0, zt1)) = zoom_highlight {
            draw_zoom_overlay(canvas, theme, data, t0, t1, zt0, zt1);
        }

        draw_selected_hop_badge(canvas, theme, region, scale, snapshot, sel_idx, color, lang);

        if let Some((x, y)) = hover {
            if data.contains(x, y) {
                draw_hover(
                    canvas,
                    theme,
                    region,
                    pad,
                    scale,
                    snapshot,
                    view,
                    x,
                    y,
                    sel_idx,
                    1,
                    data.height,
                    single_y_max,
                    t0,
                    t1,
                    span,
                    view_columns,
                    lang,
                );
            }
        }
    } else {
        // Multi-hop stacked bands view. The lanes below tile the whole plot,
        // so a time gridline drawn here would be covered by the lane
        // backgrounds. Skip it: the resulting pixels match the old order
        // without paying for the overdraw.
        draw_time_axis(
            canvas,
            theme,
            region,
            scale,
            t0,
            t1,
            false,
            hover_lane.is_some(),
        );
        draw_y_unit(canvas, theme, region, scale);

        let lane_divider = blend(theme.grid, theme.background, 4);
        // Paint lane fills and dividers before the axis so the Y-axis guide
        // lines are not erased by a target or hover tint. The waveform pass
        // then draws over the guides.
        for row in 0..visible {
            let index = offset + row;
            let is_target = target_index == Some(index);
            let hovered = hover_lane == Some(row);
            let bg = lane_bg(theme, is_target, hovered);
            let lane = lane_rect(data, row, visible, band);
            // The whole region was already filled with the theme background;
            // repainting an untinted, unhovered lane writes identical pixels.
            if bg != theme.background {
                canvas.fill(lane, bg);
            }
            if row > 0 {
                canvas.hline(data.x, lane.y, data.width, lane_divider);
            }
        }

        draw_y_axis(canvas, theme, region, scale, y_max, visible, band);

        for row in 0..visible {
            let index = offset + row;
            let lane = lane_rect(data, row, visible, band);
            let is_target = target_index == Some(index);
            let hovered = hover_lane == Some(row);
            let bg = lane_bg(theme, is_target, hovered);
            let color = if is_target {
                theme.target
            } else {
                snapshot
                    .hops
                    .get(index)
                    .map_or(theme.muted, |hop| theme.hop_color(hop.ttl))
            };
            if let Some(lane_data) = view.and_then(|view| view.lanes.get(index)) {
                draw_lane(
                    canvas, theme, lane, lane_data, color, bg, y_max, is_target, scale, max_gap_px,
                );
            } else {
                draw_lane_guides(canvas, theme, lane, bg, scale);
            }
        }

        draw_route_events(
            canvas, theme, region, scale, snapshot, t0, t1, offset, visible, band,
        );

        if let Some((zt0, zt1)) = zoom_highlight {
            draw_zoom_overlay(canvas, theme, data, t0, t1, zt0, zt1);
        }

        // With no selected hop the table has no focus row, so the full
        // selected-hop badge cannot represent the graph. Label every visible
        // lane with its responder instead using one uniform font height derived
        // from `band` so the remainder row matches every other lane and does
        // not add an extra glyph-atlas size.
        if let Some(badge_scale) = lane_label_scale(scale, band) {
            for row in 0..visible {
                let index = offset + row;
                let lane = lane_rect(data, row, visible, band);
                let color = if target_index == Some(index) {
                    theme.target
                } else {
                    snapshot
                        .hops
                        .get(index)
                        .map_or(theme.muted, |hop| theme.hop_color(hop.ttl))
                };
                draw_lane_hop_badge(
                    canvas,
                    theme,
                    lane,
                    scale,
                    badge_scale,
                    snapshot,
                    index,
                    color,
                );
            }
        }

        if visible < hop_total {
            draw_hops_range_pill(
                canvas,
                theme,
                region.plot,
                pad,
                scale,
                offset,
                visible,
                hop_total,
                lang,
            );
        }

        if let Some((x, y)) = hover {
            if data.contains(x, y) {
                draw_hover(
                    canvas,
                    theme,
                    region,
                    pad,
                    scale,
                    snapshot,
                    view,
                    x,
                    y,
                    offset,
                    visible,
                    band,
                    y_max,
                    t0,
                    t1,
                    span,
                    view_columns,
                    lang,
                );
            }
        }
    }

    GraphOutcome {
        hop_offset: offset,
        visible_hops: visible,
    }
}

fn lane_rect(data: Rect, row: usize, visible: usize, band: i32) -> Rect {
    let top = data.y + row as i32 * band;
    let bottom = if row + 1 == visible {
        data.bottom()
    } else {
        top + band
    };
    Rect::new(data.x, top, data.width, (bottom - top).max(0))
}

#[allow(clippy::too_many_arguments)]
fn draw_hops_range_pill(
    canvas: &mut Canvas,
    theme: &Theme,
    plot: Rect,
    pad: i32,
    scale: u32,
    offset: usize,
    visible: usize,
    hop_total: usize,
    lang: Lang,
) {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let mut indicator = TextBuf::<48>::new();
    i18n::write_hops_range(
        &mut indicator,
        lang,
        offset + 1,
        offset + visible,
        hop_total,
    );
    let text_w = font::text_width(indicator.as_str(), scale) as i32;
    let rect = Rect::new(
        plot.right() - text_w - 3 * pad,
        plot.bottom() - line_h - 2 * pad,
        text_w + 2 * pad,
        line_h + pad,
    );
    canvas.fill_rounded_rect(rect, 3 * s, theme.panel_alt);
    canvas.outline_rounded_rect(rect, 3 * s, theme.grid);
    canvas.text(
        rect.x + pad,
        rect.y + pad / 2,
        indicator.as_str(),
        theme.muted,
        scale,
    );
}

fn draw_zoom_overlay(
    canvas: &mut Canvas,
    theme: &Theme,
    data: Rect,
    t0: u64,
    t1: u64,
    zt0: u64,
    zt1: u64,
) {
    if t1 <= t0 || zt1 <= zt0 || zt1 < t0 || zt0 > t1 {
        return;
    }
    let x0 = time_to_x(zt0.clamp(t0, t1), t0, t1, data);
    let x1 = time_to_x(zt1.clamp(t0, t1), t0, t1, data);
    let left = x0.min(x1);
    let right = x0.max(x1);
    let width = (right - left).max(2).min((data.right() - left).max(0));
    if width <= 0 {
        return;
    }
    canvas.fill_rect_alpha(left, data.y, width, data.height, theme.accent, 26);
    canvas.vline(
        left,
        data.y,
        data.height,
        blend(theme.accent, theme.background, 5),
    );
    canvas.vline(
        (left + width - 1).min(data.right().saturating_sub(1)),
        data.y,
        data.height,
        blend(theme.accent, theme.background, 5),
    );
}

fn lane_bg(theme: &Theme, is_target: bool, hovered: bool) -> u32 {
    if is_target {
        if hovered {
            blend(theme.row_hover, theme.target_bg, 3)
        } else {
            theme.target_bg
        }
    } else if hovered {
        theme.row_hover
    } else {
        theme.background
    }
}

/// Whether a route event is a real route change within the currently known target route.
///
/// Initial hop discovery (`old == None`) is excluded so the start of a session does not draw a
/// starter marker. Without a target route there is no trustworthy range, so no event is shown.
pub(crate) fn route_event_in_target(snapshot: &Snapshot, event: &RouteEvent) -> bool {
    snapshot.route_len > 0
        && event.ttl > 0
        && event.ttl <= snapshot.route_len
        && event.old.is_some()
}

fn route_event_color(theme: &Theme, snapshot: &Snapshot, ttl: u8) -> u32 {
    if snapshot.target_index() == Some(usize::from(ttl.saturating_sub(1))) {
        theme.target
    } else {
        theme.hop_color(ttl)
    }
}

/// Upper bound on labelled intervals in one Y-axis column. This is a
/// readability cap, not a fit cap: eleven labels are denser than the old fixed
/// five but still read as a scale instead of a ruler. Short lanes are limited
/// by [`axis_intervals`] instead.
const MAX_AXIS_INTERVALS: i32 = 10;

/// Number of equal value intervals that fit a lane without overlapping labels.
///
/// `-1` means not even one label fits, `0` means only the maximum label fits,
/// and `n > 0` means the scale can show `0`, `y_max`, and `n - 1` interior
/// steps. The usable height reserves the lane's bottom padding, one line per
/// label, and a small gap between adjacent glyph cells.
fn axis_intervals(y_max: u16, lane_top: i32, lane_bottom: i32, scale: u32) -> i32 {
    let line_h = font::line_height(scale) as i32;
    let height = lane_bottom - lane_top;
    if height < line_h {
        return -1;
    }
    let s = font::ui_scale(scale);
    let usable = height - 4 * s;
    if usable < line_h {
        // A very short lane can still show one clamped maximum label.
        return 0;
    }
    let gap = 2 * s;
    let max_intervals = ((usable - line_h) / (line_h + gap)).max(0);
    let max_intervals = max_intervals
        .min(i32::from(y_max.max(1)))
        .min(MAX_AXIS_INTERVALS);
    // Prefer a count that divides the range exactly so the printed labels are
    // evenly spaced round millisecond values (50 -> 0,5,...,50 rather than
    // 0,2,3,5,...). The cap above is small, so this stays a short scan.
    let mut intervals = max_intervals;
    let y_max = i32::from(y_max.max(1));
    while intervals > 1 && y_max % intervals != 0 {
        intervals -= 1;
    }
    intervals
}

/// Value for label `index` of `intervals`: 0 at the baseline, `y_max` at the
/// top, and evenly rounded millisecond steps in between.
fn axis_value(y_max: u16, index: i32, intervals: i32) -> u16 {
    if index <= 0 {
        return 0;
    }
    if index >= intervals {
        return y_max;
    }
    let intervals = intervals.max(1) as u32;
    let numerator = u32::from(y_max) * index as u32 + intervals / 2;
    (numerator / intervals).min(u32::from(y_max)) as u16
}

/// Largest font height that can place at least one label line inside `height`.
///
/// The full UI font is preferred. Only very short, dense bands (for example a
/// 12-hop all-hops graph at 2x) fall back to compact digits, so every visible
/// lane still gets a scale reference without overlapping its neighbours.
fn axis_label_scale(scale: u32, height: i32) -> Option<u32> {
    let preferred = font::line_height(scale) as i32;
    let s = font::ui_scale(scale);
    if height >= preferred {
        return Some(scale);
    }
    if height <= 0 {
        return None;
    }
    let compact = (height - 2 * s).clamp(font::MIN_FONT_PX as i32, preferred);
    if compact > height {
        return None;
    }
    u32::try_from(compact).ok()
}

/// Paint the numeric millisecond scale for one lane.
///
/// The selected view passes `show_steps = true` and gets the full adaptive
/// zero-to-maximum scale. The all-hops view passes `false` and keeps one
/// maximum-value anchor per band, so repeating a full scale on every hop does
/// not crowd the plot; the cursor readout supplies values between anchors.
/// Labels are clamped inside their own band and never overlap.
#[allow(clippy::too_many_arguments)]
fn draw_y_axis_lane(
    canvas: &mut Canvas,
    theme: &Theme,
    data: Rect,
    lane: Rect,
    axis_left: i32,
    y_max: u16,
    scale: u32,
    show_steps: bool,
) {
    if data.is_empty() || lane.is_empty() {
        return;
    }
    let y_max = y_max.clamp(1, 9999);
    let Some(label_scale) = axis_label_scale(scale, lane.height) else {
        return;
    };
    let intervals = axis_intervals(y_max, lane.y, lane.bottom(), label_scale);
    if intervals < 0 {
        return;
    }
    // The all-hops view only anchors each band with its maximum value. With
    // every hop visible, repeating 0/mid/max on every lane is too busy; the
    // selected view and the cursor readout carry the detailed scale instead.
    let intervals = if show_steps { intervals } else { 0 };
    let s = font::ui_scale(scale);
    let label_s = font::ui_scale(label_scale);
    let line_h = font::line_height(label_scale) as i32;
    let plot_top = lane.y + 3 * s;
    let plot_bottom = lane.bottom() - 4 * s;
    if plot_bottom <= plot_top {
        return;
    }
    let grid_soft = blend(theme.grid, theme.background, 3);
    let mid_tick = blend(theme.grid, theme.background, 4);
    let label_bottom = (lane.bottom() - 4 * label_s - line_h).max(lane.y);
    let mut buffer = TextBuf::<24>::new();

    let mut paint = |canvas: &mut Canvas, index: i32, value: u16| {
        let y = y_for(u64::from(value), plot_top, plot_bottom, i32::from(y_max));
        if index > 0 && index < intervals {
            canvas.dotted_hline(data.x, y, data.width, 4 * s, grid_soft);
            canvas.hline(data.x - 2 * s, y, s, mid_tick);
        } else {
            canvas.hline(data.x - 3 * s, y, 2 * s, theme.grid);
        }
        let text = buffer.u64(u64::from(value));
        let text_w = font::text_width(text, label_scale) as i32;
        let label_x = (data.x - text_w - 4 * s).max(axis_left);
        let label_y = (y - line_h / 2).clamp(lane.y, label_bottom);
        canvas.text(label_x, label_y, text, theme.muted, label_scale);
    };

    if intervals == 0 {
        paint(canvas, 0, y_max);
    } else {
        for index in 0..=intervals {
            paint(canvas, index, axis_value(y_max, index, intervals));
        }
    }
}

/// Draw the shared "ms" unit once beside the time axis. Keeping it out of the
/// tick column leaves the vertical strip free for dense, non-overlapping labels.
fn draw_y_unit(canvas: &mut Canvas, theme: &Theme, region: GraphRegion, scale: u32) {
    let axis = region.axis;
    let plot = region.plot;
    let data = region.data;
    if axis.is_empty() || plot.is_empty() || data.is_empty() {
        return;
    }
    let line_h = font::line_height(scale) as i32;
    let s = font::ui_scale(scale);
    let text = "ms";
    let width = font::text_width(text, scale) as i32;
    let x = (data.x - width - 4 * s).max(plot.x);
    let y = axis.y + (axis.height - line_h).max(0) / 2;
    canvas.text(x, y, text, blend(theme.muted, theme.background, 5), scale);
}

fn draw_single_hop_y_axis(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    y_max: u16,
) {
    let plot = region.plot;
    let data = region.data;
    if plot.is_empty() || data.is_empty() {
        return;
    }
    canvas.vline(data.x - 1, data.y, data.height, theme.grid);
    draw_y_axis_lane(canvas, theme, data, data, plot.x, y_max, scale, true);
}

#[allow(clippy::too_many_arguments)]
fn draw_selected_hop_badge(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    snapshot: &Snapshot,
    index: usize,
    color: u32,
    lang: Lang,
) {
    let Some(hop) = snapshot.hops.get(index) else {
        return;
    };
    let data = region.data;
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let pad_x = 10 * s;
    let pad_y = 6 * s;
    let line_gap = 2 * s;

    use std::fmt::Write as _;
    let mut hop_buf = TextBuf::<24>::new();
    i18n::write_hop(&mut hop_buf, lang, hop.ttl);

    let mut ip_buf = TextBuf::<40>::new();
    let ip_str = if let Some(addr) = hop.addr {
        let _ = write!(ip_buf, "{addr}");
        if !hop.alternates.is_empty() {
            let _ = write!(ip_buf, " +{}", hop.alternates.len());
        }
        ip_buf.as_str()
    } else {
        "* * *"
    };

    let ptr_str = hop.name.as_deref().filter(|n| !n.is_empty());

    let mut asn_buf = TextBuf::<24>::new();
    let asn_str = hop.asn.map(|asn| {
        let _ = write!(asn_buf, "{asn}");
        asn_buf.as_str()
    });

    let mut lines: [(&str, u32); 4] = [("", 0); 4];
    let mut count = 0_usize;
    lines[count] = (hop_buf.as_str(), color);
    count += 1;
    lines[count] = (
        ip_str,
        if hop.addr.is_some() {
            theme.text
        } else {
            theme.muted
        },
    );
    count += 1;
    if let Some(ptr) = ptr_str {
        lines[count] = (ptr, theme.muted);
        count += 1;
    }
    if let Some(asn) = asn_str {
        lines[count] = (asn, theme.muted);
        count += 1;
    }

    let mut max_line_w = 0_i32;
    for &(text, _) in &lines[..count] {
        max_line_w = max_line_w.max(font::text_width(text, scale) as i32);
    }

    let max_w = (data.width - 16 * s).max(0);
    let card_w = (max_line_w + 2 * pad_x).min(max_w);
    let card_h = 2 * pad_y + (count as i32) * line_h + ((count as i32) - 1) * line_gap;
    if card_w <= 24 * s || card_h >= data.height - 8 * s {
        return;
    }

    let rect = Rect::new(data.x + 8 * s, data.y + 8 * s, card_w, card_h);
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(rect.x + 2 * s, rect.y + 2 * s, rect.width, rect.height),
        radius,
        0x0000_0000,
        56,
    );
    canvas.fill_rounded_rect(rect, radius, theme.panel);
    canvas.outline_rounded_rect(rect, radius, blend(color, theme.grid, 4));

    let inner_w = (card_w - 2 * pad_x).max(0);
    let mut y = rect.y + pad_y;
    for &(text, text_color) in &lines[..count] {
        canvas.text_fit(rect.x + pad_x, y, text, text_color, scale, inner_w as u32);
        y += line_h + line_gap;
    }
}

/// Largest text height for a one-line lane label that keeps a small inset
/// above and below. Dense bands step down to compact glyphs, matching the
/// Y-axis fallback, instead of letting labels overlap neighbouring lanes.
fn lane_label_scale(scale: u32, height: i32) -> Option<u32> {
    let s = font::ui_scale(scale);
    let preferred = font::line_height(scale) as i32;
    let available = height - 2 * s;
    if available < font::MIN_FONT_PX as i32 {
        return None;
    }
    if available >= preferred {
        Some(scale)
    } else {
        u32::try_from(available).ok()
    }
}

/// One-line identity label for a lane in the all-hops (no selection) view.
///
/// The selected-hop badge can afford the hop number, address, PTR, and ASN;
/// a stacked band usually cannot. This draws only the responder address (or
/// the usual `* * *` placeholder) in the lane's own color, so each waveform
/// stays identifiable without covering the whole band.
#[allow(clippy::too_many_arguments)]
fn draw_lane_hop_badge(
    canvas: &mut Canvas,
    theme: &Theme,
    lane: Rect,
    scale: u32,
    label_scale: u32,
    snapshot: &Snapshot,
    index: usize,
    color: u32,
) {
    let Some(hop) = snapshot.hops.get(index) else {
        return;
    };
    let s = font::ui_scale(scale);
    let line_h = font::line_height(label_scale) as i32;
    let pad_x = 6 * s;
    let pad_y = s;
    let card_h = line_h + 2 * pad_y;
    if card_h > lane.height {
        return;
    }

    use std::fmt::Write as _;
    let mut ip_buf = TextBuf::<40>::new();
    let text = if let Some(addr) = hop.addr {
        let _ = write!(ip_buf, "{addr}");
        ip_buf.as_str()
    } else {
        "* * *"
    };

    let max_w = (lane.width - 16 * s).max(0);
    let text_w = font::text_width(text, label_scale) as i32;
    let card_w = (text_w + 2 * pad_x).min(max_w);
    if card_w <= 2 * pad_x {
        return;
    }

    // Prefer the top-left corner but center within very short bands so the
    // card never crosses a lane divider.
    let inset_y = 4 * s;
    let y = lane.y + inset_y.min((lane.height - card_h).max(0) / 2);
    let rect = Rect::new(lane.x + 8 * s, y, card_w, card_h);
    let radius = 4 * s;
    canvas.fill_rounded_rect(rect, radius, theme.panel);
    canvas.outline_rounded_rect(rect, radius, blend(color, theme.grid, 4));
    canvas.text_fit(
        rect.x + pad_x,
        rect.y + pad_y,
        text,
        color,
        label_scale,
        (card_w - 2 * pad_x).max(0) as u32,
    );
}

fn draw_y_grid(canvas: &mut Canvas, theme: &Theme, region: GraphRegion, scale: u32, y_max: u16) {
    let plot = region.plot;
    let data = region.data;
    if plot.is_empty() || data.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let grid_soft = blend(theme.grid, theme.background, 3);
    canvas.vline(data.x - 1, data.y, data.height, theme.grid);
    let mut buffer = TextBuf::<24>::new();
    let y_max = y_max.min(9999);
    let label_h = font::line_height(scale) as i32;
    for division in [0_u32, 2, 4] {
        let value = ((u64::from(y_max) * u64::from(division) / 4) as u16).min(9999);
        let y = y_for(u64::from(value), data.y, data.bottom(), i32::from(y_max));
        canvas.dotted_hline(data.x, y, data.width, 4 * s, grid_soft);
        canvas.hline(data.x - 3 * s, y, 2 * s, theme.grid);
        let text = buffer.u64(u64::from(value));
        let text_w = font::text_width(text, scale) as i32;
        let label_y = (y - label_h / 2).clamp(plot.y, (plot.bottom() - label_h).max(plot.y));
        canvas.text(
            (data.x - text_w - 4 * s).max(plot.x),
            label_y,
            text,
            theme.muted,
            scale,
        );
    }
}

fn draw_y_axis(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    y_max: u16,
    visible: usize,
    band: i32,
) {
    let plot = region.plot;
    let data = region.data;
    if plot.is_empty() || data.is_empty() || visible == 0 {
        return;
    }
    // Crisp vertical axis spine separating the scale strip from the waveform plot.
    canvas.vline(data.x - 1, data.y, data.height, theme.grid);

    // Every visible lane is anchored by its maximum value. The selected view
    // shows the full scale; when all hops are visible, repeating every step on
    // every band is too busy. Labels are clamped inside their own band, so the
    // anchors never overlap even in a dense multi-hop plot.
    for row in 0..visible {
        let lane = lane_rect(data, row, visible, band);
        if lane.is_empty() {
            continue;
        }
        draw_y_axis_lane(canvas, theme, data, lane, plot.x, y_max, scale, false);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_time_axis(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    t0: u64,
    t1: u64,
    draw_plot_grid: bool,
    suppress_labels: bool,
) {
    let axis = region.axis;
    let data = region.data;
    if axis.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let vgrid_color = blend(theme.grid, theme.background, 2);
    canvas.hline(data.x - 1, axis.y, data.width + 1, theme.grid);
    let span = t1.saturating_sub(t0).max(1);
    let label_w = font::text_width("00:00:00", scale) as i64;
    let gap = 16 * i64::from(s);
    let max_labels = (i64::from(data.width.max(1)) / (label_w + gap)).max(1) as u64;
    let wanted = max_labels.clamp(1, 6);
    let min_step = span / wanted.max(1);
    const STEPS: [u64; 18] = [
        1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000,
        1_800_000, 3_600_000, 7_200_000, 10_800_000, 21_600_000, 43_200_000, 86_400_000,
    ];
    let step = STEPS
        .iter()
        .copied()
        .find(|step| *step >= min_step)
        .unwrap_or(86_400_000);
    let first = t0.div_ceil(step).saturating_mul(step);
    let mut buffer = TextBuf::<24>::new();
    let mut last_right = i32::MIN;
    let mut drawn = 0_u32;
    let mut tick = first;
    while tick <= t1 && drawn < 24 {
        let x = time_to_x(tick, t0, t1, data);
        // Subtle vertical time gridline through the plot area.
        if draw_plot_grid && x > data.x && x < data.right() - 1 {
            canvas.vline(x, data.y, data.height, vgrid_color);
        }
        canvas.vline(x, axis.y, 4 * s, theme.grid);
        let text = buffer.clock(tick);
        let text_w = font::text_width(text, scale) as i32;
        // Keep time labels inside the data area. A centred first label used to
        // spill into the Y-axis strip, where it could collide with the unit
        // marker; clamping at `data.x` keeps the strip exclusively vertical.
        let text_x = (x - text_w / 2).clamp(data.x, (data.right() - text_w).max(data.x));
        if !suppress_labels && text_x >= last_right + gap as i32 {
            canvas.text(text_x, axis.y + 6 * s, text, theme.muted, scale);
            last_right = text_x + text_w;
            drawn += 1;
        }
        tick = tick.saturating_add(step);
        if step == 0 {
            break;
        }
    }
    if !suppress_labels && drawn == 0 {
        let text = buffer.clock(t0);
        canvas.text_fit(
            data.x,
            axis.y + 6 * s,
            text,
            theme.muted,
            scale,
            data.width.max(1) as u32,
        );
    }
}

fn draw_lane_guides(canvas: &mut Canvas, theme: &Theme, lane: Rect, bg: u32, scale: u32) {
    let s = font::ui_scale(scale);
    let plot_top = lane.y + 3 * s;
    let plot_bottom = lane.bottom() - 4 * s;
    if plot_bottom <= plot_top {
        return;
    }
    let baseline = blend(theme.grid, bg, 3);
    canvas.hline(lane.x, plot_bottom, lane.width, baseline);
    // Intermediate value guides come from the per-lane Y-axis ticks so every
    // dotted line lines up with a printed millisecond label.
}

#[allow(clippy::too_many_arguments)]
fn draw_lane(
    canvas: &mut Canvas,
    theme: &Theme,
    lane: Rect,
    data: &[SampleAgg],
    color: u32,
    bg: u32,
    y_max: u16,
    is_target: bool,
    scale: u32,
    max_gap_px: i32,
) {
    if lane.is_empty() {
        return;
    }
    draw_lane_guides(canvas, theme, lane, bg, scale);
    if data.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let y_max_tenths = i32::from(y_max.max(1)).saturating_mul(10);
    let plot_top = lane.y + 3 * s;
    let plot_bottom = lane.bottom() - 4 * s;
    if plot_bottom <= plot_top {
        return;
    }
    let fill_color = blend(color, bg, 1);
    let range_color = blend(color, bg, 3);
    let loss_wash = blend(theme.loss, bg, 3);
    let columns = (lane.width as usize).min(data.len());
    // When samples are sparser than 1 per pixel (e.g. 5m view or zoomed 60s
    // view), adjacent ticks have empty sub-tick columns between them. Derive
    // the bridge budget from the observed sample spacing so zoomed waveforms
    // and loss bursts render continuously while real gaps stay open. The
    // caller's time-bounded budget also covers short stalls in an otherwise
    // dense window.
    let sampled_cols = data
        .iter()
        .take(columns)
        .filter(|agg| agg.samples > 0)
        .count();
    let avg_step = if sampled_cols >= 2 {
        (columns / sampled_cols) as i32
    } else {
        1
    };
    let max_bridge = (avg_step * 2 + 2)
        .max(max_gap_px)
        .clamp(4 * s, (lane.width / 3).max(4 * s));
    let mut previous: Option<(i32, i32)> = None;
    let mut last_good_x: Option<i32> = None;
    let mut last_measured_x: Option<i32> = None;
    // Open loss run: (first loss column, column of the preceding reply).
    let mut loss_run: Option<(i32, Option<i32>)> = None;
    // Loop-invariant second-line state: accent highlight for the target or at
    // 2x, plus the over-scale warning threshold.
    let second_line = is_target || s == 2;
    let second_color = blend(color, bg, 5);
    let y_limit = u64::try_from(y_max_tenths).unwrap_or(u64::MAX);

    for (index, agg) in data.iter().take(columns).enumerate() {
        let x = lane.x + index as i32;
        if agg.samples == 0 {
            // Sub-tick columns are empty, not lost; keep a short loss run open
            // so the fill spans the whole interval between arriving packets.
            // A gap longer than the bridge budget is a real stall and closes
            // the run at the last measured column.
            if let Some((start, anchor)) = loss_run {
                if last_measured_x.is_some_and(|last| x - last > max_bridge) {
                    fill_loss_span(
                        canvas,
                        lane,
                        anchor.unwrap_or(start),
                        last_measured_x.unwrap_or(start),
                        plot_top,
                        plot_bottom,
                        loss_wash,
                    );
                    loss_run = None;
                }
            }
            continue;
        }
        if agg.replies == 0 {
            previous = None;
            if loss_run.is_none() {
                let anchor = last_good_x.filter(|good| x - *good <= max_bridge);
                loss_run = Some((x, anchor));
            }
            last_measured_x = Some(x);
            continue;
        }
        // Fill the whole interval between the surrounding successful replies,
        // then draw this reply's waveform over the shaded span.
        if let Some((start, anchor)) = loss_run.take() {
            let end_x = if last_measured_x.is_some_and(|last| x - last <= max_bridge) {
                x
            } else {
                last_measured_x.unwrap_or(start)
            };
            fill_loss_span(
                canvas,
                lane,
                anchor.unwrap_or(start),
                end_x,
                plot_top,
                plot_bottom,
                loss_wash,
            );
        }
        let avg_tenths = (agg.sum_tenths + u64::from(agg.replies) / 2) / u64::from(agg.replies);
        let y = y_for(avg_tenths, plot_top, plot_bottom, y_max_tenths);

        // Smooth area fill under the waveform, interpolating across bridged
        // sub-tick columns so the fill has no vertical picket-fence stripes.
        if let Some((px, py)) = previous {
            let dx = x - px;
            if dx > 1 && dx <= max_bridge {
                for step in 1..dx {
                    let interp_y = py + (y - py) * step / dx;
                    if plot_bottom > interp_y + 1 {
                        canvas.vline(
                            px + step,
                            interp_y + 1,
                            plot_bottom - interp_y - 1,
                            fill_color,
                        );
                    }
                }
            }
        }
        if plot_bottom > y + 1 {
            canvas.vline(x, y + 1, plot_bottom - y - 1, fill_color);
        }
        // Min-max variance envelope when aggregated over multiple samples.
        if agg.max_tenths > agg.min_tenths {
            let top = y_for(
                u64::from(agg.max_tenths),
                plot_top,
                plot_bottom,
                y_max_tenths,
            );
            let bottom = y_for(
                u64::from(agg.min_tenths),
                plot_top,
                plot_bottom,
                y_max_tenths,
            );
            canvas.vline(x, top, (bottom - top).max(1), range_color);
        }
        if let Some((previous_x, previous_y)) = previous {
            if x - previous_x <= max_bridge {
                // One-pixel horizontal steps with at most a one-row rise are
                // exactly the AA line's single endpoint pixel; skip the
                // division/Bresenham path in the dense waveform case.
                if x == previous_x + 1 && (y - previous_y).abs() <= 1 {
                    canvas.pixel(x, y, color);
                } else {
                    canvas.aa_line(previous_x, previous_y, x, y, color);
                }
                if second_line {
                    let previous_second = (previous_y + 1).min(plot_bottom);
                    let second = (y + 1).min(plot_bottom);
                    if x == previous_x + 1 && (second - previous_second).abs() <= 1 {
                        canvas.pixel(x, second, second_color);
                    } else {
                        canvas.aa_line(previous_x, previous_second, x, second, second_color);
                    }
                }
            } else {
                canvas.pixel(x, y, color);
                if second_line {
                    canvas.pixel(x, (y + 1).min(plot_bottom), second_color);
                }
            }
        } else {
            canvas.pixel(x, y, color);
            if second_line {
                canvas.pixel(x, (y + 1).min(plot_bottom), second_color);
            }
        }
        previous = Some((x, y));
        last_good_x = Some(x);
        last_measured_x = Some(x);
        if u64::from(agg.max_tenths) > y_limit {
            let mark_w = (2 * s).min((lane.right() - x).max(0));
            canvas.fill_rect(x, plot_top, mark_w, 2 * s, theme.warning);
        }
    }
    if let Some((start, anchor)) = loss_run {
        fill_loss_span(
            canvas,
            lane,
            anchor.unwrap_or(start),
            last_measured_x.unwrap_or(start),
            plot_top,
            plot_bottom,
            loss_wash,
        );
    }
}

/// Shade a loss interval, clipped to the lane's plot area.
#[allow(clippy::too_many_arguments)]
fn fill_loss_span(
    canvas: &mut Canvas,
    lane: Rect,
    start: i32,
    end: i32,
    top: i32,
    bottom: i32,
    color: u32,
) {
    let start = start.max(lane.x);
    let end = end.min(lane.right() - 1);
    if end < start || bottom <= top {
        return;
    }
    canvas.fill_rect(start, top, end - start + 1, bottom - top, color);
}

#[allow(clippy::too_many_arguments)]
fn draw_route_events(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    snapshot: &Snapshot,
    t0: u64,
    t1: u64,
    offset: usize,
    visible: usize,
    band: i32,
) {
    let data = region.data;
    if data.is_empty() || t1 <= t0 {
        return;
    }
    const MAX_ROUTE_MARKERS: usize = 256;
    let s = font::ui_scale(scale);
    let dash = 4 * s;
    // Draw every event in range up to the cap; when there are more, the most
    // recent 256 within the visible range win rather than an arbitrary prefix.
    let in_range = snapshot
        .route_events
        .iter()
        .filter(|event| {
            route_event_in_target(snapshot, event) && event.unix_ms >= t0 && event.unix_ms <= t1
        })
        .count();
    let skip = in_range.saturating_sub(MAX_ROUTE_MARKERS);
    let mut seen = 0_usize;
    for event in snapshot.route_events.iter().filter(|event| {
        route_event_in_target(snapshot, event) && event.unix_ms >= t0 && event.unix_ms <= t1
    }) {
        if seen < skip {
            seen += 1;
            continue;
        }
        seen += 1;
        let ttl_index = usize::from(event.ttl).saturating_sub(1);
        let color = route_event_color(theme, snapshot, event.ttl);
        let x = time_to_x(event.unix_ms, t0, t1, data);
        let mut y = data.y;
        while y < data.bottom() {
            let end = (y + dash).min(data.bottom());
            canvas.vline(x, y, end - y, color);
            y += dash * 2;
        }
        canvas.hline(x.saturating_sub(s), data.y, 3 * s, color);
        if ttl_index >= offset && ttl_index < offset + visible {
            let row = ttl_index - offset;
            let lane_bottom = lane_rect(data, row, visible, band).bottom();
            canvas.fill_rect(
                x.saturating_sub(s),
                lane_bottom - 4 * s,
                3 * s,
                3 * s,
                color,
            );
        }
    }
}

/// Number of adjacent pixel columns searched when the cursor lands in a gap.
const HOVER_SAMPLE_SCAN: usize = 8;

fn column_has_samples(view: Option<&ViewData>, hop_count: usize, column: usize) -> bool {
    let Some(view) = view else {
        return false;
    };
    view.lanes
        .iter()
        .take(hop_count)
        .any(|lane| lane.get(column).is_some_and(|agg| agg.samples > 0))
}

/// Snap an empty hover column to the nearest column carrying samples.
///
/// The scan is deliberately bounded to eight columns in either direction so a
/// sparse window or a large gap still reports "no samples" honestly.
fn nearest_sample_column(
    view: Option<&ViewData>,
    hop_count: usize,
    column: usize,
    columns: u32,
) -> (usize, bool) {
    if columns == 0 {
        return (0, false);
    }
    let last = columns as usize - 1;
    let column = column.min(last);
    if column_has_samples(view, hop_count, column) {
        return (column, false);
    }
    for step in 1..=HOVER_SAMPLE_SCAN {
        if let Some(left) = column.checked_sub(step) {
            if column_has_samples(view, hop_count, left) {
                return (left, true);
            }
        }
        let right = column.saturating_add(step);
        if right <= last && column_has_samples(view, hop_count, right) {
            return (right, true);
        }
    }
    (column, false)
}

/// Draw the cursor-height latency tag in the Y-axis strip.
///
/// The tag is anchored to the horizontal crosshair, not to a sampled packet:
/// it reports the latency corresponding to the cursor's vertical position in
/// the hovered lane, with one decimal of millisecond precision. Its panel
/// covers the static tick label underneath, and its text shares the static
/// labels' right edge so the column stays visually aligned.
fn draw_hover_axis_tag(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    tenths: u32,
    cursor_y: i32,
) {
    let data = region.data;
    let plot = region.plot;
    if data.is_empty() || plot.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let mut buffer = TextBuf::<8>::new();
    let text = format_tenths(&mut buffer, tenths);
    let text_w = font::text_width(text, scale) as i32;
    let pad_x = 2 * s;
    let pad_y = 2 * s;
    let strip_w = (data.x - plot.x).max(1);
    let chip_w = (text_w + 2 * pad_x).min(strip_w);
    let chip_h = line_h + 2 * pad_y;
    let text_x = (data.x - text_w - 4 * s).max(plot.x);
    let chip_x = (text_x - pad_x).max(plot.x);
    let chip_y = (cursor_y - chip_h / 2).clamp(data.y, (data.bottom() - chip_h).max(data.y));
    let rect = Rect::new(chip_x, chip_y, chip_w, chip_h);
    canvas.fill_rounded_rect(rect, 3 * s, theme.panel);
    canvas.outline_rounded_rect(rect, 3 * s, theme.accent);
    let text_y = chip_y + (chip_h - line_h).max(0) / 2;
    canvas.text_fit(
        text_x,
        text_y,
        text,
        theme.accent,
        scale,
        (chip_w - 2 * pad_x).max(0) as u32,
    );
}

/// Draw the cursor-column time tag in the time-axis row.
///
/// It mirrors the latency tag: the panel follows the vertical crosshair and
/// shows the exact clock time at that sampled column (with `~` when the cursor
/// was snapped to a nearby sample).
fn draw_hover_time_tag(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    text: &str,
    cursor_x: i32,
) {
    let data = region.data;
    let axis = region.axis;
    if data.is_empty() || axis.is_empty() || text.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let text_w = font::text_width(text, scale) as i32;
    let pad_x = 4 * s;
    let pad_y = 2 * s;
    let chip_w = (text_w + 2 * pad_x).min(data.width.max(1));
    let chip_h = line_h + 2 * pad_y;
    let max_x = (data.right() - chip_w).max(data.x);
    let chip_x = (cursor_x - chip_w / 2).clamp(data.x, max_x);
    let chip_y = axis.y + (axis.height - chip_h).max(0) / 2;
    let rect = Rect::new(chip_x, chip_y, chip_w, chip_h);
    canvas.fill_rounded_rect(rect, 3 * s, theme.panel);
    canvas.outline_rounded_rect(rect, 3 * s, theme.accent);
    let text_x = chip_x + (chip_w - text_w).max(0) / 2;
    let text_y = chip_y + (chip_h - line_h).max(0) / 2;
    canvas.text_fit(
        text_x,
        text_y,
        text,
        theme.accent,
        scale,
        (chip_w - 2 * pad_x).max(0) as u32,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_hover(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    pad: i32,
    scale: u32,
    snapshot: &Snapshot,
    view: Option<&ViewData>,
    x: i32,
    y: i32,
    offset: usize,
    visible: usize,
    band: i32,
    y_max: u16,
    t0: u64,
    t1: u64,
    span: u64,
    view_columns: u32,
    lang: Lang,
) {
    let data = region.data;
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let canvas_w = i32::try_from(canvas.width()).unwrap_or(i32::MAX);
    let canvas_h = i32::try_from(canvas.height()).unwrap_or(i32::MAX);
    let hovered_row = (((y - data.y) / band.max(1)) as usize).min(visible.saturating_sub(1));
    let hovered_index = offset + hovered_row;
    let column = (((x - data.x) as i64 * i64::from(view_columns)) / i64::from(data.width.max(1)))
        .clamp(0, i64::from(view_columns.saturating_sub(1))) as usize;
    let (column, approximate) =
        nearest_sample_column(view, snapshot.hops.len(), column, view_columns);
    let time = t0.saturating_add(
        (u128::from(span) * column as u128 / u128::from(view_columns.max(1))) as u64,
    );

    let cross_x = data.x
        + (column as i64 * i64::from(data.width.max(1)) / i64::from(view_columns.max(1)))
            .min(i64::from(data.width.max(1) - 1)) as i32;
    // Quiet crosshair guides: the vertical and horizontal lines share one
    // muted accent so neither dominates the waveform.
    let guide = blend(theme.accent, theme.background, 3);
    canvas.vline(cross_x, data.y, data.height, guide);
    canvas.hline(data.x, y, data.width, guide);

    let hovered_agg = view
        .and_then(|view| view.lanes.get(hovered_index))
        .and_then(|lane| lane.get(column))
        .copied();

    let lane = lane_rect(data, hovered_row, visible, band);
    let lane_top = lane.y;
    let lane_bottom = lane.bottom();
    let plot_top = lane_top + 3 * s;
    let plot_bottom = lane_bottom - 4 * s;
    if hovered_row < visible && plot_bottom > plot_top {
        // The horizontal guide is a value readout, not a sample marker: map its
        // pixel row through the hovered lane's scale so it follows the cursor
        // exactly. The tooltip below still reports the sampled value at `x`.
        let cursor_tenths = tenths_for_y(
            y.clamp(plot_top, plot_bottom - 1),
            plot_top,
            plot_bottom,
            y_max,
        );
        draw_hover_axis_tag(canvas, theme, region, scale, cursor_tenths, y);
    }

    // Precision sample marker on the hovered lane's curve.
    if let Some(agg) = hovered_agg {
        if agg.replies > 0 && hovered_row < visible && plot_bottom > plot_top {
            let avg_tenths = (agg.sum_tenths + u64::from(agg.replies) / 2) / u64::from(agg.replies);
            let sample_y = y_for(
                avg_tenths,
                plot_top,
                plot_bottom,
                i32::from(y_max.max(1)).saturating_mul(10),
            );
            canvas.circle_dot(cross_x, sample_y, 3 * s, theme.accent);
            canvas.circle_dot(cross_x, sample_y, s, theme.background);
        }
    }

    let mut clock_buffer = TextBuf::<16>::new();
    let clock_text = clock_buffer.clock(time);
    let mut time_buffer = TextBuf::<20>::new();
    let time_text = if approximate {
        use std::fmt::Write as _;
        let _ = write!(time_buffer, "~{clock_text}");
        time_buffer.as_str()
    } else {
        clock_text
    };
    draw_hover_time_tag(canvas, theme, region, scale, time_text, cross_x);

    use std::fmt::Write as _;
    let mut latency_buf = TextBuf::<48>::new();
    let (latency_text, latency_color) = if let Some(agg) = hovered_agg {
        if agg.replies > 0 {
            let avg = ((agg.sum_tenths + u64::from(agg.replies) / 2) / u64::from(agg.replies))
                .min(99_999);
            let min_v = u64::from(agg.min_tenths).min(99_999);
            let max_v = u64::from(agg.max_tenths).min(99_999);
            if agg.replies == 1 || min_v == max_v {
                let _ = write!(latency_buf, "{}.{} ms", avg / 10, avg % 10);
            } else {
                i18n::write_latency_avg(&mut latency_buf, lang, min_v, max_v, avg);
            }
            (latency_buf.as_str(), theme.text)
        } else {
            ("--", theme.muted)
        }
    } else {
        ("--", theme.muted)
    };

    let mut loss_buf = TextBuf::<48>::new();
    let (loss_text, loss_color) = if let Some(agg) = hovered_agg {
        if agg.samples > 0 {
            let lost = agg.samples.saturating_sub(agg.replies);
            let pct = (f64::from(lost) * 100.0) / f64::from(agg.samples);
            i18n::write_loss(&mut loss_buf, lang, pct);
            (
                loss_buf.as_str(),
                if lost > 0 { theme.loss } else { theme.muted },
            )
        } else {
            (i18n::NO_SAMPLES.get(lang), theme.muted)
        }
    } else {
        (i18n::NO_SAMPLES.get(lang), theme.muted)
    };

    // Check if the cursor is hovering on a route-change dotted line.
    let route_hit_tol = 5 * s;
    let route_event = snapshot.route_events.iter().rev().find(|event| {
        if !route_event_in_target(snapshot, event) || event.unix_ms < t0 || event.unix_ms > t1 {
            return false;
        }
        let ex = time_to_x(event.unix_ms, t0, t1, data);
        (x - ex).abs() <= route_hit_tol
    });
    let mut route_hop_buf = TextBuf::<8>::new();
    let mut route_ip_buf = TextBuf::<64>::new();
    let route_info = route_event.map(|ev| {
        let _ = write!(route_hop_buf, "{}", ev.ttl);
        match ev.old {
            Some(addr) => {
                let _ = write!(route_ip_buf, "{addr}");
            }
            None => {
                let _ = write!(route_ip_buf, "*");
            }
        }
        let _ = write!(route_ip_buf, " -> ");
        match ev.new {
            Some(addr) => {
                let _ = write!(route_ip_buf, "{addr}");
            }
            None => {
                let _ = write!(route_ip_buf, "*");
            }
        }
        let hop_col = route_event_color(theme, snapshot, ev.ttl);
        (route_hop_buf.as_str(), route_ip_buf.as_str(), hop_col)
    });

    let pad_x = 10 * s;
    let pad_y = 7 * s;
    let line_gap = 2 * s;
    let mut content_w = font::text_width(time_text, scale) as i32;
    content_w = content_w.max(font::text_width(latency_text, scale) as i32);
    content_w = content_w.max(font::text_width(loss_text, scale) as i32);
    if let Some((hop_s, ip_s, _)) = route_info {
        let rw =
            font::text_width(hop_s, scale) as i32 + 8 * s + font::text_width(ip_s, scale) as i32;
        content_w = content_w.max(rw);
    }

    let box_w = (content_w + 2 * pad_x).min(canvas_w - 2 * pad).max(96 * s);
    let extra_route_h = if route_info.is_some() {
        line_h + 8 * s
    } else {
        0
    };
    let box_h = 2 * pad_y + 3 * line_h + 2 * line_gap + extra_route_h;
    let mut box_x = x + 14 * s;
    if box_x + box_w > canvas_w - pad {
        box_x = x - box_w - 14 * s;
    }
    let graph_left = region.data.x;
    let graph_right = region.panel.right() - pad;
    let (min_x, max_x) = if graph_right - graph_left >= box_w {
        (graph_left, graph_right - box_w)
    } else {
        (pad, (canvas_w - box_w - pad).max(pad))
    };
    let box_x = box_x.clamp(min_x, max_x.max(min_x));
    let mut box_y = y + 14 * s;
    if box_y + box_h > canvas_h - pad {
        box_y = y - box_h - 14 * s;
    }
    let box_y = box_y.clamp(pad, (canvas_h - box_h - pad).max(pad));
    let tooltip = Rect::new(box_x, box_y, box_w, box_h);
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(tooltip.x + 2 * s, tooltip.y + 3 * s, box_w, box_h),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(tooltip, radius, theme.panel);
    canvas.outline_rounded_rect(tooltip, radius, theme.grid);

    let inner_w = (box_w - 2 * pad_x).max(0) as u32;
    let mut ty = tooltip.y + pad_y;
    canvas.text_fit(
        tooltip.x + pad_x,
        ty,
        time_text,
        theme.muted,
        scale,
        inner_w,
    );
    ty += line_h + line_gap;
    canvas.text_fit(
        tooltip.x + pad_x,
        ty,
        latency_text,
        latency_color,
        scale,
        inner_w,
    );
    ty += line_h + line_gap;
    canvas.text_fit(tooltip.x + pad_x, ty, loss_text, loss_color, scale, inner_w);

    if let Some((hop_s, ip_s, hop_col)) = route_info {
        ty += line_h + 4 * s;
        canvas.hline(
            tooltip.x + pad_x,
            ty,
            (box_w - 2 * pad_x).max(0),
            theme.grid,
        );
        ty += 4 * s;
        let hop_w = font::text_width(hop_s, scale) as i32;
        canvas.text(tooltip.x + pad_x, ty, hop_s, hop_col, scale);
        let ip_x = tooltip.x + pad_x + hop_w + 8 * s;
        let ip_room = (tooltip.right() - pad_x - ip_x).max(0) as u32;
        canvas.text_fit(ip_x, ty, ip_s, theme.route, scale, ip_room);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_empty_state(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    pad: i32,
    scale: u32,
    snapshot: &Snapshot,
    view: Option<&ViewData>,
    lang: Lang,
) {
    let plot = region.plot;
    if plot.is_empty() {
        return;
    }
    let line_h = font::line_height(scale) as i32;
    let mut title = TextBuf::<160>::new();
    let mut title_color = theme.muted;
    use std::fmt::Write as _;
    let resolving =
        snapshot.resolved.is_none() || snapshot.state == crate::model::RunState::Resolving;
    if snapshot.state == crate::model::RunState::Replay {
        let _ = title.write_str(i18n::REPLAY_EMPTY.get(lang));
    } else if snapshot.state == crate::model::RunState::Stopped {
        let _ = title.write_str(i18n::MONITORING_STOPPED.get(lang));
    } else if resolving {
        let target = if snapshot.target.is_empty() {
            i18n::TARGET_PLACEHOLDER.get(lang)
        } else {
            snapshot.target.as_str()
        };
        i18n::write_resolving(&mut title, lang, target);
        title_color = theme.accent;
    } else if snapshot.route_len == 0 {
        if snapshot.ticks == 0 {
            let _ = title.write_str(i18n::TRACING_ROUTE.get(lang));
        } else {
            let _ = title.write_str(i18n::NO_TARGET_ROUTE.get(lang));
        }
        title_color = theme.warning;
    } else if snapshot.ticks == 0 || view.is_none() {
        let _ = title.write_str(i18n::WAITING_FIRST_REPLY.get(lang));
    } else {
        let _ = title.write_str(i18n::NO_SAMPLES_RANGE.get(lang));
    }
    let available = (plot.width - 2 * pad).max(0);
    let text_w = font::text_width(title.as_str(), scale) as i32;
    let x = plot.x + (plot.width - text_w.min(available)) / 2;
    let y = plot.y + (plot.height - line_h) / 2;
    canvas.text_fit(x, y, title.as_str(), title_color, scale, available as u32);

    let mut detail_y = y + line_h + pad;
    let mut draw_detail = |text: &str, color: u32, detail_y: &mut i32| {
        if *detail_y + line_h <= plot.bottom() - pad {
            canvas.text_fit(
                plot.x + pad,
                *detail_y,
                text,
                color,
                scale,
                available as u32,
            );
            *detail_y += line_h + pad;
        }
    };

    let mut transport = TextBuf::<96>::new();
    if !snapshot.transport.is_empty() {
        i18n::write_transport(&mut transport, lang, &snapshot.transport);
        draw_detail(transport.as_str(), theme.muted, &mut detail_y);
    }
    if let Some(ip) = snapshot.resolved {
        let mut address = TextBuf::<32>::new();
        let _ = write!(address, "{ip}");
        draw_detail(
            address.as_str(),
            if resolving { theme.accent } else { theme.muted },
            &mut detail_y,
        );
    }
    if let Some(error) = snapshot.resolution_error.as_deref() {
        let mut line = TextBuf::<192>::new();
        if snapshot.state == crate::model::RunState::Stopped {
            i18n::write_error(&mut line, lang, error);
        } else {
            i18n::write_error_retry(&mut line, lang, error);
        }
        draw_detail(line.as_str(), theme.loss, &mut detail_y);
    }
}

/// Tenths of a millisecond represented by a vertical position inside one lane.
///
/// This is the inverse of [`y_for`], used by the cursor-height readout. The
/// position is clamped to the plot and rounded to the nearest tenth so the
/// label agrees with the printed scale.
fn tenths_for_y(y: i32, top: i32, bottom: i32, y_max: u16) -> u32 {
    let span = (i64::from(bottom) - 1 - i64::from(top)).max(1) as u64;
    let max = u64::from(y_max.max(1)) * 10;
    let offset = (i64::from(bottom) - 1 - i64::from(y)).clamp(0, span as i64) as u64;
    let value = (offset * max + span / 2) / span;
    value.min(max) as u32
}

/// Format tenths as `12.3`. The cursor tag is deliberately capped at
/// `999.9 ms` (three digits plus one decimal) for the default timeout design;
/// values beyond that range are shown as `>999` so the label cannot grow wider.
fn format_tenths(buffer: &mut TextBuf<8>, tenths: u32) -> &str {
    use std::fmt::Write as _;
    buffer.clear();
    if tenths > 9999 {
        let _ = write!(buffer, ">999");
    } else {
        let _ = write!(buffer, "{}.{}", tenths / 10, tenths % 10);
    }
    buffer.as_str()
}

fn y_for(value: u64, top: i32, bottom: i32, y_max: i32) -> i32 {
    let max = y_max.max(1);
    let height = (bottom - top).max(1);
    // Every real plot value is at most a few thousand milliseconds and every
    // lane is a few hundred pixels tall, so the product stays inside `u32`.
    // Fall back to the original `i64` formula when a hostile rectangle or
    // scale would overflow.
    if value <= max as u64 {
        if let (Ok(value32), Ok(height32)) = (u32::try_from(value), u32::try_from(height)) {
            if let Some(product) = value32.checked_mul(height32) {
                let offset = product / max as u32;
                let y = i64::from(bottom) - 1 - i64::from(offset);
                return y.clamp(i64::from(top), i64::from(bottom)) as i32;
            }
        }
    }
    let height = i64::from(height);
    let max = i64::from(max);
    let value = i64::try_from(value).unwrap_or(i64::MAX).min(max);
    let offset = value.saturating_mul(height) / max;
    (i64::from(bottom) - 1 - offset).clamp(i64::from(top), i64::from(bottom)) as i32
}

fn time_to_x(time: u64, t0: u64, t1: u64, data: Rect) -> i32 {
    let span = t1.saturating_sub(t0).max(1);
    let width = data.width.max(1) as u128;
    let offset = u128::from(time.saturating_sub(t0));
    let x = u128::from(data.x.max(0) as u64) + offset.saturating_mul(width) / u128::from(span);
    i32::try_from(x).unwrap_or(i32::MAX).min(data.right() - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(agg: &mut SampleAgg) {
        agg.push(Some(100));
    }

    #[test]
    fn axis_intervals_follow_the_lane_height() {
        // A 12 px band cannot hold a 13 px glyph line; 13 px fits one label.
        assert_eq!(axis_intervals(50, 0, 12, 1), -1);
        assert_eq!(axis_intervals(50, 0, 13, 1), 0);
        assert_eq!(axis_intervals(50, 0, 19, 1), 0);
        // 48 px bands fit max / mid / zero without overlapping.
        assert_eq!(axis_intervals(50, 0, 48, 1), 2);
        // Tall plots use the dense but readable cap, bounded by the value range.
        assert_eq!(axis_intervals(50, 0, 575, 1), 10);
        assert_eq!(axis_intervals(10, 0, 575, 1), 10);
        // At 2x the line height doubles, so fewer intervals fit.
        assert_eq!(axis_intervals(50, 0, 48, 2), 0);
        assert_eq!(axis_intervals(50, 0, 128, 2), 2);
    }

    #[test]
    fn axis_values_cover_the_full_range_without_duplicates() {
        for (y_max, intervals) in [(10_u16, 10_i32), (25, 2), (50, 32), (5000, 32)] {
            let mut previous = None;
            for index in 0..=intervals {
                let value = axis_value(y_max, index, intervals);
                assert!(value <= y_max);
                assert!(
                    previous.is_none_or(|prior| value > prior),
                    "values must strictly increase: {y_max} ms over {intervals} intervals"
                );
                previous = Some(value);
            }
            assert_eq!(axis_value(y_max, 0, intervals), 0);
            assert_eq!(axis_value(y_max, intervals, intervals), y_max);
        }
    }

    #[test]
    fn short_lanes_fall_back_to_compact_axis_digits() {
        assert_eq!(axis_label_scale(1, 13), Some(1));
        assert_eq!(axis_label_scale(1, 12), Some(10));
        assert_eq!(axis_label_scale(2, 27), Some(2));
        assert_eq!(axis_label_scale(2, 20), Some(16));
        assert_eq!(axis_label_scale(1, 4), None);
        assert_eq!(axis_label_scale(1, 0), None);
    }

    #[test]
    fn lane_labels_shrink_to_fit_short_bands() {
        // Full text when a normal line plus its inset fits, compact glyphs on
        // dense bands, and nothing when even the minimum font would overlap.
        assert_eq!(lane_label_scale(1, 56), Some(1));
        assert_eq!(lane_label_scale(1, 16), Some(1));
        assert_eq!(lane_label_scale(1, 14), Some(12));
        assert_eq!(lane_label_scale(1, 12), Some(10));
        assert_eq!(lane_label_scale(1, 9), None);
        assert_eq!(lane_label_scale(2, 30), Some(2));
        assert_eq!(lane_label_scale(2, 24), Some(20));
        assert_eq!(lane_label_scale(2, 12), Some(8));
        assert_eq!(lane_label_scale(2, 10), None);
    }

    #[test]
    fn compact_lane_labels_stay_inside_a_minimum_band() {
        let theme = crate::ui::theme::DARK;
        let lane = Rect::new(0, 0, 200, 12);
        let mut snapshot = Snapshot::empty();
        snapshot.hops.push(crate::model::HopSnapshot {
            ttl: 1,
            addr: Some("192.0.2.1".parse().expect("test IPv4")),
            ..crate::model::HopSnapshot::empty(1)
        });
        let mut canvas = Canvas::new(200, 12);
        canvas.clear(theme.background);
        let badge_scale = lane_label_scale(1, lane.height).expect("fits 12px band");
        draw_lane_hop_badge(
            &mut canvas,
            &theme,
            lane,
            1,
            badge_scale,
            &snapshot,
            0,
            theme.hop_color(1),
        );
        assert_eq!(
            canvas.get_pixel(20, 0),
            Some(blend(theme.hop_color(1), theme.grid, 4)),
            "the compact label starts at the lane's top edge"
        );
        assert_eq!(
            canvas.get_pixel(20, 11),
            Some(blend(theme.hop_color(1), theme.grid, 4)),
            "the compact label ends at the lane's bottom edge"
        );
    }

    #[test]
    fn hover_axis_tag_tracks_the_cursor_row() {
        let theme = crate::ui::theme::DARK;
        let plot = Rect::new(0, 0, 100, 120);
        let data = Rect::new(38, 0, 62, 120);
        let region = GraphRegion {
            panel: plot,
            plot,
            data,
            axis: Rect::new(0, 120, 100, 24),
        };
        let mut canvas = Canvas::new(100, 144);
        canvas.clear(theme.background);
        draw_hover_axis_tag(&mut canvas, &theme, region, 1, 423, 60);
        let accent =
            (0..data.x).any(|x| (40..80).any(|y| canvas.get_pixel(x, y) == Some(theme.accent)));
        assert!(
            accent,
            "cursor tag should draw an accent value in the strip"
        );
    }

    #[test]
    fn hover_time_tag_draws_in_the_axis_row() {
        let theme = crate::ui::theme::DARK;
        let plot = Rect::new(0, 0, 300, 120);
        let data = Rect::new(46, 0, 254, 120);
        let axis = Rect::new(0, 120, 300, 24);
        let region = GraphRegion {
            panel: plot,
            plot,
            data,
            axis,
        };
        let mut canvas = Canvas::new(300, 144);
        canvas.clear(theme.background);
        draw_hover_time_tag(&mut canvas, &theme, region, 1, "12:34:56", 150);
        let accent = (data.x..data.right())
            .any(|x| (axis.y..axis.bottom()).any(|y| canvas.get_pixel(x, y) == Some(theme.accent)));
        assert!(
            accent,
            "cursor time tag should draw an accent value in the axis row"
        );
    }

    #[test]
    fn every_visible_lane_gets_its_own_y_axis_labels() {
        let theme = crate::ui::theme::DARK;
        let plot = Rect::new(0, 0, 100, 300);
        let data = Rect::new(38, 0, 62, 300);
        let region = GraphRegion {
            panel: plot,
            plot,
            data,
            axis: Rect::new(0, 300, 100, 24),
        };
        let mut canvas = Canvas::new(100, 324);
        canvas.clear(theme.background);
        draw_y_axis(&mut canvas, &theme, region, 1, 50, 6, 50);
        for row in 0..6 {
            let top = row * 50;
            let bottom = top + 50;
            let labelled = (top..bottom)
                .any(|y| (0..data.x).any(|x| canvas.get_pixel(x, y) == Some(theme.muted)));
            assert!(labelled, "lane {row} has no millisecond label");
        }
    }

    #[test]
    fn short_two_x_lanes_still_get_compact_labels() {
        let theme = crate::ui::theme::DARK;
        let plot = Rect::new(0, 0, 120, 120);
        let data = Rect::new(64, 0, 56, 120);
        let region = GraphRegion {
            panel: plot,
            plot,
            data,
            axis: Rect::new(0, 120, 120, 48),
        };
        let mut canvas = Canvas::new(120, 168);
        canvas.clear(theme.background);
        draw_y_axis(&mut canvas, &theme, region, 2, 50, 6, 20);
        for row in 0..6 {
            let top = row * 20;
            let bottom = top + 20;
            let labelled = (top..bottom)
                .any(|y| (0..data.x).any(|x| canvas.get_pixel(x, y) == Some(theme.muted)));
            assert!(labelled, "compact lane {row} has no millisecond label");
        }
    }

    #[test]
    fn hover_snaps_to_the_nearest_sample_within_eight_columns() {
        // 300 sampled columns out of 520 matches a 5 minute view at 1 s ticks.
        let width = 520_usize;
        let mut lanes = vec![vec![SampleAgg::default(); width]; 12];
        for lane in &mut lanes {
            for agg in lane.iter_mut().take(300) {
                sample(agg);
            }
        }
        let view = ViewData {
            t0_ms: 0,
            t1_ms: 520,
            width: width as u32,
            y_max_ms: 20,
            lanes,
        };
        assert_eq!(
            nearest_sample_column(Some(&view), 12, 305, 520),
            (299, true)
        );
        assert_eq!(
            nearest_sample_column(Some(&view), 12, 300, 520),
            (299, true)
        );
        assert_eq!(
            nearest_sample_column(Some(&view), 12, 100, 520),
            (100, false)
        );
        assert_eq!(
            nearest_sample_column(Some(&view), 12, 400, 520),
            (400, false),
            "a distant gap is not silently snapped"
        );
        assert_eq!(nearest_sample_column(None, 12, 40, 520), (40, false));
    }

    #[test]
    fn loss_is_filled_between_the_surrounding_replies() {
        let theme = crate::ui::theme::DARK;
        let lane = Rect::new(0, 0, 100, 60);
        let y_max: u16 = 20;
        let plot_top = lane.y + 3;
        let loss = blend(theme.loss, theme.background, 3);
        let mut data = vec![SampleAgg::default(); 20];
        for (index, agg) in data.iter_mut().enumerate() {
            if index == 10 {
                agg.push(None);
            } else {
                sample(agg);
            }
        }
        let mut canvas = Canvas::new(100, 60);
        canvas.clear(theme.background);
        draw_lane(
            &mut canvas,
            &theme,
            lane,
            &data,
            theme.hop_colors[0],
            theme.background,
            y_max,
            false,
            1,
            5,
        );
        for x in 9..=11 {
            assert_eq!(
                canvas.get_pixel(x, plot_top + 1),
                Some(loss),
                "loss fill between replies at column {x}"
            );
        }
        assert_eq!(
            canvas.get_pixel(8, plot_top + 1),
            Some(theme.background),
            "the fill stops at the preceding reply"
        );
        assert_eq!(
            canvas.get_pixel(12, plot_top + 1),
            Some(theme.background),
            "the fill stops at the following reply"
        );
        assert_eq!(
            canvas.get_pixel(10, lane.bottom() - 3),
            Some(theme.background),
            "no 1px loss bar is painted below the fill"
        );

        // Sparse views leave empty pixel columns between probes. The fill must
        // cover those sub-tick columns between the arriving packets.
        let mut sparse = vec![SampleAgg::default(); 30];
        for index in [2_usize, 10, 18] {
            if index == 10 {
                sparse[index].push(None);
            } else {
                sample(&mut sparse[index]);
            }
        }
        let mut canvas = Canvas::new(100, 60);
        canvas.clear(theme.background);
        draw_lane(
            &mut canvas,
            &theme,
            lane,
            &sparse,
            theme.hop_colors[0],
            theme.background,
            y_max,
            false,
            1,
            20,
        );
        for x in [3, 6, 10, 14, 17] {
            assert_eq!(
                canvas.get_pixel(x, plot_top + 1),
                Some(loss),
                "sparse loss fill covers sub-tick column {x}"
            );
        }
        assert_eq!(
            canvas.get_pixel(2, plot_top + 1),
            Some(loss),
            "the fill starts at the preceding arriving packet"
        );
        assert_eq!(
            canvas.get_pixel(18, plot_top + 1),
            Some(loss),
            "the fill reaches the following arriving packet"
        );
        assert_eq!(
            canvas.get_pixel(19, plot_top + 1),
            Some(theme.background),
            "the fill stops after the following packet"
        );
    }

    #[test]
    fn short_unmeasured_gaps_are_bridged_and_long_gaps_stay_open() {
        let theme = crate::ui::theme::DARK;
        let lane = Rect::new(0, 0, 100, 60);
        let y_max: u16 = 20;
        let plot_top = lane.y + 3;
        let plot_bottom = lane.bottom() - 4;
        let y = y_for(100, plot_top, plot_bottom, i32::from(y_max) * 10);
        let fill = blend(theme.hop_colors[0], theme.background, 1);

        let mut short = vec![SampleAgg::default(); 100];
        for (index, agg) in short.iter_mut().enumerate() {
            if !(40..50).contains(&index) {
                sample(agg);
            }
        }
        let mut canvas = Canvas::new(100, 60);
        canvas.clear(theme.background);
        draw_lane(
            &mut canvas,
            &theme,
            lane,
            &short,
            theme.hop_colors[0],
            theme.background,
            y_max,
            false,
            13,
            20,
        );
        assert_eq!(
            canvas.get_pixel(45, y + 2),
            Some(fill),
            "a short unmeasured gap is interpolated"
        );

        let mut long = vec![SampleAgg::default(); 100];
        for (index, agg) in long.iter_mut().enumerate() {
            if !(40..60).contains(&index) {
                sample(agg);
            }
        }
        let mut canvas = Canvas::new(100, 60);
        canvas.clear(theme.background);
        draw_lane(
            &mut canvas,
            &theme,
            lane,
            &long,
            theme.hop_colors[0],
            theme.background,
            y_max,
            false,
            13,
            5,
        );
        assert_eq!(
            canvas.get_pixel(50, y + 2),
            Some(theme.background),
            "a gap beyond the time budget stays open"
        );
    }

    fn y_for_reference(value: u64, top: i32, bottom: i32, y_max: i32) -> i32 {
        let height = (bottom - top).max(1) as i64;
        let max = i64::from(y_max.max(1));
        let value = i64::try_from(value).unwrap_or(i64::MAX).min(max);
        let offset = value.saturating_mul(height) / max;
        (i64::from(bottom) - 1 - offset).clamp(i64::from(top), i64::from(bottom)) as i32
    }

    #[test]
    fn y_for_fast_path_matches_the_reference_formula() {
        let bounds = [
            (100, 700, 100),
            (5, 6, 10),
            (0, 100_000, 9_999),
            (-1_000_000, 1_000_000, 9_999),
            (10, 1_000_010, 2_000_000_000),
        ];
        for (top, bottom, y_max) in bounds {
            let max = i64::from(y_max.max(1));
            let values = [
                0,
                1,
                (max / 2) as u64,
                y_max.max(0) as u64,
                y_max.max(0) as u64 + 1,
                u64::MAX,
            ];
            for value in values {
                assert_eq!(
                    y_for(value, top, bottom, y_max),
                    y_for_reference(value, top, bottom, y_max),
                    "value={value} top={top} bottom={bottom} y_max={y_max}"
                );
            }
        }
    }

    #[test]
    fn cursor_height_maps_back_to_tenths_of_a_millisecond() {
        for (top, bottom, y_max) in [(0, 1000, 50_u16), (3, 4000, 25), (0, 10_000, 999)] {
            for value in [0, 1, y_max / 2, y_max - 1, y_max] {
                let y = y_for(u64::from(value), top, bottom, i32::from(y_max));
                let back = tenths_for_y(y, top, bottom, y_max);
                assert!(
                    back.abs_diff(u32::from(value) * 10) <= 1,
                    "top={top} bottom={bottom} max={y_max}: {value} -> y={y} -> {back}"
                );
            }
        }
        assert_eq!(tenths_for_y(0, 0, 1000, 50), 500, "top is the maximum");
        assert_eq!(tenths_for_y(999, 0, 1000, 50), 0, "baseline is zero");
        assert_eq!(tenths_for_y(1000, 0, 1000, 50), 0, "below clamps");
        assert_eq!(tenths_for_y(-10, 0, 1000, 50), 500, "above clamps");
    }

    #[test]
    fn cursor_latency_text_has_one_decimal_and_three_digit_cap() {
        let mut buffer = TextBuf::<8>::new();
        assert_eq!(format_tenths(&mut buffer, 0), "0.0");
        assert_eq!(format_tenths(&mut buffer, 5), "0.5");
        assert_eq!(format_tenths(&mut buffer, 423), "42.3");
        assert_eq!(format_tenths(&mut buffer, 9999), "999.9");
        assert_eq!(
            format_tenths(&mut buffer, 10_000),
            ">999",
            "values beyond the default timeout range stay four cells wide"
        );
    }

    #[test]
    fn route_events_are_bounded_by_the_current_target() {
        let mut snapshot = Snapshot::empty();
        snapshot.route_len = 12;
        let event = |ttl, old| RouteEvent {
            unix_ms: 0,
            ttl,
            old,
            new: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2))),
        };
        let prev = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1)));
        assert!(route_event_in_target(&snapshot, &event(12, prev)));
        assert!(!route_event_in_target(&snapshot, &event(12, None)));
        assert!(!route_event_in_target(&snapshot, &event(13, prev)));
        assert!(!route_event_in_target(&snapshot, &event(0, prev)));
        snapshot.route_len = 0;
        assert!(!route_event_in_target(&snapshot, &event(1, prev)));
    }

    #[test]
    fn fractional_tenth_ms_samples_plot_at_distinct_rows() {
        let top = 10;
        let bottom = 210;
        let y_max_tenths = 100; // 10.0 ms scale across 200 px (2 px per 0.1 ms)
        let y_zero = y_for(0, top, bottom, y_max_tenths);
        let y_04 = y_for(4, top, bottom, y_max_tenths);
        let y_09 = y_for(9, top, bottom, y_max_tenths);
        let y_10 = y_for(10, top, bottom, y_max_tenths);
        assert!(y_zero > y_04, "0.4 ms must plot higher than 0.0 ms");
        assert!(y_04 > y_09, "0.9 ms must plot higher than 0.4 ms");
        assert!(y_09 > y_10, "1.0 ms must plot higher than 0.9 ms");
    }
}
