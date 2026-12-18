//! Floating UI overlays: Help card, status toast, tooltips, and copy pop-up.

use crate::cli;
use crate::i18n::{self, Lang, Text};
use crate::ui::Layout;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font;
use crate::ui::header::{FooterStatus, StatusKind};
use crate::ui::table::CopyPopup;
use crate::ui::tabs::draw_x_mark;
use crate::ui::theme::Theme;

/// Draw a transient status toast over the bottom-left of the body with optional fade `alpha`.
pub(crate) fn draw_status_toast(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    status: Option<(&FooterStatus, u8)>,
) {
    let Some((status, alpha)) = status else {
        return;
    };
    if alpha == 0 || layout.body.is_empty() {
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
    canvas.fill_rounded_rect_alpha(rect, radius, theme.panel_alt, alpha);
    canvas.outline_rounded_rect_alpha(rect, radius, border, alpha);
    canvas.text_fit_alpha(
        rect.x + pad_x,
        rect.y + pad_y,
        &status.text,
        text,
        scale,
        (rect.width - 2 * pad_x).max(0) as u32,
        alpha,
    );
}

/// Draw a short text tooltip near the pointer, clamped inside the canvas.
///
/// `text` may contain `\n`; each line is drawn in the same panel.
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

/// Draw a square `×` close control, shared by Help and Settings cards.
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
    draw_x_mark(canvas, rect, arm, color);
}

#[derive(Clone, Copy)]
enum KeyLabel {
    Fixed(&'static str),
    Localized(Text),
}

impl KeyLabel {
    const fn get(self, lang: Lang) -> &'static str {
        match self {
            Self::Fixed(s) => s,
            Self::Localized(t) => t.get(lang),
        }
    }
}

const HELP_SHORTCUTS: [(KeyLabel, Text); 12] = [
    (KeyLabel::Localized(i18n::KEY_SPACE), i18n::HELP_SPACE),
    (KeyLabel::Fixed("R"), i18n::HELP_RESET),
    (KeyLabel::Fixed("1-6"), i18n::HELP_TIMEFRAMES),
    (KeyLabel::Fixed("T"), i18n::HELP_THEME),
    (KeyLabel::Localized(i18n::KEY_CLOSE_TAB), i18n::HELP_CLOSE),
    (KeyLabel::Fixed("+ / -"), i18n::HELP_INTERVAL),
    (KeyLabel::Fixed("Enter"), i18n::HELP_FOCUS),
    (KeyLabel::Fixed("Ctrl+A/C/X/V"), i18n::HELP_CLIPBOARD),
    (
        KeyLabel::Localized(i18n::KEY_UP_DOWN_TAB),
        i18n::HELP_SCROLL,
    ),
    (KeyLabel::Localized(i18n::KEY_LEFT_RIGHT), i18n::HELP_PAN),
    (KeyLabel::Localized(i18n::KEY_DRAG_WHEEL), i18n::HELP_DRAG),
    (
        KeyLabel::Localized(i18n::KEY_RIGHT_CLICK),
        i18n::HELP_RIGHT_CLICK,
    ),
];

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
    let shortcuts_h = HELP_SHORTCUTS.len() as i32 * row_step;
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
    canvas.fill_rect_alpha(0, 0, layout.width, layout.height, 0x0000_0000, 110);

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

    let key_col_w = HELP_SHORTCUTS
        .iter()
        .map(|(key, _)| font::text_width(key.get(lang), scale) as i32)
        .max()
        .unwrap_or(0)
        + 16 * s;
    let mut y = header_line_y + 10 * s;
    for (key, desc) in HELP_SHORTCUTS {
        if y + line_h > rect.bottom() - pad {
            break;
        }
        let key_str = key.get(lang);
        let kw = font::text_width(key_str, scale) as i32 + 10 * s;
        let krect = Rect::new(rect.x + pad, y - s, kw, line_h + 2 * s);
        canvas.fill_rounded_rect(krect, 2 * s, theme.panel_alt);
        canvas.outline_rounded_rect(krect, 2 * s, theme.grid);
        canvas.text(krect.x + 5 * s, y, key_str, theme.accent, scale);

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
        let bottom = note_rect.bottom() - note_pad / 2;
        let step = line_h + 2 * s;
        let mut ny = note_rect.y + note_pad;
        for (idx, line) in notes.iter().enumerate() {
            let color = if idx == 0 { theme.text } else { theme.muted };
            for_each_wrapped_line(line.get(lang), note_text_w, scale, 32, |segment| {
                if ny + line_h > bottom {
                    return false;
                }
                canvas.text_fit(
                    note_rect.x + note_pad,
                    ny,
                    segment,
                    color,
                    scale,
                    note_text_w,
                );
                ny += step;
                true
            });
        }
    }
}

/// Yield word-wrapped segments without allocating, stopping when `visit` returns `false`.
fn for_each_wrapped_line(
    text: &str,
    max_width: u32,
    scale: u32,
    max_lines: usize,
    mut visit: impl FnMut(&str) -> bool,
) {
    let cell = font::cell_advance(scale) as i32;
    if cell <= 0 || max_width == 0 || max_lines == 0 {
        return;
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
        let segment = rest[..cut].trim_end();
        if !segment.is_empty() {
            if !visit(segment) {
                break;
            }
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
}

fn wrapped_line_count(text: &str, max_width: u32, scale: u32, max_lines: usize) -> usize {
    let mut count = 0_usize;
    for_each_wrapped_line(text, max_width, scale, max_lines, |_| {
        count += 1;
        true
    });
    count
}

/// Compute the screen rectangle of the floating copy pop-up anchored directly
/// above `(popup.x, popup.y)` and clamped within the canvas.
pub(crate) fn copy_popup_rect(layout: &Layout, scale: u32, popup: &CopyPopup) -> Rect {
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let pad_x = 10 * s;
    let pad_y = 5 * s;
    let gap = 10 * s;
    let margin = 8 * s;
    let max_w = (layout.width - 2 * margin).max(1);
    let text_w = (font::text_width(&popup.text, scale) as i32).min((max_w - 2 * pad_x).max(1));
    let w = (text_w + 2 * pad_x).min(max_w);
    let h = line_h + 2 * pad_y;
    let card_x = (popup.x - w / 2).clamp(margin, (layout.width - w - margin).max(margin));
    let above_y = popup.y - h - gap;
    let card_y = if above_y >= margin {
        above_y
    } else {
        (popup.y + gap).min((layout.height - h - margin).max(margin))
    };
    Rect::new(card_x, card_y, w, h)
}

/// Draw the anchored `"copied: ..."` pop-up directly above the clicked cell
/// with overall opacity `alpha` (`0..=255`).
pub(crate) fn draw_copy_popup(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    popup: &CopyPopup,
    alpha: u8,
) {
    if alpha == 0 || popup.text.is_empty() {
        return;
    }
    let s = font::ui_scale(scale);
    let line_h = font::line_height(scale) as i32;
    let pad_x = 10 * s;
    let card = copy_popup_rect(layout, scale, popup);
    let radius = 4 * s;
    let shadow_alpha = ((u16::from(alpha) * 72) / 255) as u8;
    if shadow_alpha > 0 {
        canvas.fill_rounded_rect_alpha(
            Rect::new(card.x + 2 * s, card.y + 3 * s, card.width, card.height),
            radius,
            0x0000_0000,
            shadow_alpha,
        );
    }
    canvas.fill_rounded_rect_alpha(card, radius, theme.panel, alpha);
    canvas.outline_rounded_rect_alpha(card, radius, theme.accent, alpha);
    let room = (card.width - 2 * pad_x).max(1) as u32;
    canvas.text_fit_alpha(
        card.x + pad_x,
        card.y + (card.height - line_h) / 2,
        &popup.text,
        theme.text,
        scale,
        room,
        alpha,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::DARK;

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
}
