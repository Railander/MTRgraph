//! Mini-MTR (split view) statistics table with 3-line stacked IP/PTR/ASN cells.

use std::net::IpAddr;

use crate::i18n::{self, Lang, Text};
use crate::model::{Snapshot, WindowHopStats};
use crate::ui::Layout;
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::{self, TextBuf};
use crate::ui::theme::{Theme, blend};

use super::full;
use super::{
    Align, CellCopyHit, CopyField, CopyFlash, MetricCells, TableColsCache, TableColsKey,
    TableTooltip, aligned_x, data_row_height, draw_column_dividers, draw_copy_flash_halo,
    draw_empty_table, draw_focus_header_badge, draw_scrollbar, effective_hop_metrics,
    measure_metric_widths, write_hop_ip,
};

const COLUMN_COUNT: usize = 9;

pub(super) fn table_headings() -> [Text; COLUMN_COUNT] {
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

/// Rectangle occupied by the `+N` suffix of a multipath identity cell.
pub(super) fn ecmp_marker_rect(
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
    let mut metric_need: [i32; 8] = text_need[1..].try_into().unwrap_or([0; 8]);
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
        measure_metric_widths(metrics, scale, 0, &mut metric_need);
    }
    text_need[1..].copy_from_slice(&metric_need);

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

/// Draw the statistics table, returning `(clamped_offset, hovered_tooltip)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_table(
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
    let panel = layout.stats;
    if panel.is_empty() {
        return (0, None);
    }
    if layout.mtr_only {
        return full::draw_mtr_table(
            canvas,
            theme,
            layout,
            scale,
            snapshot,
            generation,
            focus_range,
            focus_stats,
            cols_cache,
            copy_flash,
            offset,
            selected,
            hovered,
            scrollbar_hot,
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
    let cols_key = TableColsKey {
        generation,
        inner_w,
        scale,
        lang,
        mtr_only: false,
        focus_range: focus_stats.is_some().then_some(focus_range).flatten(),
    };
    let (widths, ttl_prefix_w) = if cols_cache.key == Some(cols_key) {
        (cols_cache.mini_widths, cols_cache.mini_ttl_prefix_w)
    } else {
        let computed = mini_column_widths(snapshot, focus_stats, inner_w, scale, lang);
        cols_cache.key = Some(cols_key);
        cols_cache.mini_widths = computed.0;
        cols_cache.mini_ttl_prefix_w = computed.1;
        computed
    };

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
        if index == 0 && focus_stats.is_some() {
            let badge_w = font::text_width(i18n::FOCUS_BADGE.get(lang), scale) as i32 + 16 * s;
            if width > text_w + badge_w {
                draw_focus_header_badge(canvas, theme, x + width, top, header_h, scale, lang);
            }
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
        let mut ip_buf = TextBuf::<64>::new();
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

        let cells = MetricCells::format(effective_hop_metrics(hop, focus_stats), theme);
        for cell_index in 0..8 {
            let (text, color) = cells.get(cell_index);
            let width = widths[1 + cell_index];
            let room = (width - 2 * s).max(1);
            let text_w = font::text_width(text, scale) as i32;
            let draw_x = aligned_x(x, width, text_w, Align::Center);
            canvas.text_fit(draw_x, mid_y, text, color, scale, room as u32);
            x += width;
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
            scrollbar_hot,
        );
    }
    (offset, table_tooltip)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn mini_copy_hit(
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
    let line_h = font::line_height(scale) as i32;
    let rows_top = panel.y + layout.metrics.table_header_h;
    let row_h = data_row_height(layout);
    let avail_h = (panel.bottom() - rows_top).max(0);
    let visible = (avail_h / row_h).max(0) as usize;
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
    let table_x = panel.x + 3 * s;
    let content_x = table_x + ttl_prefix_w;
    let id_room = (widths[0] - ttl_prefix_w - 2 * s).max(1);
    if x < content_x || x >= content_x + id_room {
        return None;
    }
    let pad_y = s;
    let hit_pad_x = 4 * s;
    if y >= line1_y - pad_y && y < line1_y + line_h + pad_y {
        let addr = hop.addr?;
        use std::fmt::Write as _;
        let mut buf = TextBuf::<48>::new();
        let _ = write!(buf, "{addr}");
        let w = (font::text_width(buf.as_str(), scale) as i32)
            .min(id_room)
            .saturating_add(hit_pad_x);
        if x >= content_x + w.min(id_room) {
            return None;
        }
        return Some(CellCopyHit {
            hop_index: index,
            responder: 0,
            field: CopyField::Ip,
            text: addr.to_string(),
        });
    }
    if y >= line2_y - pad_y && y < line2_y + line_h + pad_y {
        let ptr = hop.name.as_ref()?;
        let w = (font::text_width(ptr, scale) as i32)
            .min(id_room)
            .saturating_add(hit_pad_x);
        if x >= content_x + w.min(id_room) {
            return None;
        }
        return Some(CellCopyHit {
            hop_index: index,
            responder: 0,
            field: CopyField::Ptr,
            text: ptr.clone(),
        });
    }
    if y >= line3_y - pad_y && y < line3_y + line_h + pad_y {
        let asn = hop.asn?;
        use std::fmt::Write as _;
        let mut buf = TextBuf::<16>::new();
        let _ = write!(buf, "{asn}");
        let w = (font::text_width(buf.as_str(), scale) as i32)
            .min(id_room)
            .saturating_add(hit_pad_x);
        if x >= content_x + w.min(id_room) {
            return None;
        }
        return Some(CellCopyHit {
            hop_index: index,
            responder: 0,
            field: CopyField::Asn,
            text: asn.to_string(),
        });
    }
    None
}
