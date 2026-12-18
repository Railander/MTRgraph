//! Full-window MTR table with separate IP, PTR, and ASN columns and ECMP rows.

use crate::i18n::{self, Lang, Text};
use crate::model::{HopSnapshot, Snapshot, WindowHopStats};
use crate::ui::Layout;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};

use super::{
    Align, CellCopyHit, CopyField, CopyFlash, MetricCells, TableColsCache, TableColsKey,
    TableTooltip, aligned_x, data_row_height, draw_column_dividers, draw_copy_flash_halo,
    draw_empty_table, draw_focus_header_badge, draw_scrollbar, effective_hop_metrics,
    measure_metric_widths,
};

const MTR_COLUMN_COUNT: usize = 12;

pub(super) fn mtr_headings() -> [Text; MTR_COLUMN_COUNT] {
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

fn mtr_hop_rows(hop: &HopSnapshot) -> usize {
    if hop.addr.is_some() {
        1 + hop.alternates.len()
    } else {
        1
    }
}

pub(super) fn mtr_display_rows(snapshot: &Snapshot) -> usize {
    snapshot.hops.iter().map(mtr_hop_rows).sum()
}

pub(super) fn mtr_row(snapshot: &Snapshot, mut row: usize) -> Option<(usize, usize)> {
    for (index, hop) in snapshot.hops.iter().enumerate() {
        let rows = mtr_hop_rows(hop);
        if row < rows {
            return Some((index, row));
        }
        row -= rows;
    }
    None
}

pub(super) fn mtr_hop_row(snapshot: &Snapshot, hop: usize) -> usize {
    snapshot.hops.iter().take(hop).map(mtr_hop_rows).sum()
}

pub(super) fn mtr_selected_rect(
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

pub(super) fn mtr_column_widths(
    snapshot: &Snapshot,
    focus_stats: Option<&[WindowHopStats]>,
    inner_w: i32,
    scale: u32,
    lang: Lang,
) -> [i32; MTR_COLUMN_COUNT] {
    use std::fmt::Write as _;
    let s = font::ui_scale(scale);
    let gap = 4 * s;
    let headings = mtr_headings();
    let mut need = [0_i32; MTR_COLUMN_COUNT];
    for (index, heading) in headings.iter().enumerate() {
        need[index] = font::text_width(heading.get(lang), scale) as i32 + gap;
    }
    let mut metric_need: [i32; 8] = need[4..].try_into().unwrap_or([0; 8]);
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
            let _ = std::fmt::Write::write_str(&mut buffer, "1234567");
        }
        need[3] = need[3].max(font::text_width(buffer.as_str(), scale) as i32 + gap);

        let metrics = effective_hop_metrics(hop, focus_stats);
        measure_metric_widths(metrics, scale, gap, &mut metric_need);
    }
    need[4..].copy_from_slice(&metric_need);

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
pub(super) fn draw_mtr_table(
    canvas: &mut Canvas,
    theme: &Theme,
    layout: &Layout,
    scale: u32,
    snapshot: &Snapshot,
    generation: u64,
    focus_range: Option<(u64, u64)>,
    focus_stats: Option<&[WindowHopStats]>,
    cols_cache: &mut TableColsCache,
    copy_flash: Option<CopyFlash>,
    offset: usize,
    selected: Option<usize>,
    hovered: Option<usize>,
    scrollbar_hot: bool,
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
    let cols_key = TableColsKey {
        generation,
        inner_w,
        scale,
        lang,
        mtr_only: true,
        focus_range: focus_stats.is_some().then_some(focus_range).flatten(),
    };
    let widths = if cols_cache.key == Some(cols_key) {
        cols_cache.mtr_widths
    } else {
        let computed = mtr_column_widths(snapshot, focus_stats, inner_w, scale, lang);
        cols_cache.key = Some(cols_key);
        cols_cache.mtr_widths = computed;
        computed
    };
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
        if index == 2 && focus_stats.is_some() {
            let badge_w = font::text_width(i18n::FOCUS_BADGE.get(lang), scale) as i32 + 16 * s;
            if width > text_w + badge_w {
                draw_focus_header_badge(canvas, theme, x + width, top, header_h, scale, lang);
            }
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

    // Advance `(index, responder)` incrementally in O(1) per drawn row instead
    // of rescanning from hop 0 on every display row.
    let mut cursor = mtr_row(snapshot, offset);
    for row in 0..draw_rows {
        let Some((index, responder)) = cursor else {
            break;
        };
        let hop = &snapshot.hops[index];
        let next_responder = responder + 1;
        cursor = if next_responder < mtr_hop_rows(hop) {
            Some((index, next_responder))
        } else if index + 1 < snapshot.hops.len() {
            Some((index + 1, 0))
        } else {
            None
        };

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

        let cells = MetricCells::format(effective_hop_metrics(hop, focus_stats), theme);
        for cell_index in 0..8 {
            let (text, color) = cells.get(cell_index);
            let column = 4 + cell_index;
            draw_mtr_cell(
                canvas,
                x,
                widths[column],
                text_y,
                text,
                color,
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
            scrollbar_hot,
        );
    }
    (offset, table_tooltip)
}

#[allow(clippy::too_many_arguments)]
fn draw_mtr_cell(
    canvas: &mut Canvas,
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

#[allow(clippy::too_many_arguments)]
pub(super) fn mtr_copy_hit(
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
    let s = font::ui_scale(scale);
    let rows_top = panel.y + layout.metrics.table_header_h;
    let row_h = data_row_height(layout);
    let avail_h = (panel.bottom() - rows_top).max(0);
    let visible = (avail_h / row_h).max(0) as usize;
    let count = mtr_display_rows(snapshot);
    let max_offset = count.saturating_sub(visible);
    let offset = offset.min(max_offset);
    let scrollbar_w = if max_offset > 0 { 8 * s } else { 0 };
    let inner_w = (panel.width - s - scrollbar_w - 2 * s).max(0);
    let widths = mtr_column_widths(snapshot, focus_stats, inner_w, scale, lang);
    let display_row = offset + ((y - rows_top) / row_h) as usize;
    let (index, responder) = mtr_row(snapshot, display_row)?;
    let hop = snapshot.hops.get(index)?;
    let table_x = panel.x + 3 * s;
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
    None
}
