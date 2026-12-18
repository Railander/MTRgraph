//! Empty-launcher view shown when no host tabs are open.

use crate::i18n::{self, Lang};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::theme::{Metrics, Theme};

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
        let card_content_h = line_h + 6 * s + line_h + 14 * s + 4 * step_h + 10 * s + line_h;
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
        (i18n::KEY_CLICK.get(lang), i18n::LAUNCHER_CLICK),
        (i18n::KEY_DRAG.get(lang), i18n::LAUNCHER_DRAG),
        ("F1", i18n::LAUNCHER_HELP),
    ];
    let key_slot_w = steps
        .iter()
        .map(|(k, _)| font::text_width(k, scale) as i32)
        .max()
        .unwrap_or(0)
        + 12 * s;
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
}
