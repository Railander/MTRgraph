//! Waveform lane rasterization, loss fills, and route-change markers.

use crate::model::{SampleAgg, Snapshot};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::theme::{Theme, blend};

use super::{
    GraphRegion, lane_rect, route_event_color, route_event_in_target, route_events_in_window,
    time_to_x, y_for,
};

pub(super) fn draw_lane_guides(
    canvas: &mut Canvas,
    theme: &Theme,
    lane: Rect,
    bg: u32,
    scale: u32,
) {
    let s = font::ui_scale(scale);
    let plot_top = lane.y + 3 * s;
    let plot_bottom = lane.bottom() - 4 * s;
    if plot_bottom <= plot_top {
        return;
    }
    let baseline = blend(theme.grid, bg, 3);
    canvas.hline(lane.x, plot_bottom, lane.width, baseline);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_lane(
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
    let mut loss_run: Option<(i32, Option<i32>)> = None;
    let second_line = is_target || s == 2;
    let second_color = blend(color, bg, 5);
    let y_limit = u64::try_from(y_max_tenths).unwrap_or(u64::MAX);

    for (index, agg) in data.iter().take(columns).enumerate() {
        let x = lane.x + index as i32;
        if agg.samples == 0 {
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
        let Some(avg_tenths) = agg.avg_tenths() else {
            previous = None;
            if loss_run.is_none() {
                let anchor = last_good_x.filter(|good| x - *good <= max_bridge);
                loss_run = Some((x, anchor));
            }
            last_measured_x = Some(x);
            continue;
        };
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
        let y = y_for(avg_tenths, plot_top, plot_bottom, y_max_tenths);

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
pub(super) fn draw_route_events(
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
    let window = route_events_in_window(snapshot, t0, t1);
    let in_range = window
        .iter()
        .filter(|event| route_event_in_target(snapshot, event))
        .count();
    let skip = in_range.saturating_sub(MAX_ROUTE_MARKERS);
    let mut seen = 0_usize;
    for event in window
        .iter()
        .filter(|event| route_event_in_target(snapshot, event))
    {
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
