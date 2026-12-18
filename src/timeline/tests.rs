use std::mem::size_of;

use crate::config::{MAX_HOPS, RING_BUDGET_BYTES};
use crate::model::{NO_REPLY, SampleAgg, Tick};

use super::*;

fn tick(unix_ms: u64, active: &[u8], rtts: &[Option<u16>]) -> Tick {
    let mut tick = Tick {
        unix_ms,
        ..Tick::default()
    };
    for (index, ttl) in active.iter().enumerate() {
        tick.set_active(*ttl, true);
        let value = rtts.get(index).copied().flatten();
        tick.set_rtt(*ttl, value);
    }
    tick
}

#[test]
fn capacity_respects_time_and_byte_budgets() {
    let week = Timeline::new(168, 1000, 30);
    assert_eq!(week.capacity(), 604_800);
    assert_eq!(week.tick_bytes(), 76);
    assert!(week.capacity() * week.tick_bytes() <= RING_BUDGET_BYTES);

    let week_wide = Timeline::new(168, 1000, 64);
    assert_eq!(week_wide.capacity(), 604_800);
    assert_eq!(week_wide.tick_bytes(), 144);
    assert!(week_wide.capacity() * week_wide.tick_bytes() <= RING_BUDGET_BYTES);

    let fast = Timeline::new(168, 100, 30);
    assert_eq!(fast.capacity(), RING_BUDGET_BYTES / 76);

    let worst = Timeline::new(168, 100, 64);
    assert_eq!(worst.capacity(), RING_BUDGET_BYTES / 144);
    assert!(worst.capacity() >= 864_000);
    assert!(worst.capacity() * worst.tick_bytes() <= RING_BUDGET_BYTES);

    let tiny = Timeline::new(1, 1000, 30);
    assert_eq!(tiny.capacity(), 3_600);
}

#[test]
fn push_len_and_span_are_ordered() {
    let mut timeline = Timeline::new(1, 1000, 30);
    assert!(timeline.is_empty());
    assert_eq!(timeline.span(), None);

    timeline.push(tick(1000, &[], &[]));
    timeline.push(tick(2000, &[], &[]));
    assert_eq!(timeline.len(), 2);
    assert_eq!(timeline.span(), Some((1000, 2000)));
    assert_eq!(timeline.oldest().map(|tick| tick.unix_ms), Some(1000));
    assert_eq!(timeline.newest().map(|tick| tick.unix_ms), Some(2000));
    assert_eq!(timeline.iter().count(), 2);
    assert_eq!(timeline.memory_used_bytes(), 2 * 76);
}

#[test]
fn byte_cap_evicts_the_oldest_ticks() {
    let mut timeline = Timeline::new(1, 100, 30);
    let limit = timeline.capacity();
    for index in 0..=limit {
        timeline.push(tick(index as u64, &[], &[]));
    }
    assert_eq!(timeline.len(), limit);
    assert_eq!(timeline.span(), Some((1, limit as u64)));
    assert!(timeline.memory_used_bytes() <= RING_BUDGET_BYTES);
}

#[test]
fn view_aggregates_replies_loss_and_gaps() {
    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(1000, &[1, 2], &[Some(100), Some(200)]));
    timeline.push(tick(2000, &[1, 2], &[Some(200), None]));
    timeline.push(tick(3000, &[2], &[None]));
    timeline.push(tick(4000, &[], &[]));
    let view = timeline.view(0, 5000, 2);
    assert_eq!(view.width, 2);
    assert_eq!(view.lanes.len(), 2);
    assert_eq!(view.lanes[0][0].samples, 2);
    assert_eq!(view.lanes[0][0].replies, 2);
    assert_eq!(view.lanes[0][0].min_tenths, 100);
    assert_eq!(view.lanes[0][0].max_tenths, 200);
    assert_eq!(view.lanes[0][0].sum_tenths, 300);
    assert_eq!(view.lanes[1][0].samples, 2);
    assert_eq!(view.lanes[1][0].replies, 1);
    assert!(!view.lanes[1][0].is_loss());
    assert!(view.lanes[1][1].is_loss());
    assert_eq!(view.lanes[0][1].samples, 0);
    assert_eq!(view.y_max_ms, 20);
}

#[test]
fn view_columns_match_the_exact_multiplication_definition() {
    let cases = [
        (1_700_000_000_000_u64, 101_u64, 7_u32),
        (1_700_000_000_000_u64, 604_800_001, 1600),
        (1_700_000_000_000_u64, 999, 13),
        (u64::MAX - 5_000, 1_000, 17),
    ];
    for (t0, span, width) in cases {
        let t1 = t0 + span;
        let mut timeline = Timeline::new(1, 1, 3);

        let mut offsets: Vec<u64> = (0..500_u64)
            .map(|index| (index.wrapping_mul(7919) + index / 3) % span)
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        for offset in offsets {
            let mut tick = Tick {
                unix_ms: t0 + offset,
                ..Tick::default()
            };
            for ttl in 1..=3_u8 {
                tick.set_active(ttl, true);
                tick.set_rtt(
                    ttl,
                    (offset % 7 != 0).then_some((offset as u16 + u16::from(ttl)) % 500 + 1),
                );
            }
            timeline.push(tick);
        }

        let view = timeline.view(t0, t1, width);
        assert_eq!(view.lanes.len(), 3);
        let columns = width as usize;
        let mut expected_samples = vec![0_u32; columns];
        let mut expected_sum = vec![0_u64; columns];
        for tick in timeline.iter() {
            if tick.unix_ms < t0 || tick.unix_ms >= t1 {
                continue;
            }
            let offset = u128::from(tick.unix_ms - t0);
            let column = (offset * u128::from(width) / u128::from(span)) as usize;
            expected_samples[column] += 1;
            if let Some(rtt) = tick.rtt(1) {
                expected_sum[column] += u64::from(rtt);
            }
        }
        for column in 0..columns {
            assert_eq!(
                view.lanes[0][column].samples, expected_samples[column],
                "t0={t0} span={span} width={width} column={column}"
            );
            assert_eq!(
                view.lanes[0][column].sum_tenths, expected_sum[column],
                "t0={t0} span={span} width={width} column={column} sum"
            );
        }
    }
}

#[test]
fn shifted_views_match_a_full_aggregation() {
    let start = 1_700_000_000_000_u64;
    let mut timeline = Timeline::new(1, 1000, 8);
    for index in 0..20_000_u64 {
        let mut tick = Tick {
            unix_ms: start + index * 1000,
            ..Tick::default()
        };
        let hops = if index % 97 == 0 {
            8
        } else {
            3 + (index % 5) as u8
        };
        for ttl in 1..=hops {
            tick.set_active(ttl, true);
            tick.set_rtt(
                ttl,
                ((index + u64::from(ttl)) % 31 != 0)
                    .then_some(((index * 7 + u64::from(ttl)) % 400) as u16 + 1),
            );
        }
        timeline.push(tick);
    }

    let exact = (3_600_000_u64, 120_u32, 30_000_u64);
    for shift in [-17_i64, -1, 0, 1, 23] {
        let old_t0 = start + 4_000_000;
        let new_t0 = old_t0.wrapping_add_signed(shift * exact.2 as i64);
        let old = timeline.view(old_t0, old_t0 + exact.0, exact.1);
        let expected = timeline.view(new_t0, new_t0 + exact.0, exact.1);
        let reused = timeline.view_reusing(&old, new_t0, new_t0 + exact.0, exact.1);
        assert_eq!(reused, expected, "exact shifts: {shift} columns");
    }
    let fractional = (10_000_u64, 6_u32);
    for (shift, delta_ms) in [(-3_i64, -5_000_i64), (0, 0), (3, 5_000)] {
        let old_t0 = start + 4_000_000;
        let new_t0 = old_t0.wrapping_add_signed(delta_ms);
        let old = timeline.view(old_t0, old_t0 + fractional.0, fractional.1);
        let expected = timeline.view(new_t0, new_t0 + fractional.0, fractional.1);
        let reused = timeline.view_reusing(&old, new_t0, new_t0 + fractional.0, fractional.1);
        assert_eq!(
            reused, expected,
            "fractional span shifts: {shift} columns ({delta_ms} ms)"
        );
    }
    let panned = (299_796_u64, 602_u32, 498_u64);
    for shift in [-37_i64, -1, 0, 1, 41] {
        let old_t0 = start + 4_000_000;
        let new_t0 = old_t0.wrapping_add_signed(shift * panned.2 as i64);
        let old = timeline.view(old_t0, old_t0 + panned.0, panned.1);
        let expected = timeline.view(new_t0, new_t0 + panned.0, panned.1);
        let reused = timeline.view_reusing(&old, new_t0, new_t0 + panned.0, panned.1);
        assert_eq!(reused, expected, "column-aligned historical pan: {shift}");
    }

    let span = 10_000_u64;
    let width = 6_u32;
    let old_t0 = start + 4_000_000;
    let old = timeline.view(old_t0, old_t0 + span, width);
    let new_t0 = old_t0 + 1;
    assert_eq!(
        timeline.view_reusing(&old, new_t0, new_t0 + span, width),
        timeline.view(new_t0, new_t0 + span, width)
    );
}

#[test]
fn view_empty_ranges_are_empty_but_keep_shape() {
    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(5000, &[1], &[Some(4)]));
    for (t0, t1, width) in [(0, 0, 100), (10, 5, 100), (0, 10_000, 0)] {
        let view = timeline.view(t0, t1, width);
        assert_eq!(view.t0_ms, t0);
        assert_eq!(view.t1_ms, t1);
        assert!(view.lanes.is_empty());
        assert_eq!(view.y_max_ms, 10);
    }
    assert!(timeline.view(0, 4000, 100).lanes.is_empty());
    assert!(timeline.view(6000, 10_000, 100).lanes.is_empty());
}

#[test]
fn recent_loss_only_counts_active_ticks() {
    let mut timeline = Timeline::new(1, 1000, 30);
    for index in 0..6 {
        let rtts = if index % 3 == 0 { [None] } else { [Some(5)] };
        timeline.push(tick(1000 + index, &[1], &rtts));
    }
    timeline.push(tick(2000, &[], &[]));
    let loss = timeline.recent_loss_pct(1, 60);
    assert!((loss - 33.333).abs() < 0.01);
    assert_eq!(timeline.recent_loss_pct(2, 60), 0.0);
    assert_eq!(timeline.recent_loss_pct(1, 0), 0.0);
}

fn reference_recent_loss(timeline: &Timeline, ttl: u8, max_ticks: usize) -> f32 {
    let slot = usize::from(ttl) - 1;
    let mut active = 0_usize;
    let mut replies = 0_usize;
    for index in (0..timeline.len()).rev() {
        let phys = timeline.phys_index(index);
        if timeline.masks[phys] & (1_u64 << slot) == 0 {
            continue;
        }
        active += 1;
        if timeline.rtts[phys * timeline.max_hops + slot] != NO_REPLY {
            replies += 1;
        }
        if active >= max_ticks {
            break;
        }
    }
    if active == 0 {
        0.0
    } else {
        (active - replies) as f32 / active as f32 * 100.0
    }
}

#[test]
fn recent_loss_matches_the_backward_scan_across_sparse_masks_and_eviction() {
    let mut timeline = Timeline::new(1, 1000, 4);
    let capacity = timeline.capacity();
    for index in 0..(capacity as u64 + 250) {
        let mut tick = Tick {
            unix_ms: index * 1000,
            ..Tick::default()
        };
        if index % 3 == 0 {
            tick.set_active(1, true);
            tick.set_rtt(1, (index % 7 != 0).then_some((index % 50) as u16 + 1));
        }
        if index % 5 < 2 {
            tick.set_active(2, true);
            tick.set_rtt(2, (index % 11 != 0).then_some(100));
        }
        if index % 40 == 0 {
            tick.set_active(3, true);
            tick.set_rtt(3, ((index / 40) % 3 != 0).then_some(200));
        }
        if index % 90 == 0 {
            tick.set_active(4, true);
            tick.set_rtt(4, None);
        }
        timeline.push(tick);
    }

    let check = |timeline: &Timeline, label: &str| {
        for ttl in 1..=4_u8 {
            for max_ticks in [1_usize, 2, 5, 60, 64] {
                let actual = timeline.recent_loss_pct(ttl, max_ticks);
                let expected = reference_recent_loss(timeline, ttl, max_ticks);
                assert!(
                    (actual - expected).abs() < 0.001,
                    "{label}: ttl {ttl} max_ticks {max_ticks}: {actual} != {expected}"
                );
            }
        }
    };

    check(&timeline, "steady");
    // Advance past retain_ms to force bulk time-cutoff eviction through pop_front.
    let latest = timeline.span().expect("span").1;
    timeline.push(tick(latest + 3_500_000, &[1, 2], &[Some(10), None]));
    check(&timeline, "after time eviction");
}

#[test]
fn recent_loss_is_bounded_to_the_tracked_window() {
    let mut timeline = Timeline::new(1, 1000, 1);
    for index in 0..36_u64 {
        timeline.push(tick(index, &[1], &[None]));
    }
    for index in 36..100_u64 {
        timeline.push(tick(index, &[1], &[Some(5)]));
    }
    assert_eq!(timeline.recent_loss_pct(1, 1000), 0.0);
    assert_eq!(
        timeline.recent_loss_pct(1, 1000),
        timeline.recent_loss_pct(1, 64)
    );

    let mut small = Timeline::new(1, 1000, 1);
    small.push(tick(0, &[1], &[None]));
    small.push(tick(1, &[1], &[Some(1)]));
    assert!((small.recent_loss_pct(1, 60) - 50.0).abs() < 0.01);
    assert!((small.recent_loss_pct(1, 1000) - 50.0).abs() < 0.01);
}

#[test]
fn view_width_is_bounded() {
    let timeline = Timeline::new(1, 1000, 30);
    let view = timeline.view(0, 1000, u32::MAX);
    assert_eq!(view.width, MAX_VIEW_WIDTH);
}

#[test]
fn view_reads_rows_across_the_ring_wrap_point() {
    let mut timeline = Timeline::new(1, 1000, 3);
    let capacity = timeline.capacity();
    for index in 0..(capacity as u64 + 10) {
        let mut tick = Tick {
            unix_ms: index * 1000,
            ..Tick::default()
        };
        for ttl in 1..=3_u8 {
            tick.set_active(ttl, true);
            tick.set_rtt(
                ttl,
                ((index + u64::from(ttl)) % 5 != 0)
                    .then_some(u16::from(ttl) * 10 + (index % 7) as u16),
            );
        }
        timeline.push(tick);
    }
    let [first, second] = timeline.chunks_from(0);
    assert!(
        !first.0.is_empty() && !second.0.is_empty(),
        "test must exercise the wrapped ring"
    );

    let (t0, _) = timeline.span().expect("span");
    let t1 = t0 + 100_000;
    let width = 97_u32;
    let mut expected: Vec<Vec<SampleAgg>> = Vec::new();
    for view_tick in timeline.iter() {
        if view_tick.unix_ms < t0 || view_tick.unix_ms >= t1 {
            continue;
        }
        let needed = (u64::BITS - view_tick.active_mask.leading_zeros()) as usize;
        while expected.len() < needed {
            expected.push(vec![SampleAgg::default(); width as usize]);
        }
        let column = ((u128::from(view_tick.unix_ms - t0) * u128::from(width))
            / u128::from(t1 - t0)) as usize;
        for ttl in 1..=needed as u8 {
            if view_tick.active(ttl) {
                expected[usize::from(ttl) - 1][column].push(view_tick.rtt(ttl));
            }
        }
    }

    let actual = timeline.view(t0, t1, width);
    assert_eq!(actual.lanes, expected);
}

#[test]
fn column_math_uses_the_u128_fallback_on_overflow() {
    let mut timeline = Timeline::new(1, 1000, 1);
    let unix_ms = u64::MAX - 1;
    timeline.push(tick(unix_ms, &[1], &[Some(7)]));
    let width = MAX_VIEW_WIDTH;
    let view = timeline.view(0, u64::MAX, width);
    let expected = ((u128::from(unix_ms) * u128::from(width)) / u128::from(u64::MAX)) as usize;
    assert_eq!(view.lanes.len(), 1);
    assert_eq!(view.lanes[0][expected].samples, 1);
    assert_eq!(
        view.lanes[0]
            .iter()
            .map(|bucket| bucket.samples)
            .sum::<u32>(),
        1
    );
}

#[test]
fn view_skips_the_out_of_range_prefix_exactly() {
    let mut timeline = Timeline::new(1, 10, 4);
    for index in 0..4_000_u64 {
        let unix_ms = index * 10;
        let first = (index % 7 != 0).then_some((index % 50) as u16);
        let second = (index % 11 != 0).then_some(100 + (index % 20) as u16);
        timeline.push(tick(unix_ms, &[1, 2], &[first, second]));
    }

    let cases = [
        (0_u64, 40_000_u64, 40_u32),
        (30_000, 40_000, 10),
        (30_001, 40_000, 7),
        (30_000, 30_500, 5),
        (39_990, 40_000, 4),
        (29_995, 30_005, 1),
    ];
    for (t0, t1, width) in cases {
        let view = timeline.view(t0, t1, width);
        assert_eq!(view.lanes.len(), 2, "range {t0}..{t1}");
        for (slot, lane) in view.lanes.iter().enumerate() {
            let mut expected = vec![SampleAgg::default(); width as usize];
            for index in 0..4_000_u64 {
                let unix_ms = index * 10;
                if unix_ms < t0 || unix_ms >= t1 {
                    continue;
                }
                let column =
                    ((u128::from(unix_ms - t0) * u128::from(width)) / u128::from(t1 - t0)) as usize;
                let value = match slot {
                    0 => (index % 7 != 0).then_some((index % 50) as u16),
                    _ => (index % 11 != 0).then_some(100 + (index % 20) as u16),
                };
                expected[column].push(value);
            }
            assert_eq!(lane, &expected, "range {t0}..{t1} slot {slot}");
        }
    }

    assert!(timeline.view(40_000, 50_000, 10).lanes.is_empty());
    assert!(timeline.view(1, 5, 10).lanes.is_empty());
    let one = timeline.view(39_990, 39_991, 1);
    assert_eq!(one.lanes.len(), 2);
    assert_eq!(one.lanes[0][0].samples, 1);
}

#[test]
fn view_keeps_duplicate_timestamps_at_the_window_start() {
    let mut timeline = Timeline::new(1, 1000, 1);
    timeline.push(tick(1000, &[1], &[Some(10)]));
    timeline.push(tick(1000, &[1], &[Some(20)]));
    timeline.push(tick(2000, &[1], &[Some(30)]));

    assert_eq!(timeline.first_at_or_after(1000), 0);
    assert_eq!(timeline.first_at_or_after(1001), 2);
    let view = timeline.view(1000, 3000, 2);
    let samples: u32 = view.lanes[0].iter().map(|bucket| bucket.samples).sum();
    assert_eq!(samples, 3);
    assert_eq!(view.lanes[0][0].min_tenths, 10);
    assert_eq!(view.lanes[0][0].max_tenths, 20);
}

#[test]
fn rings_are_preallocated_and_never_grow_during_a_fill() {
    let mut timeline = Timeline::new(168, 1000, 64);
    let tick_bytes = timeline.tick_bytes();
    assert_eq!(timeline.capacity(), 604_800);
    assert!(timeline.capacity() * tick_bytes <= RING_BUDGET_BYTES);
    let allocated = |timeline: &Timeline| {
        timeline.times.capacity() * size_of::<u64>()
            + timeline.masks.capacity() * size_of::<u64>()
            + timeline.rtts.capacity() * size_of::<u16>()
    };
    let preallocated = allocated(&timeline);
    assert!(preallocated >= timeline.capacity() * tick_bytes);
    assert!(preallocated <= RING_BUDGET_BYTES);
    for index in 0..100_000_u64 {
        timeline.push(tick(index, &[], &[]));
    }
    assert_eq!(allocated(&timeline), preallocated, "rings grew during fill");
    assert_eq!(timeline.memory_used_bytes(), timeline.len() * tick_bytes);
}

#[test]
fn cadence_growth_reserves_once_and_slowing_preserves_retained_history() {
    let mut timeline = Timeline::new(168, 10_000, 30);
    assert_eq!(timeline.capacity(), 60_480);
    for index in 0..60_480_u64 {
        timeline.push(tick(index * 1000, &[], &[]));
    }
    timeline.set_cadence(1000);
    assert_eq!(timeline.capacity(), 604_800);
    assert_eq!(timeline.len(), 60_480);
    assert!(timeline.times.capacity() >= 604_800);
    assert!(timeline.rtts.capacity() >= 604_800 * 30);
    let grown = (
        timeline.times.capacity(),
        timeline.masks.capacity(),
        timeline.rtts.capacity(),
    );

    // Push more ticks beyond the 10 s capacity, then slow back to 10 s:
    // already-retained ticks within retention must not be wiped!
    for index in 60_480..65_000_u64 {
        timeline.push(tick(index * 1000, &[], &[]));
    }
    timeline.set_cadence(10_000);
    assert_eq!(timeline.len(), 65_000);
    assert_eq!(timeline.capacity(), 65_000);
    assert_eq!(
        (
            timeline.times.capacity(),
            timeline.masks.capacity(),
            timeline.rtts.capacity(),
        ),
        grown
    );
}

#[test]
fn view_window_boundaries_are_inclusive_start_exclusive_end() {
    let mut timeline = Timeline::new(1, 1000, 4);
    for index in 0..100_u64 {
        timeline.push(tick(index * 1000, &[1, 2], &[Some(3), Some(4)]));
    }
    let view = timeline.view(50_000, 55_000, 10);
    assert_eq!(view.lanes[0].iter().map(|agg| agg.samples).sum::<u32>(), 5);
    assert_eq!(view.lanes[1].iter().map(|agg| agg.samples).sum::<u32>(), 5);
    let narrow = timeline.view(49_500, 50_500, 10);
    assert_eq!(
        narrow.lanes[0].iter().map(|agg| agg.samples).sum::<u32>(),
        1
    );
    assert_eq!(narrow.lanes[0][5].samples, 1);
}

#[test]
fn lane_growth_handles_late_discovery() {
    let mut timeline = Timeline::new(1, 1000, 30);
    timeline.push(tick(1000, &[1], &[Some(3)]));
    timeline.push(tick(2000, &[1, 2, 3], &[Some(4), Some(5), Some(6)]));
    let view = timeline.view(0, 4000, 20);
    assert_eq!(view.lanes.len(), 3);
    assert_eq!(view.lanes[2].iter().map(|agg| agg.samples).sum::<u32>(), 1);
    assert_eq!(view.lanes[0].iter().map(|agg| agg.samples).sum::<u32>(), 2);
    assert_eq!(view.lanes[0][0].samples, 0);
    assert_eq!(view.lanes[0][5].samples, 1);
    assert_eq!(MAX_HOPS, 64);
}

#[test]
fn first_at_or_after_handles_prefixes_and_boundaries() {
    let mut timeline = Timeline::new(1, 1000, 30);
    for unix_ms in [100_u64, 200, 200, 300] {
        timeline.push(tick(unix_ms, &[1], &[Some(1)]));
    }
    assert_eq!(timeline.first_at_or_after(0), 0);
    assert_eq!(timeline.first_at_or_after(100), 0);
    assert_eq!(timeline.first_at_or_after(150), 1);
    assert_eq!(timeline.first_at_or_after(200), 1);
    assert_eq!(timeline.first_at_or_after(250), 3);
    assert_eq!(timeline.first_at_or_after(300), 3);
    assert_eq!(timeline.first_at_or_after(301), 4);
    assert_eq!(timeline.first_at_or_after(u64::MAX), 4);

    let empty = Timeline::new(1, 1000, 30);
    assert_eq!(empty.first_at_or_after(0), 0);
    assert_eq!(empty.first_at_or_after(u64::MAX), 0);
}

#[test]
fn short_views_visit_only_ticks_inside_the_window() {
    let mut timeline = Timeline::new(168, 1000, 30);
    for index in 0..100_000_u64 {
        timeline.push(tick(1_000_000 + index, &[1], &[Some((index % 100) as u16)]));
    }
    let t0 = 1_000_000 + 99_990;
    let view = timeline.view(t0, t0 + 10, 10);
    assert_eq!(view.lanes.len(), 1);
    assert_eq!(
        view.lanes[0]
            .iter()
            .map(|bucket| bucket.samples)
            .sum::<u32>(),
        10
    );
    for (column, bucket) in view.lanes[0].iter().enumerate() {
        assert_eq!(bucket.samples, 1, "column {column}");
    }
    let after = timeline.view(2_000_000, 2_001_000, 8);
    assert!(after.lanes.is_empty());
    assert_eq!(after.width, 8);
    let wide = timeline.view(0, u64::MAX, 16);
    assert_eq!(wide.lanes.len(), 1);
    assert_eq!(
        wide.lanes[0]
            .iter()
            .map(|bucket| bucket.samples)
            .sum::<u32>() as usize,
        timeline.len()
    );
}

#[test]
fn view_reusing_rebuilds_when_shift_is_zero_or_empty_became_populated() {
    let mut timeline = Timeline::new(1, 1000, 4);
    let empty = timeline.view(0, 60_000, 60);
    assert!(empty.lanes.is_empty());

    timeline.push(tick(10_000, &[1], &[Some(10)]));
    let shifted = timeline.view_reusing(&empty, 1_000, 61_000, 60);
    assert_eq!(shifted, timeline.view(1_000, 61_000, 60));
    assert_eq!(shifted.lanes[0][9].replies, 1);

    let first = timeline.view(0, 60_000, 60);
    assert_eq!(first.lanes[0][10].replies, 1);
    timeline.push(tick(20_000, &[1], &[Some(25)]));
    let second = timeline.view_reusing(&first, 0, 60_000, 60);
    assert_eq!(second.lanes[0][20].replies, 1);
    assert_eq!(second.lanes[0][20].max_tenths, 25);
}

#[test]
fn window_stats_aggregates_only_ticks_inside_the_focus_range() {
    let mut timeline = Timeline::new(1, 1000, 4);
    timeline.push(tick(1_000, &[1, 2], &[Some(10), Some(20)]));
    timeline.push(tick(2_000, &[1, 2], &[None, Some(100)]));
    timeline.push(tick(3_000, &[1, 2], &[Some(500), Some(120)]));
    timeline.push(tick(4_000, &[1, 2], &[Some(700), Some(140)]));
    timeline.push(tick(5_000, &[1, 2], &[Some(20), Some(30)]));

    let stats = timeline.window_stats(2_000, 4_000);
    assert_eq!(stats.len(), 2);
    assert_eq!(stats[0].ttl, 1);
    assert_eq!(stats[0].sent, 3);
    assert_eq!(stats[0].recv, 2);
    assert!((stats[0].loss_pct - 33.333_33).abs() < 0.1);
    assert_eq!(stats[0].min_ms, Some(50.0));
    assert_eq!(stats[0].max_ms, Some(70.0));
    assert_eq!(stats[0].avg_ms, Some(60.0));

    assert_eq!(stats[1].ttl, 2);
    assert_eq!(stats[1].sent, 3);
    assert_eq!(stats[1].recv, 3);
    assert_eq!(stats[1].loss_pct, 0.0);
    assert_eq!(stats[1].min_ms, Some(10.0));
    assert_eq!(stats[1].max_ms, Some(14.0));
    assert_eq!(stats[1].avg_ms, Some(12.0));
}
