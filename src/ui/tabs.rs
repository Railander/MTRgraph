//! Host tab strip: geometry, hit testing, and drawing.
//!
//! The strip is always visible at the top of the window. It holds one tab per
//! host, the settings button, and the window controls. Geometry is pure integer
//! math; drawing goes through [`Canvas`] and the embedded font with zero
//! per-frame heap allocation.

use crate::ui::MAX_TABS;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::theme::{Metrics, Theme, blend};

/// Tab-bar geometry for one tab count at one window size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TabBarLayout {
    /// One rectangle per visible tab.
    pub(crate) tabs: [Rect; MAX_TABS],
    /// Close control inside each tab.
    pub(crate) closes: [Rect; MAX_TABS],
    /// Number of live tab rectangles.
    pub(crate) count: usize,
    /// The settings button on the right side of the tab bar.
    pub(crate) settings: Rect,
    /// Window minimize button (`-`).
    pub(crate) win_min: Rect,
    /// Window maximize/restore button (`□`).
    pub(crate) win_max: Rect,
    /// Window close button (`×`).
    pub(crate) win_close: Rect,
}

impl TabBarLayout {
    /// Compute the strip geometry using uniform default tab widths.
    #[cfg(test)]
    pub(crate) fn compute(bar: Rect, metrics: Metrics, scale: u32, count: usize) -> Self {
        let s = font::ui_scale(scale);
        let widths = [200 * s; MAX_TABS];
        let count = count.min(MAX_TABS);
        Self::compute_with_widths(bar, metrics, scale, &widths[..count])
    }

    /// Compute the strip geometry with per-tab desired widths (hostname + timer).
    pub(crate) fn compute_with_widths(
        bar: Rect,
        _metrics: Metrics,
        scale: u32,
        desired_widths: &[i32],
    ) -> Self {
        let count = desired_widths.len().min(MAX_TABS);
        let mut layout = Self {
            tabs: [Rect::EMPTY; MAX_TABS],
            closes: [Rect::EMPTY; MAX_TABS],
            count,
            settings: Rect::EMPTY,
            win_min: Rect::EMPTY,
            win_max: Rect::EMPTY,
            win_close: Rect::EMPTY,
        };
        let s = font::ui_scale(scale);
        let h_margin = 5 * s;
        let v_margin = 4 * s;
        let gap = 4 * s;
        let win_gap = 6 * s;
        let inner_w = bar.width - 2 * h_margin;
        let h = bar.height - 2 * v_margin;
        if inner_w <= 0 || h <= 0 {
            return layout;
        }
        let y = bar.y + v_margin;
        let btn_w = h.min(inner_w);

        // Right-aligned window controls: [ - ] [ □ ] [ x ]
        let close_x = bar.right() - h_margin - btn_w;
        layout.win_close = Rect::new(close_x, y, btn_w, h);
        let max_x = close_x - gap - btn_w;
        if max_x >= bar.x + h_margin {
            layout.win_max = Rect::new(max_x, y, btn_w, h);
        }
        let min_x = max_x - gap - btn_w;
        if min_x >= bar.x + h_margin {
            layout.win_min = Rect::new(min_x, y, btn_w, h);
        }

        // Settings button to the left of the window controls.
        let settings_x = min_x - win_gap - btn_w;
        if settings_x >= bar.x + h_margin {
            layout.settings = Rect::new(settings_x, y, btn_w, h);
        } else {
            return layout;
        }

        if count == 0 {
            return layout;
        }
        let tabs_left = bar.x + h_margin;
        let tabs_right = (settings_x - win_gap).max(tabs_left);
        let tabs_area = (tabs_right - tabs_left).max(0);
        let total_gaps = (count.saturating_sub(1) as i32) * gap;
        let avail = (tabs_area - total_gaps).max(count as i32);

        let max_tab_w = 280 * s;
        let min_tab_w = 96 * s;
        let mut widths = [0_i32; MAX_TABS];
        let mut sum = 0_i32;
        for i in 0..count {
            let w = desired_widths[i].clamp(min_tab_w, max_tab_w);
            widths[i] = w;
            sum += w;
        }
        if sum > avail {
            let per_tab = (avail / count as i32).max(1);
            for w in widths.iter_mut().take(count) {
                *w = (*w).min(per_tab).max(1);
            }
        }

        let close_side = (h - 6 * s).max(12 * s).min(h - 2 * s).max(0);
        let mut x = tabs_left;
        for index in 0..count {
            let remaining = tabs_right - x;
            if remaining <= 0 {
                break;
            }
            let tab_w = widths[index].min(remaining);
            let tab = Rect::new(x, y, tab_w, h);
            layout.tabs[index] = tab;
            let cw = close_side.min(tab_w);
            let close_x = (tab.right() - cw - 3 * s).max(tab.x);
            let close_y = y + (h - cw) / 2;
            layout.closes[index] = Rect::new(close_x, close_y, cw, cw);
            x += tab_w + gap;
        }
        layout
    }

    /// Preferred width for a single tab containing `name`, a stable timer slot,
    /// and a close button.
    pub(crate) fn preferred_tab_width(metrics: Metrics, scale: u32, name: &str) -> i32 {
        let s = font::ui_scale(scale);
        let pad = (metrics.padding + 4 * s).max(6 * s);
        let name_w = font::text_width(name, scale) as i32;
        let timer_w = font::text_width("00:00:00", scale) as i32;
        let close_w = (metrics.button_h - 4 * s).max(14 * s);
        pad + name_w + 10 * s + timer_w + 8 * s + close_w + 4 * s
    }

    /// The tab under a point, if any.
    pub(crate) fn tab_at(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.count).find(|index| self.tabs[*index].contains(x, y))
    }

    /// The close control under a point, if any.
    pub(crate) fn close_at(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.count).find(|index| self.closes[*index].contains(x, y))
    }

    /// Whether the point is the settings button.
    pub(crate) fn settings_at(&self, x: i32, y: i32) -> bool {
        self.settings.contains(x, y)
    }

    /// Whether the point is the minimize button.
    pub(crate) fn win_min_at(&self, x: i32, y: i32) -> bool {
        self.win_min.contains(x, y)
    }

    /// Whether the point is the maximize/restore button.
    pub(crate) fn win_max_at(&self, x: i32, y: i32) -> bool {
        self.win_max.contains(x, y)
    }

    /// Whether the point is the window close button.
    pub(crate) fn win_close_at(&self, x: i32, y: i32) -> bool {
        self.win_close.contains(x, y)
    }

    /// Whether a point inside the tab bar is an empty draggable caption area.
    pub(crate) fn is_draggable(&self, x: i32, y: i32) -> bool {
        self.tab_at(x, y).is_none()
            && self.close_at(x, y).is_none()
            && !self.settings_at(x, y)
            && !self.win_min_at(x, y)
            && !self.win_max_at(x, y)
            && !self.win_close_at(x, y)
    }
}

/// Paint the strip background and its bottom divider.
pub(crate) fn draw_bar(canvas: &mut Canvas, theme: &Theme, bar: Rect) {
    if bar.is_empty() {
        return;
    }
    canvas.fill(bar, theme.panel);
    canvas.hline(bar.x, bar.bottom().saturating_sub(1), bar.width, theme.grid);
}

/// Paint one host tab with its monitoring timer and close control.
///
/// Returns `true` when `name` was clipped to fit inside the tab so the caller
/// can show a full-hostname hover tooltip.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_tab(
    canvas: &mut Canvas,
    theme: &Theme,
    metrics: Metrics,
    scale: u32,
    tab: Rect,
    close: Rect,
    name: &str,
    timer: &str,
    active: bool,
    hovered: bool,
    close_hovered: bool,
    dragging: bool,
) -> bool {
    if tab.is_empty() {
        return false;
    }
    let s = font::ui_scale(scale);
    let radius = 3 * s;
    if dragging {
        canvas.fill_rounded_rect(tab, radius, theme.button_active);
        canvas.outline_rounded_rect(tab, radius, theme.accent);
        canvas.fill_rect(
            tab.x + radius,
            tab.y,
            (tab.width - 2 * radius).max(0),
            2 * s,
            theme.accent,
        );
    } else if active {
        canvas.fill_rounded_rect(tab, radius, theme.button_active);
        canvas.outline_rounded_rect(tab, radius, blend(theme.accent, theme.grid, 4));
    } else if hovered {
        canvas.fill_rounded_rect(tab, radius, theme.row_hover);
        canvas.outline_rounded_rect(tab, radius, theme.grid);
    } else {
        canvas.fill_rounded_rect(tab, radius, theme.button);
        canvas.outline_rounded_rect(tab, radius, theme.grid);
    }
    let pad = (metrics.padding + 4 * s).max(6 * s);
    let text_x = tab.x + pad;
    let line_h = font::line_height(scale) as i32;
    let text_y = tab.y + (tab.height - line_h) / 2;

    let timer_w = font::text_width(timer, scale) as i32;
    let timer_gap = 8 * s;
    let close_left = if close.is_empty() {
        tab.right() - pad
    } else {
        close.x - 6 * s
    };
    let show_timer = !timer.is_empty() && close_left - text_x >= timer_w + 36 * s;
    let name_room = if show_timer {
        (close_left - timer_w - timer_gap - text_x).max(0)
    } else {
        (close_left - text_x).max(0)
    };
    let name_clipped = font::text_width(name, scale) as i32 > name_room;

    canvas.text_fit(
        text_x,
        text_y,
        name,
        if active || hovered {
            theme.text
        } else {
            theme.muted
        },
        scale,
        name_room as u32,
    );
    if show_timer {
        let timer_x = close_left - timer_w;
        canvas.text(timer_x, text_y, timer, theme.muted, scale);
    }
    if !close.is_empty() {
        if close_hovered {
            canvas.fill_rounded_rect(close, 3 * s, theme.panel_alt);
            canvas.outline_rounded_rect(close, 3 * s, theme.grid);
        }
        let x_color = if close_hovered {
            theme.text
        } else if active || hovered {
            blend(theme.text, theme.muted, 4)
        } else {
            theme.muted
        };
        let arm = ((close.height - 10 * s) / 2).max(3 * s);
        draw_x_mark(canvas, close, arm, x_color);
    }
    name_clipped
}

/// Draw a centered `×` cross inside `rect`.
pub(crate) fn draw_x_mark(canvas: &mut Canvas, rect: Rect, arm: i32, color: u32) {
    let cx = rect.x + rect.width / 2;
    let cy = rect.y + rect.height / 2;
    canvas.aa_line(cx - arm, cy - arm, cx + arm, cy + arm, color);
    canvas.aa_line(cx - arm, cy + arm, cx + arm, cy - arm, color);
}

/// Paint the custom window controls (`-`, `□`, `×`) to the right of Settings.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_window_controls(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    win_min: Rect,
    win_max: Rect,
    win_close: Rect,
    maximized: bool,
    hover: Option<(i32, i32)>,
) {
    let s = font::ui_scale(scale);
    let radius = 3 * s;

    if !win_min.is_empty() {
        let hovered = hover.is_some_and(|(x, y)| win_min.contains(x, y));
        canvas.fill_rounded_rect(
            win_min,
            radius,
            if hovered {
                theme.row_hover
            } else {
                theme.panel_alt
            },
        );
        canvas.outline_rounded_rect(
            win_min,
            radius,
            if hovered { theme.accent } else { theme.grid },
        );
        let color = if hovered { theme.text } else { theme.muted };
        let w = (win_min.width - 12 * s).max(6 * s);
        let x = win_min.x + (win_min.width - w) / 2;
        let y = win_min.y + win_min.height / 2;
        canvas.fill_rect(x, y, w, s, color);
    }

    if !win_max.is_empty() {
        let hovered = hover.is_some_and(|(x, y)| win_max.contains(x, y));
        canvas.fill_rounded_rect(
            win_max,
            radius,
            if hovered {
                theme.row_hover
            } else {
                theme.panel_alt
            },
        );
        canvas.outline_rounded_rect(
            win_max,
            radius,
            if hovered { theme.accent } else { theme.grid },
        );
        let color = if hovered { theme.text } else { theme.muted };
        let side = (win_max.height - 14 * s).max(7 * s);
        let x = win_max.x + (win_max.width - side) / 2;
        let y = win_max.y + (win_max.height - side) / 2;
        if maximized {
            let sub = (side - 2 * s).max(5 * s);
            canvas.outline(Rect::new(x, y + 2 * s, sub, sub), color);
            canvas.hline(x + 2 * s, y, sub, color);
            canvas.vline(x + 2 * s + sub - 1, y, sub, color);
        } else {
            canvas.outline(Rect::new(x, y, side, side), color);
        }
    }

    if !win_close.is_empty() {
        let hovered = hover.is_some_and(|(x, y)| win_close.contains(x, y));
        canvas.fill_rounded_rect(
            win_close,
            radius,
            if hovered { theme.loss } else { theme.panel_alt },
        );
        canvas.outline_rounded_rect(
            win_close,
            radius,
            if hovered { theme.loss } else { theme.grid },
        );
        let color = if hovered {
            theme.background
        } else {
            theme.muted
        };
        let arm = ((win_close.height - 14 * s) / 2).max(3 * s);
        draw_x_mark(canvas, win_close, arm, color);
    }
}

/// Paint the settings button in the tab strip.
pub(crate) fn draw_settings_button(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    rect: Rect,
    active: bool,
    hovered: bool,
) {
    if rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let radius = 3 * s;
    let fill = if active {
        theme.button_active
    } else if hovered {
        theme.row_hover
    } else {
        theme.panel_alt
    };
    let outline = if active || hovered {
        theme.accent
    } else {
        theme.grid
    };
    canvas.fill_rounded_rect(rect, radius, fill);
    canvas.outline_rounded_rect(rect, radius, outline);

    let icon_color = if active || hovered {
        theme.text
    } else {
        theme.muted
    };
    let bar_w = (rect.width - 10 * s).max(6 * s);
    let left = rect.x + (rect.width - bar_w) / 2;
    let cy = rect.y + rect.height / 2;
    let rows = [
        (cy - 4 * s, left + bar_w * 3 / 10),
        (cy, left + bar_w * 7 / 10),
        (cy + 4 * s, left + bar_w * 4 / 10),
    ];
    for (ry, knob_x) in rows {
        canvas.fill_rect(left, ry, bar_w, s, icon_color);
        canvas.fill_rect(
            knob_x - s,
            ry - s,
            3 * s,
            3 * s,
            if active { theme.accent } else { icon_color },
        );
    }
}

/// Left edge for `text_w` centered inside `width` starting at `x`.
pub(crate) fn centered_x(x: i32, width: i32, text_w: i32) -> i32 {
    x + (width - text_w).max(0) / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> Rect {
        Rect::new(0, 0, 900, 40)
    }

    #[test]
    fn eight_tabs_fit_without_overlap_at_the_minimum_width() {
        let layout = TabBarLayout::compute(bar(), Metrics::for_scale(1), 1, 8);
        assert_eq!(layout.count, 8);
        for index in 0..8 {
            assert!(!layout.tabs[index].is_empty(), "tab {index}");
            assert!(!layout.closes[index].is_empty(), "close {index}");
            assert!(layout.closes[index].right() <= layout.tabs[index].right());
            if index > 0 {
                assert!(
                    layout.tabs[index - 1].right() <= layout.tabs[index].x,
                    "tabs {index} overlap"
                );
            }
        }
        assert!(layout.tabs[7].right() <= layout.settings.x);
        assert!(layout.settings.right() <= layout.win_min.x);
        assert!(layout.win_min.right() <= layout.win_max.x);
        assert!(layout.win_max.right() <= layout.win_close.x);
        assert_eq!(layout.win_close.right(), 895);
        assert_eq!(layout.settings.width, 32);
        assert_eq!(layout.win_close.width, 32);
    }

    #[test]
    fn scale_two_doubles_the_strip_height_and_controls() {
        let layout = TabBarLayout::compute(Rect::new(0, 0, 1280, 80), Metrics::for_scale(2), 2, 2);
        assert_eq!(layout.tabs[0].height, 64);
        assert_eq!(layout.settings.width, 64);
        assert_eq!(layout.win_min.width, 64);
        assert_eq!(layout.win_max.width, 64);
        assert_eq!(layout.win_close.width, 64);
        assert!(layout.tabs[1].right() <= layout.settings.x);
        assert!(layout.settings.right() <= layout.win_min.x);
    }

    #[test]
    fn hit_testing_finds_tabs_closes_settings_and_window_controls() {
        let layout = TabBarLayout::compute(bar(), Metrics::for_scale(1), 1, 2);
        let first = layout.tabs[0];
        assert_eq!(layout.tab_at(first.x + 2, first.y + 2), Some(0), "tab body");
        let close = layout.closes[1];
        assert_eq!(layout.close_at(close.x + 1, close.y + 1), Some(1));
        assert!(layout.settings_at(layout.settings.x + 1, layout.settings.y + 1));
        assert!(layout.win_min_at(layout.win_min.x + 1, layout.win_min.y + 1));
        assert!(layout.win_max_at(layout.win_max.x + 1, layout.win_max.y + 1));
        assert!(layout.win_close_at(layout.win_close.x + 1, layout.win_close.y + 1));
    }

    #[test]
    fn tiny_strip_has_no_interactive_geometry() {
        let layout = TabBarLayout::compute(Rect::new(0, 0, 10, 10), Metrics::for_scale(1), 1, 3);
        assert!(layout.tabs.iter().all(|rect| rect.is_empty()));
        assert!(layout.settings.is_empty());
        assert!(layout.win_close.is_empty());
    }
}
