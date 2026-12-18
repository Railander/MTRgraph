use std::net::{IpAddr, Ipv4Addr};

use crate::i18n::Lang;
use crate::model::{HopSnapshot, RunState, Snapshot};
use crate::ui::Layout;
use crate::ui::canvas::Rect;
use crate::ui::font;
use crate::ui::theme::Metrics;

use super::full::{
    mtr_column_widths, mtr_display_rows, mtr_headings, mtr_hop_row, mtr_row, mtr_selected_rect,
};
use super::mini::{ecmp_marker_rect, table_headings};
use super::{
    Align, aligned_x, data_row_height, table_row_at, table_row_for_hop, table_visible_rows,
};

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

    let rect = mtr_selected_rect(&snapshot, Some(0), 0, 100, 20, 38, 600).expect("selected group");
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
    let partial_y = rows_top + visible as i32 * layout.metrics.table_row_h + 1;
    if partial_y < layout.stats.bottom() {
        assert_eq!(
            table_row_at(&layout, 0, &snapshot, x, partial_y),
            Some(visible)
        );
    }
    assert_eq!(table_row_at(&layout, 0, &snapshot, 0, rows_top + 1), None);
}
