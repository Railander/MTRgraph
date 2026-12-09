//! Host tab strip: geometry, hit testing, and drawing.
//!
//! The strip is always visible at the top of the window. It holds one tab per
//! host and the window controls; the header below it holds the `MTR` view
//! toggle and the host-entry field. Geometry is pure integer math
//! and is recomputed from the current tab count; drawing goes through
//! [`Canvas`] and the embedded font, so the per-frame render path performs no
//! heap allocation.
//!
//! Host entry consumes ASCII key events only. IME composition and non-ASCII
//! text input are intentionally out of scope for v1; the field filters the
//! input alphabet before `cli::validate_target` sees it.

use crate::config::IpVersion;
use crate::i18n::{self, Lang};
use crate::ui::MAX_TABS;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::theme::{Metrics, Theme, blend};

/// Supported zoom percentage presets in the settings popover.
pub(crate) const ZOOM_PRESETS: [u32; 5] = [75, 100, 125, 150, 200];

/// IP protocol choices offered by the settings dropdown, in display order.
pub(crate) const IP_VERSION_OPTIONS: [IpVersion; 3] =
    [IpVersion::Auto, IpVersion::V4, IpVersion::V6];

/// Languages offered by the settings dropdown, in display order.
pub(crate) const LANGUAGE_OPTIONS: [Lang; 2] = [Lang::En, Lang::PtBr];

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

    /// Preferred width for a single tab containing `name`, `timer`, and a close button.
    pub(crate) fn preferred_tab_width(
        metrics: Metrics,
        scale: u32,
        name: &str,
        timer: &str,
    ) -> i32 {
        let s = font::ui_scale(scale);
        let pad = (metrics.padding + 4 * s).max(6 * s);
        let name_w = font::text_width(name, scale) as i32;
        let timer_w = font::text_width(timer, scale) as i32;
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

/// Hit-test outcome for the settings popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsHit {
    /// Focus the numeric font-size typebox.
    FontInput,
    /// Select a UI zoom percentage.
    ZoomPct(u32),
    /// Toggle between light and dark themes.
    ThemeToggle,
    /// Open or close the IP protocol dropdown.
    IpVersionToggle,
    /// Open or close the language dropdown.
    LanguageToggle,
    /// Restore every UI setting to its compiled default.
    RestoreDefaults,
    /// Close the settings popover.
    Close,
    /// Inside the popover card but not on an option button.
    Inside,
}

/// Geometry of the anchored settings popover.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SettingsPopoverLayout {
    /// Outer popover card rectangle.
    pub(crate) panel: Rect,
    /// Numeric font-size typebox (`8..=32` px).
    pub(crate) font_input: Rect,
    /// Zoom-percentage option buttons (`75%..200%`).
    pub(crate) zoom_buttons: [Rect; 5],
    /// Sun/moon theme toggle hit rectangle.
    pub(crate) theme_toggle: Rect,
    /// IP protocol dropdown field (above Language).
    pub(crate) ip_version_button: Rect,
    /// Current-language dropdown field.
    pub(crate) language_button: Rect,
    /// Restore-defaults action button.
    pub(crate) restore_defaults: Rect,
    /// Top-right `×` close button.
    pub(crate) close: Rect,
    /// The three IP protocol dropdown options, shown only while open.
    pub(crate) ip_version_options: [Rect; 3],
    /// The two dropdown options, shown only while the menu is open.
    pub(crate) language_options: [Rect; 2],
}

impl SettingsPopoverLayout {
    /// Compute the popover geometry anchored below the settings button.
    pub(crate) fn compute(
        anchor: Rect,
        bar: Rect,
        canvas_w: i32,
        canvas_h: i32,
        scale: u32,
    ) -> Self {
        let s = font::ui_scale(scale);
        let pad = 14 * s;
        let line_h = font::line_height(scale) as i32;
        let btn_h = line_h + 10 * s;
        let gap = 4 * s;
        let zoom_labels = ["75%", "100%", "125%", "150%", "200%"];
        let mut zoom_widths = [0_i32; 5];
        let mut zoom_total = 0_i32;
        for (i, label) in zoom_labels.iter().enumerate() {
            let w = font::text_width(label, scale) as i32 + 14 * s;
            zoom_widths[i] = w;
            zoom_total += w;
        }
        zoom_total += 4 * gap;

        let close_side = (line_h + 8 * s).min(24 * s).max(16 * s);
        let title_w = font::text_width(i18n::SETTINGS.get(Lang::En), scale)
            .max(font::text_width(i18n::SETTINGS.get(Lang::PtBr), scale))
            as i32;
        let restore_text_w = font::text_width(i18n::RESTORE_DEFAULTS.get(Lang::En), scale).max(
            font::text_width(i18n::RESTORE_DEFAULTS.get(Lang::PtBr), scale),
        ) as i32;
        let restore_w = restore_text_w + 14 * s;
        let restore_h = line_h + 6 * s;
        let header_need = 2 * pad + title_w + 8 * s + restore_w + 8 * s + close_side;
        let panel_w = (zoom_total + 2 * pad)
            .max(300 * s)
            .max(header_need)
            .min((canvas_w - 16 * s).max(1));
        let title_h = line_h + 8 * s;
        let section_gap = 12 * s;
        let theme_row_h = btn_h;
        let panel_h = (pad
            + title_h
            + 10 * s
            + line_h
            + 6 * s
            + btn_h
            + section_gap
            + line_h
            + 6 * s
            + btn_h
            + section_gap
            + theme_row_h
            + section_gap
            + btn_h
            + section_gap
            + btn_h
            + pad)
            .min((canvas_h - bar.bottom() - 8 * s).max(1));

        let x = (anchor.right() - panel_w).clamp(8 * s, (canvas_w - panel_w - 8 * s).max(8 * s));
        let y = (bar.bottom() + 4 * s).clamp(8 * s, (canvas_h - panel_h - 8 * s).max(8 * s));
        let panel = Rect::new(x, y, panel_w, panel_h);

        let inner_x = panel.x + pad;
        let inner_w = (panel.width - 2 * pad).max(1);
        let font_y = panel.y + pad + title_h + 10 * s + line_h + 6 * s;
        let font_box_w = (88 * s).min(inner_w);
        let font_input = Rect::new(inner_x, font_y, font_box_w, btn_h);

        let zoom_y = font_y + btn_h + section_gap + line_h + 6 * s;
        let mut zoom_buttons = [Rect::EMPTY; 5];
        let mut zx = inner_x;
        let extra = (inner_w - zoom_total).max(0);
        for i in 0..5 {
            let w = if i == 4 {
                (inner_x + inner_w - zx).max(1)
            } else {
                zoom_widths[i] + extra / 5
            };
            zoom_buttons[i] = Rect::new(zx, zoom_y, w, btn_h);
            zx += w + gap;
        }

        let theme_y = zoom_y + btn_h + section_gap;
        let toggle_w = (96 * s).min(inner_w);
        let theme_toggle = Rect::new(inner_x + inner_w - toggle_w, theme_y, toggle_w, theme_row_h);

        let dropdown_w = (170 * s).min(inner_w);
        let ip_version_y = theme_y + theme_row_h + section_gap;
        let ip_version_button = Rect::new(
            inner_x + inner_w - dropdown_w,
            ip_version_y,
            dropdown_w,
            btn_h,
        );
        let language_y = ip_version_y + btn_h + section_gap;
        let language_button = Rect::new(
            inner_x + inner_w - dropdown_w,
            language_y,
            dropdown_w,
            btn_h,
        );
        let close = Rect::new(
            panel.right() - pad - close_side,
            panel.y + pad - 3 * s,
            close_side,
            close_side,
        );
        let restore_defaults = Rect::new(
            close.x - 8 * s - restore_w,
            close.y + (close_side - restore_h) / 2,
            restore_w,
            restore_h,
        );
        let option_h = btn_h;
        let menu_pad = 3 * s;
        let menu_w = dropdown_w;

        let ip_menu_h = 3 * option_h + 2 * menu_pad;
        let ip_below = ip_version_button.bottom() + 3 * s;
        let ip_menu_y = if ip_below + ip_menu_h <= canvas_h - 8 * s {
            ip_below
        } else {
            (ip_version_button.y - ip_menu_h - 3 * s).max(8 * s)
        };
        let mut ip_version_options = [Rect::EMPTY; 3];
        for (index, rect) in ip_version_options.iter_mut().enumerate() {
            *rect = Rect::new(
                ip_version_button.x + menu_pad,
                ip_menu_y + menu_pad + index as i32 * option_h,
                (menu_w - 2 * menu_pad).max(1),
                option_h,
            );
        }

        let menu_h = 2 * option_h + 2 * menu_pad;
        let below = (language_button.bottom() + 3 * s).max(panel.bottom() + 4 * s);
        let menu_y = if below + menu_h <= canvas_h - 8 * s {
            below
        } else {
            (language_button.y - menu_h - 3 * s).max(8 * s)
        };
        let mut language_options = [Rect::EMPTY; 2];
        for (index, rect) in language_options.iter_mut().enumerate() {
            *rect = Rect::new(
                language_button.x + menu_pad,
                menu_y + menu_pad + index as i32 * option_h,
                (menu_w - 2 * menu_pad).max(1),
                option_h,
            );
        }

        Self {
            panel,
            font_input,
            zoom_buttons,
            theme_toggle,
            ip_version_button,
            language_button,
            restore_defaults,
            close,
            ip_version_options,
            language_options,
        }
    }

    /// Hit-test a pointer position against the popover.
    pub(crate) fn hit(&self, x: i32, y: i32) -> Option<SettingsHit> {
        if self.font_input.contains(x, y) {
            return Some(SettingsHit::FontInput);
        }
        for (i, rect) in self.zoom_buttons.iter().enumerate() {
            if rect.contains(x, y) {
                return Some(SettingsHit::ZoomPct(ZOOM_PRESETS[i]));
            }
        }
        if self.theme_toggle.contains(x, y) {
            return Some(SettingsHit::ThemeToggle);
        }
        if self.ip_version_button.contains(x, y) {
            return Some(SettingsHit::IpVersionToggle);
        }
        if self.language_button.contains(x, y) {
            return Some(SettingsHit::LanguageToggle);
        }
        if self.restore_defaults.contains(x, y) {
            return Some(SettingsHit::RestoreDefaults);
        }
        if self.close.contains(x, y) {
            return Some(SettingsHit::Close);
        }
        self.panel.contains(x, y).then_some(SettingsHit::Inside)
    }

    /// Which open IP protocol dropdown row is under the pointer, if any.
    pub(crate) fn ip_version_option_at(&self, x: i32, y: i32) -> Option<IpVersion> {
        self.ip_version_options
            .iter()
            .position(|rect| rect.contains(x, y))
            .and_then(|index| IP_VERSION_OPTIONS.get(index).copied())
    }

    /// Bounding rectangle of the open IP protocol dropdown rows.
    pub(crate) fn ip_version_menu_rect(&self) -> Rect {
        let first = self.ip_version_options[0];
        let last = self.ip_version_options[2];
        Rect::new(
            first.x,
            first.y,
            first.width,
            last.bottom().saturating_sub(first.y),
        )
    }

    /// Which open dropdown row is under the pointer, if any.
    pub(crate) fn language_option_at(&self, x: i32, y: i32) -> Option<Lang> {
        self.language_options
            .iter()
            .position(|rect| rect.contains(x, y))
            .and_then(|index| LANGUAGE_OPTIONS.get(index).copied())
    }

    /// Bounding rectangle of the open dropdown rows.
    pub(crate) fn language_menu_rect(&self) -> Rect {
        let first = self.language_options[0];
        let last = self.language_options[1];
        Rect::new(
            first.x,
            first.y,
            first.width,
            last.bottom().saturating_sub(first.y),
        )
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
) -> bool {
    if tab.is_empty() {
        return false;
    }
    let s = font::ui_scale(scale);
    let radius = 3 * s;
    if active {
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
        let cx = close.x + close.width / 2;
        let cy = close.y + close.height / 2;
        canvas.aa_line(cx - arm, cy - arm, cx + arm, cy + arm, x_color);
        canvas.aa_line(cx - arm, cy + arm, cx + arm, cy - arm, x_color);
    }
    name_clipped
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

    // Minimize (-)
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

    // Maximize / Restore (□)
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
            // Overlapping restore squares.
            let sub = (side - 2 * s).max(5 * s);
            canvas.outline(Rect::new(x, y + 2 * s, sub, sub), color);
            canvas.hline(x + 2 * s, y, sub, color);
            canvas.vline(x + 2 * s + sub - 1, y, sub, color);
        } else {
            canvas.outline(Rect::new(x, y, side, side), color);
        }
    }

    // Close (×)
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
        let cx = win_close.x + win_close.width / 2;
        let cy = win_close.y + win_close.height / 2;
        canvas.aa_line(cx - arm, cy - arm, cx + arm, cy + arm, color);
        canvas.aa_line(cx - arm, cy + arm, cx + arm, cy - arm, color);
    }
}

/// Paint the settings button on the right side of the host-entry field.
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

    // Crisp 3-slider icon centered inside the button.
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

/// Paint the anchored settings popover (font size typebox, zoom %, and theme toggle).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_settings_popover(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    popover: SettingsPopoverLayout,
    font_input: &str,
    font_input_active: bool,
    zoom_pct: u32,
    dark_theme: bool,
    hover: Option<(i32, i32)>,
    ip_version: IpVersion,
    ip_menu_open: bool,
    ip_highlight: usize,
    lang: Lang,
    language_menu_open: bool,
    language_highlight: usize,
) {
    let panel = popover.panel;
    if panel.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let pad = 14 * s;
    let radius = 5 * s;
    let line_h = font::line_height(scale) as i32;

    // Dim the whole window behind the card, matching the Help overlay.
    canvas.fill_rect_alpha(
        0,
        0,
        canvas.width() as i32,
        canvas.height() as i32,
        0x0000_0000,
        110,
    );

    // Soft rounded elevation shadow + rounded card (no top accent hairline).
    canvas.fill_rounded_rect_alpha(
        Rect::new(panel.x + 3 * s, panel.y + 4 * s, panel.width, panel.height),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(panel, radius, theme.panel);
    canvas.outline_rounded_rect(panel, radius, theme.grid);

    let inner_x = panel.x + pad;
    let inner_w = (panel.width - 2 * pad).max(0);
    let restore = popover.restore_defaults;
    let title_room = (restore.x - 8 * s - (panel.x + pad)).max(0) as u32;
    canvas.text_fit(
        inner_x,
        panel.y + pad,
        i18n::SETTINGS.get(lang),
        theme.text,
        scale,
        title_room,
    );
    if !restore.is_empty() {
        let hovered = hover.is_some_and(|(x, y)| restore.contains(x, y));
        draw_option_pill(
            canvas,
            theme,
            scale,
            restore,
            i18n::RESTORE_DEFAULTS.get(lang),
            false,
            hovered,
        );
    }
    let close_hovered = hover.is_some_and(|(x, y)| popover.close.contains(x, y));
    crate::ui::table::draw_close_button(canvas, theme, popover.close, scale, close_hovered);
    let header_line_y = panel.y + pad + line_h + 8 * s;
    canvas.hline(inner_x, header_line_y, inner_w, theme.grid);

    // Section 1: Font size typebox
    let font_label_y = header_line_y + 10 * s;
    canvas.text_fit(
        inner_x,
        font_label_y,
        i18n::FONT_SIZE.get(lang),
        theme.muted,
        scale,
        inner_w as u32,
    );
    let frect = popover.font_input;
    let fhovered = hover.is_some_and(|(x, y)| frect.contains(x, y));
    canvas.fill_rounded_rect(frect, 3 * s, theme.panel_alt);
    let foutline = if font_input_active {
        theme.accent
    } else if fhovered {
        blend(theme.accent, theme.grid, 4)
    } else {
        theme.grid
    };
    canvas.outline_rounded_rect(frect, 3 * s, foutline);
    let fx = frect.x + 8 * s;
    let fy = frect.y + (frect.height - line_h) / 2;
    let froom = (frect.width - 16 * s).max(0) as u32;
    let drawn = if font_input.is_empty() {
        0
    } else {
        canvas.text_fit(fx, fy, font_input, theme.text, scale, froom) as i32
    };
    if font_input_active {
        let caret_x = (fx + drawn + s).min(frect.right() - 6 * s);
        canvas.fill_rect(caret_x, fy, 2 * s, line_h, theme.accent);
    }
    let unit_x = frect.right() + 8 * s;
    let unit_room = (panel.right() - pad - unit_x).max(0) as u32;
    if unit_room > 0 {
        canvas.text_fit(
            unit_x,
            fy,
            i18n::FONT_UNIT.get(lang),
            theme.muted,
            scale,
            unit_room,
        );
    }

    // Section 2: Zoom %
    let zoom_label_y = popover.font_input.bottom() + 12 * s;
    canvas.text_fit(
        inner_x,
        zoom_label_y,
        i18n::ZOOM.get(lang),
        theme.muted,
        scale,
        inner_w as u32,
    );
    let zoom_labels = ["75%", "100%", "125%", "150%", "200%"];
    for (i, rect) in popover.zoom_buttons.iter().enumerate() {
        let active = ZOOM_PRESETS[i] == zoom_pct;
        let hovered = hover.is_some_and(|(x, y)| rect.contains(x, y));
        draw_option_pill(canvas, theme, scale, *rect, zoom_labels[i], active, hovered);
    }

    // Section 3: Theme toggle with sun (left) and moon (right) icons.
    let trect = popover.theme_toggle;
    if !trect.is_empty() {
        let label_y = trect.y + (trect.height - line_h) / 2;
        canvas.text_fit(
            inner_x,
            label_y,
            i18n::THEME.get(lang),
            theme.muted,
            scale,
            (trect.x - inner_x).max(0) as u32,
        );
        let cy = trect.y + trect.height / 2;
        let hovered = hover.is_some_and(|(x, y)| trect.contains(x, y));

        // Sun icon on the left side of the switch.
        let cy_f = trect.y as f32 + trect.height as f32 * 0.5;
        let sun_cx = trect.x as f32 + 10.0 * s as f32;
        let sun_color = if !dark_theme {
            theme.warning
        } else {
            theme.muted
        };
        draw_sun_icon(canvas, sun_cx, cy_f, s as f32, sun_color);

        // Smooth vector oval pill switch track in the middle.
        let track_w = 38 * s;
        let track_h = 18 * s;
        let track_x = trect.x + (trect.width - track_w) / 2;
        let track_y = cy - track_h / 2;
        let track = Rect::new(track_x, track_y, track_w, track_h);
        let track_r = track_h / 2;
        let track_fill = if dark_theme {
            theme.button_active
        } else {
            theme.panel_alt
        };
        let track_outline = if hovered { theme.accent } else { theme.grid };
        canvas.fill_rounded_rect(track, track_r, track_fill);
        canvas.outline_rounded_rect(track, track_r, track_outline);

        // Smooth vector sliding circular thumb (left = light/sun, right = dark/moon).
        let track_cy_f = track.y as f32 + track.height as f32 * 0.5;
        let knob_r = (track.height as f32 * 0.5 - 3.0 * s as f32).max(3.0 * s as f32);
        let knob_cx = if dark_theme {
            track.right() as f32 - track.height as f32 * 0.5
        } else {
            track.x as f32 + track.height as f32 * 0.5
        };
        canvas.fill_circle_f(
            knob_cx,
            track_cy_f,
            knob_r,
            if dark_theme {
                theme.accent
            } else {
                theme.warning
            },
        );

        // Smooth vector crescent moon icon on the right side of the switch.
        let moon_cx = trect.right() as f32 - 10.0 * s as f32;
        let moon_color = if dark_theme {
            theme.accent
        } else {
            theme.muted
        };
        draw_moon_icon(canvas, moon_cx, cy_f, s as f32, moon_color);
    }

    // Section 4: IP protocol dropdown (above Language).
    let ip_btn = popover.ip_version_button;
    if !ip_btn.is_empty() {
        let label_y = ip_btn.y + (ip_btn.height - line_h) / 2;
        canvas.text_fit(
            inner_x,
            label_y,
            i18n::IP_PROTOCOL.get(lang),
            theme.muted,
            scale,
            (ip_btn.x - inner_x).max(0) as u32,
        );
        let ip_hovered = ip_menu_open || hover.is_some_and(|(x, y)| ip_btn.contains(x, y));
        draw_dropdown(
            canvas,
            theme,
            scale,
            ip_btn,
            i18n::ip_version_label(ip_version, lang),
            ip_hovered,
            ip_menu_open,
        );
    }

    // Section 5: Language dropdown.
    let lbutton = popover.language_button;
    if !lbutton.is_empty() {
        let label_y = lbutton.y + (lbutton.height - line_h) / 2;
        canvas.text_fit(
            inner_x,
            label_y,
            i18n::LANGUAGE.get(lang),
            theme.muted,
            scale,
            (lbutton.x - inner_x).max(0) as u32,
        );
        let lhovered = language_menu_open || hover.is_some_and(|(x, y)| lbutton.contains(x, y));
        draw_dropdown(
            canvas,
            theme,
            scale,
            lbutton,
            lang.label(),
            lhovered,
            language_menu_open,
        );
    }

    // Draw open dropdown menus last so they float cleanly above lower rows.
    if ip_menu_open {
        draw_ip_version_menu(
            canvas,
            theme,
            scale,
            popover,
            ip_version,
            lang,
            hover,
            ip_highlight,
        );
    } else if language_menu_open {
        draw_language_menu(
            canvas,
            theme,
            scale,
            popover,
            lang,
            hover,
            language_highlight,
        );
    }
}

/// Draw the open IP protocol menu below (or above) its dropdown field.
#[allow(clippy::too_many_arguments)]
fn draw_ip_version_menu(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    popover: SettingsPopoverLayout,
    current: IpVersion,
    lang: Lang,
    hover: Option<(i32, i32)>,
    highlight: usize,
) {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let menu = popover.ip_version_menu_rect();
    if menu.is_empty() {
        return;
    }
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(menu.x + 2 * s, menu.y + 3 * s, menu.width, menu.height),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(menu, radius, theme.panel);
    canvas.outline_rounded_rect(menu, radius, theme.grid);

    for (index, rect) in popover.ip_version_options.iter().enumerate() {
        let Some(version) = IP_VERSION_OPTIONS.get(index).copied() else {
            break;
        };
        let hovered = hover.is_some_and(|(x, y)| rect.contains(x, y));
        let active = version == current;
        if hovered {
            canvas.fill_rounded_rect(*rect, 3 * s, theme.row_hover);
        } else if index == highlight {
            canvas.outline_rounded_rect(*rect, 3 * s, blend(theme.accent, theme.grid, 4));
        }
        let text_color = if active {
            theme.accent
        } else if hovered {
            theme.text
        } else {
            theme.muted
        };
        let pad = 8 * s;
        canvas.text_fit(
            rect.x + pad,
            rect.y + (rect.height - line_h) / 2,
            i18n::ip_version_label(version, lang),
            text_color,
            scale,
            (rect.width - 2 * pad - 8 * s).max(0) as u32,
        );
        if active {
            let cx = rect.right() - 12 * s;
            let cy = rect.y + rect.height / 2;
            canvas.aa_line(cx - 3 * s, cy, cx, cy + 3 * s, theme.accent);
            canvas.aa_line(cx, cy + 3 * s, cx + 4 * s, cy - 3 * s, theme.accent);
        }
    }
}

/// Draw the closed language dropdown field with its caret.
fn draw_dropdown(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    rect: Rect,
    label: &str,
    hovered: bool,
    open: bool,
) {
    if rect.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let fill = if open {
        theme.button_active
    } else {
        theme.panel_alt
    };
    let outline = if open || hovered {
        theme.accent
    } else {
        theme.grid
    };
    canvas.fill_rounded_rect(rect, 3 * s, fill);
    canvas.outline_rounded_rect(rect, 3 * s, outline);
    let text_color = if open || hovered {
        theme.text
    } else {
        theme.muted
    };
    let pad = 8 * s;
    canvas.text_fit(
        rect.x + pad,
        rect.y + (rect.height - line_h) / 2,
        label,
        text_color,
        scale,
        (rect.width - 3 * pad - 8 * s).max(0) as u32,
    );
    // Caret at the right edge, pointing down when closed and up when open.
    let cx = rect.right() - 10 * s;
    let cy = rect.y + rect.height / 2;
    let arm = 3 * s;
    if open {
        canvas.aa_line(cx - arm, cy + arm / 2, cx, cy - arm / 2, text_color);
        canvas.aa_line(cx, cy - arm / 2, cx + arm, cy + arm / 2, text_color);
    } else {
        canvas.aa_line(cx - arm, cy - arm / 2, cx, cy + arm / 2, text_color);
        canvas.aa_line(cx, cy + arm / 2, cx + arm, cy - arm / 2, text_color);
    }
}

/// Draw the open language menu below (or above) the dropdown field.
fn draw_language_menu(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    popover: SettingsPopoverLayout,
    current: Lang,
    hover: Option<(i32, i32)>,
    highlight: usize,
) {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let menu = popover.language_menu_rect();
    if menu.is_empty() {
        return;
    }
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(menu.x + 2 * s, menu.y + 3 * s, menu.width, menu.height),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(menu, radius, theme.panel);
    canvas.outline_rounded_rect(menu, radius, theme.grid);

    for (index, rect) in popover.language_options.iter().enumerate() {
        let Some(lang) = LANGUAGE_OPTIONS.get(index).copied() else {
            break;
        };
        let hovered = hover.is_some_and(|(x, y)| rect.contains(x, y));
        let active = lang == current;
        if hovered {
            canvas.fill_rounded_rect(*rect, 3 * s, theme.row_hover);
        } else if index == highlight {
            canvas.outline_rounded_rect(*rect, 3 * s, blend(theme.accent, theme.grid, 4));
        }
        let text_color = if active {
            theme.accent
        } else if hovered {
            theme.text
        } else {
            theme.muted
        };
        let pad = 8 * s;
        canvas.text_fit(
            rect.x + pad,
            rect.y + (rect.height - line_h) / 2,
            lang.label(),
            text_color,
            scale,
            (rect.width - 2 * pad - 8 * s).max(0) as u32,
        );
        if active {
            let cx = rect.right() - 12 * s;
            let cy = rect.y + rect.height / 2;
            canvas.aa_line(cx - 3 * s, cy, cx, cy + 3 * s, theme.accent);
            canvas.aa_line(cx, cy + 3 * s, cx + 4 * s, cy - 3 * s, theme.accent);
        }
    }
}

/// Vector sun icon (core disc with 8 rounded radial rays).
fn draw_sun_icon(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, color: u32) {
    canvas.fill_circle_f(cx, cy, 2.7 * s, color);
    let inner = 4.5 * s;
    let outer = 6.1 * s;
    let ray_r = 0.65 * s;
    for i in 0..8 {
        let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
        let (sin_a, cos_a) = angle.sin_cos();
        canvas.aa_capsule(
            cx + cos_a * inner,
            cy + sin_a * inner,
            cx + cos_a * outer,
            cy + sin_a * outer,
            ray_r,
            color,
        );
    }
}

/// Vector SVG-style crescent moon icon (exact CSG SDF difference).
fn draw_moon_icon(canvas: &mut Canvas, cx: f32, cy: f32, s: f32, color: u32) {
    canvas.fill_crescent_f(cx, cy, 5.2 * s, 2.5 * s, -2.0 * s, 4.3 * s, color);
}

fn draw_option_pill(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    rect: Rect,
    label: &str,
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
    let outline = if active { theme.accent } else { theme.grid };
    canvas.fill_rounded_rect(rect, radius, fill);
    canvas.outline_rounded_rect(rect, radius, outline);
    let text_w = font::text_width(label, scale) as i32;
    let tx = rect.x + (rect.width - text_w).max(0) / 2;
    let ty = rect.y + (rect.height - font::line_height(scale) as i32) / 2;
    canvas.text_fit(
        tx,
        ty,
        label,
        if active || hovered {
            theme.text
        } else {
            theme.muted
        },
        scale,
        rect.width.max(0) as u32,
    );
}

/// Left edge for `text_w` centered inside `width` starting at `x`.
fn centered_x(x: i32, width: i32, text_w: i32) -> i32 {
    x + (width - text_w).max(0) / 2
}

/// Paint the host-entry field, including the caret, selection, and validation tint.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_input(
    canvas: &mut Canvas,
    theme: &Theme,
    metrics: Metrics,
    scale: u32,
    rect: Rect,
    text: &str,
    active: bool,
    selected: bool,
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

    // Show the tail of a long entry so the caret and the characters just typed
    // stay visible. The suffix is measured in one backward pass; whole UTF-8
    // characters are advanced even though the current input filter accepts
    // ASCII only, so a future paste path cannot panic.
    let start = font::visible_tail_start(text, room as u32, scale);
    let visible = &text[start..];
    if active && selected {
        let text_w = (font::text_width(visible, scale) as i32).min(room);
        let sel_h = font::line_height(scale) as i32 + 2 * s;
        canvas.fill_rect_alpha(x, y - s, text_w, sel_h, theme.accent, 72);
    }
    let drawn = canvas.text_fit(x, y, visible, theme.text, scale, room as u32) as i32;
    if active {
        let caret_x = (x + drawn).min(rect.right() - pad - s);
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

/// Centered empty-launcher geometry: host-entry input box right above the
/// greetings card.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LauncherLayout {
    /// Host-entry input box centered above the greetings card.
    pub(crate) input: Rect,
    /// Greetings card rectangle.
    pub(crate) card: Rect,
}

impl LauncherLayout {
    /// Compute the centered launcher geometry inside `area`.
    pub(crate) fn compute(area: Rect, metrics: Metrics, scale: u32) -> Self {
        if area.is_empty() {
            return Self {
                input: Rect::EMPTY,
                card: Rect::EMPTY,
            };
        }
        let s = font::ui_scale(scale);
        let pad = 22 * s;
        let line_h = font::line_height(scale) as i32;
        let input_h = (metrics.button_h + 6 * s).min(area.height / 4).max(1);
        let gap = 14 * s;

        let card_w = (area.width - 48 * s).min(640 * s).max(1);
        let step_h = line_h + 10 * s;
        let card_content_h = line_h // title
            + 6 * s
            + line_h // subtitle
            + 14 * s // divider spacing
            + 4 * step_h // 4 clear instructions
            + 10 * s
            + line_h; // footnote
        let card_h = (card_content_h + 2 * pad).min((area.height - input_h - gap - 24 * s).max(1));
        let total_h = input_h + gap + card_h;
        let top_y = area.y + ((area.height - total_h).max(0)) / 2;
        let x = area.x + (area.width - card_w) / 2;

        Self {
            input: Rect::new(x, top_y, card_w, input_h),
            card: Rect::new(x, top_y + input_h + gap, card_w, card_h),
        }
    }
}

/// Paint the empty-launcher greetings card shown when no host tab is open.
pub(crate) fn draw_launcher(
    canvas: &mut Canvas,
    theme: &Theme,
    area: Rect,
    metrics: Metrics,
    scale: u32,
    enabled: bool,
    lang: Lang,
) {
    let layout = LauncherLayout::compute(area, metrics, scale);
    let panel = layout.card;
    if panel.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let pad = 22 * s;
    let line_h = font::line_height(scale) as i32;
    let radius = 6 * s;

    // Soft rounded elevation shadow + clean card (no top accent hairline).
    canvas.fill_rounded_rect_alpha(
        Rect::new(panel.x + 3 * s, panel.y + 4 * s, panel.width, panel.height),
        radius,
        0x0000_0000,
        64,
    );
    canvas.fill_rounded_rect(panel, radius, theme.panel);
    canvas.outline_rounded_rect(panel, radius, theme.grid);

    let inner_x = panel.x + pad;
    let inner_w = (panel.width - 2 * pad).max(0) as u32;
    let mut y = panel.y + pad;

    canvas.text_fit(inner_x, y, "MTRgraph", theme.text, scale, inner_w);
    let title_w = font::text_width("MTRgraph", scale) as i32;
    if title_w + 14 * s < inner_w as i32 {
        canvas.text_fit(
            inner_x + title_w + 10 * s,
            y,
            i18n::LAUNCHER_SUBTITLE.get(lang),
            theme.accent,
            scale,
            (inner_w as i32 - title_w - 10 * s).max(0) as u32,
        );
    }
    y += line_h + 6 * s;
    canvas.text_fit(
        inner_x,
        y,
        i18n::LAUNCHER_DESCRIPTION.get(lang),
        theme.muted,
        scale,
        inner_w,
    );
    y += line_h + 12 * s;
    canvas.hline(inner_x, y, inner_w as i32, theme.grid);
    y += 12 * s;

    let steps = [
        ("Enter", i18n::LAUNCHER_ENTER),
        ("Click", i18n::LAUNCHER_CLICK),
        ("Drag", i18n::LAUNCHER_DRAG),
        ("F1", i18n::LAUNCHER_HELP),
    ];
    let key_slot_w = font::text_width("Enter", scale) as i32 + 12 * s;
    for (key, desc) in steps {
        if y + line_h > panel.bottom() - pad {
            break;
        }
        let kw = font::text_width(key, scale) as i32 + 10 * s;
        let krect = Rect::new(inner_x, y - 2 * s, kw, line_h + 4 * s);
        canvas.fill_rounded_rect(krect, 3 * s, theme.panel_alt);
        canvas.outline_rounded_rect(krect, 3 * s, theme.grid);
        canvas.text(krect.x + 5 * s, y, key, theme.accent, scale);

        let desc_x = inner_x + key_slot_w + 10 * s;
        let desc_w = (panel.right() - pad - desc_x).max(0) as u32;
        canvas.text_fit(desc_x, y, desc.get(lang), theme.text, scale, desc_w);
        y += line_h + 10 * s;
    }

    y += 4 * s;
    if y + line_h <= panel.bottom() - pad / 2 {
        canvas.text_fit(
            inner_x,
            y,
            if enabled {
                i18n::LAUNCHER_FOOTNOTE.get(lang)
            } else {
                i18n::LAUNCHER_DISABLED.get(lang)
            },
            theme.muted,
            scale,
            inner_w,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::DARK;

    fn bar() -> Rect {
        Rect::new(0, 0, 900, 40)
    }

    #[test]
    fn placeholder_text_is_centered_in_the_input_field() {
        assert_eq!(centered_x(10, 100, 20), 50);
        assert_eq!(centered_x(10, 99, 20), 49);
        assert_eq!(centered_x(10, 100, 101), 10);
        let label = i18n::INPUT_PLACEHOLDER.get(Lang::En);
        let text_w = font::text_width(label, 1) as i32;
        assert!(text_w > 0);
        assert_eq!(
            centered_x(30, 220, text_w),
            30 + (220 - text_w) / 2,
            "the placeholder should sit in the middle of the field"
        );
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
    fn settings_popover_hits_font_input_and_zoom_options() {
        let layout = TabBarLayout::compute(bar(), Metrics::for_scale(1), 1, 1);
        let pop = SettingsPopoverLayout::compute(layout.settings, bar(), 900, 640, 1);
        assert!(!pop.panel.is_empty());
        assert_eq!(
            pop.hit(pop.font_input.x + 4, pop.font_input.y + 4),
            Some(SettingsHit::FontInput)
        );
        assert_eq!(
            pop.hit(pop.zoom_buttons[2].x + 4, pop.zoom_buttons[2].y + 4),
            Some(SettingsHit::ZoomPct(125))
        );
        assert_eq!(
            pop.hit(pop.language_button.x + 4, pop.language_button.y + 4),
            Some(SettingsHit::LanguageToggle)
        );
        assert_eq!(
            pop.hit(pop.restore_defaults.x + 4, pop.restore_defaults.y + 4),
            Some(SettingsHit::RestoreDefaults)
        );
        assert_eq!(
            pop.hit(pop.panel.x + 2, pop.panel.y + 2),
            Some(SettingsHit::Inside)
        );
        assert_eq!(pop.hit(0, 0), None);
    }

    #[test]
    fn language_menu_options_are_ordered_inside_the_canvas() {
        let layout = TabBarLayout::compute(bar(), Metrics::for_scale(1), 1, 1);
        let pop = SettingsPopoverLayout::compute(layout.settings, bar(), 900, 640, 1);
        assert!(pop.language_options[0].y < pop.language_options[1].y);
        assert_eq!(
            pop.language_option_at(pop.language_options[1].x + 2, pop.language_options[1].y + 2),
            Some(Lang::PtBr)
        );
        let menu = pop.language_menu_rect();
        assert!(menu.contains(pop.language_options[0].x, pop.language_options[0].y));
        assert!(menu.bottom() <= 640);
        assert!(menu.bottom() > pop.panel.y);
    }

    #[test]
    fn tiny_strip_has_no_interactive_geometry() {
        let layout = TabBarLayout::compute(Rect::new(0, 0, 10, 10), Metrics::for_scale(1), 1, 3);
        assert!(layout.tabs.iter().all(|rect| rect.is_empty()));
        assert!(layout.settings.is_empty());
        assert!(layout.win_close.is_empty());
    }

    #[test]
    fn launcher_renders_visible_text() {
        let mut canvas = Canvas::new(900, 500);
        draw_launcher(
            &mut canvas,
            &DARK,
            Rect::new(0, 0, 900, 500),
            Metrics::for_scale(1),
            1,
            true,
            Lang::En,
        );
        assert!(canvas.pixels().contains(&DARK.accent));
        assert!(canvas.pixels().contains(&DARK.text));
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
            true,
            false,
            false,
            true,
            Lang::En,
        );
    }
}
