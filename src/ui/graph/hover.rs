//! Graph cursor crosshair, axis tags, sample snapping, and hover tooltip.

use crate::i18n::{self, Lang};
use crate::model::{Snapshot, ViewData};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};

use super::{
    GraphRegion, format_tenths, lane_rect, route_event_color, route_event_in_target,
    route_events_in_window, tenths_for_y, time_to_x, y_for,
};

/// Number of adjacent pixel columns searched when the cursor lands in a gap.
const HOVER_SAMPLE_SCAN: usize = 8;

fn column_has_samples(
    view: Option<&ViewData>,
    hop_count: usize,
    selected_hop: Option<usize>,
    column: usize,
) -> bool {
    let Some(view) = view else {
        return false;
    };
    if let Some(sel) = selected_hop {
        return view
            .lanes
            .get(sel)
            .and_then(|lane| lane.get(column))
            .is_some_and(|agg| agg.samples > 0);
    }
    view.lanes
        .iter()
        .take(hop_count)
        .any(|lane| lane.get(column).is_some_and(|agg| agg.samples > 0))
}

/// Snap an empty hover column to the nearest column carrying samples.
pub(super) fn nearest_sample_column(
    view: Option<&ViewData>,
    hop_count: usize,
    selected_hop: Option<usize>,
    column: usize,
    columns: u32,
) -> (usize, bool) {
    if columns == 0 {
        return (0, false);
    }
    let last = columns as usize - 1;
    let column = column.min(last);
    if column_has_samples(view, hop_count, selected_hop, column) {
        return (column, false);
    }
    for step in 1..=HOVER_SAMPLE_SCAN {
        if let Some(left) = column.checked_sub(step) {
            if column_has_samples(view, hop_count, selected_hop, left) {
                return (left, true);
            }
        }
        let right = column.saturating_add(step);
        if right <= last && column_has_samples(view, hop_count, selected_hop, right) {
            return (right, true);
        }
    }
    (column, false)
}

/// Draw the cursor-height latency tag in the Y-axis strip.
pub(super) fn draw_hover_axis_tag(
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
pub(super) fn draw_hover_time_tag(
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
pub(super) fn draw_hover(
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
    selected_hop: Option<usize>,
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
    let (column, approximate) = nearest_sample_column(
        view,
        snapshot.hops.len(),
        selected_hop,
        column,
        view_columns,
    );
    let time = t0.saturating_add(
        (u128::from(span) * column as u128 / u128::from(view_columns.max(1))) as u64,
    );

    let cross_x = data.x
        + (column as i64 * i64::from(data.width.max(1)) / i64::from(view_columns.max(1)))
            .min(i64::from(data.width.max(1) - 1)) as i32;
    let guide = blend(theme.accent, theme.background, 3);
    canvas.vline(cross_x, data.y, data.height, guide);
    canvas.hline(data.x, y, data.width, guide);

    let hovered_agg = view
        .and_then(|view| view.lanes.get(hovered_index))
        .and_then(|lane| lane.get(column))
        .copied();

    let lane = lane_rect(data, hovered_row, visible, band);
    let plot_top = lane.y + 3 * s;
    let plot_bottom = lane.bottom() - 4 * s;
    if hovered_row < visible && plot_bottom > plot_top {
        let cursor_tenths = tenths_for_y(
            y.clamp(plot_top, plot_bottom - 1),
            plot_top,
            plot_bottom,
            y_max,
        );
        draw_hover_axis_tag(canvas, theme, region, scale, cursor_tenths, y);
    }

    if let Some(agg) = hovered_agg {
        if let Some(avg_tenths) = agg.avg_tenths() {
            if hovered_row < visible && plot_bottom > plot_top {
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
        if let Some(avg) = agg.avg_tenths() {
            let avg = avg.min(99_999);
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

    let route_hit_tol = 5 * s;
    let route_event = route_events_in_window(snapshot, t0, t1)
        .iter()
        .rev()
        .find(|event| {
            if !route_event_in_target(snapshot, event) {
                return false;
            }
            let ex = time_to_x(event.unix_ms, t0, t1, data);
            (x - ex).abs() <= route_hit_tol
        });
    let mut route_hop_buf = TextBuf::<8>::new();
    let mut route_ip_buf = TextBuf::<96>::new();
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
    let graph_left = region.data.x;
    let graph_right = region.panel.right() - pad;
    let mut box_x = x + 14 * s;
    if box_x + box_w > graph_right {
        box_x = x - box_w - 14 * s;
    }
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
