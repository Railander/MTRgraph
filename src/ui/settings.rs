//! Anchored settings popover: font size, UI zoom, theme toggle, IP version, and language.

use crate::config::IpVersion;
use crate::i18n::{self, Lang};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::overlays::draw_close_button;
use crate::ui::theme::{Theme, blend};

/// Supported zoom percentage presets in the settings popover.
pub(crate) const ZOOM_PRESETS: [u32; 5] = [75, 100, 125, 150, 200];

/// IP protocol choices offered by the settings dropdown, in display order.
pub(crate) const IP_VERSION_OPTIONS: [IpVersion; 3] =
    [IpVersion::Auto, IpVersion::V4, IpVersion::V6];

/// Languages offered by the settings dropdown, in display order.
pub(crate) const LANGUAGE_OPTIONS: [Lang; 2] = [Lang::En, Lang::PtBr];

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
        let max_dropdown_label_w = [
            i18n::IP_AUTO.get(Lang::En),
            i18n::IP_AUTO.get(Lang::PtBr),
            Lang::En.label(),
            Lang::PtBr.label(),
        ]
        .into_iter()
        .map(|label| font::text_width(label, scale) as i32)
        .max()
        .unwrap_or(0);
        let max_row_label_w = [
            i18n::IP_PROTOCOL.get(Lang::En),
            i18n::IP_PROTOCOL.get(Lang::PtBr),
            i18n::LANGUAGE.get(Lang::En),
            i18n::LANGUAGE.get(Lang::PtBr),
        ]
        .into_iter()
        .map(|label| font::text_width(label, scale) as i32)
        .max()
        .unwrap_or(0);
        let desired_dropdown_w = (max_dropdown_label_w + 34 * s).max(170 * s);
        let dropdown_row_need = 2 * pad + max_row_label_w + 12 * s + desired_dropdown_w;
        let header_need = 2 * pad + title_w + 8 * s + restore_w + 8 * s + close_side;
        let panel_w = (zoom_total + 2 * pad)
            .max(300 * s)
            .max(header_need)
            .max(dropdown_row_need)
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

        let dropdown_w = desired_dropdown_w.min(inner_w);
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
        let below = language_button.bottom() + 3 * s;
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

    /// Bounding rectangle of the open IP protocol dropdown popup (including padding).
    pub(crate) fn ip_version_menu_rect(&self, scale: u32) -> Rect {
        menu_bounds(&self.ip_version_options, 3 * font::ui_scale(scale))
    }

    /// Which open dropdown row is under the pointer, if any.
    pub(crate) fn language_option_at(&self, x: i32, y: i32) -> Option<Lang> {
        self.language_options
            .iter()
            .position(|rect| rect.contains(x, y))
            .and_then(|index| LANGUAGE_OPTIONS.get(index).copied())
    }

    /// Bounding rectangle of the open dropdown popup (including padding).
    pub(crate) fn language_menu_rect(&self, scale: u32) -> Rect {
        menu_bounds(&self.language_options, 3 * font::ui_scale(scale))
    }
}

fn menu_bounds(options: &[Rect], pad: i32) -> Rect {
    let (Some(first), Some(last)) = (options.first(), options.last()) else {
        return Rect::EMPTY;
    };
    Rect::new(
        first.x - pad,
        first.y - pad,
        first.width + 2 * pad,
        last.bottom().saturating_sub(first.y) + 2 * pad,
    )
}

/// Paint the anchored settings popover.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_settings_popover(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    popover: SettingsPopoverLayout,
    font_input: &str,
    font_input_active: bool,
    font_input_selected: bool,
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

    canvas.fill_rect_alpha(
        0,
        0,
        canvas.width() as i32,
        canvas.height() as i32,
        0x0000_0000,
        110,
    );

    canvas.fill_rounded_rect_alpha(
        Rect::new(panel.x + 3 * s, panel.y + 4 * s, panel.width, panel.height),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(panel, radius, theme.panel);
    canvas.outline_rounded_rect(panel, radius, theme.grid);
    canvas.set_clip(Some(panel));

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
    draw_close_button(canvas, theme, popover.close, scale, close_hovered);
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
        if font_input_active && font_input_selected {
            let text_w = (font::text_width(font_input, scale) as i32).min(froom as i32);
            canvas.fill_rect_alpha(fx, fy - s, text_w, line_h + 2 * s, theme.accent, 72);
        }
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

        let cy_f = trect.y as f32 + trect.height as f32 * 0.5;
        let sun_cx = trect.x as f32 + 10.0 * s as f32;
        let sun_color = if !dark_theme {
            theme.warning
        } else {
            theme.muted
        };
        draw_sun_icon(canvas, sun_cx, cy_f, s as f32, sun_color);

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

    canvas.set_clip(None);

    // Draw open dropdown menus last so they float cleanly above lower rows.
    if ip_menu_open {
        let labels = [
            i18n::ip_version_label(IP_VERSION_OPTIONS[0], lang),
            i18n::ip_version_label(IP_VERSION_OPTIONS[1], lang),
            i18n::ip_version_label(IP_VERSION_OPTIONS[2], lang),
        ];
        let active_idx = IP_VERSION_OPTIONS
            .iter()
            .position(|&v| v == ip_version)
            .unwrap_or(0);
        draw_dropdown_menu(
            canvas,
            theme,
            scale,
            popover.ip_version_menu_rect(scale),
            &popover.ip_version_options,
            &labels,
            active_idx,
            hover,
            ip_highlight,
        );
    } else if language_menu_open {
        let labels = [LANGUAGE_OPTIONS[0].label(), LANGUAGE_OPTIONS[1].label()];
        let active_idx = LANGUAGE_OPTIONS
            .iter()
            .position(|&l| l == lang)
            .unwrap_or(0);
        draw_dropdown_menu(
            canvas,
            theme,
            scale,
            popover.language_menu_rect(scale),
            &popover.language_options,
            &labels,
            active_idx,
            hover,
            language_highlight,
        );
    }
}

/// Draw an open dropdown menu popup (shared by IP protocol and Language selectors).
#[allow(clippy::too_many_arguments)]
fn draw_dropdown_menu(
    canvas: &mut Canvas,
    theme: &Theme,
    scale: u32,
    menu: Rect,
    options: &[Rect],
    labels: &[&str],
    active_index: usize,
    hover: Option<(i32, i32)>,
    highlight: usize,
) {
    if menu.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let radius = 4 * s;
    canvas.fill_rounded_rect_alpha(
        Rect::new(menu.x + 2 * s, menu.y + 3 * s, menu.width, menu.height),
        radius,
        0x0000_0000,
        72,
    );
    canvas.fill_rounded_rect(menu, radius, theme.panel);
    canvas.outline_rounded_rect(menu, radius, theme.grid);

    for (index, (rect, label)) in options.iter().zip(labels.iter()).enumerate() {
        let hovered = hover.is_some_and(|(x, y)| rect.contains(x, y));
        let active = index == active_index;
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
            label,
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

/// Draw a closed dropdown field with its caret.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tabs::TabBarLayout;
    use crate::ui::theme::Metrics;

    fn bar() -> Rect {
        Rect::new(0, 0, 900, 40)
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
        let menu = pop.language_menu_rect(1);
        assert!(menu.contains(pop.language_options[0].x, pop.language_options[0].y));
        assert!(menu.bottom() <= 640);
        assert!(menu.bottom() > pop.panel.y);
    }
}
