//! Graph Y/X axes, gridlines, and hop identity badges.

use crate::i18n::{self, Lang};
use crate::model::Snapshot;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};

use super::{GraphRegion, lane_rect, time_to_x, y_for};

/// Upper bound on labelled intervals in one Y-axis column.
const MAX_AXIS_INTERVALS: i32 = 10;

/// Number of equal value intervals that fit a lane without overlapping labels.
///
/// `-1` means not even one label fits, `0` means only the maximum label fits,
/// and `n > 0` means the scale can show `0`, `y_max`, and `n - 1` interior steps.
pub(super) fn axis_intervals(y_max: u16, lane_top: i32, lane_bottom: i32, scale: u32) -> i32 {
    let line_h = font::line_height(scale) as i32;
    let height = lane_bottom - lane_top;
    if height < line_h {
        return -1;
    }
    let s = font::ui_scale(scale);
    let usable = height - 4 * s;
    if usable < line_h {
        return 0;
    }
    let gap = 2 * s;
    let max_intervals = ((usable - line_h) / (line_h + gap)).max(0);
    let max_intervals = max_intervals
        .min(i32::from(y_max.max(1)))
        .min(MAX_AXIS_INTERVALS);
    let mut intervals = max_intervals;
    let y_max = i32::from(y_max.max(1));
    while intervals > 1 && y_max % intervals != 0 {
        intervals -= 1;
    }
    intervals
}

/// Value for label `index` of `intervals`: 0 at the baseline, `y_max` at the top.
pub(super) fn axis_value(y_max: u16, index: i32, intervals: i32) -> u16 {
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
pub(super) fn axis_label_scale(scale: u32, height: i32) -> Option<u32> {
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
#[allow(clippy::too_many_arguments)]
fn draw_y_axis_lane(
    canvas: &mut Canvas,
    theme: &Theme,
    data: Rect,
    lane: Rect,
    axis_left: i32,
    y_max: u16,
    scale: u32,
    label_scale: u32,
    show_steps: bool,
) {
    if data.is_empty() || lane.is_empty() {
        return;
    }
    let y_max = y_max.clamp(1, 9999);
    let intervals = axis_intervals(y_max, lane.y, lane.bottom(), label_scale);
    if intervals < 0 {
        return;
    }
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

/// Draw the shared "ms" unit once beside the time axis.
pub(super) fn draw_y_unit(canvas: &mut Canvas, theme: &Theme, region: GraphRegion, scale: u32) {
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

pub(super) fn draw_single_hop_y_axis(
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
    if let Some(label_scale) = axis_label_scale(scale, data.height) {
        draw_y_axis_lane(
            canvas,
            theme,
            data,
            data,
            plot.x,
            y_max,
            scale,
            label_scale,
            true,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_selected_hop_badge(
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

    let mut ip_buf = TextBuf::<64>::new();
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

/// Largest text height for a one-line lane label that keeps a small inset above and below.
pub(super) fn lane_label_scale(scale: u32, height: i32) -> Option<u32> {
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
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_lane_hop_badge(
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
    let mut ip_buf = TextBuf::<64>::new();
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

pub(super) fn draw_y_grid(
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

pub(super) fn draw_y_axis(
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
    canvas.vline(data.x - 1, data.y, data.height, theme.grid);
    // Compute one uniform `label_scale` from `band` so the remainder last lane
    // doesn't instantiate an extra glyph-atlas size.
    let Some(label_scale) = axis_label_scale(scale, band) else {
        return;
    };

    for row in 0..visible {
        let lane = lane_rect(data, row, visible, band);
        if lane.is_empty() {
            continue;
        }
        draw_y_axis_lane(
            canvas,
            theme,
            data,
            lane,
            plot.x,
            y_max,
            scale,
            label_scale,
            false,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_time_axis(
    canvas: &mut Canvas,
    theme: &Theme,
    region: GraphRegion,
    scale: u32,
    t0: u64,
    t1: u64,
    draw_plot_grid: bool,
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
    let multi_day = span > crate::timefmt::MS_PER_DAY;
    let sample_label = if multi_day { "00-00 00:00" } else { "00:00:00" };
    let label_w = font::text_width(sample_label, scale) as i64;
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
        if draw_plot_grid && x > data.x && x < data.right() - 1 {
            canvas.vline(x, data.y, data.height, vgrid_color);
        }
        canvas.vline(x, axis.y, 4 * s, theme.grid);
        let text = if multi_day {
            buffer.date_clock(tick)
        } else {
            buffer.clock(tick)
        };
        let text_w = font::text_width(text, scale) as i32;
        let text_x = (x - text_w / 2).clamp(data.x, (data.right() - text_w).max(data.x));
        if text_x >= last_right + gap as i32 {
            canvas.text(text_x, axis.y + 6 * s, text, theme.muted, scale);
            last_right = text_x + text_w;
            drawn += 1;
        }
        tick = tick.saturating_add(step);
        if step == 0 {
            break;
        }
    }
    if drawn == 0 {
        let text = if multi_day {
            buffer.date_clock(t0)
        } else {
            buffer.clock(t0)
        };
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
