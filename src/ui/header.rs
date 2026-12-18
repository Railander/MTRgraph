//! Single-row header bar: host entry, MTR toggle, probe parameter pills,
//! interval steppers, timeframe segmented control, and utility buttons.

use crate::i18n::{self, Lang};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::tabs::centered_x;
use crate::ui::theme::{Metrics, Theme, blend};
use crate::ui::{Layout, SpanPreset};

/// Number of controls in the header row.
pub(crate) const CONTROL_COUNT: usize = 9;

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
pub(crate) fn draw_header(canvas: &mut Canvas, theme: &Theme, layout: &Layout) {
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
    selected_preset: Option<SpanPreset>,
    help_open: bool,
    hover: Option<(i32, i32)>,
    lang: Lang,
) {
    let s = font::ui_scale(scale);
    let radius = 3 * s;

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

/// Map a click X coordinate inside `rect` to a character byte offset in `text`.
pub(crate) fn input_cursor_from_x(
    metrics: Metrics,
    scale: u32,
    rect: Rect,
    text: &str,
    current_cursor: usize,
    click_x: i32,
) -> usize {
    if text.is_empty() || rect.is_empty() {
        return 0;
    }
    let s = font::ui_scale(scale);
    let pad = (metrics.padding + 4 * s).max(6 * s);
    let x = rect.x + pad;
    let room = (rect.width - 2 * pad).max(0) as u32;
    let (start, end) = font::visible_slice_for_cursor(text, current_cursor, room, scale);
    let visible = &text[start..end];
    let cell = font::cell_advance(scale) as i32;
    if cell <= 0 {
        return text.len();
    }
    let rel = (click_x - x).max(0);
    let cells = ((rel + cell / 2) / cell) as usize;
    if visible.is_ascii() {
        (start + cells.min(visible.len())).min(text.len())
    } else {
        let offset = visible
            .char_indices()
            .nth(cells)
            .map_or(visible.len(), |(idx, _)| idx);
        (start + offset).min(text.len())
    }
}

/// Paint the host-entry field, including the caret, selection, hover, and validation tint.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_input(
    canvas: &mut Canvas,
    theme: &Theme,
    metrics: Metrics,
    scale: u32,
    rect: Rect,
    text: &str,
    cursor: usize,
    active: bool,
    selected: bool,
    hovered: bool,
    error: bool,
    enabled: bool,
    lang: Lang,
) {
    if rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let radius = 3 * s;
    let pad = (metrics.padding + 4 * s).max(6 * s);
    canvas.fill_rounded_rect(rect, radius, theme.panel_alt);
    let outline = if !enabled {
        blend(theme.grid, theme.panel, 4)
    } else if error {
        theme.loss
    } else if active {
        theme.accent
    } else if hovered {
        blend(theme.accent, theme.grid, 4)
    } else {
        theme.grid
    };
    canvas.outline_rounded_rect(rect, radius, outline);
    let x = rect.x + pad;
    let y = rect.y + (rect.height - font::line_height(scale) as i32) / 2;
    let room = (rect.width - 2 * pad).max(0);
    if !enabled {
        canvas.text_fit(
            x,
            y,
            i18n::INPUT_UNAVAILABLE.get(lang),
            theme.muted,
            scale,
            room as u32,
        );
        return;
    }
    if text.is_empty() {
        let label = i18n::INPUT_PLACEHOLDER.get(lang);
        let text_w = font::text_width(label, scale) as i32;
        let placeholder_x = centered_x(x, room, text_w);
        canvas.text_fit(placeholder_x, y, label, theme.muted, scale, room as u32);
        if active {
            canvas.fill_rect(x, y, 2 * s, font::line_height(scale) as i32, theme.accent);
        }
        return;
    }

    let cursor = cursor.min(text.len());
    let (start, end) = font::visible_slice_for_cursor(text, cursor, room as u32, scale);
    let visible = &text[start..end];
    if active && selected {
        let text_w = (font::text_width(visible, scale) as i32).min(room);
        let sel_h = font::line_height(scale) as i32 + 2 * s;
        canvas.fill_rect_alpha(x, y - s, text_w, sel_h, theme.accent, 72);
    }
    let _ = canvas.text_fit(x, y, visible, theme.text, scale, room as u32);
    if active {
        let before_cursor = cursor.saturating_sub(start).min(visible.len());
        let caret_offset = if visible.is_char_boundary(before_cursor) {
            font::text_width(&visible[..before_cursor], scale) as i32
        } else {
            font::text_width(visible, scale) as i32
        };
        let caret_x = (x + caret_offset).min(rect.right() - pad - s);
        canvas.fill_rect(
            caret_x,
            y,
            2 * s,
            font::line_height(scale) as i32,
            theme.accent,
        );
    }
}

/// Draw the `MTR` on/off toggle that switches the body to the full-window
/// statistics table.
pub(crate) fn draw_mtr_toggle(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    scale: u32,
    on: bool,
    hovered: bool,
    lang: Lang,
) {
    if rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let radius = 3 * s;
    let (fill, outline) = if on {
        (theme.button_active, theme.accent)
    } else if hovered {
        (theme.row_hover, theme.accent)
    } else {
        (theme.panel_alt, theme.grid)
    };
    canvas.fill_rounded_rect(rect, radius, fill);
    canvas.outline_rounded_rect(rect, radius, outline);
    let label = i18n::MTR_VIEW.get(lang);
    let label_w = font::text_width(label, scale) as i32;
    let line_h = font::line_height(scale) as i32;
    let color = if on {
        theme.accent
    } else if hovered {
        theme.text
    } else {
        theme.muted
    };
    canvas.text(
        rect.x + (rect.width - label_w) / 2,
        rect.y + (rect.height - line_h) / 2,
        label,
        color,
        scale,
    );
}

/// Draw an inline editable header pill for packet size or DSCP.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_probe_param_box(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    scale: u32,
    display_label: &str,
    edit_text: &str,
    active: bool,
    selected: bool,
    non_default: bool,
    hovered: bool,
) {
    if rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let radius = 3 * s;
    let line_h = font::line_height(scale) as i32;
    let fill = if active {
        theme.panel_alt
    } else if non_default {
        theme.button_active
    } else if hovered {
        theme.row_hover
    } else {
        theme.panel_alt
    };
    let outline = if active || hovered {
        theme.accent
    } else if non_default {
        blend(theme.accent, theme.grid, 4)
    } else {
        theme.grid
    };
    canvas.fill_rounded_rect(rect, radius, fill);
    canvas.outline_rounded_rect(rect, radius, outline);

    let pad = 6 * s;
    let room = (rect.width - 2 * pad).max(1);
    let ty = rect.y + (rect.height - line_h) / 2;
    if active {
        let drawn = if edit_text.is_empty() {
            0
        } else {
            if selected {
                let text_w = (font::text_width(edit_text, scale) as i32).min(room);
                canvas.fill_rect_alpha(
                    rect.x + pad,
                    ty - s,
                    text_w,
                    line_h + 2 * s,
                    theme.accent,
                    72,
                );
            }
            canvas.text_fit(rect.x + pad, ty, edit_text, theme.text, scale, room as u32) as i32
        };
        let caret_x = (rect.x + pad + drawn + s).min(rect.right() - pad);
        canvas.fill_rect(caret_x, ty, 2 * s, line_h, theme.accent);
    } else {
        let text_w = font::text_width(display_label, scale) as i32;
        let tx = centered_x(rect.x + pad, room, text_w);
        let color = if non_default || hovered {
            theme.text
        } else {
            theme.muted
        };
        canvas.text_fit(tx, ty, display_label, color, scale, room as u32);
    }
}

/// Draw the sampling-interval readout and its stacked step buttons.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_interval_controls(
    canvas: &mut Canvas,
    theme: &Theme,
    text_rect: Rect,
    up_rect: Rect,
    down_rect: Rect,
    interval_ms: u64,
    scale: u32,
    hover: Option<(i32, i32)>,
) {
    if text_rect.is_empty() {
        return;
    }
    let line_h = font::line_height(scale) as i32;
    let mut buffer = font::TextBuf::<32>::new();
    let label = buffer.interval_ms(interval_ms);
    let label_w = font::text_width(label, scale) as i32;
    canvas.text(
        text_rect.x + (text_rect.width - label_w) / 2,
        text_rect.y + (text_rect.height - line_h) / 2,
        label,
        theme.muted,
        scale,
    );
    draw_interval_arrow(canvas, theme, up_rect, scale, true, hover);
    draw_interval_arrow(canvas, theme, down_rect, scale, false, hover);
}

fn draw_interval_arrow(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    scale: u32,
    up: bool,
    hover: Option<(i32, i32)>,
) {
    if rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let radius = 2 * s;
    let hovered = hover.is_some_and(|(x, y)| rect.contains(x, y));
    canvas.fill_rounded_rect(
        rect,
        radius,
        if hovered {
            theme.row_hover
        } else {
            theme.panel_alt
        },
    );
    canvas.outline_rounded_rect(
        rect,
        radius,
        if hovered { theme.accent } else { theme.grid },
    );
    let inset = 4 * s;
    let mid_x = rect.x + rect.width / 2;
    let top = rect.y + inset;
    let bottom = rect.bottom() - inset;
    let color = if hovered { theme.text } else { theme.muted };
    if up {
        canvas.line(rect.x + inset, bottom, mid_x, top, color);
        canvas.line(mid_x, top, rect.right() - inset, bottom, color);
    } else {
        canvas.line(rect.x + inset, top, mid_x, bottom, color);
        canvas.line(mid_x, bottom, rect.right() - inset, top, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::DARK;

    #[test]
    fn placeholder_text_is_centered_in_the_input_field() {
        assert_eq!(centered_x(10, 100, 20), 50);
        assert_eq!(centered_x(10, 99, 20), 49);
        assert_eq!(centered_x(10, 100, 101), 10);
        let label = i18n::INPUT_PLACEHOLDER.get(Lang::En);
        let text_w = font::text_width(label, 1) as i32;
        assert!(text_w > 0);
        assert_eq!(centered_x(30, 220, text_w), 30 + (220 - text_w) / 2);
    }

    #[test]
    fn input_tail_handles_multibyte_text_without_panicking() {
        let mut canvas = Canvas::new(120, 40);
        draw_input(
            &mut canvas,
            &DARK,
            Metrics::for_scale(1),
            1,
            Rect::new(0, 0, 60, 24),
            "éééééééééé",
            20,
            true,
            false,
            false,
            false,
            true,
            Lang::En,
        );
    }

    #[test]
    fn utility_buttons_keep_a_border_and_help_uses_the_toggle_fill() {
        let theme = DARK;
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
}
