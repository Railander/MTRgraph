//! Statistics table (mini-MTR split view and full-window MTR view).
//!
//! All numbers are formatted into fixed-size stack buffers; the per-frame draw
//! path performs no heap allocation.

mod full;
mod mini;
#[cfg(test)]
mod tests;

use crate::i18n::{self, Lang};
use crate::model::{HopSnapshot, Snapshot, WindowHopStats};
use crate::ui::Layout;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::Theme;

pub(crate) use mini::draw_table;

/// Cache key for measured table column widths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TableColsKey {
    pub(super) generation: u64,
    pub(super) inner_w: i32,
    pub(super) scale: u32,
    pub(super) lang: Lang,
    pub(super) mtr_only: bool,
    pub(super) focus_range: Option<(u64, u64)>,
}

/// Cached table column widths so hover/animation frames skip re-measuring every hop.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TableColsCache {
    pub(super) key: Option<TableColsKey>,
    pub(super) mini_widths: [i32; 9],
    pub(super) mini_ttl_prefix_w: i32,
    pub(super) mtr_widths: [i32; 12],
}

/// Horizontal alignment of one table cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Align {
    /// Left edge of the column (identity columns).
    Left,
    /// Centered in the column (numeric columns).
    Center,
}

/// A hovered table element that needs a tooltip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableTooltip {
    /// A clipped PTR name at this hop.
    Ptr(usize),
    /// The `+N` multipath marker at this hop.
    Ecmp(usize),
}

/// Which identity field of a hop row was clicked for copy-to-clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyField {
    /// Responder IP address.
    Ip,
    /// Reverse-DNS hostname.
    Ptr,
    /// Origin ASN.
    Asn,
}

/// Active brief visual highlight around a copied IP / PTR / ASN cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopyFlash {
    /// Zero-based hop index in `snapshot.hops`.
    pub(crate) hop_index: usize,
    /// 0 = primary responder, 1.. = stacked ECMP alternate row in full-MTR view.
    pub(crate) responder: usize,
    /// Which identity field is flashing.
    pub(crate) field: CopyField,
    /// Remaining highlight intensity (`0..=255`).
    pub(crate) alpha: u8,
}

/// Result of clicking a copyable IP / PTR / ASN cell in mini-MTR or full-MTR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CellCopyHit {
    /// Zero-based hop index.
    pub(crate) hop_index: usize,
    /// 0 = primary responder, 1.. = ECMP alternate.
    pub(crate) responder: usize,
    /// Clicked field.
    pub(crate) field: CopyField,
    /// Exact text to place in the clipboard.
    pub(crate) text: String,
}

/// Anchored `"copied: ..."` pop-up displayed directly above the clicked cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyPopup {
    /// Click X coordinate in canvas pixels.
    pub(crate) x: i32,
    /// Click Y coordinate in canvas pixels.
    pub(crate) y: i32,
    /// Formatted label (e.g. `copied: 192.0.2.1`).
    pub(crate) text: String,
}

#[derive(Clone, Copy)]
pub(super) struct HopMetrics {
    pub(super) sent: u64,
    pub(super) recv: u64,
    pub(super) loss_pct: f32,
    pub(super) avg_ms: Option<f32>,
    pub(super) min_ms: Option<f32>,
    pub(super) max_ms: Option<f32>,
    pub(super) stddev_ms: Option<f32>,
    pub(super) jitter_ms: Option<f32>,
}

pub(super) fn effective_hop_metrics(
    hop: &HopSnapshot,
    focus: Option<&[WindowHopStats]>,
) -> HopMetrics {
    if let Some(window) = focus {
        let slot = usize::from(hop.ttl.saturating_sub(1));
        if let Some(w) = window.get(slot).filter(|w| w.ttl == hop.ttl) {
            return HopMetrics {
                sent: w.sent,
                recv: w.recv,
                loss_pct: w.loss_pct,
                avg_ms: w.avg_ms,
                min_ms: w.min_ms,
                max_ms: w.max_ms,
                stddev_ms: w.stddev_ms,
                jitter_ms: w.jitter_ms,
            };
        }
        return HopMetrics {
            sent: 0,
            recv: 0,
            loss_pct: 0.0,
            avg_ms: None,
            min_ms: None,
            max_ms: None,
            stddev_ms: None,
            jitter_ms: None,
        };
    }
    HopMetrics {
        sent: hop.sent,
        recv: hop.recv,
        loss_pct: hop.loss_pct,
        avg_ms: hop.avg_ms,
        min_ms: hop.min_ms,
        max_ms: hop.max_ms,
        stddev_ms: hop.stddev_ms,
        jitter_ms: hop.jitter_ms,
    }
}

/// Stack-formatted metric columns (`Sent`, `Lost`, `Loss%`, `Avg`, `Min`, `Max`, `StDev`, `Jitter`).
pub(super) struct MetricCells {
    bufs: [TextBuf<24>; 8],
    colors: [u32; 8],
}

impl MetricCells {
    pub(super) fn format(metrics: HopMetrics, theme: &Theme) -> Self {
        let mut bufs = [TextBuf::<24>::new(); 8];
        let lost_packets = metrics.sent.saturating_sub(metrics.recv);
        bufs[0].u64(metrics.sent);
        bufs[1].u64(lost_packets);
        bufs[2].one_decimal(metrics.loss_pct.clamp(0.0, 100.0));
        bufs[3].optional_one_decimal(metrics.avg_ms);
        bufs[4].optional_one_decimal(metrics.min_ms);
        bufs[5].optional_one_decimal(metrics.max_ms);
        bufs[6].optional_one_decimal(metrics.stddev_ms);
        bufs[7].optional_one_decimal(metrics.jitter_ms);

        let lost_p_color = if lost_packets > 0 {
            theme.loss
        } else {
            theme.muted
        };
        let row_loss_color = if !metrics.loss_pct.is_finite() || metrics.loss_pct <= 0.0 {
            theme.muted
        } else {
            theme.loss
        };
        let colors = [
            theme.muted,
            lost_p_color,
            row_loss_color,
            theme.text,
            theme.muted,
            theme.muted,
            theme.muted,
            theme.muted,
        ];
        Self { bufs, colors }
    }

    pub(super) fn get(&self, index: usize) -> (&str, u32) {
        (self.bufs[index].as_str(), self.colors[index])
    }
}

/// Update `need` with the rendered width of all 8 numeric metric columns for one hop.
pub(super) fn measure_metric_widths(
    metrics: HopMetrics,
    scale: u32,
    gap: i32,
    need: &mut [i32; 8],
) {
    let mut buffer = TextBuf::<24>::new();
    let lost_packets = metrics.sent.saturating_sub(metrics.recv);
    let widths = [
        font::text_width(buffer.u64(metrics.sent), scale) as i32,
        font::text_width(buffer.u64(lost_packets), scale) as i32,
        font::text_width(
            buffer.one_decimal(metrics.loss_pct.clamp(0.0, 100.0)),
            scale,
        ) as i32,
        font::text_width(buffer.optional_one_decimal(metrics.avg_ms), scale) as i32,
        font::text_width(buffer.optional_one_decimal(metrics.min_ms), scale) as i32,
        font::text_width(buffer.optional_one_decimal(metrics.max_ms), scale) as i32,
        font::text_width(buffer.optional_one_decimal(metrics.stddev_ms), scale) as i32,
        font::text_width(buffer.optional_one_decimal(metrics.jitter_ms), scale) as i32,
    ];
    for (slot, w) in need.iter_mut().zip(widths) {
        *slot = (*slot).max(w + gap);
    }
}

pub(super) fn draw_copy_flash_halo(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    scale: u32,
    alpha: u8,
) {
    if alpha == 0 || rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let pad_x = 4 * s;
    let pad_y = 2 * s;
    let pill = Rect::new(
        rect.x - pad_x,
        rect.y - pad_y,
        rect.width + 2 * pad_x,
        rect.height + 2 * pad_y,
    );
    let outer = Rect::new(
        pill.x - s,
        pill.y - s,
        pill.width + 2 * s,
        pill.height + 2 * s,
    );
    let radius = 3 * s;
    canvas.fill_rounded_rect_alpha(outer, radius + s, theme.accent, alpha / 5);
    canvas.fill_rounded_rect_alpha(pill, radius, theme.accent, alpha / 3);
    canvas.outline_rounded_rect_alpha(pill, radius, theme.accent, alpha);
}

pub(super) fn draw_focus_header_badge(
    canvas: &mut Canvas,
    theme: &Theme,
    right_x: i32,
    header_y: i32,
    header_h: i32,
    scale: u32,
    lang: Lang,
) {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let label = i18n::FOCUS_BADGE.get(lang);
    let badge_w = font::text_width(label, scale) as i32 + 8 * s;
    let badge_h = (line_h + 2 * s).min(header_h.saturating_sub(2 * s)).max(1);
    let x = right_x - badge_w - 4 * s;
    let y = header_y + (header_h - badge_h) / 2;
    let rect = Rect::new(x, y, badge_w, badge_h);
    canvas.fill_rounded_rect(rect, 2 * s, theme.button_active);
    canvas.outline_rounded_rect(rect, 2 * s, theme.accent);
    canvas.text(
        rect.x + 4 * s,
        rect.y + (rect.height - line_h) / 2,
        label,
        theme.accent,
        scale,
    );
}

/// Left/top position for `text_w` inside a `width`-wide cell at `x`.
pub(super) fn aligned_x(x: i32, width: i32, text_w: i32, align: Align) -> i32 {
    match align {
        Align::Left => x,
        Align::Center => x + (width.saturating_sub(text_w)).max(0) / 2,
    }
}

pub(super) fn write_hop_ip(out: &mut impl std::fmt::Write, hop: &HopSnapshot) {
    if let Some(addr) = hop.addr {
        let _ = write!(out, "{addr}");
        if !hop.alternates.is_empty() {
            let _ = write!(out, " +{}", hop.alternates.len());
        }
    } else {
        let _ = out.write_str("* * *");
    }
}

/// Draw the resolving/waiting message used when a session has no hop rows.
pub(super) fn draw_empty_table(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    snapshot: &Snapshot,
    lang: Lang,
) -> (usize, Option<TableTooltip>) {
    let panel = layout.stats;
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let inner_x = panel.x + s;
    let inner_w = (panel.width - 3 * s).max(0);
    let mut line_y = panel.y + line_h;
    use std::fmt::Write as _;
    let mut empty = TextBuf::<160>::new();
    let empty_color =
        if snapshot.resolved.is_none() || snapshot.state == crate::model::RunState::Resolving {
            let target = if snapshot.target.is_empty() {
                i18n::TARGET_PLACEHOLDER.get(lang)
            } else {
                snapshot.target.as_str()
            };
            i18n::write_resolving(&mut empty, lang, target);
            theme.accent
        } else if snapshot.route_len == 0 {
            let _ = empty.write_str(i18n::WAITING_ROUTE.get(lang));
            theme.warning
        } else {
            let _ = empty.write_str(i18n::WAITING_DATA.get(lang));
            theme.muted
        };
    canvas.text_fit(
        inner_x,
        line_y,
        empty.as_str(),
        empty_color,
        scale,
        inner_w as u32,
    );
    line_y += line_h + 2 * s;
    let mut detail = TextBuf::<192>::new();
    if !snapshot.transport.is_empty() {
        detail.clear();
        i18n::write_transport(&mut detail, lang, snapshot.transport);
        canvas.text_fit(
            inner_x,
            line_y,
            detail.as_str(),
            theme.muted,
            scale,
            inner_w as u32,
        );
        line_y += line_h + 2 * s;
    }
    if let Some(error) = snapshot.resolution_error.as_deref() {
        detail.clear();
        let retrying = snapshot.state != crate::model::RunState::Stopped;
        if retrying {
            i18n::write_error_retry(&mut detail, lang, error);
        } else {
            i18n::write_error(&mut detail, lang, error);
        }
        canvas.text_fit(
            inner_x,
            line_y,
            detail.as_str(),
            theme.loss,
            scale,
            inner_w as u32,
        );
    }
    (0, None)
}

pub(super) fn draw_column_dividers(
    canvas: &mut Canvas,
    table_x: i32,
    widths: &[i32],
    top: i32,
    height: i32,
    s: i32,
    color: u32,
) {
    if height <= 0 || widths.len() < 2 {
        return;
    }
    let mut div_x = table_x;
    for &w in widths.iter().take(widths.len() - 1) {
        div_x += w;
        canvas.vline(div_x - s, top, height, color);
    }
}

/// Compute the table scrollbar `(track, thumb, max_offset)` when scrolling is needed.
pub(crate) fn table_scrollbar_rects(
    layout: &Layout,
    offset: usize,
    snapshot: &Snapshot,
) -> Option<(Rect, Rect, usize)> {
    let panel = layout.stats;
    if panel.is_empty() {
        return None;
    }
    let s = layout.scale as i32;
    let rows_top = panel.y + layout.metrics.table_header_h;
    let row_h = data_row_height(layout);
    let avail_h = (panel.bottom() - rows_top).max(0);
    let visible = (avail_h / row_h).max(0) as usize;
    let count = table_row_count(layout, snapshot);
    let max_offset = count.saturating_sub(visible);
    if max_offset == 0 || avail_h <= 0 {
        return None;
    }
    let offset = offset.min(max_offset);
    let scrollbar_w = 8 * s;
    let track = Rect::new(
        panel.right() - scrollbar_w,
        rows_top,
        (scrollbar_w - 2 * s).max(2 * s),
        avail_h.max(1),
    );
    let min_thumb = (10 * s).min(track.height).max(1);
    let thumb_h = (((track.height as usize * visible.max(1)) / count.max(1)) as i32)
        .max(min_thumb)
        .min(track.height);
    let travel = (track.height - thumb_h).max(0);
    let thumb_y = track.y + ((travel as usize * offset) / max_offset.max(1)) as i32;
    let thumb = Rect::new(track.x, thumb_y, track.width, thumb_h);
    Some((track, thumb, max_offset))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_scrollbar(
    canvas: &mut Canvas,
    theme: &Theme,
    x: i32,
    y: i32,
    scrollbar_w: i32,
    avail_h: i32,
    visible: usize,
    count: usize,
    offset: usize,
    max_offset: usize,
    s: i32,
    hot: bool,
) {
    let track = Rect::new(x, y, (scrollbar_w - 2 * s).max(2 * s), avail_h.max(1));
    canvas.fill_rounded_rect(track, 2 * s, theme.panel_alt);
    let min_thumb = (10 * s).min(track.height).max(1);
    let thumb_h = (((track.height as usize * visible.max(1)) / count.max(1)) as i32)
        .max(min_thumb)
        .min(track.height);
    let travel = (track.height - thumb_h).max(0);
    let thumb_y = track.y + ((travel as usize * offset) / max_offset.max(1)) as i32;
    canvas.fill_rounded_rect(
        Rect::new(track.x, thumb_y, track.width, thumb_h),
        2 * s,
        if hot { theme.accent } else { theme.muted },
    );
}

/// Row height for the active table presentation.
pub(crate) fn data_row_height(layout: &Layout) -> i32 {
    if layout.mtr_only {
        layout.metrics.table_header_h.max(1)
    } else {
        layout.metrics.table_row_h.max(1)
    }
}

/// Number of fully visible table rows for the current layout.
pub(crate) fn table_visible_rows(layout: &Layout) -> usize {
    let rows_top = layout.stats.y + layout.metrics.table_header_h;
    let h = layout.stats.bottom() - rows_top;
    (h / data_row_height(layout)).max(0) as usize
}

/// Number of logical rows in the active table presentation.
pub(crate) fn table_row_count(layout: &Layout, snapshot: &Snapshot) -> usize {
    if layout.mtr_only {
        full::mtr_display_rows(snapshot)
    } else {
        snapshot.hops.len()
    }
}

/// First display row of `hop` in the active table presentation.
pub(crate) fn table_row_for_hop(layout: &Layout, snapshot: &Snapshot, hop: usize) -> usize {
    if layout.mtr_only {
        full::mtr_hop_row(snapshot, hop)
    } else {
        hop
    }
}

/// Map a pointer position to `(hop_index, responder_index)`.
pub(crate) fn table_row_responder_at(
    layout: &Layout,
    offset: usize,
    snapshot: &Snapshot,
    x: i32,
    y: i32,
) -> Option<(usize, usize)> {
    if !layout.stats.contains(x, y) {
        return None;
    }
    let rows_top = layout.stats.y + layout.metrics.table_header_h;
    if y < rows_top {
        return None;
    }
    let visible = table_visible_rows(layout);
    let count = table_row_count(layout, snapshot);
    if count > visible {
        let scrollbar_w = 8 * layout.scale as i32;
        if x >= layout.stats.right() - scrollbar_w {
            return None;
        }
    }
    let row = offset + ((y - rows_top) / data_row_height(layout)) as usize;
    if layout.mtr_only {
        full::mtr_row(snapshot, row)
    } else {
        (row < snapshot.hops.len()).then_some((row, 0))
    }
}

/// Hit-test whether `(x, y)` landed directly on a copyable IP, PTR, or ASN
/// value in either the mini-MTR (split) or full-MTR table.
#[allow(clippy::too_many_arguments)]
pub(crate) fn table_copy_hit(
    layout: &Layout,
    scale: u32,
    offset: usize,
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
    x: i32,
    y: i32,
    lang: Lang,
) -> Option<CellCopyHit> {
    let panel = layout.stats;
    if panel.is_empty() || !panel.contains(x, y) || snapshot.hops.is_empty() {
        return None;
    }
    let rows_top = panel.y + layout.metrics.table_header_h;
    if y < rows_top {
        return None;
    }
    if layout.mtr_only {
        full::mtr_copy_hit(layout, scale, offset, snapshot, focus_stats, x, y, lang)
    } else {
        mini::mini_copy_hit(layout, scale, offset, snapshot, focus_stats, x, y, lang)
    }
}

/// Map a pointer position to a table row index, including a partially visible
/// bottom row clipped by the table border.
pub(crate) fn table_row_at(
    layout: &Layout,
    offset: usize,
    snapshot: &Snapshot,
    x: i32,
    y: i32,
) -> Option<usize> {
    table_row_responder_at(layout, offset, snapshot, x, y).map(|(hop, _)| hop)
}
