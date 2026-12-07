//! Timeline ring and per-pixel aggregation tests.

use std::collections::VecDeque;

use mtrg::config::{MAX_RETAIN_HOURS, RING_BUDGET_BYTES};
use mtrg::model::{MAX_HOPS, NO_REPLY, Tick};
use mtrg::timeline::{MAX_VIEW_WIDTH, Timeline};

const MS_PER_HOUR: u64 = 60 * 60 * 1000;
const MS_PER_DAY: u64 = 24 * MS_PER_HOUR;
const WEEK_TICKS_1S: usize = 7 * 24 * 60 * 60;

fn tick(unix_ms: u64, active_mask: u64, rtts: &[(u8, u16)]) -> Tick {
    let mut tick = Tick {
        unix_ms,
        active_mask,
        ..Tick::default()
    };
    for (ttl, rtt) in rtts {
        let slot = usize::from(*ttl - 1);
        if slot < MAX_HOPS {
            tick.rtt_tenths[slot] = *rtt;
        }
    }
    tick
}

fn all_active(hops: u8) -> u64 {
    if hops >= 64 {
        u64::MAX
    } else {
        (1_u64 << hops) - 1
    }
}

#[test]
fn seven_day_capacity_is_time_bound_at_every_hop_count() {
    assert_eq!(MAX_RETAIN_HOURS, 168);
    let narrow = Timeline::new(168, 1000, 30);
    assert_eq!(narrow.capacity(), WEEK_TICKS_1S);
    assert_eq!(narrow.tick_bytes(), 76);
    assert_eq!(narrow.capacity() * narrow.tick_bytes(), 45_964_800);
    assert!(narrow.memory_used_bytes() <= RING_BUDGET_BYTES);

    let wide = Timeline::new(168, 1000, 64);
    assert_eq!(wide.capacity(), WEEK_TICKS_1S);
    assert_eq!(wide.tick_bytes(), 144);
    assert_eq!(wide.capacity() * wide.tick_bytes(), 87_091_200);
    assert!(wide.capacity() * wide.tick_bytes() <= RING_BUDGET_BYTES);

    // Faster cadences hit the fixed byte budget before the time window, which
    // intentionally shortens the effective retention.
    let fast = Timeline::new(168, 100, 30);
    assert_eq!(fast.capacity(), RING_BUDGET_BYTES / 76);
    assert!((fast.capacity() as u64) * 100 < 168 * MS_PER_HOUR);

    let wide_fast = Timeline::new(168, 100, 64);
    assert_eq!(wide_fast.capacity(), RING_BUDGET_BYTES / 144);

    // Hop counts outside the data model are clamped defensively.
    assert_eq!(Timeline::new(1, 1000, 0).tick_bytes(), 16 + 2);
    assert_eq!(Timeline::new(1, 1000, 200).tick_bytes(), 16 + 2 * MAX_HOPS);
}

#[test]
fn seven_day_view_aggregates_every_sample() {
    let start = 1_700_000_000_000_u64;
    let interval = 600_000_u64;
    let mut timeline = Timeline::new(168, interval, 2);
    assert_eq!(timeline.capacity(), 7 * 24 * 6);
    for index in 0..(7 * 24 * 6_u64) {
        let unix_ms = start + index * interval;
        let loss = index % 7 == 0;
        let rtts = if loss {
            [(1, NO_REPLY), (2, 200)]
        } else {
            [(1, 100), (2, 200)]
        };
        timeline.push(tick(unix_ms, all_active(2), &rtts));
    }
    assert_eq!(timeline.len(), 7 * 24 * 6);
    assert_eq!(
        timeline.memory_used_bytes(),
        timeline.len() * timeline.tick_bytes()
    );

    let view = timeline.view(start, start + 7 * MS_PER_DAY, 168);
    assert_eq!(view.width, 168);
    assert_eq!(view.lanes.len(), 2);
    assert_eq!(view.y_max_ms, 20);
    for (column, bucket) in view.lanes[0].iter().enumerate() {
        assert_eq!(bucket.samples, 6, "column {column}");
        assert!(
            bucket.replies == 5 || bucket.replies == 6,
            "column {column}"
        );
        assert_eq!(bucket.min_tenths, 100);
        assert_eq!(bucket.max_tenths, 100);
    }
    let mut lane_one_samples = 0_u64;
    let mut lane_one_replies = 0_u64;
    let mut lane_two_samples = 0_u64;
    let mut lane_two_replies = 0_u64;
    for (column, bucket) in view.lanes[1].iter().enumerate() {
        assert_eq!(bucket.samples, 6, "column {column}");
        assert_eq!(bucket.replies, 6, "column {column}");
        lane_one_samples += u64::from(view.lanes[0][column].samples);
        lane_one_replies += u64::from(view.lanes[0][column].replies);
        lane_two_samples += u64::from(bucket.samples);
        lane_two_replies += u64::from(bucket.replies);
    }
    assert_eq!(lane_one_samples, 7 * 24 * 6);
    assert_eq!(lane_one_replies, lane_one_samples - lane_one_samples / 7);
    assert_eq!(lane_two_samples, lane_one_samples);
    assert_eq!(lane_two_replies, lane_two_samples);
    assert_eq!(view.lanes[1][0].replies, 6);
    assert!(
        view.lanes[0]
            .iter()
            .any(|bucket| bucket.samples > bucket.replies)
    );
}

#[test]
fn sixty_four_hop_values_round_trip() {
    let mut source = Tick {
        unix_ms: 42,
        active_mask: u64::MAX,
        ..Tick::default()
    };
    for (slot, rtt) in source.rtt_tenths.iter_mut().enumerate() {
        *rtt = if slot % 9 == 0 {
            NO_REPLY
        } else {
            100 + slot as u16 * 3
        };
    }
    let mut timeline = Timeline::new(1, 1000, 64);
    timeline.push(source);

    let view = timeline.newest().expect("newest");
    assert_eq!(view.unix_ms, 42);
    assert_eq!(view.active_mask, u64::MAX);
    assert_eq!(view.active_hops(), 64);
    for slot in 0..MAX_HOPS {
        let ttl = slot as u8 + 1;
        assert!(view.active(ttl));
        let expected = (slot % 9 != 0).then_some(100 + slot as u16 * 3);
        assert_eq!(view.rtt(ttl), expected, "ttl {ttl}");
        assert_eq!(view.has_reply(ttl), expected.is_some(), "ttl {ttl}");
    }
    assert_eq!(view.rtt(0), None);
    assert_eq!(view.rtt(65), None);
    assert_eq!(timeline.iter().count(), 1);
    assert_eq!(timeline.iter().next().map(|tick| tick.unix_ms), Some(42));
}

#[test]
fn push_ignores_active_bits_beyond_the_stride() {
    let mut source = Tick {
        unix_ms: 7,
        active_mask: u64::MAX,
        ..Tick::default()
    };
    for (slot, rtt) in source.rtt_tenths.iter_mut().enumerate() {
        *rtt = 500 + slot as u16;
    }
    let mut timeline = Timeline::new(1, 1000, 8);
    timeline.push(source);
    let view = timeline.newest().expect("newest");
    assert_eq!(view.active_mask, 0xFF);
    assert_eq!(view.active_hops(), 8);
    assert!(view.active(8));
    assert!(!view.active(9));
    assert_eq!(view.rtt(8), Some(507));
    assert_eq!(view.rtt(9), None);
    assert_eq!(timeline.view(0, 10, 16).lanes.len(), 8);
}

#[test]
fn adopt_preserves_packed_rows_and_trims_to_retention() {
    let mut ticks = VecDeque::new();
    for index in 0..5_000_u64 {
        let rtt = if index % 3 == 0 {
            NO_REPLY
        } else {
            (index % 1000) as u16
        };
        ticks.push_back(tick(index * 1000, all_active(2), &[(1, rtt), (2, 9)]));
    }
    let timeline = Timeline::adopt(ticks, 1, 1000, 30);
    assert_eq!(timeline.capacity(), 3_600);
    assert_eq!(timeline.len(), 3_600);
    assert_eq!(timeline.oldest().expect("oldest").unix_ms, 1_400_000);
    assert_eq!(timeline.newest().expect("newest").unix_ms, 4_999_000);
    let first = timeline.oldest().expect("oldest");
    assert_eq!(first.active_mask, all_active(2));
    assert!(first.active(2));
    assert_eq!(first.rtt(2), Some(9));
    assert_eq!(timeline.iter().len(), 3_600);

    let empty = Timeline::adopt(VecDeque::new(), 168, 1000, 30);
    assert!(empty.is_empty());
    assert_eq!(empty.capacity(), WEEK_TICKS_1S);
}

#[test]
fn adopt_keeps_short_inputs_intact() {
    let mut ticks = VecDeque::new();
    for index in 0..10_u64 {
        ticks.push_back(tick(index, all_active(1), &[(1, index as u16)]));
    }
    let timeline = Timeline::adopt(ticks, 168, 10_000, 1);
    assert_eq!(timeline.capacity(), 60_480);
    assert_eq!(timeline.len(), 10);
    assert_eq!(timeline.span(), Some((0, 9)));
    assert_eq!(timeline.oldest().expect("oldest").rtt(1), Some(0));
    assert_eq!(timeline.newest().expect("newest").rtt(1), Some(9));
}

#[test]
fn one_sample_per_pixel_maps_to_the_right_columns() {
    let mut timeline = Timeline::new(1, 1000, 30);
    for index in 0..4_u64 {
        timeline.push(tick(
            1000 + index * 1000,
            all_active(1),
            &[(1, 100 + index as u16 * 10)],
        ));
    }
    let view = timeline.view(1000, 5000, 4);
    assert_eq!(view.width, 4);
    assert_eq!(view.lanes.len(), 1);
    for (column, bucket) in view.lanes[0].iter().enumerate() {
        assert_eq!(bucket.samples, 1);
        assert_eq!(bucket.replies, 1);
        assert_eq!(bucket.min_tenths, 100 + column as u16 * 10);
        assert_eq!(bucket.max_tenths, 100 + column as u16 * 10);
    }
    assert_eq!(view.y_max_ms, 20);
}

#[test]
fn many_samples_per_pixel_aggregate_min_max_sum_and_loss() {
    let mut timeline = Timeline::new(1, 1000, 30);
    for index in 0..40_u64 {
        let rtt = if index % 5 == 0 {
            NO_REPLY
        } else {
            10 + (index % 4) as u16
        };
        timeline.push(tick(index * 10, all_active(1), &[(1, rtt)]));
    }
    let view = timeline.view(0, 400, 4);
    assert_eq!(view.lanes.len(), 1);
    let first = view.lanes[0][0];
    assert_eq!(first.samples, 10);
    assert_eq!(first.replies, 8);
    assert!(!first.is_loss());
    assert_eq!(first.min_tenths, 10);
    assert_eq!(first.max_tenths, 13);
    assert_eq!(
        first.sum_tenths,
        (11 + 12 + 13 + 10 + 12 + 13 + 10 + 11) as u64
    );
    assert_eq!(first.samples - first.replies, 2);
}

#[test]
fn active_mask_distinguishes_gaps_from_packet_loss() {
    let mut timeline = Timeline::new(1, 1000, 30);
    // Hop 1 active with no reply = loss. Hop 2 not active = gap.
    timeline.push(tick(0, 0b001, &[(1, NO_REPLY)]));
    // Hop 2 now active with no reply = loss; hop 3 inactive = gap.
    timeline.push(tick(10, 0b010, &[(2, NO_REPLY)]));
    // Hop 3 active and replying.
    timeline.push(tick(20, 0b100, &[(3, 7)]));
    let view = timeline.view(0, 30, 3);
    assert_eq!(view.lanes.len(), 3);
    assert!(view.lanes[0][0].is_loss());
    assert_eq!(view.lanes[0][0].samples, 1);
    assert!(view.lanes[1][1].is_loss());
    assert_eq!(view.lanes[1][1].samples, 1);
    assert_eq!(view.lanes[2][2].samples, 1);
    assert_eq!(view.lanes[2][2].replies, 1);
    // Inactive slots produce empty buckets, never zero-latency samples.
    assert_eq!(view.lanes[1][0].samples, 0);
    assert_eq!(view.lanes[2][0].samples, 0);
}

#[test]
fn partial_ranges_exclude_outside_ticks_and_clamp_edges() {
    let mut timeline = Timeline::new(1, 1000, 30);
    for index in 0..10_u64 {
        timeline.push(tick(index * 100, all_active(1), &[(1, index as u16)]));
    }
    let view = timeline.view(200, 700, 5);
    assert_eq!(view.lanes.len(), 1);
    assert_eq!(view.lanes[0][0].min_tenths, 2);
    assert_eq!(view.lanes[0][0].max_tenths, 2);
    assert_eq!(view.lanes[0][4].min_tenths, 6);
    assert_eq!(view.lanes[0][4].max_tenths, 6);
    assert_eq!(
        view.lanes[0]
            .iter()
            .map(|bucket| bucket.samples)
            .sum::<u32>(),
        5
    );

    // A tick on the exclusive upper bound is not included.
    let view = timeline.view(0, 200, 2);
    assert_eq!(view.lanes[0][1].samples, 1);
    assert_eq!(view.lanes[0][0].samples, 1);
    assert_eq!(
        view.lanes[0]
            .iter()
            .map(|bucket| bucket.samples)
            .sum::<u32>(),
        2
    );

    // Width larger than the span still clamps every sample into a real column.
    let view = timeline.view(0, 900, 100);
    assert_eq!(
        view.lanes[0]
            .iter()
            .map(|bucket| bucket.samples)
            .sum::<u32>(),
        9
    );
    assert!(!view.lanes[0].is_empty());
}

#[test]
fn empty_views_and_width_zero_are_safe() {
    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(1000, all_active(1), &[(1, 4)]));
    for (t0, t1, width) in [(0, 0, 10), (10, 5, 10), (0, 1000, 0), (5, 500, 10)] {
        let view = timeline.view(t0, t1, width);
        assert_eq!(view.t0_ms, t0);
        assert_eq!(view.t1_ms, t1);
        assert!(view.lanes.is_empty());
        assert_eq!(view.y_max_ms, 10);
    }
    let view = timeline.view(0, 2000, u32::MAX);
    assert_eq!(view.width, MAX_VIEW_WIDTH);
    assert_eq!(view.lanes.len(), 1);
}

#[test]
fn ring_evicts_by_time_and_capacity() {
    let mut timeline = Timeline::new(1, 1000, 30);
    assert_eq!(timeline.capacity(), 3600);
    for index in 0..5000_u64 {
        timeline.push(tick(index * 1000, all_active(1), &[(1, 1)]));
    }
    assert_eq!(timeline.len(), timeline.capacity());
    assert_eq!(timeline.span(), Some(((5000 - 3600) * 1000, 4999 * 1000)));
    assert_eq!(timeline.memory_used_bytes(), 3600 * timeline.tick_bytes());

    // Retention also evicts when the timestamps jump beyond the window.
    let mut gap = Timeline::new(1, 1000, 30);
    gap.push(tick(0, all_active(1), &[(1, 1)]));
    gap.push(tick(2 * MS_PER_HOUR, all_active(1), &[(1, 2)]));
    assert_eq!(gap.len(), 1);
    assert_eq!(gap.newest().expect("newest").rtt(1), Some(2));
}

#[test]
fn y_scale_is_shared_and_never_below_ten_ms() {
    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(0, all_active(2), &[(1, 110), (2, 30)]));
    let view = timeline.view(0, 1000, 10);
    assert_eq!(view.lanes.len(), 2);
    assert_eq!(view.y_max_ms, 20);

    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(0, all_active(1), &[(1, 0)]));
    assert_eq!(timeline.view(0, 1000, 10).y_max_ms, 10);

    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(0, all_active(1), &[(1, 201)]));
    assert_eq!(timeline.view(0, 1000, 10).y_max_ms, 25);
}

#[test]
fn lane_count_follows_late_discovery_and_ignores_inactive_bits() {
    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(0, 0b1, &[(1, 3)]));
    timeline.push(tick(1000, 0b101, &[(1, 4), (3, 9)]));
    let view = timeline.view(0, 2000, 20);
    assert_eq!(view.lanes.len(), 3);
    assert_eq!(view.lanes[0].iter().map(|b| b.samples).sum::<u32>(), 2);
    assert_eq!(view.lanes[1].iter().map(|b| b.samples).sum::<u32>(), 0);
    assert_eq!(view.lanes[2].iter().map(|b| b.samples).sum::<u32>(), 1);
}

#[test]
fn cadence_changes_retune_capacity_within_the_byte_budget() {
    let mut timeline = Timeline::new(168, 1000, 30);
    assert_eq!(timeline.capacity(), WEEK_TICKS_1S);
    timeline.set_cadence(100);
    assert_eq!(timeline.capacity(), RING_BUDGET_BYTES / 76);
    timeline.set_cadence(10_000);
    assert_eq!(timeline.capacity(), 60_480);
}

#[test]
fn recent_loss_uses_only_active_ticks() {
    let mut timeline = Timeline::new(1, 1000, 30);
    for index in 0..10_u64 {
        let rtt = if index % 2 == 0 { NO_REPLY } else { 5 };
        timeline.push(tick(index, all_active(2), &[(1, rtt), (2, 5)]));
    }
    assert!((timeline.recent_loss_pct(1, 60) - 50.0).abs() < 0.01);
    assert_eq!(timeline.recent_loss_pct(2, 60), 0.0);
    assert_eq!(timeline.recent_loss_pct(3, 60), 0.0);
    assert_eq!(timeline.recent_loss_pct(1, 2), 50.0);
}
