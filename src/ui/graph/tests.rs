use crate::model::{RouteEvent, SampleAgg, Snapshot, ViewData};
use crate::ui::canvas::{Canvas, Rect};
use crate::ui::font::TextBuf;
use crate::ui::theme::blend;

use super::axes::{
    axis_intervals, axis_label_scale, axis_value, draw_lane_hop_badge, draw_y_axis,
    lane_label_scale,
};
use super::hover::{draw_hover_axis_tag, draw_hover_time_tag, nearest_sample_column};
use super::waveform::draw_lane;
use super::{GraphRegion, format_tenths, route_event_in_target, tenths_for_y, y_for};

fn sample(agg: &mut SampleAgg) {
    agg.push(Some(100));
}

#[test]
fn axis_intervals_follow_the_lane_height() {
    assert_eq!(axis_intervals(50, 0, 12, 1), -1);
    assert_eq!(axis_intervals(50, 0, 13, 1), 0);
    assert_eq!(axis_intervals(50, 0, 19, 1), 0);
    assert_eq!(axis_intervals(50, 0, 48, 1), 2);
    assert_eq!(axis_intervals(50, 0, 575, 1), 10);
    assert_eq!(axis_intervals(10, 0, 575, 1), 10);
    assert_eq!(axis_intervals(50, 0, 48, 2), 0);
    assert_eq!(axis_intervals(50, 0, 128, 2), 2);
}

#[test]
fn axis_values_cover_the_full_range_without_duplicates() {
    for (y_max, intervals) in [(10_u16, 10_i32), (25, 2), (50, 32), (5000, 32)] {
        let mut previous = None;
        for index in 0..=intervals {
            let value = axis_value(y_max, index, intervals);
            assert!(value <= y_max);
            assert!(
                previous.is_none_or(|prior| value > prior),
                "values must strictly increase: {y_max} ms over {intervals} intervals"
            );
            previous = Some(value);
        }
        assert_eq!(axis_value(y_max, 0, intervals), 0);
        assert_eq!(axis_value(y_max, intervals, intervals), y_max);
    }
}

#[test]
fn short_lanes_fall_back_to_compact_axis_digits() {
    assert_eq!(axis_label_scale(1, 13), Some(1));
    assert_eq!(axis_label_scale(1, 12), Some(10));
    assert_eq!(axis_label_scale(2, 27), Some(2));
    assert_eq!(axis_label_scale(2, 20), Some(16));
    assert_eq!(axis_label_scale(1, 4), None);
    assert_eq!(axis_label_scale(1, 0), None);
}

#[test]
fn lane_labels_shrink_to_fit_short_bands() {
    assert_eq!(lane_label_scale(1, 56), Some(1));
    assert_eq!(lane_label_scale(1, 16), Some(1));
    assert_eq!(lane_label_scale(1, 14), Some(12));
    assert_eq!(lane_label_scale(1, 12), Some(10));
    assert_eq!(lane_label_scale(1, 9), None);
    assert_eq!(lane_label_scale(2, 30), Some(2));
    assert_eq!(lane_label_scale(2, 24), Some(20));
    assert_eq!(lane_label_scale(2, 12), Some(8));
    assert_eq!(lane_label_scale(2, 10), None);
}

#[test]
fn compact_lane_labels_stay_inside_a_minimum_band() {
    let theme = crate::ui::theme::DARK;
    let lane = Rect::new(0, 0, 200, 12);
    let mut snapshot = Snapshot::empty();
    snapshot.hops.push(crate::model::HopSnapshot {
        ttl: 1,
        addr: Some("192.0.2.1".parse().expect("test IPv4")),
        ..crate::model::HopSnapshot::empty(1)
    });
    let mut canvas = Canvas::new(200, 12);
    canvas.clear(theme.background);
    let badge_scale = lane_label_scale(1, lane.height).expect("fits 12px band");
    draw_lane_hop_badge(
        &mut canvas,
        &theme,
        lane,
        1,
        badge_scale,
        &snapshot,
        0,
        theme.hop_color(1),
    );
    assert_eq!(
        canvas.get_pixel(20, 0),
        Some(blend(theme.hop_color(1), theme.grid, 4)),
        "the compact label starts at the lane's top edge"
    );
    assert_eq!(
        canvas.get_pixel(20, 11),
        Some(blend(theme.hop_color(1), theme.grid, 4)),
        "the compact label ends at the lane's bottom edge"
    );
}

#[test]
fn hover_axis_tag_tracks_the_cursor_row() {
    let theme = crate::ui::theme::DARK;
    let plot = Rect::new(0, 0, 100, 120);
    let data = Rect::new(38, 0, 62, 120);
    let region = GraphRegion {
        panel: plot,
        plot,
        data,
        axis: Rect::new(0, 120, 100, 24),
    };
    let mut canvas = Canvas::new(100, 144);
    canvas.clear(theme.background);
    draw_hover_axis_tag(&mut canvas, &theme, region, 1, 423, 60);
    let accent =
        (0..data.x).any(|x| (40..80).any(|y| canvas.get_pixel(x, y) == Some(theme.accent)));
    assert!(
        accent,
        "cursor tag should draw an accent value in the strip"
    );
}

#[test]
fn hover_time_tag_draws_in_the_axis_row() {
    let theme = crate::ui::theme::DARK;
    let plot = Rect::new(0, 0, 300, 120);
    let data = Rect::new(46, 0, 254, 120);
    let axis = Rect::new(0, 120, 300, 24);
    let region = GraphRegion {
        panel: plot,
        plot,
        data,
        axis,
    };
    let mut canvas = Canvas::new(300, 144);
    canvas.clear(theme.background);
    draw_hover_time_tag(&mut canvas, &theme, region, 1, "12:34:56", 150);
    let accent = (data.x..data.right())
        .any(|x| (axis.y..axis.bottom()).any(|y| canvas.get_pixel(x, y) == Some(theme.accent)));
    assert!(
        accent,
        "cursor time tag should draw an accent value in the axis row"
    );
}

#[test]
fn every_visible_lane_gets_its_own_y_axis_labels() {
    let theme = crate::ui::theme::DARK;
    let plot = Rect::new(0, 0, 100, 300);
    let data = Rect::new(38, 0, 62, 300);
    let region = GraphRegion {
        panel: plot,
        plot,
        data,
        axis: Rect::new(0, 300, 100, 24),
    };
    let mut canvas = Canvas::new(100, 324);
    canvas.clear(theme.background);
    draw_y_axis(&mut canvas, &theme, region, 1, 50, 6, 50);
    for row in 0..6 {
        let top = row * 50;
        let bottom = top + 50;
        let labelled =
            (top..bottom).any(|y| (0..data.x).any(|x| canvas.get_pixel(x, y) == Some(theme.muted)));
        assert!(labelled, "lane {row} has no millisecond label");
    }
}

#[test]
fn short_two_x_lanes_still_get_compact_labels() {
    let theme = crate::ui::theme::DARK;
    let plot = Rect::new(0, 0, 120, 120);
    let data = Rect::new(64, 0, 56, 120);
    let region = GraphRegion {
        panel: plot,
        plot,
        data,
        axis: Rect::new(0, 120, 120, 48),
    };
    let mut canvas = Canvas::new(120, 168);
    canvas.clear(theme.background);
    draw_y_axis(&mut canvas, &theme, region, 2, 50, 6, 20);
    for row in 0..6 {
        let top = row * 20;
        let bottom = top + 20;
        let labelled =
            (top..bottom).any(|y| (0..data.x).any(|x| canvas.get_pixel(x, y) == Some(theme.muted)));
        assert!(labelled, "compact lane {row} has no millisecond label");
    }
}

#[test]
fn hover_snaps_to_the_nearest_sample_within_eight_columns() {
    let width = 520_usize;
    let mut lanes = vec![vec![SampleAgg::default(); width]; 12];
    for (idx, lane) in lanes.iter_mut().enumerate() {
        if idx == 1 {
            continue;
        }
        for agg in lane.iter_mut().take(300) {
            sample(agg);
        }
    }
    let view = ViewData {
        t0_ms: 0,
        t1_ms: 520,
        width: width as u32,
        y_max_ms: 20,
        lanes,
    };
    assert_eq!(
        nearest_sample_column(Some(&view), 12, None, 305, 520),
        (299, true)
    );
    assert_eq!(
        nearest_sample_column(Some(&view), 12, None, 300, 520),
        (299, true)
    );
    assert_eq!(
        nearest_sample_column(Some(&view), 12, None, 100, 520),
        (100, false)
    );
    assert_eq!(
        nearest_sample_column(Some(&view), 12, None, 400, 520),
        (400, false),
        "a distant gap is not silently snapped"
    );
    assert_eq!(
        nearest_sample_column(Some(&view), 12, Some(1), 305, 520),
        (305, false),
        "single-hop focus must not snap to another hop's sample"
    );
    assert_eq!(nearest_sample_column(None, 12, None, 40, 520), (40, false));
}

#[test]
fn loss_is_filled_between_the_surrounding_replies() {
    let theme = crate::ui::theme::DARK;
    let lane = Rect::new(0, 0, 100, 60);
    let y_max: u16 = 20;
    let plot_top = lane.y + 3;
    let loss = blend(theme.loss, theme.background, 3);
    let mut data = vec![SampleAgg::default(); 20];
    for (index, agg) in data.iter_mut().enumerate() {
        if index == 10 {
            agg.push(None);
        } else {
            sample(agg);
        }
    }
    let mut canvas = Canvas::new(100, 60);
    canvas.clear(theme.background);
    draw_lane(
        &mut canvas,
        &theme,
        lane,
        &data,
        theme.hop_colors[0],
        theme.background,
        y_max,
        false,
        1,
        5,
    );
    for x in 9..=11 {
        assert_eq!(
            canvas.get_pixel(x, plot_top + 1),
            Some(loss),
            "loss fill between replies at column {x}"
        );
    }
    assert_eq!(
        canvas.get_pixel(8, plot_top + 1),
        Some(theme.background),
        "the fill stops at the preceding reply"
    );
    assert_eq!(
        canvas.get_pixel(12, plot_top + 1),
        Some(theme.background),
        "the fill stops at the following reply"
    );
    assert_eq!(
        canvas.get_pixel(10, lane.bottom() - 3),
        Some(theme.background),
        "no 1px loss bar is painted below the fill"
    );

    let mut sparse = vec![SampleAgg::default(); 30];
    for index in [2_usize, 10, 18] {
        if index == 10 {
            sparse[index].push(None);
        } else {
            sample(&mut sparse[index]);
        }
    }
    let mut canvas = Canvas::new(100, 60);
    canvas.clear(theme.background);
    draw_lane(
        &mut canvas,
        &theme,
        lane,
        &sparse,
        theme.hop_colors[0],
        theme.background,
        y_max,
        false,
        1,
        20,
    );
    for x in [3, 6, 10, 14, 17] {
        assert_eq!(
            canvas.get_pixel(x, plot_top + 1),
            Some(loss),
            "sparse loss fill covers sub-tick column {x}"
        );
    }
    assert_eq!(
        canvas.get_pixel(2, plot_top + 1),
        Some(loss),
        "the fill starts at the preceding arriving packet"
    );
    assert_eq!(
        canvas.get_pixel(18, plot_top + 1),
        Some(loss),
        "the fill reaches the following arriving packet"
    );
    assert_eq!(
        canvas.get_pixel(19, plot_top + 1),
        Some(theme.background),
        "the fill stops after the following packet"
    );
}

#[test]
fn short_unmeasured_gaps_are_bridged_and_long_gaps_stay_open() {
    let theme = crate::ui::theme::DARK;
    let lane = Rect::new(0, 0, 100, 60);
    let y_max: u16 = 20;
    let plot_top = lane.y + 3;
    let plot_bottom = lane.bottom() - 4;
    let y = y_for(100, plot_top, plot_bottom, i32::from(y_max) * 10);
    let fill = blend(theme.hop_colors[0], theme.background, 1);

    let mut short = vec![SampleAgg::default(); 100];
    for (index, agg) in short.iter_mut().enumerate() {
        if !(40..50).contains(&index) {
            sample(agg);
        }
    }
    let mut canvas = Canvas::new(100, 60);
    canvas.clear(theme.background);
    draw_lane(
        &mut canvas,
        &theme,
        lane,
        &short,
        theme.hop_colors[0],
        theme.background,
        y_max,
        false,
        13,
        20,
    );
    assert_eq!(
        canvas.get_pixel(45, y + 2),
        Some(fill),
        "a short unmeasured gap is interpolated"
    );

    let mut long = vec![SampleAgg::default(); 100];
    for (index, agg) in long.iter_mut().enumerate() {
        if !(40..60).contains(&index) {
            sample(agg);
        }
    }
    let mut canvas = Canvas::new(100, 60);
    canvas.clear(theme.background);
    draw_lane(
        &mut canvas,
        &theme,
        lane,
        &long,
        theme.hop_colors[0],
        theme.background,
        y_max,
        false,
        13,
        5,
    );
    assert_eq!(
        canvas.get_pixel(50, y + 2),
        Some(theme.background),
        "a gap beyond the time budget stays open"
    );
}

fn y_for_reference(value: u64, top: i32, bottom: i32, y_max: i32) -> i32 {
    let height = (bottom - top).max(1) as i64;
    let max = i64::from(y_max.max(1));
    let value = i64::try_from(value).unwrap_or(i64::MAX).min(max);
    let offset = value.saturating_mul(height) / max;
    (i64::from(bottom) - 1 - offset).clamp(i64::from(top), i64::from(bottom)) as i32
}

#[test]
fn y_for_fast_path_matches_the_reference_formula() {
    let bounds = [
        (100, 700, 100),
        (5, 6, 10),
        (0, 100_000, 9_999),
        (-1_000_000, 1_000_000, 9_999),
        (10, 1_000_010, 2_000_000_000),
    ];
    for (top, bottom, y_max) in bounds {
        let max = i64::from(y_max.max(1));
        let values = [
            0,
            1,
            (max / 2) as u64,
            y_max.max(0) as u64,
            y_max.max(0) as u64 + 1,
            u64::MAX,
        ];
        for value in values {
            assert_eq!(
                y_for(value, top, bottom, y_max),
                y_for_reference(value, top, bottom, y_max),
                "value={value} top={top} bottom={bottom} y_max={y_max}"
            );
        }
    }
}

#[test]
fn cursor_height_maps_back_to_tenths_of_a_millisecond() {
    for (top, bottom, y_max) in [(0, 1000, 50_u16), (3, 4000, 25), (0, 10_000, 999)] {
        for value in [0, 1, y_max / 2, y_max - 1, y_max] {
            let y = y_for(u64::from(value), top, bottom, i32::from(y_max));
            let back = tenths_for_y(y, top, bottom, y_max);
            assert!(
                back.abs_diff(u32::from(value) * 10) <= 1,
                "top={top} bottom={bottom} max={y_max}: {value} -> y={y} -> {back}"
            );
        }
    }
    assert_eq!(tenths_for_y(0, 0, 1000, 50), 500, "top is the maximum");
    assert_eq!(tenths_for_y(999, 0, 1000, 50), 0, "baseline is zero");
    assert_eq!(tenths_for_y(1000, 0, 1000, 50), 0, "below clamps");
    assert_eq!(tenths_for_y(-10, 0, 1000, 50), 500, "above clamps");
}

#[test]
fn cursor_latency_text_has_one_decimal_and_three_digit_cap() {
    let mut buffer = TextBuf::<8>::new();
    assert_eq!(format_tenths(&mut buffer, 0), "0.0");
    assert_eq!(format_tenths(&mut buffer, 5), "0.5");
    assert_eq!(format_tenths(&mut buffer, 423), "42.3");
    assert_eq!(format_tenths(&mut buffer, 9999), "999.9");
    assert_eq!(
        format_tenths(&mut buffer, 10_000),
        ">999",
        "values beyond the default timeout range stay four cells wide"
    );
}

#[test]
fn route_events_are_bounded_by_the_current_target() {
    let mut snapshot = Snapshot::empty();
    snapshot.route_len = 12;
    let event = |ttl, old| RouteEvent {
        unix_ms: 0,
        ttl,
        old,
        new: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2))),
    };
    let prev = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1)));
    assert!(route_event_in_target(&snapshot, &event(12, prev)));
    assert!(!route_event_in_target(&snapshot, &event(12, None)));
    assert!(!route_event_in_target(&snapshot, &event(13, prev)));
    assert!(!route_event_in_target(&snapshot, &event(0, prev)));
    snapshot.route_len = 0;
    assert!(!route_event_in_target(&snapshot, &event(1, prev)));
}

#[test]
fn fractional_tenth_ms_samples_plot_at_distinct_rows() {
    let top = 10;
    let bottom = 210;
    let y_max_tenths = 100;
    let y_zero = y_for(0, top, bottom, y_max_tenths);
    let y_04 = y_for(4, top, bottom, y_max_tenths);
    let y_09 = y_for(9, top, bottom, y_max_tenths);
    let y_10 = y_for(10, top, bottom, y_max_tenths);
    assert!(y_zero > y_04, "0.4 ms must plot higher than 0.0 ms");
    assert!(y_04 > y_09, "0.9 ms must plot higher than 0.4 ms");
    assert!(y_09 > y_10, "1.0 ms must plot higher than 0.9 ms");
}
