//! Graph lanes, shared axes, loss fills, route markers, and hover tooltip.
//!
//! The renderer consumes immutable [`Snapshot`] and [`ViewData`] values; it
//! performs no I/O and no heap allocation in the per-frame path. Loss is drawn
//! as a red fill between the surrounding successful replies, never as a
//! zero-latency sample. Route changes come from `Snapshot::route_events` and
//! are drawn as dashed vertical markers.

mod axes;
mod hover;
#[cfg(test)]
mod tests;
mod waveform;

use crate::i18n::{self, Lang};
use crate::model::{RouteEvent, Snapshot, ViewData};
use crate::stats::{nice_ceiling, nice_ceiling_tenths};
use crate::ui::Layout;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};

use axes::{
    draw_lane_hop_badge, draw_selected_hop_badge, draw_single_hop_y_axis, draw_time_axis,
    draw_y_axis, draw_y_grid, draw_y_unit, lane_label_scale,
};
use hover::draw_hover;
use waveform::{draw_lane, draw_lane_guides, draw_route_events};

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
            if span_s >= 86_400 {
                let days = span_s / 86_400;
                let hours = (span_s % 86_400) / 3_600;
                let _ = write!(info, "{t0_str} - {t1_str}  ({days}d {hours}h)");
            } else if span_s >= 3_600 {
                let hours = span_s / 3_600;
                let mins = (span_s % 3_600) / 60;
                let _ = write!(info, "{t0_str} - {t1_str}  ({hours}h {mins}m)");
            } else if span_s >= 60 {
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
        let bg = theme.background;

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

        draw_time_axis(canvas, theme, region, scale, t0, t1, true);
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
                    Some(sel_idx),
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
        draw_time_axis(canvas, theme, region, scale, t0, t1, false);
        draw_y_unit(canvas, theme, region, scale);

        let lane_divider = blend(theme.grid, theme.background, 4);
        for row in 0..visible {
            let hovered = hover_lane == Some(row);
            let bg = lane_bg(theme, hovered);
            let lane = lane_rect(data, row, visible, band);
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
            let bg = lane_bg(theme, hovered);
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
                    None,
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

pub(super) fn lane_rect(data: Rect, row: usize, visible: usize, band: i32) -> Rect {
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

fn lane_bg(theme: &Theme, hovered: bool) -> u32 {
    if hovered {
        theme.row_hover
    } else {
        theme.background
    }
}

/// Whether a route event is a real route change within the currently known target route.
pub(crate) fn route_event_in_target(snapshot: &Snapshot, event: &RouteEvent) -> bool {
    snapshot.route_len > 0
        && event.ttl > 0
        && event.ttl <= snapshot.route_len
        && event.old.is_some()
}

pub(super) fn route_event_color(theme: &Theme, snapshot: &Snapshot, ttl: u8) -> u32 {
    if snapshot.target_index() == Some(usize::from(ttl.saturating_sub(1))) {
        theme.target
    } else {
        theme.hop_color(ttl)
    }
}

/// Binary-search slice of `snapshot.route_events` whose timestamps lie in `[t0, t1]`.
pub(super) fn route_events_in_window(snapshot: &Snapshot, t0: u64, t1: u64) -> &[RouteEvent] {
    let events = &*snapshot.route_events;
    let start = events.partition_point(|e| e.unix_ms < t0);
    let end = events[start..].partition_point(|e| e.unix_ms <= t1) + start;
    &events[start..end]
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
    if snapshot.state == crate::model::RunState::Stopped {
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
        i18n::write_transport(&mut transport, lang, snapshot.transport);
        draw_detail(transport.as_str(), theme.muted, &mut detail_y);
    }
    if let Some(ip) = snapshot.resolved {
        let mut address = TextBuf::<48>::new();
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
pub(super) fn tenths_for_y(y: i32, top: i32, bottom: i32, y_max: u16) -> u32 {
    let span = (i64::from(bottom) - 1 - i64::from(top)).max(1) as u64;
    let max = u64::from(y_max.max(1)) * 10;
    let offset = (i64::from(bottom) - 1 - i64::from(y)).clamp(0, span as i64) as u64;
    let value = (offset * max + span / 2) / span;
    value.min(max) as u32
}

/// Format tenths as `12.3`, capped at `>999` beyond `999.9 ms`.
pub(super) fn format_tenths(buffer: &mut TextBuf<8>, tenths: u32) -> &str {
    use std::fmt::Write as _;
    buffer.clear();
    if tenths > 9999 {
        let _ = write!(buffer, ">999");
    } else {
        let _ = write!(buffer, "{}.{}", tenths / 10, tenths % 10);
    }
    buffer.as_str()
}

pub(super) fn y_for(value: u64, top: i32, bottom: i32, y_max: i32) -> i32 {
    let max = y_max.max(1);
    let height = (bottom - top).max(1);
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

pub(super) fn time_to_x(time: u64, t0: u64, t1: u64, data: Rect) -> i32 {
    let span = t1.saturating_sub(t0).max(1);
    let width = data.width.max(1) as u128;
    let offset = u128::from(time.saturating_sub(t0));
    let x = u128::from(data.x.max(0) as u64) + offset.saturating_mul(width) / u128::from(span);
    i32::try_from(x).unwrap_or(i32::MAX).min(data.right() - 1)
}
