//! Header, controls, statistics table, footer, help overlay, and text chrome.
//!
//! Everything here draws through [`Canvas`] and the embedded font. All numbers
//! are formatted into fixed-size stack buffers; the render path performs no
//! heap allocation.

use std::net::IpAddr;

use crate::cli;
use crate::i18n::{self, Lang, Text};
use crate::model::{HopSnapshot, Snapshot, WindowHopStats};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};
use crate::ui::{Layout, SpanPreset};

/// Number of columns in the statistics table.
const COLUMN_COUNT: usize = 9;

/// Number of controls in the header row.
pub(crate) const CONTROL_COUNT: usize = 9;

/// Horizontal alignment of one table cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    /// Left edge of the column (the identity column).
    Left,
    /// Centered in the column (every numeric column).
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

/// One action in the hop right-click context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContextAction {
    CopyIp,
    CopyPtr,
    CopyAsn,
    CopyRow,
    CopyTable,
    Whois,
    ToggleFocus,
}

/// Open hop right-click context menu state.
#[derive(Clone, Debug)]
pub(crate) struct ContextMenuState {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) hop_index: usize,
    pub(crate) responder: usize,
    pub(crate) ip: Option<IpAddr>,
    pub(crate) ptr: Option<String>,
    pub(crate) asn: Option<u32>,
    pub(crate) is_focused: bool,
}

/// Open WHOIS modal state.
#[derive(Clone, Debug)]
pub(crate) struct WhoisModalState {
    pub(crate) ip: IpAddr,
    pub(crate) server: String,
    pub(crate) loading: bool,
    pub(crate) lines: Vec<String>,
    pub(crate) is_error: bool,
    pub(crate) scroll: usize,
}

#[derive(Clone, Copy)]
struct HopMetrics {
    sent: u64,
    recv: u64,
    loss_pct: f32,
    avg_ms: Option<f32>,
    min_ms: Option<f32>,
    max_ms: Option<f32>,
    stddev_ms: Option<f32>,
    jitter_ms: Option<f32>,
}

fn effective_hop_metrics(hop: &HopSnapshot, focus: Option<&[WindowHopStats]>) -> HopMetrics {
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

fn draw_copy_flash_halo(canvas: &mut Canvas, theme: &Theme, rect: Rect, scale: u32, alpha: u8) {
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
    let border = blend(theme.accent, theme.panel, u32::from((255 - alpha) / 16));
    canvas.outline_rounded_rect(pill, radius, border);
}

fn draw_focus_header_badge(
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
fn aligned_x(x: i32, width: i32, text_w: i32, align: Align) -> i32 {
    match align {
        Align::Left => x,
        Align::Center => x + (width.saturating_sub(text_w)).max(0) / 2,
    }
}

/// The nine table headings, both languages side by side.
fn table_headings() -> [Text; COLUMN_COUNT] {
    [
        i18n::COL_ID,
        i18n::COL_SENT,
        i18n::COL_LOST_PACKETS,
        i18n::COL_LOSS,
        i18n::COL_AVG,
        i18n::COL_MIN,
        i18n::COL_MAX,
        i18n::COL_STDEV,
        i18n::COL_JITTER,
    ]
}

/// One clickable header control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    /// Pause or resume sampling.
    Pause,
    /// One-minute preset.
    Span1m,
    /// Five-minute preset.
    Span5m,
    /// One-hour preset.
    Span1h,
    /// Six-hour preset.
    Span6h,
    /// Twenty-four-hour preset.
    Span24h,
    /// Seven-day preset.
    Span7d,
    /// Restore the last integer timeframe and clear a custom zoom.
    Reset,
    /// Toggle help.
    Help,
}

impl Control {
    /// The visible label for this control.
    pub(crate) fn label(self, lang: Lang, paused: bool) -> &'static str {
        match self {
            Self::Pause => {
                if paused {
                    i18n::RESUME.get(lang)
                } else {
                    i18n::PAUSE.get(lang)
                }
            }
            Self::Span1m => "1m",
            Self::Span5m => "5m",
            Self::Span1h => "1h",
            Self::Span6h => "6h",
            Self::Span24h => "24h",
            Self::Span7d => "7d",
            Self::Reset => i18n::RESET.get(lang),
            Self::Help => i18n::HELP.get(lang),
        }
    }

    /// Preferred width in physical pixels at `scale`.
    pub(crate) fn preferred_width(self, scale: u32) -> i32 {
        // Reserve the widest label in either language so changing the language
        // or Pause/Resume never shifts the control row.
        let label = match self {
            Self::Pause => {
                if font::text_width("Resume", scale) >= font::text_width("Retomar", scale) {
                    "Resume"
                } else {
                    "Retomar"
                }
            }
            Self::Reset => {
                if font::text_width("Reset", scale) >= font::text_width("Redefinir", scale) {
                    "Reset"
                } else {
                    "Redefinir"
                }
            }
            Self::Help => {
                if font::text_width("Help", scale) >= font::text_width("Ajuda", scale) {
                    "Help"
                } else {
                    "Ajuda"
                }
            }
            other => other.label(Lang::En, false),
        };
        let text = font::text_width(label, scale) as i32;
        text.saturating_add(20 * font::ui_scale(scale))
    }

    /// Time span selected by a preset control.
    pub(crate) fn span(self) -> Option<SpanPreset> {
        match self {
            Self::Span1m => Some(SpanPreset::Minute1),
            Self::Span5m => Some(SpanPreset::Minute5),
            Self::Span1h => Some(SpanPreset::Hour1),
            Self::Span6h => Some(SpanPreset::Hour6),
            Self::Span24h => Some(SpanPreset::Hour24),
            Self::Span7d => Some(SpanPreset::Day7),
            _ => None,
        }
    }
}

/// A control and its hit rectangle, stored by the layout.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ButtonRect {
    /// Which control this rectangle activates.
    pub(crate) control: Control,
    /// Physical-pixel hit rectangle.
    pub(crate) rect: Rect,
}

/// Severity of a transient status message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusKind {
    /// Neutral information.
    Info,
    /// Operation succeeded.
    Success,
    /// Operation failed.
    Error,
}

/// A transient status message tracked by the UI.
#[derive(Clone, Debug)]
pub(crate) struct FooterStatus {
    /// Message text.
    pub(crate) text: String,
    /// How it is categorized.
    pub(crate) kind: StatusKind,
}

/// Draw the single-row control bar background and bottom divider.
pub(crate) fn draw_header(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    _scale: u32,
    _snapshot: &Snapshot,
    _paused: bool,
) {
    let header = layout.header;
    if header.is_empty() {
        return;
    }
    canvas.fill(header, theme.panel);
    canvas.hline(
        header.x,
        header.bottom().saturating_sub(1),
        header.width,
        theme.grid,
    );
}

/// Draw the header control row with grouped playback pills, a unified
/// segmented span selector, and minimal utility controls.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_buttons(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    paused: bool,
    _follow: bool,
    selected_preset: Option<SpanPreset>,
    help_open: bool,
    hover: Option<(i32, i32)>,
    lang: Lang,
) {
    let s = font::ui_scale(scale);
    let radius = 3 * s;

    // Draw a single unified segmented track behind the span presets when they
    // sit on the same row.
    let mut span_track: Option<Rect> = None;
    let mut span_same_row = true;
    for button in layout.buttons.iter().flatten() {
        if button.control.span().is_some() && !button.rect.is_empty() {
            match span_track {
                None => span_track = Some(button.rect),
                Some(ref mut track) => {
                    if button.rect.y != track.y {
                        span_same_row = false;
                    }
                    let left = track.x.min(button.rect.x);
                    let right = track.right().max(button.rect.right());
                    *track = Rect::new(left, track.y, right - left, track.height);
                }
            }
        }
    }
    if span_same_row {
        if let Some(track) = span_track {
            let outer = Rect::new(
                track.x - 2 * s,
                track.y - s,
                track.width + 4 * s,
                track.height + 2 * s,
            );
            canvas.fill_rounded_rect(outer, radius + s, theme.panel_alt);
            canvas.outline_rounded_rect(outer, radius + s, theme.grid);
        }
    }

    for button in layout.buttons.iter().flatten() {
        let rect = button.rect;
        if rect.is_empty() {
            continue;
        }
        let is_span = button.control.span().is_some();
        let is_utility = matches!(button.control, Control::Reset | Control::Help);
        let active = match button.control {
            Control::Pause => paused,
            Control::Span1m
            | Control::Span5m
            | Control::Span1h
            | Control::Span6h
            | Control::Span24h
            | Control::Span7d => button.control.span() == selected_preset,
            Control::Help => help_open,
            _ => false,
        };
        let hovered = hover.is_some_and(|(x, y)| rect.contains(x, y));

        if is_span && span_same_row {
            if active {
                canvas.fill_rounded_rect(rect, radius, theme.button_active);
                canvas.outline_rounded_rect(rect, radius, blend(theme.accent, theme.grid, 5));
            } else if hovered {
                canvas.fill_rounded_rect(rect, radius, theme.row_hover);
            }
        } else if is_utility {
            let fill = if active {
                theme.button_active
            } else if hovered {
                theme.row_hover
            } else {
                theme.panel_alt
            };
            canvas.fill_rounded_rect(rect, radius, fill);
            canvas.outline_rounded_rect(
                rect,
                radius,
                if active || hovered {
                    theme.accent
                } else {
                    theme.grid
                },
            );
        } else {
            let fill = if active {
                theme.button_active
            } else if hovered {
                theme.row_hover
            } else {
                theme.panel_alt
            };
            canvas.fill_rounded_rect(rect, radius, fill);
            canvas.outline_rounded_rect(
                rect,
                radius,
                if active {
                    blend(theme.accent, theme.grid, 5)
                } else {
                    theme.grid
                },
            );
        }

        let label = button.control.label(lang, paused);
        let text_w = font::text_width(label, scale) as i32;
        let text_x = rect.x + (rect.width - text_w) / 2;
        let text_y = rect.y + (rect.height - font::line_height(scale) as i32) / 2;
        canvas.text(
            text_x,
            text_y,
            label,
            if active || hovered {
                theme.text
            } else {
                theme.muted
            },
            scale,
        );
    }
}

/// Draw the resolving/waiting message used when a session has no hop rows.
fn draw_empty_table(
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
        i18n::write_transport(&mut detail, lang, &snapshot.transport);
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

/// Compute column widths for the mini-MTR (split) table.
fn mini_column_widths(
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
    inner_w: i32,
    scale: u32,
    lang: Lang,
) -> ([i32; COLUMN_COUNT], i32) {
    let s = font::ui_scale(scale);
    let headings = table_headings();
    let col_gap = 8 * s;
    let ttl_prefix_w = font::text_width("99", scale) as i32 + 6 * s;
    let mut text_need = [0_i32; COLUMN_COUNT];
    for (index, heading) in headings.iter().enumerate() {
        text_need[index] = font::text_width(heading.get(lang), scale) as i32;
    }
    let mut buffer = TextBuf::<128>::new();
    for hop in &snapshot.hops {
        let metrics = effective_hop_metrics(hop, focus_stats);
        let ip_w = {
            buffer.clear();
            write_hop_ip(&mut buffer, hop);
            font::text_width(buffer.as_str(), scale) as i32
        };
        let ptr_w = hop
            .name
            .as_deref()
            .map_or(0, |name| font::text_width(name, scale) as i32);
        let asn_w = hop.asn.map_or(0, |asn| {
            use std::fmt::Write as _;
            buffer.clear();
            let _ = write!(buffer, "{asn}");
            font::text_width(buffer.as_str(), scale) as i32
        });
        text_need[0] = text_need[0].max(ttl_prefix_w + ip_w.max(ptr_w).max(asn_w));

        let text = buffer.u64(metrics.sent);
        text_need[1] = text_need[1].max(font::text_width(text, scale) as i32);
        let lost_packets = metrics.sent.saturating_sub(metrics.recv);
        let text = buffer.u64(lost_packets);
        text_need[2] = text_need[2].max(font::text_width(text, scale) as i32);
        let text = buffer.one_decimal(metrics.loss_pct.clamp(0.0, 100.0));
        text_need[3] = text_need[3].max(font::text_width(text, scale) as i32);
        let text = buffer.optional_one_decimal(metrics.avg_ms);
        text_need[4] = text_need[4].max(font::text_width(text, scale) as i32);
        let text = buffer.optional_one_decimal(metrics.min_ms);
        text_need[5] = text_need[5].max(font::text_width(text, scale) as i32);
        let text = buffer.optional_one_decimal(metrics.max_ms);
        text_need[6] = text_need[6].max(font::text_width(text, scale) as i32);
        let text = buffer.optional_one_decimal(metrics.stddev_ms);
        text_need[7] = text_need[7].max(font::text_width(text, scale) as i32);
        let text = buffer.optional_one_decimal(metrics.jitter_ms);
        text_need[8] = text_need[8].max(font::text_width(text, scale) as i32);
    }

    let mut need = [0_i32; COLUMN_COUNT];
    for (index, value) in need.iter_mut().enumerate() {
        *value = text_need[index] + col_gap;
    }
    let need_sum: i32 = need.iter().sum();
    let mut widths = [0_i32; COLUMN_COUNT];
    if need_sum <= inner_w {
        widths = need;
        widths[0] += inner_w - need_sum;
    } else {
        let non_id_sum: i32 = need_sum - need[0];
        let min_id = (130 * s).min(need[0]);
        if non_id_sum + min_id <= inner_w {
            widths = need;
            widths[0] = inner_w - non_id_sum;
        } else {
            let tight_gap = 2 * s;
            let mut tight = [0_i32; COLUMN_COUNT];
            for (index, value) in tight.iter_mut().enumerate() {
                *value = text_need[index] + tight_gap;
            }
            let tight_non_id: i32 = tight.iter().sum::<i32>() - tight[0];
            if tight_non_id + min_id <= inner_w {
                widths = tight;
                widths[0] = inner_w - tight_non_id;
            } else {
                let tight_sum: i32 = tight.iter().sum::<i32>().max(1);
                let mut used = 0_i32;
                for (index, base) in tight.iter().enumerate() {
                    let width = if index == tight.len() - 1 {
                        (inner_w - used).max(1)
                    } else {
                        ((i64::from(inner_w) * i64::from(*base)) / i64::from(tight_sum)) as i32
                    };
                    widths[index] = width.max(1);
                    used += widths[index];
                }
            }
        }
    }
    (widths, ttl_prefix_w)
}

/// Draw the statistics table, returning `(clamped_offset, hovered_clipped_ptr)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_table(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
    copy_flash: Option<CopyFlash>,
    offset: usize,
    selected: Option<usize>,
    hovered: Option<usize>,
    pointer: Option<(i32, i32)>,
    lang: Lang,
) -> (usize, Option<TableTooltip>) {
    let panel = layout.stats;
    if panel.is_empty() {
        return (0, None);
    }
    if layout.mtr_only {
        return draw_mtr_table(
            canvas,
            theme,
            layout,
            scale,
            snapshot,
            focus_stats,
            copy_flash,
            offset,
            selected,
            hovered,
            pointer,
            lang,
        );
    }
    canvas.fill(panel, theme.panel);
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let top = panel.y;
    let inner_x = panel.x + s;
    let header_h = layout.metrics.table_header_h;
    let row_h = data_row_height(layout);
    let rows_top = top + header_h;
    let avail_h = (panel.bottom() - rows_top).max(0);
    let visible = (avail_h / row_h).max(0) as usize;
    let draw_rows = if avail_h > 0 {
        ((avail_h + row_h - 1) / row_h) as usize
    } else {
        0
    };
    let count = snapshot.hops.len();
    let max_offset = count.saturating_sub(visible);
    let offset = offset.min(max_offset);
    let scrollbar_w = if max_offset > 0 { 8 * s } else { 0 };
    let inner_w = (panel.width - s - scrollbar_w - 2 * s).max(0);
    let block_w = inner_w + 2 * s;

    if count == 0 {
        return draw_empty_table(canvas, theme, layout, scale, snapshot, lang);
    }

    let headings = table_headings();
    let (widths, ttl_prefix_w) = mini_column_widths(snapshot, focus_stats, inner_w, scale, lang);

    let header_rect = Rect::new(inner_x, top, block_w, header_h);
    canvas.fill(header_rect, theme.panel_alt);
    canvas.hline(inner_x, top + header_h - 1, block_w, theme.grid);
    let table_x = inner_x + 2 * s;
    let mut x = table_x;
    for (index, heading) in headings.iter().enumerate() {
        let width = widths[index];
        let room = (width - 2 * s).max(1);
        let label = heading.get(lang);
        let text_w = font::text_width(label, scale) as i32;
        let align = if index == 0 {
            Align::Left
        } else {
            Align::Center
        };
        let draw_x = aligned_x(x, width, text_w, align);
        canvas.text_fit(
            draw_x,
            top + (header_h - line_h) / 2,
            label,
            theme.muted,
            scale,
            room as u32,
        );
        if index == 0 && focus_stats.is_some() && width > text_w + 56 * s {
            draw_focus_header_badge(canvas, theme, x + width, top, header_h, scale, lang);
        }
        x += width;
    }

    let target_ttl = snapshot.target_index();
    let row_sep = blend(theme.grid, theme.panel, 3);
    let col_sep = blend(theme.grid, theme.panel, 3);
    let subtle_muted = blend(theme.muted, theme.panel, 4);
    let mut table_tooltip: Option<TableTooltip> = None;
    let mut selected_outline: Option<(Rect, u32)> = None;
    let rows_clip = Rect::new(inner_x, rows_top, block_w, avail_h);
    canvas.set_clip(Some(rows_clip));
    for row in 0..draw_rows {
        let index = offset + row;
        let Some(hop) = snapshot.hops.get(index) else {
            break;
        };
        let row_rect = Rect::new(inner_x, rows_top + row as i32 * row_h, block_w, row_h);
        let is_target = target_ttl == Some(index);
        let is_selected = selected == Some(index);
        if is_selected {
            canvas.fill(row_rect, theme.row_selected);
            selected_outline = Some((
                row_rect,
                if is_target {
                    theme.target
                } else {
                    theme.accent
                },
            ));
        } else if hovered == Some(index) {
            canvas.fill(row_rect, theme.row_hover);
        } else if is_target {
            canvas.fill(row_rect, theme.target_bg);
        }
        if row > 0 {
            canvas.hline(inner_x, row_rect.y, block_w, row_sep);
        }
        let stack_gap = s;
        let stack_h = 3 * line_h + 2 * stack_gap;
        let line1_y = row_rect.y + ((row_h - stack_h).max(0)) / 2;
        let line2_y = line1_y + line_h + stack_gap;
        let line3_y = line2_y + line_h + stack_gap;
        let mid_y = row_rect.y + (row_h - line_h) / 2;

        // Stacked 3-line "IP, PTR, ASN" cell:
        // Line 1: hop # + IP address
        // Line 2: PTR hostname (below IP)
        // Line 3: ASN (below PTR)
        let mut x = table_x;
        let id_col_w = widths[0];
        let mut number = TextBuf::<16>::new();
        let hop_text = number.u64(u64::from(hop.ttl));
        let hop_color = if is_target {
            theme.target
        } else {
            theme.hop_color(hop.ttl)
        };
        let hop_w = font::text_width(hop_text, scale) as i32;
        let hop_x = x + (ttl_prefix_w - 6 * s - hop_w).max(0);
        canvas.text_fit(
            hop_x,
            line1_y,
            hop_text,
            hop_color,
            scale,
            ttl_prefix_w.max(1) as u32,
        );

        let content_x = x + ttl_prefix_w;
        let id_room = (id_col_w - ttl_prefix_w - 2 * s).max(1);
        let mut ip_buf = TextBuf::<56>::new();
        write_hop_ip(&mut ip_buf, hop);
        let ip_text = ip_buf.as_str();
        let ip_w = font::text_width(ip_text, scale) as i32;
        if hop.addr.is_some() && !hop.alternates.is_empty() && ip_w <= id_room {
            if let Some(addr) = hop.addr {
                let plus_rect = ecmp_marker_rect(content_x, line1_y, line_h, ip_text, addr, scale);
                if pointer.is_some_and(|(px, py)| {
                    rows_clip.contains(px, py) && plus_rect.contains(px, py)
                }) {
                    table_tooltip = Some(TableTooltip::Ecmp(index));
                }
            }
        }
        if let (Some(flash), Some(addr)) = (
            copy_flash
                .filter(|f| f.hop_index == index && f.responder == 0 && f.field == CopyField::Ip),
            hop.addr,
        ) {
            use std::fmt::Write as _;
            let mut addr_only = TextBuf::<48>::new();
            let _ = write!(addr_only, "{addr}");
            let w = (font::text_width(addr_only.as_str(), scale) as i32).min(id_room);
            draw_copy_flash_halo(
                canvas,
                theme,
                Rect::new(content_x, line1_y, w, line_h),
                scale,
                flash.alpha,
            );
        }
        canvas.text_fit(
            content_x,
            line1_y,
            ip_text,
            if hop.addr.is_some() {
                theme.text
            } else {
                theme.muted
            },
            scale,
            id_room as u32,
        );
        if line2_y + line_h <= row_rect.bottom() {
            match hop.name.as_deref() {
                Some(ptr) => {
                    if let Some(flash) = copy_flash.filter(|f| {
                        f.hop_index == index && f.responder == 0 && f.field == CopyField::Ptr
                    }) {
                        let w = (font::text_width(ptr, scale) as i32).min(id_room);
                        draw_copy_flash_halo(
                            canvas,
                            theme,
                            Rect::new(content_x, line2_y, w, line_h),
                            scale,
                            flash.alpha,
                        );
                    }
                    canvas.text_fit(content_x, line2_y, ptr, theme.muted, scale, id_room as u32);
                    if font::text_width(ptr, scale) as i32 > id_room {
                        let ptr_rect = Rect::new(content_x, line2_y, id_room, line_h);
                        if pointer.is_some_and(|(px, py)| {
                            rows_clip.contains(px, py) && ptr_rect.contains(px, py)
                        }) {
                            table_tooltip = Some(TableTooltip::Ptr(index));
                        }
                    }
                }
                None => {
                    canvas.text_fit(
                        content_x,
                        line2_y,
                        "--",
                        subtle_muted,
                        scale,
                        id_room as u32,
                    );
                }
            }
        }
        if line3_y + line_h <= row_rect.bottom() {
            if let Some(asn) = hop.asn {
                use std::fmt::Write as _;
                let mut asn_buf = TextBuf::<16>::new();
                let _ = write!(asn_buf, "{asn}");
                if let Some(flash) = copy_flash.filter(|f| {
                    f.hop_index == index && f.responder == 0 && f.field == CopyField::Asn
                }) {
                    let w = (font::text_width(asn_buf.as_str(), scale) as i32).min(id_room);
                    draw_copy_flash_halo(
                        canvas,
                        theme,
                        Rect::new(content_x, line3_y, w, line_h),
                        scale,
                        flash.alpha,
                    );
                }
                canvas.text_fit(
                    content_x,
                    line3_y,
                    asn_buf.as_str(),
                    theme.muted,
                    scale,
                    id_room as u32,
                );
            } else {
                canvas.text_fit(
                    content_x,
                    line3_y,
                    "--",
                    subtle_muted,
                    scale,
                    id_room as u32,
                );
            }
        }
        x += id_col_w;

        let metrics = effective_hop_metrics(hop, focus_stats);
        let mut sent = TextBuf::<24>::new();
        let mut lost_p = TextBuf::<24>::new();
        let mut loss = TextBuf::<24>::new();
        let mut avg = TextBuf::<24>::new();
        let mut min = TextBuf::<24>::new();
        let mut max = TextBuf::<24>::new();
        let mut stddev = TextBuf::<24>::new();
        let mut jitter = TextBuf::<24>::new();
        let lost_packets = metrics.sent.saturating_sub(metrics.recv);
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
        let cells: [(&str, u32); 8] = [
            (sent.u64(metrics.sent), theme.muted),
            (lost_p.u64(lost_packets), lost_p_color),
            (
                loss.one_decimal(metrics.loss_pct.clamp(0.0, 100.0)),
                row_loss_color,
            ),
            (avg.optional_one_decimal(metrics.avg_ms), theme.text),
            (min.optional_one_decimal(metrics.min_ms), theme.muted),
            (max.optional_one_decimal(metrics.max_ms), theme.muted),
            (stddev.optional_one_decimal(metrics.stddev_ms), theme.muted),
            (jitter.optional_one_decimal(metrics.jitter_ms), theme.muted),
        ];
        for (cell_index, (text, color)) in cells.iter().enumerate() {
            let width = widths[1 + cell_index];
            let room = (width - 2 * s).max(1);
            let text_w = font::text_width(text, scale) as i32;
            let draw_x = aligned_x(x, width, text_w, Align::Center);
            canvas.text_fit(draw_x, mid_y, text, *color, scale, room as u32);
            x += width;
        }
    }
    canvas.set_clip(None);

    // Subtle vertical column dividers spanning the table header and rows viewport.
    draw_column_dividers(
        canvas,
        table_x,
        &widths,
        top,
        (panel.bottom() - top).max(0),
        s,
        col_sep,
    );

    if let Some((rect, color)) = selected_outline {
        canvas.set_clip(Some(rows_clip));
        canvas.outline(rect, color);
        canvas.set_clip(None);
    }

    if max_offset > 0 {
        draw_scrollbar(
            canvas,
            theme,
            panel.right() - scrollbar_w,
            rows_top,
            scrollbar_w,
            avail_h,
            visible,
            count,
            offset,
            max_offset,
            s,
        );
    }
    (offset, table_tooltip)
}

fn draw_column_dividers(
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

#[allow(clippy::too_many_arguments)]
fn draw_scrollbar(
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
        theme.muted,
    );
}

/// Columns in the full-window MTR table: every identity field is its own
/// column so dense sessions stay readable.
const MTR_COLUMN_COUNT: usize = 12;

fn mtr_headings() -> [Text; MTR_COLUMN_COUNT] {
    [
        i18n::COL_HOP,
        i18n::COL_IP,
        i18n::COL_PTR,
        i18n::COL_ASN,
        i18n::COL_SENT,
        i18n::COL_LOST_PACKETS,
        i18n::COL_LOSS,
        i18n::COL_AVG,
        i18n::COL_MIN,
        i18n::COL_MAX,
        i18n::COL_STDEV,
        i18n::COL_JITTER,
    ]
}

/// Row height for the active table presentation. The MTR view uses compact
/// single-line rows; the split view stacks IP/PTR/ASN and needs three lines.
pub(crate) fn data_row_height(layout: &Layout) -> i32 {
    if layout.mtr_only {
        layout.metrics.table_header_h.max(1)
    } else {
        layout.metrics.table_row_h.max(1)
    }
}

/// Number of MTR rows for one hop: the primary responder plus one row per
/// alternate, matching `mtr`'s stacked ECMP display.
fn mtr_hop_rows(hop: &HopSnapshot) -> usize {
    if hop.addr.is_some() {
        1 + hop.alternates.len()
    } else {
        1
    }
}

/// Total display rows in the MTR view.
fn mtr_display_rows(snapshot: &Snapshot) -> usize {
    snapshot.hops.iter().map(mtr_hop_rows).sum()
}

/// Map a display row to `(hop index, responder index)`. Responder 0 is the
/// primary address; 1.. are the stacked alternates.
fn mtr_row(snapshot: &Snapshot, mut row: usize) -> Option<(usize, usize)> {
    for (index, hop) in snapshot.hops.iter().enumerate() {
        let rows = mtr_hop_rows(hop);
        if row < rows {
            return Some((index, row));
        }
        row -= rows;
    }
    None
}

/// First display row of a hop.
fn mtr_hop_row(snapshot: &Snapshot, hop: usize) -> usize {
    snapshot.hops.iter().take(hop).map(mtr_hop_rows).sum()
}

/// Outer rectangle for a selected hop and all of its stacked ECMP responders.
///
/// Drawing one rectangle around the whole group keeps the shared boundaries
/// between the primary and its alternates to a single pixel line.
fn mtr_selected_rect(
    snapshot: &Snapshot,
    selected: Option<usize>,
    offset: usize,
    rows_top: i32,
    row_h: i32,
    x: i32,
    width: i32,
) -> Option<Rect> {
    let hop_index = selected?;
    let hop = snapshot.hops.get(hop_index)?;
    let start_row = mtr_hop_row(snapshot, hop_index);
    let top = rows_top + (start_row as i32 - offset as i32) * row_h;
    Some(Rect::new(x, top, width, (mtr_hop_rows(hop) as i32) * row_h))
}

fn mtr_align(index: usize) -> Align {
    if (1..=3).contains(&index) {
        Align::Left
    } else {
        Align::Center
    }
}

fn write_hop_ip(out: &mut impl std::fmt::Write, hop: &crate::model::HopSnapshot) {
    if let Some(addr) = hop.addr {
        let _ = write!(out, "{addr}");
        if !hop.alternates.is_empty() {
            let _ = write!(out, " +{}", hop.alternates.len());
        }
    } else {
        let _ = out.write_str("* * *");
    }
}

/// Rectangle occupied by the `+N` suffix of a multipath identity cell.
fn ecmp_marker_rect(
    content_x: i32,
    line_y: i32,
    line_h: i32,
    ip_text: &str,
    addr: IpAddr,
    scale: u32,
) -> Rect {
    use std::fmt::Write as _;
    let mut addr_buf = TextBuf::<48>::new();
    let _ = write!(addr_buf, "{addr}");
    let addr_w = font::text_width(addr_buf.as_str(), scale) as i32;
    let ip_w = font::text_width(ip_text, scale) as i32;
    Rect::new(content_x + addr_w, line_y, (ip_w - addr_w).max(1), line_h)
}

fn mtr_column_widths(
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
    inner_w: i32,
    scale: u32,
    lang: Lang,
) -> [i32; 12] {
    use std::fmt::Write as _;
    let s = font::ui_scale(scale);
    let gap = 4 * s;
    let headings = mtr_headings();
    let mut need = [0_i32; MTR_COLUMN_COUNT];
    for (index, heading) in headings.iter().enumerate() {
        need[index] = font::text_width(heading.get(lang), scale) as i32 + gap;
    }
    let mut buffer = TextBuf::<64>::new();
    for hop in &snapshot.hops {
        buffer.clear();
        buffer.u64(u64::from(hop.ttl));
        need[0] = need[0].max(font::text_width(buffer.as_str(), scale) as i32 + gap);

        buffer.clear();
        if let Some(addr) = hop.addr {
            let _ = write!(buffer, "{addr}");
            need[1] = need[1].max(font::text_width(buffer.as_str(), scale) as i32 + gap);
        }
        for addr in &hop.alternates {
            buffer.clear();
            let _ = write!(buffer, "{addr}");
            let indent = 2 * s;
            need[1] = need[1].max(font::text_width(buffer.as_str(), scale) as i32 + indent + gap);
        }

        let ptr_w = hop
            .name
            .as_deref()
            .map_or(0, |name| font::text_width(name, scale) as i32)
            .min(340 * s);
        need[2] = need[2].max(ptr_w + gap);

        buffer.clear();
        if let Some(asn) = hop.asn {
            let _ = write!(buffer, "{asn}");
        } else {
            // Reserve a stable, realistic ASN width rather than the absolute
            // 10-digit u32 maximum, which would crowd out the IP column at 2x.
            let _ = std::fmt::Write::write_str(&mut buffer, "1234567");
        }
        need[3] = need[3].max(font::text_width(buffer.as_str(), scale) as i32 + gap);

        let metrics = effective_hop_metrics(hop, focus_stats);
        let lost_packets = metrics.sent.saturating_sub(metrics.recv);
        buffer.clear();
        let text = buffer.u64(metrics.sent);
        need[4] = need[4].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.u64(lost_packets);
        need[5] = need[5].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.one_decimal(metrics.loss_pct.clamp(0.0, 100.0));
        need[6] = need[6].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.optional_one_decimal(metrics.avg_ms);
        need[7] = need[7].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.optional_one_decimal(metrics.min_ms);
        need[8] = need[8].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.optional_one_decimal(metrics.max_ms);
        need[9] = need[9].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.optional_one_decimal(metrics.stddev_ms);
        need[10] = need[10].max(font::text_width(text, scale) as i32 + gap);
        buffer.clear();
        let text = buffer.optional_one_decimal(metrics.jitter_ms);
        need[11] = need[11].max(font::text_width(text, scale) as i32 + gap);
    }

    let mut widths = need;
    let sum: i32 = widths.iter().sum();
    if sum < inner_w {
        widths[2] += inner_w - sum;
        return widths;
    }
    let mut deficit = sum - inner_w;
    for (index, minimum) in [(2, 70 * s), (1, 100 * s), (2, 24 * s)] {
        let free = (widths[index] - minimum).max(0);
        let take = free.min(deficit);
        widths[index] -= take;
        deficit -= take;
        if deficit == 0 {
            return widths;
        }
    }
    let total: i32 = widths.iter().sum::<i32>().max(1);
    let mut used = 0_i32;
    for (index, width) in widths.iter_mut().enumerate() {
        *width = if index + 1 == MTR_COLUMN_COUNT {
            (inner_w - used).max(1)
        } else {
            ((i64::from(inner_w) * i64::from(*width)) / i64::from(total)) as i32
        }
        .max(1);
        used += *width;
    }
    widths
}

/// Draw the classic full-window MTR table with separate IP, PTR, and ASN
/// columns and compact single-line rows.
#[allow(clippy::too_many_arguments)]
fn draw_mtr_table(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
    copy_flash: Option<CopyFlash>,
    offset: usize,
    selected: Option<usize>,
    hovered: Option<usize>,
    pointer: Option<(i32, i32)>,
    lang: Lang,
) -> (usize, Option<TableTooltip>) {
    use std::fmt::Write as _;
    let panel = layout.stats;
    canvas.fill(panel, theme.panel);
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let top = panel.y;
    let inner_x = panel.x + s;
    let header_h = layout.metrics.table_header_h;
    let row_h = data_row_height(layout);
    let rows_top = top + header_h;
    let avail_h = (panel.bottom() - rows_top).max(0);
    let visible = (avail_h / row_h).max(0) as usize;
    let draw_rows = if avail_h > 0 {
        ((avail_h + row_h - 1) / row_h) as usize
    } else {
        0
    };
    let count = mtr_display_rows(snapshot);
    if count == 0 {
        return draw_empty_table(canvas, theme, layout, scale, snapshot, lang);
    }
    let max_offset = count.saturating_sub(visible);
    let offset = offset.min(max_offset);
    let scrollbar_w = if max_offset > 0 { 8 * s } else { 0 };
    let inner_w = (panel.width - s - scrollbar_w - 2 * s).max(0);
    let block_w = inner_w + 2 * s;
    let widths = mtr_column_widths(snapshot, focus_stats, inner_w, scale, lang);
    let headings = mtr_headings();

    let header_rect = Rect::new(inner_x, top, block_w, header_h);
    canvas.fill(header_rect, theme.panel_alt);
    canvas.hline(inner_x, top + header_h - 1, block_w, theme.grid);
    let table_x = inner_x + 2 * s;
    let mut x = table_x;
    for (index, heading) in headings.iter().enumerate() {
        let width = widths[index];
        let room = (width - 4 * s).max(1);
        let label = heading.get(lang);
        let text_w = font::text_width(label, scale) as i32;
        let draw_x = aligned_x(x + 2 * s, width - 4 * s, text_w, mtr_align(index));
        canvas.text_fit(
            draw_x,
            top + (header_h - line_h) / 2,
            label,
            theme.muted,
            scale,
            room as u32,
        );
        if index == 2 && focus_stats.is_some() && width > text_w + 56 * s {
            draw_focus_header_badge(canvas, theme, x + width, top, header_h, scale, lang);
        }
        x += width;
    }

    let target_ttl = snapshot.target_index();
    let selected_rect = mtr_selected_rect(
        snapshot, selected, offset, rows_top, row_h, inner_x, block_w,
    );
    let row_sep = blend(theme.grid, theme.panel, 3);
    let col_sep = blend(theme.grid, theme.panel, 3);
    let subtle_muted = blend(theme.muted, theme.panel, 4);
    let mut table_tooltip: Option<TableTooltip> = None;
    let rows_clip = Rect::new(inner_x, rows_top, block_w, avail_h);
    canvas.set_clip(Some(rows_clip));
    for row in 0..draw_rows {
        let display_row = offset + row;
        let Some((index, responder)) = mtr_row(snapshot, display_row) else {
            break;
        };
        let hop = &snapshot.hops[index];
        let row_rect = Rect::new(inner_x, rows_top + row as i32 * row_h, block_w, row_h);
        let is_target = target_ttl == Some(index);
        let is_selected = selected == Some(index);
        if is_selected {
            canvas.fill(row_rect, theme.row_selected);
        } else if hovered == Some(index) {
            canvas.fill(row_rect, theme.row_hover);
        } else if is_target {
            canvas.fill(row_rect, theme.target_bg);
        }
        if responder == 0 && row > 0 {
            canvas.hline(inner_x, row_rect.y, block_w, row_sep);
        }
        let text_y = row_rect.y + (row_h - line_h).max(0) / 2;
        let mut x = table_x;

        if responder == 0 {
            let mut number = TextBuf::<16>::new();
            let hop_text = number.u64(u64::from(hop.ttl));
            draw_mtr_cell(
                canvas,
                theme,
                x,
                widths[0],
                text_y,
                hop_text,
                if is_target {
                    theme.target
                } else {
                    theme.hop_color(hop.ttl)
                },
                scale,
                Align::Center,
                s,
            );
        }
        x += widths[0];

        let (addr, indent) = if responder == 0 {
            (hop.addr, 0)
        } else {
            (hop.alternates.get(responder - 1).copied(), 2 * s)
        };
        let mut ip_buf = TextBuf::<64>::new();
        let ip_text = if let Some(addr) = addr {
            let _ = write!(ip_buf, "{addr}");
            ip_buf.as_str()
        } else {
            "* * *"
        };
        if let (Some(flash), Some(_)) = (
            copy_flash.filter(|f| {
                f.hop_index == index && f.responder == responder && f.field == CopyField::Ip
            }),
            addr,
        ) {
            let room = (widths[1] - indent - 4 * s).max(1);
            let w = (font::text_width(ip_text, scale) as i32).min(room);
            draw_copy_flash_halo(
                canvas,
                theme,
                Rect::new(x + indent + 2 * s, text_y, w, line_h),
                scale,
                flash.alpha,
            );
        }
        draw_mtr_cell(
            canvas,
            theme,
            x + indent,
            (widths[1] - indent).max(1),
            text_y,
            ip_text,
            if addr.is_some() {
                theme.text
            } else {
                theme.muted
            },
            scale,
            Align::Left,
            s,
        );
        x += widths[1];

        let ptr = if responder == 0 {
            hop.name.as_deref()
        } else {
            None
        };
        if let (Some(flash), Some(ptr_str)) = (
            copy_flash.filter(|f| {
                f.hop_index == index && f.responder == responder && f.field == CopyField::Ptr
            }),
            ptr,
        ) {
            let room = (widths[2] - 4 * s).max(1);
            let w = (font::text_width(ptr_str, scale) as i32).min(room);
            draw_copy_flash_halo(
                canvas,
                theme,
                Rect::new(x + 2 * s, text_y, w, line_h),
                scale,
                flash.alpha,
            );
        }
        draw_mtr_cell(
            canvas,
            theme,
            x,
            widths[2],
            text_y,
            ptr.unwrap_or("--"),
            if ptr.is_some() {
                theme.muted
            } else {
                subtle_muted
            },
            scale,
            Align::Left,
            s,
        );
        if let Some(ptr) = ptr {
            let room = (widths[2] - 4 * s).max(1);
            if font::text_width(ptr, scale) as i32 > room {
                let id_cell = Rect::new(x, row_rect.y, widths[2], row_h);
                if pointer
                    .is_some_and(|(px, py)| rows_clip.contains(px, py) && id_cell.contains(px, py))
                {
                    table_tooltip = Some(TableTooltip::Ptr(index));
                }
            }
        }
        x += widths[2];

        let asn = if responder == 0 { hop.asn } else { None };
        let mut asn_buf = TextBuf::<24>::new();
        let asn_text = if let Some(asn) = asn {
            let _ = write!(asn_buf, "{asn}");
            asn_buf.as_str()
        } else {
            "--"
        };
        if let (Some(flash), Some(_)) = (
            copy_flash.filter(|f| {
                f.hop_index == index && f.responder == responder && f.field == CopyField::Asn
            }),
            asn,
        ) {
            let room = (widths[3] - 4 * s).max(1);
            let w = (font::text_width(asn_text, scale) as i32).min(room);
            draw_copy_flash_halo(
                canvas,
                theme,
                Rect::new(x + 2 * s, text_y, w, line_h),
                scale,
                flash.alpha,
            );
        }
        draw_mtr_cell(
            canvas,
            theme,
            x,
            widths[3],
            text_y,
            asn_text,
            if asn.is_some() {
                theme.muted
            } else {
                subtle_muted
            },
            scale,
            Align::Left,
            s,
        );
        x += widths[3];

        if responder != 0 {
            continue;
        }

        let metrics = effective_hop_metrics(hop, focus_stats);
        let mut sent = TextBuf::<24>::new();
        let mut lost_p = TextBuf::<24>::new();
        let mut loss = TextBuf::<24>::new();
        let mut avg = TextBuf::<24>::new();
        let mut min = TextBuf::<24>::new();
        let mut max = TextBuf::<24>::new();
        let mut stddev = TextBuf::<24>::new();
        let mut jitter = TextBuf::<24>::new();
        let lost_packets = metrics.sent.saturating_sub(metrics.recv);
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
        let cells: [(&str, u32); 8] = [
            (sent.u64(metrics.sent), theme.muted),
            (lost_p.u64(lost_packets), lost_p_color),
            (
                loss.one_decimal(metrics.loss_pct.clamp(0.0, 100.0)),
                row_loss_color,
            ),
            (avg.optional_one_decimal(metrics.avg_ms), theme.text),
            (min.optional_one_decimal(metrics.min_ms), theme.muted),
            (max.optional_one_decimal(metrics.max_ms), theme.muted),
            (stddev.optional_one_decimal(metrics.stddev_ms), theme.muted),
            (jitter.optional_one_decimal(metrics.jitter_ms), theme.muted),
        ];
        for (cell_index, (text, color)) in cells.iter().enumerate() {
            let column = 4 + cell_index;
            draw_mtr_cell(
                canvas,
                theme,
                x,
                widths[column],
                text_y,
                text,
                *color,
                scale,
                Align::Center,
                s,
            );
            x += widths[column];
        }
    }
    canvas.set_clip(None);

    draw_column_dividers(
        canvas,
        table_x,
        &widths,
        top,
        (panel.bottom() - top).max(0),
        s,
        col_sep,
    );

    if let Some(rect) = selected_rect {
        let selected_hop = selected.unwrap_or(0);
        let color = if target_ttl == Some(selected_hop) {
            theme.target
        } else {
            theme.accent
        };
        canvas.set_clip(Some(rows_clip));
        canvas.outline(rect, color);
        canvas.set_clip(None);
    }

    if max_offset > 0 {
        draw_scrollbar(
            canvas,
            theme,
            panel.right() - scrollbar_w,
            rows_top,
            scrollbar_w,
            avail_h,
            visible,
            count,
            offset,
            max_offset,
            s,
        );
    }
    (offset, table_tooltip)
}

#[allow(clippy::too_many_arguments)]
fn draw_mtr_cell(
    canvas: &mut Canvas,
    _theme: &Theme,
    x: i32,
    width: i32,
    y: i32,
    text: &str,
    color: u32,
    scale: u32,
    align: Align,
    s: i32,
) {
    let room = (width - 4 * s).max(1);
    let text_w = font::text_width(text, scale) as i32;
    let draw_x = aligned_x(x + 2 * s, width - 4 * s, text_w, align);
    canvas.text_fit(draw_x, y, text, color, scale, room as u32);
}

/// Draw a custom GUI-styled floating tooltip near `(anchor_x, anchor_y)`.
/// Draw a transient status toast over the bottom-left of the body.
pub(crate) fn draw_status_toast(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    status: Option<&FooterStatus>,
) {
    let Some(status) = status else {
        return;
    };
    if layout.body.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let pad_x = 10 * s;
    let pad_y = 5 * s;
    let line_h = font::line_height(scale) as i32;
    let max_w = (layout.body.width - 2 * layout.metrics.margin).max(1);
    let text_w = font::text_width(&status.text, scale) as i32;
    let box_w = (text_w + 2 * pad_x).clamp(1, max_w);
    let box_h = line_h + 2 * pad_y;
    if box_h > layout.body.height {
        return;
    }
    let x = layout.body.x + layout.metrics.margin;
    let y = layout.body.bottom() - layout.metrics.margin - box_h;
    let rect = Rect::new(x, y, box_w, box_h);
    let (border, text) = match status.kind {
        StatusKind::Info => (theme.grid, theme.text),
        StatusKind::Success => (theme.accent, theme.accent),
        StatusKind::Error => (theme.loss, theme.loss),
    };
    let radius = 3 * s;
    canvas.fill_rounded_rect(rect, radius, theme.panel_alt);
    canvas.outline_rounded_rect(rect, radius, border);
    canvas.text_fit(
        rect.x + pad_x,
        rect.y + pad_y,
        &status.text,
        text,
        scale,
        (rect.width - 2 * pad_x).max(0) as u32,
    );
}

/// Draw a short text tooltip near the pointer, clamped inside the canvas.
///
/// `text` may contain `\n`; each line is drawn in the same panel. This is used
/// for the multipath `+N` list, where every responder gets its own line.
pub(crate) fn draw_tooltip(
    canvas: &mut Canvas,
    theme: &Theme,
    anchor_x: i32,
    anchor_y: i32,
    text: &str,
    scale: u32,
) {
    if text.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let pad_x = 8 * s;
    let pad_y = 5 * s;
    let line_h = font::line_height(scale) as i32;
    let line_step = line_h + s;
    let max_w = (canvas.width() as i32 - 16 * s).max(40 * s);
    let content_max = (max_w - 2 * pad_x).max(1);
    let mut widest = 0_i32;
    let mut line_count = 0_i32;
    for line in text.split('\n') {
        widest = widest.max(font::text_width(line, scale) as i32);
        line_count += 1;
    }
    let text_w = widest.min(content_max);
    let box_w = text_w + 2 * pad_x;
    let box_h = line_h + (line_count - 1).max(0) * line_step + 2 * pad_y;
    let x = (anchor_x + 12 * s)
        .min(canvas.width() as i32 - box_w - 8 * s)
        .max(8 * s);
    let below_y = anchor_y + 18 * s;
    let max_y = (canvas.height() as i32 - box_h - 8 * s).max(8 * s);
    let y = if below_y <= max_y {
        below_y
    } else {
        (anchor_y - box_h - 8 * s).clamp(8 * s, max_y)
    };
    let rect = Rect::new(x, y, box_w, box_h);
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(rect.x + 2 * s, rect.y + 3 * s, rect.width, rect.height),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(rect, radius, theme.panel);
    canvas.outline_rounded_rect(rect, radius, theme.grid);
    for (index, line) in text.split('\n').enumerate() {
        canvas.text_fit(
            rect.x + pad_x,
            rect.y + pad_y + index as i32 * line_step,
            line,
            theme.text,
            scale,
            content_max as u32,
        );
    }
}

/// Draw a square `×` close control, matching the Help overlay's chrome.
pub(crate) fn draw_close_button(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    scale: u32,
    hovered: bool,
) {
    let s = font::ui_scale(scale);
    if hovered {
        canvas.fill_rounded_rect(rect, 3 * s, theme.row_hover);
        canvas.outline_rounded_rect(rect, 3 * s, theme.grid);
    }
    let color = if hovered { theme.text } else { theme.muted };
    let arm = ((rect.height - 12 * s) / 2).max(3 * s);
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;
    canvas.aa_line(cx - arm, cy - arm, cx + arm, cy + arm, color);
    canvas.aa_line(cx - arm, cy + arm, cx + arm, cy - arm, color);
}

/// Compute the Help overlay card rectangle and its top-right `×` close button.
pub(crate) fn help_card_and_close(layout: &Layout, scale: u32, lang: Lang) -> (Rect, Rect) {
    let s = font::ui_scale(scale);
    let pad = 16 * s;
    let line_h = font::line_height(scale) as i32;
    let row_step = line_h + 6 * s;
    let title_h = line_h + 10 * s;
    let note_pad = 10 * s;
    let notes = [i18n::HELP_UNITS, i18n::HELP_ICMP];
    let width = (layout.width - 2 * pad).min(760 * s).max(1);
    let note_inner_w = (width - 2 * pad - 2 * note_pad).max(0) as u32;
    let note_lines: usize = notes
        .iter()
        .map(|note| wrapped_line_count(note.get(lang), note_inner_w, scale, 32))
        .sum();
    let note_h = note_lines as i32 * (line_h + 2 * s) + 2 * note_pad;
    let shortcuts_h = 9 * row_step;
    let height = (pad + title_h + 10 * s + shortcuts_h + 4 * s + note_h + pad)
        .min((layout.height - 2 * layout.metrics.margin).max(1));
    let rect = Rect::new(
        (layout.width - width) / 2,
        (layout.height - height) / 2,
        width,
        height,
    );
    let close_side = (line_h + 8 * s).min(24 * s).max(16 * s);
    let close = Rect::new(
        rect.right() - pad - close_side,
        rect.y + pad - 3 * s,
        close_side,
        close_side,
    );
    (rect, close)
}

/// Draw the dark or light help overlay.
pub(crate) fn draw_help(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    hover: Option<(i32, i32)>,
    lang: Lang,
) {
    let s = font::ui_scale(scale);
    // Subtle backdrop scrim so the help card floats cleanly above the graph.
    canvas.fill_rect_alpha(0, 0, layout.width, layout.height, 0x0000_0000, 110);

    let shortcuts: [(&str, Text); 9] = [
        ("Space", i18n::HELP_SPACE),
        ("R", i18n::HELP_RESET),
        ("1-6", i18n::HELP_TIMEFRAMES),
        ("T", i18n::HELP_THEME),
        ("W", i18n::HELP_CLOSE),
        ("+ / -", i18n::HELP_INTERVAL),
        ("Enter", i18n::HELP_FOCUS),
        ("Up / Down", i18n::HELP_SCROLL),
        ("Drag / Wheel", i18n::HELP_DRAG),
    ];
    let notes = [i18n::HELP_UNITS, i18n::HELP_ICMP];
    let pad = 16 * s;
    let line_h = font::line_height(scale) as i32;
    let row_step = line_h + 6 * s;
    let title_h = line_h + 10 * s;
    let note_pad = 10 * s;
    let (rect, close_rect) = help_card_and_close(layout, scale, lang);
    let radius = 5 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(rect.x + 4 * s, rect.y + 4 * s, rect.width, rect.height),
        radius,
        0x0000_0000,
        84,
    );
    canvas.fill_rounded_rect(rect, radius, theme.panel);
    canvas.outline_rounded_rect(rect, radius, theme.grid);

    let title_y = rect.y + pad;
    let version_w = font::text_width(cli::RELEASE_LABEL, scale) as i32;
    let version_x = close_rect.x - 8 * s - version_w;
    let title_room = (version_x - 8 * s - (rect.x + pad)).max(0) as u32;
    canvas.text_fit(
        rect.x + pad,
        title_y,
        i18n::HELP_TITLE.get(lang),
        theme.text,
        scale,
        title_room,
    );
    if version_x > rect.x + pad {
        canvas.text(version_x, title_y, cli::RELEASE_LABEL, theme.muted, scale);
    }
    let close_hovered = hover.is_some_and(|(x, y)| close_rect.contains(x, y));
    draw_close_button(canvas, theme, close_rect, scale, close_hovered);

    let header_line_y = rect.y + pad + title_h;
    canvas.hline(
        rect.x + pad,
        header_line_y,
        (rect.width - 2 * pad).max(0),
        theme.grid,
    );

    let key_col_w = font::text_width("Drag / Wheel", scale) as i32 + 16 * s;
    let mut y = header_line_y + 10 * s;
    for (key, desc) in shortcuts {
        if y + line_h > rect.bottom() - pad {
            break;
        }
        let kw = font::text_width(key, scale) as i32 + 10 * s;
        let krect = Rect::new(rect.x + pad, y - s, kw, line_h + 2 * s);
        canvas.fill_rounded_rect(krect, 2 * s, theme.panel_alt);
        canvas.outline_rounded_rect(krect, 2 * s, theme.grid);
        canvas.text(krect.x + 5 * s, y, key, theme.accent, scale);

        let desc_x = rect.x + pad + key_col_w + 8 * s;
        let desc_w = (rect.right() - pad - desc_x).max(0) as u32;
        canvas.text_fit(desc_x, y, desc.get(lang), theme.text, scale, desc_w);
        y += row_step;
    }

    let note_rect = Rect::new(
        rect.x + pad,
        y + 4 * s,
        (rect.width - 2 * pad).max(0),
        (rect.bottom() - pad - (y + 4 * s)).max(0),
    );
    if note_rect.height >= line_h + 2 * note_pad {
        canvas.fill_rounded_rect(note_rect, 3 * s, theme.panel_alt);
        canvas.outline_rounded_rect(note_rect, 3 * s, theme.grid);
        let note_text_w = (note_rect.width - 2 * note_pad).max(0) as u32;
        let mut lines_left: usize = notes
            .iter()
            .map(|note| wrapped_line_count(note.get(lang), note_text_w, scale, 32))
            .sum();
        let mut ny = note_rect.y + note_pad;
        for (idx, line) in notes.iter().enumerate() {
            if lines_left == 0 {
                break;
            }
            let (next_y, used) = draw_wrapped_text(
                canvas,
                note_rect.x + note_pad,
                ny,
                line.get(lang),
                if idx == 0 { theme.text } else { theme.muted },
                scale,
                (note_rect.width - 2 * note_pad).max(0) as u32,
                line_h + 2 * s,
                lines_left,
                note_rect.bottom() - note_pad / 2,
            );
            ny = next_y;
            lines_left = lines_left.saturating_sub(used);
        }
    }
}

/// Count the wrapped lines a text would use at a given width, without drawing.
fn wrapped_line_count(text: &str, max_width: u32, scale: u32, max_lines: usize) -> usize {
    let cell = font::cell_advance(scale) as i32;
    if cell <= 0 || max_width == 0 || max_lines == 0 {
        return 0;
    }
    let max_cells = (max_width as i32 / cell).max(1) as usize;
    let mut rest = text.trim();
    let mut used = 0_usize;
    while !rest.is_empty() && used < max_lines {
        let mut end = 0_usize;
        let mut last_space = None;
        for (cells, (index, ch)) in rest.char_indices().enumerate() {
            if cells >= max_cells {
                break;
            }
            end = index + ch.len_utf8();
            if ch == ' ' {
                last_space = Some(index);
            }
        }
        if end == 0 {
            break;
        }
        let mut cut = end;
        if end < rest.len() {
            if let Some(space) = last_space {
                if space > 0 {
                    cut = space;
                }
            }
        }
        if cut == 0 {
            cut = end;
        }
        if !rest[..cut].trim_end().is_empty() {
            used += 1;
        }
        let mut next = cut;
        while next < rest.len() {
            let ch = rest[next..].chars().next().unwrap_or(' ');
            if ch == ' ' {
                next += ch.len_utf8();
            } else {
                break;
            }
        }
        rest = &rest[next..];
    }
    used
}

/// Draw word-wrapped text without allocating, returning the next Y and lines used.
#[allow(clippy::too_many_arguments)]
fn draw_wrapped_text(
    canvas: &mut Canvas,
    x: i32,
    y: i32,
    text: &str,
    color: u32,
    scale: u32,
    max_width: u32,
    line_step: i32,
    max_lines: usize,
    bottom: i32,
) -> (i32, usize) {
    let cell = font::cell_advance(scale) as i32;
    let line_h = font::line_height(scale) as i32;
    if cell <= 0 || max_width == 0 || max_lines == 0 {
        return (y, 0);
    }
    let max_cells = (max_width as i32 / cell).max(1) as usize;
    let mut rest = text.trim();
    let mut cursor_y = y;
    let mut used = 0_usize;
    while !rest.is_empty() && used < max_lines && cursor_y + line_h <= bottom {
        let mut end = 0_usize;
        let mut last_space = None;
        for (cells, (index, ch)) in rest.char_indices().enumerate() {
            if cells >= max_cells {
                break;
            }
            end = index + ch.len_utf8();
            if ch == ' ' {
                last_space = Some(index);
            }
        }
        if end == 0 {
            break;
        }
        let mut cut = end;
        if end < rest.len() {
            if let Some(space) = last_space {
                if space > 0 {
                    cut = space;
                }
            }
        }
        if cut == 0 {
            cut = end;
        }
        let segment = rest[..cut].trim_end();
        if !segment.is_empty() {
            canvas.text_fit(x, cursor_y, segment, color, scale, max_width);
        }
        cursor_y += line_step;
        used += 1;
        let mut next = cut;
        while next < rest.len() {
            let ch = rest[next..].chars().next().unwrap_or(' ');
            if ch == ' ' {
                next += ch.len_utf8();
            } else {
                break;
            }
        }
        rest = &rest[next..];
    }
    (cursor_y, used)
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
        mtr_display_rows(snapshot)
    } else {
        snapshot.hops.len()
    }
}

/// First display row of `hop` in the active table presentation.
pub(crate) fn table_row_for_hop(layout: &Layout, snapshot: &Snapshot, hop: usize) -> usize {
    if layout.mtr_only {
        mtr_hop_row(snapshot, hop)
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
    let row = offset + ((y - rows_top) / data_row_height(layout)) as usize;
    if layout.mtr_only {
        mtr_row(snapshot, row)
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
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let rows_top = panel.y + layout.metrics.table_header_h;
    if y < rows_top {
        return None;
    }
    let row_h = data_row_height(layout);
    let avail_h = (panel.bottom() - rows_top).max(0);
    let visible = (avail_h / row_h).max(0) as usize;
    let inner_x = panel.x + s;
    let table_x = inner_x + 2 * s;

    if layout.mtr_only {
        let count = mtr_display_rows(snapshot);
        let max_offset = count.saturating_sub(visible);
        let offset = offset.min(max_offset);
        let scrollbar_w = if max_offset > 0 { 8 * s } else { 0 };
        let inner_w = (panel.width - s - scrollbar_w - 2 * s).max(0);
        let widths = mtr_column_widths(snapshot, focus_stats, inner_w, scale, lang);
        let display_row = offset + ((y - rows_top) / row_h) as usize;
        let (index, responder) = mtr_row(snapshot, display_row)?;
        let hop = snapshot.hops.get(index)?;
        let col1_x = table_x + widths[0];
        let col2_x = col1_x + widths[1];
        let col3_x = col2_x + widths[2];
        let col4_x = col3_x + widths[3];
        if x >= col1_x && x < col2_x {
            let addr = if responder == 0 {
                hop.addr
            } else {
                hop.alternates.get(responder - 1).copied()
            };
            let addr = addr?;
            return Some(CellCopyHit {
                hop_index: index,
                responder,
                field: CopyField::Ip,
                text: addr.to_string(),
            });
        }
        if responder == 0 && x >= col2_x && x < col3_x {
            let ptr = hop.name.as_ref()?;
            return Some(CellCopyHit {
                hop_index: index,
                responder: 0,
                field: CopyField::Ptr,
                text: ptr.clone(),
            });
        }
        if responder == 0 && x >= col3_x && x < col4_x {
            let asn = hop.asn?;
            return Some(CellCopyHit {
                hop_index: index,
                responder: 0,
                field: CopyField::Asn,
                text: asn.to_string(),
            });
        }
        return None;
    }

    let count = snapshot.hops.len();
    let max_offset = count.saturating_sub(visible);
    let offset = offset.min(max_offset);
    let scrollbar_w = if max_offset > 0 { 8 * s } else { 0 };
    let inner_w = (panel.width - s - scrollbar_w - 2 * s).max(0);
    let (widths, ttl_prefix_w) = mini_column_widths(snapshot, focus_stats, inner_w, scale, lang);
    let visual_row = ((y - rows_top) / row_h) as usize;
    let index = offset + visual_row;
    let hop = snapshot.hops.get(index)?;
    let row_y = rows_top + visual_row as i32 * row_h;
    let stack_gap = s;
    let stack_h = 3 * line_h + 2 * stack_gap;
    let line1_y = row_y + ((row_h - stack_h).max(0)) / 2;
    let line2_y = line1_y + line_h + stack_gap;
    let line3_y = line2_y + line_h + stack_gap;
    let content_x = table_x + ttl_prefix_w;
    let id_room = (widths[0] - ttl_prefix_w - 2 * s).max(1);
    if x < content_x || x >= content_x + id_room {
        return None;
    }
    let pad_y = s;
    if y >= line1_y - pad_y && y < line1_y + line_h + pad_y {
        let addr = hop.addr?;
        let text = addr.to_string();
        let ip_w = (font::text_width(&text, scale) as i32).min(id_room);
        if x <= content_x + ip_w + 2 * s {
            return Some(CellCopyHit {
                hop_index: index,
                responder: 0,
                field: CopyField::Ip,
                text,
            });
        }
        return None;
    }
    if y >= line2_y - pad_y && y < line2_y + line_h + pad_y {
        let ptr = hop.name.as_ref()?;
        let ptr_w = (font::text_width(ptr, scale) as i32).min(id_room);
        if x <= content_x + ptr_w + 2 * s {
            return Some(CellCopyHit {
                hop_index: index,
                responder: 0,
                field: CopyField::Ptr,
                text: ptr.clone(),
            });
        }
        return None;
    }
    if y >= line3_y - pad_y && y < line3_y + line_h + pad_y {
        let asn = hop.asn?;
        let text = asn.to_string();
        let asn_w = (font::text_width(&text, scale) as i32).min(id_room);
        if x <= content_x + asn_w + 2 * s {
            return Some(CellCopyHit {
                hop_index: index,
                responder: 0,
                field: CopyField::Asn,
                text,
            });
        }
    }
    None
}

/// Format one hop row as a plain-text line for clipboard export.
pub(crate) fn format_hop_row_text(
    hop: &HopSnapshot,
    focus_stats: Option<&[WindowHopStats]>,
) -> String {
    let m = effective_hop_metrics(hop, focus_stats);
    let ip = hop
        .addr
        .map_or_else(|| "* * *".to_string(), |a| a.to_string());
    let ptr = hop.name.as_deref().unwrap_or("--");
    let asn = hop
        .asn
        .map_or_else(|| "--".to_string(), |a| format!("AS{a}"));
    let fmt_opt = |v: Option<f32>| v.map_or_else(|| "--".to_string(), |x| format!("{x:.1}"));
    format!(
        "{:>2}  {:<39}  {:<36}  {:<9}  Sent:{:<5} Lost:{:<4} ({:>5.1}%)  Avg:{:>6}  Min:{:>6}  Max:{:>6}  StDev:{:>5}  Jit:{:>5}",
        hop.ttl,
        ip,
        ptr,
        asn,
        m.sent,
        m.sent.saturating_sub(m.recv),
        m.loss_pct.clamp(0.0, 100.0),
        fmt_opt(m.avg_ms),
        fmt_opt(m.min_ms),
        fmt_opt(m.max_ms),
        fmt_opt(m.stddev_ms),
        fmt_opt(m.jitter_ms),
    )
}

/// Format the entire active tab's MTR table as plain text for clipboard export.
pub(crate) fn format_mtr_table_text(
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
) -> String {
    let mut out = String::new();
    let mode = if focus_stats.is_some() {
        " [FOCUS]"
    } else {
        ""
    };
    out.push_str(&format!(
        "MTRgraph - {}{mode} (interval {} ms, size {} B, DSCP {})\n",
        snapshot.target, snapshot.interval_ms, snapshot.packet_size, snapshot.dscp
    ));
    for hop in &snapshot.hops {
        out.push_str(&format_hop_row_text(hop, focus_stats));
        out.push('\n');
    }
    out
}

fn context_menu_items(
    menu: &ContextMenuState,
    lang: Lang,
) -> [(ContextAction, &'static str, bool); 7] {
    [
        (
            ContextAction::CopyIp,
            i18n::CTX_COPY_IP.get(lang),
            menu.ip.is_some(),
        ),
        (
            ContextAction::CopyPtr,
            i18n::CTX_COPY_PTR.get(lang),
            menu.ptr.is_some(),
        ),
        (
            ContextAction::CopyAsn,
            i18n::CTX_COPY_ASN.get(lang),
            menu.asn.is_some(),
        ),
        (ContextAction::CopyRow, i18n::CTX_COPY_ROW.get(lang), true),
        (
            ContextAction::CopyTable,
            i18n::CTX_COPY_TABLE.get(lang),
            true,
        ),
        (
            ContextAction::Whois,
            i18n::CTX_WHOIS.get(lang),
            menu.ip.is_some(),
        ),
        (
            ContextAction::ToggleFocus,
            if menu.is_focused {
                i18n::CTX_SHOW_ALL_HOPS.get(lang)
            } else {
                i18n::CTX_FOCUS_HOP.get(lang)
            },
            true,
        ),
    ]
}

fn context_menu_layout(
    menu: &ContextMenuState,
    canvas_w: i32,
    canvas_h: i32,
    scale: u32,
    lang: Lang,
) -> (Rect, [Rect; 7]) {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let pad = 4 * s;
    let row_h = line_h + 8 * s;
    let items = context_menu_items(menu, lang);
    let mut widest = 0_i32;
    for (_, label, _) in items {
        widest = widest.max(font::text_width(label, scale) as i32);
    }
    let w = (widest + 24 * s)
        .max(140 * s)
        .min((canvas_w - 16 * s).max(1));
    let h = 7 * row_h + 2 * pad;
    let x = menu.x.clamp(8 * s, (canvas_w - w - 8 * s).max(8 * s));
    let y = menu.y.clamp(8 * s, (canvas_h - h - 8 * s).max(8 * s));
    let card = Rect::new(x, y, w, h);
    let mut rows = [Rect::EMPTY; 7];
    for (i, r) in rows.iter_mut().enumerate() {
        *r = Rect::new(
            x + pad,
            y + pad + i as i32 * row_h,
            (w - 2 * pad).max(1),
            row_h,
        );
    }
    (card, rows)
}

/// Hit-test a pointer position against the open hop context menu.
pub(crate) fn context_menu_hit(
    menu: &ContextMenuState,
    canvas_w: i32,
    canvas_h: i32,
    scale: u32,
    lang: Lang,
    x: i32,
    y: i32,
) -> Option<Option<ContextAction>> {
    let (card, rows) = context_menu_layout(menu, canvas_w, canvas_h, scale, lang);
    if !card.contains(x, y) {
        return None;
    }
    let items = context_menu_items(menu, lang);
    for (i, rect) in rows.iter().enumerate() {
        if rect.contains(x, y) {
            let (action, _, enabled) = items[i];
            return Some(enabled.then_some(action));
        }
    }
    Some(None)
}

/// Draw the floating hop right-click context menu.
pub(crate) fn draw_context_menu(
    canvas: &mut Canvas,
    theme: &Theme,
    menu: &ContextMenuState,
    scale: u32,
    hover: Option<(i32, i32)>,
    lang: Lang,
) {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let (card, rows) = context_menu_layout(
        menu,
        canvas.width() as i32,
        canvas.height() as i32,
        scale,
        lang,
    );
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(card.x + 2 * s, card.y + 3 * s, card.width, card.height),
        radius,
        0x0000_0000,
        84,
    );
    canvas.fill_rounded_rect(card, radius, theme.panel);
    canvas.outline_rounded_rect(card, radius, theme.grid);

    let items = context_menu_items(menu, lang);
    let disabled_color = blend(theme.muted, theme.panel, 5);
    for (i, rect) in rows.iter().enumerate() {
        let (_, label, enabled) = items[i];
        let hovered = enabled && hover.is_some_and(|(hx, hy)| rect.contains(hx, hy));
        if hovered {
            canvas.fill_rounded_rect(*rect, 3 * s, theme.row_hover);
        }
        let color = if !enabled {
            disabled_color
        } else if hovered {
            theme.text
        } else {
            theme.muted
        };
        canvas.text_fit(
            rect.x + 8 * s,
            rect.y + (rect.height - line_h) / 2,
            label,
            color,
            scale,
            (rect.width - 16 * s).max(1) as u32,
        );
        if i == 2 || i == 4 {
            canvas.hline(
                card.x + 6 * s,
                rect.bottom(),
                (card.width - 12 * s).max(0),
                blend(theme.grid, theme.panel, 3),
            );
        }
    }
}

/// Geometry of the centered WHOIS modal (`card`, `copy_btn`, `close_btn`, `body_rect`).
pub(crate) fn whois_modal_rects(
    layout: &Layout,
    scale: u32,
    lang: Lang,
) -> (Rect, Rect, Rect, Rect) {
    let s = font::ui_scale(scale);
    let pad = 16 * s;
    let line_h = font::line_height(scale) as i32;
    let title_h = line_h + 10 * s;
    let width = (layout.width - 2 * pad).min(780 * s).max(1);
    let height = (layout.height - 2 * pad).min(560 * s).max(1);
    let card = Rect::new(
        (layout.width - width) / 2,
        (layout.height - height) / 2,
        width,
        height,
    );
    let close_side = (line_h + 8 * s).min(24 * s).max(16 * s);
    let close_btn = Rect::new(
        card.right() - pad - close_side,
        card.y + pad - 3 * s,
        close_side,
        close_side,
    );
    let copy_label = i18n::WHOIS_COPY_ALL.get(lang);
    let copy_w = font::text_width(copy_label, scale) as i32 + 14 * s;
    let copy_h = line_h + 6 * s;
    let copy_btn = Rect::new(
        close_btn.x - 8 * s - copy_w,
        close_btn.y + (close_side - copy_h) / 2,
        copy_w,
        copy_h,
    );
    let body_top = card.y + pad + title_h + 8 * s;
    let body = Rect::new(
        card.x + pad,
        body_top,
        (card.width - 2 * pad).max(1),
        (card.bottom() - pad - body_top).max(1),
    );
    (card, copy_btn, close_btn, body)
}

/// Draw the centered WHOIS lookup modal overlay.
pub(crate) fn draw_whois_modal(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    modal: &WhoisModalState,
    hover: Option<(i32, i32)>,
    lang: Lang,
) {
    use std::fmt::Write as _;
    let s = font::ui_scale(scale);
    let pad = 16 * s;
    let line_h = font::line_height(scale) as i32;
    let line_step = line_h + 3 * s;

    canvas.fill_rect_alpha(0, 0, layout.width, layout.height, 0x0000_0000, 110);
    let (card, copy_btn, close_btn, body) = whois_modal_rects(layout, scale, lang);
    let radius = 5 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(card.x + 4 * s, card.y + 4 * s, card.width, card.height),
        radius,
        0x0000_0000,
        84,
    );
    canvas.fill_rounded_rect(card, radius, theme.panel);
    canvas.outline_rounded_rect(card, radius, theme.grid);

    let mut title = TextBuf::<128>::new();
    let _ = write!(title, "{} - {}", i18n::WHOIS_TITLE.get(lang), modal.ip);
    if !modal.server.is_empty() && !modal.loading {
        let _ = write!(title, " ({})", modal.server);
    }
    let title_room = (copy_btn.x - 8 * s - (card.x + pad)).max(1) as u32;
    canvas.text_fit(
        card.x + pad,
        card.y + pad,
        title.as_str(),
        theme.text,
        scale,
        title_room,
    );

    if !modal.loading && !modal.lines.is_empty() {
        let copy_hovered = hover.is_some_and(|(x, y)| copy_btn.contains(x, y));
        canvas.fill_rounded_rect(
            copy_btn,
            3 * s,
            if copy_hovered {
                theme.row_hover
            } else {
                theme.panel_alt
            },
        );
        canvas.outline_rounded_rect(
            copy_btn,
            3 * s,
            if copy_hovered {
                theme.accent
            } else {
                theme.grid
            },
        );
        let label = i18n::WHOIS_COPY_ALL.get(lang);
        let tw = font::text_width(label, scale) as i32;
        canvas.text(
            copy_btn.x + (copy_btn.width - tw) / 2,
            copy_btn.y + (copy_btn.height - line_h) / 2,
            label,
            if copy_hovered {
                theme.text
            } else {
                theme.muted
            },
            scale,
        );
    }

    let close_hovered = hover.is_some_and(|(x, y)| close_btn.contains(x, y));
    draw_close_button(canvas, theme, close_btn, scale, close_hovered);
    canvas.hline(
        card.x + pad,
        body.y - 4 * s,
        (card.width - 2 * pad).max(0),
        theme.grid,
    );

    canvas.fill_rounded_rect(body, 3 * s, theme.panel_alt);
    canvas.outline_rounded_rect(body, 3 * s, blend(theme.grid, theme.panel, 3));

    let inner = Rect::new(
        body.x + 8 * s,
        body.y + 6 * s,
        (body.width - 20 * s).max(1),
        (body.height - 12 * s).max(1),
    );
    canvas.set_clip(Some(inner));
    if modal.loading {
        canvas.text_fit(
            inner.x,
            inner.y,
            i18n::WHOIS_LOADING.get(lang),
            theme.accent,
            scale,
            inner.width as u32,
        );
    } else {
        let visible = (inner.height / line_step).max(1) as usize;
        let max_scroll = modal.lines.len().saturating_sub(visible);
        let scroll = modal.scroll.min(max_scroll);
        let text_color = if modal.is_error {
            theme.loss
        } else {
            theme.text
        };
        for (row, line) in modal
            .lines
            .iter()
            .skip(scroll)
            .take(visible + 1)
            .enumerate()
        {
            let y = inner.y + row as i32 * line_step;
            if y >= inner.bottom() {
                break;
            }
            let color = if !modal.is_error && (line.starts_with('%') || line.starts_with('#')) {
                theme.muted
            } else {
                text_color
            };
            canvas.text_fit(inner.x, y, line, color, scale, inner.width as u32);
        }
        canvas.set_clip(None);
        if max_scroll > 0 {
            draw_scrollbar(
                canvas,
                theme,
                body.right() - 8 * s,
                body.y + 4 * s,
                8 * s,
                (body.height - 8 * s).max(1),
                visible,
                modal.lines.len(),
                scroll,
                max_scroll,
                s,
            );
        }
        return;
    }
    canvas.set_clip(None);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{HopSnapshot, RunState};
    use crate::ui::theme::{DARK, Metrics};
    use std::net::Ipv4Addr;

    fn target_snapshot() -> Snapshot {
        let mut snapshot = Snapshot::empty();
        snapshot.target = "target.example".to_string();
        snapshot.resolved = Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 12)));
        snapshot.state = RunState::Live;
        snapshot.ticks = 600;
        snapshot.route_len = 1;
        snapshot.hops.push(HopSnapshot::empty(1));
        snapshot.recent_loss_pct = 100.0;
        snapshot
    }

    #[test]
    fn mtr_table_uses_separate_identity_columns_and_keeps_ipv4_visible() {
        let headings = mtr_headings();
        assert_eq!(headings[0].get(Lang::En), "#");
        assert_eq!(headings[1].get(Lang::En), "IP");
        assert_eq!(headings[2].get(Lang::En), "PTR");
        assert_eq!(headings[3].get(Lang::En), "ASN");
        assert_eq!(headings[4].get(Lang::En), "Sent");

        let mut snapshot = target_snapshot();
        snapshot.hops[0].ttl = 12;
        snapshot.hops[0].addr = Some(IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255)));
        snapshot.hops[0].alternates = vec![
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 12)),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 13)),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 14)),
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 15)),
        ];
        let mut layout = Layout::compute(1280, 900, 2, Metrics::for_scale(2), 0.5, 0.5);
        let widths = mtr_column_widths(&snapshot, None, layout.width - 8, 28, Lang::En);
        let need = font::text_width("255.255.255.255", 28) as i32;
        assert!(
            widths[1] >= need,
            "2x MTR IP column clips the address: {} < {need}",
            widths[1]
        );
        assert_eq!(
            mtr_display_rows(&snapshot),
            5,
            "one primary plus four stacked alternates"
        );
        layout.set_mtr_only(true);
        assert!(table_visible_rows(&layout) > 10);
    }

    #[test]
    fn mtr_rows_stack_each_ecmp_responder_under_the_same_hop() {
        let mut snapshot = Snapshot::empty();
        let mut hop = HopSnapshot::empty(7);
        hop.addr = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)));
        hop.alternates = vec![
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 8)),
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)),
        ];
        snapshot.hops.push(hop);
        let mut hop = HopSnapshot::empty(8);
        hop.addr = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)));
        snapshot.hops.push(hop);

        assert_eq!(mtr_display_rows(&snapshot), 4);
        assert_eq!(mtr_row(&snapshot, 0), Some((0, 0)));
        assert_eq!(mtr_row(&snapshot, 1), Some((0, 1)));
        assert_eq!(mtr_row(&snapshot, 2), Some((0, 2)));
        assert_eq!(mtr_row(&snapshot, 3), Some((1, 0)));
        assert_eq!(mtr_row(&snapshot, 4), None);
        assert_eq!(mtr_hop_row(&snapshot, 1), 3);

        let mut layout = Layout::compute(1280, 900, 1, Metrics::for_scale(1), 0.5, 0.5);
        layout.set_mtr_only(true);
        let x = layout.stats.x + 4;
        let rows_top = layout.stats.y + layout.metrics.table_header_h;
        let row_h = data_row_height(&layout);
        assert_eq!(
            table_row_at(&layout, 0, &snapshot, x, rows_top + 1),
            Some(0)
        );
        assert_eq!(
            table_row_at(&layout, 0, &snapshot, x, rows_top + row_h + 1),
            Some(0),
            "the first alternate belongs to the same hop"
        );
        assert_eq!(
            table_row_at(&layout, 0, &snapshot, x, rows_top + 3 * row_h + 1),
            Some(1)
        );
        assert_eq!(
            table_row_for_hop(&layout, &snapshot, 1),
            3,
            "the next hop starts after the stacked alternates"
        );
    }

    #[test]
    fn ecmp_marker_rect_covers_only_the_plus_suffix() {
        let ip_text = "198.51.100.1 +2";
        let rect = ecmp_marker_rect(
            100,
            50,
            13,
            ip_text,
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)),
            13,
        );
        let addr_w = font::text_width("198.51.100.1", 13) as i32;
        let ip_w = font::text_width(ip_text, 13) as i32;
        assert_eq!(rect.x, 100 + addr_w);
        assert_eq!(rect.width, ip_w - addr_w);
        assert_eq!(rect.y, 50);
        assert_eq!(rect.height, 13);
    }

    #[test]
    fn multiline_tooltip_grows_to_fit_every_line() {
        let theme = DARK;
        let mut one = Canvas::new(400, 300);
        one.clear(theme.background);
        draw_tooltip(&mut one, &theme, 20, 20, "198.51.100.80", 13);
        let one_bottom = (0..300)
            .filter(|&y| (0..400).any(|x| one.get_pixel(x, y) == Some(theme.grid)))
            .max()
            .expect("tooltip outline");

        let mut many = Canvas::new(400, 300);
        many.clear(theme.background);
        draw_tooltip(
            &mut many,
            &theme,
            20,
            20,
            "198.51.100.80\n198.51.100.31\n198.51.100.100",
            13,
        );
        let many_bottom = (0..300)
            .filter(|&y| (0..400).any(|x| many.get_pixel(x, y) == Some(theme.grid)))
            .max()
            .expect("tooltip outline");
        assert!(
            many_bottom >= one_bottom + 2 * font::line_height(13) as i32,
            "multiline tooltip must grow by one line per extra address"
        );
    }

    #[test]
    fn mtr_selection_outline_covers_the_whole_ecmp_group_once() {
        let mut snapshot = Snapshot::empty();
        let mut hop = HopSnapshot::empty(7);
        hop.addr = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)));
        hop.alternates = vec![
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 8)),
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)),
        ];
        snapshot.hops.push(hop);
        let mut hop = HopSnapshot::empty(8);
        hop.addr = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)));
        snapshot.hops.push(hop);

        let rect =
            mtr_selected_rect(&snapshot, Some(0), 0, 100, 20, 38, 600).expect("selected group");
        assert_eq!(rect, Rect::new(38, 100, 600, 60));
        assert_eq!(
            mtr_selected_rect(&snapshot, Some(1), 0, 100, 20, 38, 600),
            Some(Rect::new(38, 160, 600, 20))
        );
        assert_eq!(
            mtr_selected_rect(&snapshot, Some(0), 1, 100, 20, 38, 600),
            Some(Rect::new(38, 80, 600, 60)),
            "scrolling shifts the one group rectangle, not per-row outlines"
        );
    }

    #[test]
    fn utility_buttons_keep_a_border_and_help_uses_the_toggle_fill() {
        let theme = crate::ui::theme::DARK;
        let layout = Layout::compute(1280, 820, 1, Metrics::for_scale(1), 0.5, 0.5);
        let help = layout
            .buttons
            .iter()
            .flatten()
            .find(|button| button.control == Control::Help)
            .expect("help button")
            .rect;
        let reset = layout
            .buttons
            .iter()
            .flatten()
            .find(|button| button.control == Control::Reset)
            .expect("reset button")
            .rect;

        let mut closed = Canvas::new(1280, 820);
        closed.clear(theme.background);
        draw_buttons(
            &mut closed,
            &theme,
            &layout,
            13,
            false,
            true,
            None,
            false,
            None,
            Lang::En,
        );
        assert_eq!(
            closed.get_pixel(help.x + help.width / 2, help.y),
            Some(theme.grid)
        );
        assert_eq!(
            closed.get_pixel(reset.x + reset.width / 2, reset.y),
            Some(theme.grid),
            "Reset keeps its outline when idle"
        );
        assert_eq!(
            closed.get_pixel(help.x + 5, help.y + 5),
            Some(theme.panel_alt)
        );

        let mut open = Canvas::new(1280, 820);
        open.clear(theme.background);
        draw_buttons(
            &mut open,
            &theme,
            &layout,
            13,
            false,
            true,
            None,
            true,
            None,
            Lang::En,
        );
        assert_eq!(
            open.get_pixel(help.x + help.width / 2, help.y),
            Some(theme.accent),
            "open Help uses the active outline"
        );
        assert_eq!(
            open.get_pixel(help.x + 5, help.y + 5),
            Some(theme.button_active),
            "open Help uses the same active fill as MTR/settings"
        );
    }

    #[test]
    fn numeric_cells_are_centered_and_the_identity_column_is_left_aligned() {
        assert_eq!(aligned_x(100, 50, 10, Align::Left), 100);
        assert_eq!(aligned_x(100, 50, 10, Align::Center), 120);
        assert_eq!(aligned_x(100, 5, 10, Align::Center), 100);
        let headings = table_headings();
        assert_eq!(headings[0].get(Lang::En), "IP, PTR, ASN");
        assert_eq!(headings[4].get(Lang::PtBr), "Méd");
        assert_eq!(headings[8].get(Lang::PtBr), "Jitter");
    }

    #[test]
    fn table_row_hit_testing_excludes_header_and_includes_partial_bottom_row() {
        let layout = Layout::compute(1280, 820, 1, Metrics::for_scale(1), 0.5, 0.5);
        let x = layout.stats.x + 4;
        let rows_top = layout.stats.y + layout.metrics.table_header_h;
        let visible = table_visible_rows(&layout);
        assert!(visible > 0);
        let count = visible + 10;
        let mut snapshot = Snapshot::empty();
        for ttl in 1..=count {
            snapshot.hops.push(HopSnapshot::empty(ttl as u8));
        }

        assert_eq!(table_row_at(&layout, 0, &snapshot, x, layout.stats.y), None);
        assert_eq!(
            table_row_at(&layout, 0, &snapshot, x, rows_top + 1),
            Some(0)
        );
        let last_visible_y = rows_top + (visible as i32 - 1) * layout.metrics.table_row_h + 1;
        assert_eq!(
            table_row_at(&layout, 0, &snapshot, x, last_visible_y),
            Some(visible - 1)
        );
        // A partially visible bottom row is clipped at the border and remains hittable.
        let partial_y = rows_top + visible as i32 * layout.metrics.table_row_h + 1;
        if partial_y < layout.stats.bottom() {
            assert_eq!(
                table_row_at(&layout, 0, &snapshot, x, partial_y),
                Some(visible)
            );
        }
        assert_eq!(table_row_at(&layout, 0, &snapshot, 0, rows_top + 1), None);
    }
}
