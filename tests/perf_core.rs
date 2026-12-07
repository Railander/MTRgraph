//! Release-only core performance checks with intentionally generous limits.
//!
//! Run with `cargo test --release --test perf_core -- --nocapture`. The real
//! budgets are in `PURPOSE.md` §8; these tests catch accidental algorithmic
//! regressions (for example, a per-pixel history search).

#![cfg(not(debug_assertions))]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mtrg::config::{DEFAULT_RETAIN_HOURS, MAX_RETAIN_HOURS, RING_BUDGET_BYTES};
use mtrg::history::{
    BLOCK_HEADER_LEN, END_PAYLOAD_LEN, HEADER_LEN, HistoryMeta, HistoryWriter, TICK_FIXED_LEN,
};
use mtrg::model::{NO_REPLY, Tick};
use mtrg::timeline::Timeline;

const HOPS: usize = 30;
const WIDTH: u32 = 1600;
const DAY_TICKS: u64 = 86_400;
const WEEK_TICKS: u64 = 7 * DAY_TICKS;
const HISTORY_TICKS: u64 = 100_000;
const MS_PER_DAY: u64 = 24 * 60 * 60 * 1000;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mtrg-perf-test-{}-{tag}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create temp dir: {error}"),
            }
        }
        panic!("cannot find a unique temp dir");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn history_tick(index: u64, hops: usize) -> Tick {
    let mask = if hops >= 64 {
        u64::MAX
    } else {
        (1_u64 << hops) - 1
    };
    let mut tick = Tick {
        unix_ms: 1_700_000_000_000 + index,
        active_mask: mask,
        ..Tick::default()
    };
    for slot in 0..hops {
        tick.rtt_tenths[slot] =
            (slot as u16 * 30 + (index % 41) as u16 * 10 + 10).min(u16::MAX - 1);
    }
    tick
}

fn synthetic_tick(unix_ms: u64, index: u64, hops: usize) -> Tick {
    let mut tick = Tick {
        unix_ms,
        active_mask: if hops >= 64 {
            u64::MAX
        } else {
            (1_u64 << hops) - 1
        },
        ..Tick::default()
    };
    for slot in 0..hops {
        tick.rtt_tenths[slot] = if (index + slot as u64) % 251 == 0 {
            NO_REPLY
        } else {
            (slot as u16 * 3 + (index % 41) as u16 + 1).min(u16::MAX - 1)
        };
    }
    tick
}

#[test]
fn perf_core_history_append_throughput_and_size_are_bounded() {
    for hops in [30_usize, 64] {
        let dir = TempDir::new(&format!("history-{hops}"));
        let path = dir.0.join("session.mtrg");
        let meta = HistoryMeta::new(hops as u8, false, 1000, 1_700_000_000_000, "perf.example");
        let mut writer = HistoryWriter::create(&path, &meta).expect("writer");
        let began = Instant::now();
        for index in 0..HISTORY_TICKS {
            writer
                .write_tick(&history_tick(index, hops))
                .expect("history tick");
        }
        writer
            .finish(1_700_000_000_000 + HISTORY_TICKS)
            .expect("finish");
        let elapsed = began.elapsed();

        let tick_block = (BLOCK_HEADER_LEN + TICK_FIXED_LEN + 2 * hops) as u64;
        let expected = HEADER_LEN as u64
            + HISTORY_TICKS * tick_block
            + (BLOCK_HEADER_LEN + END_PAYLOAD_LEN) as u64;
        assert_eq!(
            writer.bytes_written(),
            expected,
            "{hops}-hop history grew unexpectedly"
        );
        assert!(
            tick_block <= 200,
            "{hops}-hop ticks grew {tick_block} bytes each"
        );
        println!(
            "perf_core: {HISTORY_TICKS} x {hops}-hop history appends in {} ms ({tick_block} B/tick)",
            elapsed.as_millis()
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "{HISTORY_TICKS} x {hops}-hop history appends took {elapsed:?}"
        );
    }
}

#[test]
fn perf_core_timeline_capacity_respects_the_ring_budget() {
    assert_eq!(DEFAULT_RETAIN_HOURS, 168);
    assert_eq!(MAX_RETAIN_HOURS, 168);

    let week_30 = Timeline::new(168, 1000, 30);
    assert_eq!(week_30.capacity() as u64, WEEK_TICKS);
    assert_eq!(week_30.tick_bytes(), 76);
    assert!(week_30.capacity() * week_30.tick_bytes() <= RING_BUDGET_BYTES);
    assert_eq!(week_30.capacity() * week_30.tick_bytes(), 45_964_800);

    let week_64 = Timeline::new(168, 1000, 64);
    assert_eq!(week_64.capacity() as u64, WEEK_TICKS);
    assert_eq!(week_64.tick_bytes(), 144);
    assert!(week_64.capacity() * week_64.tick_bytes() <= RING_BUDGET_BYTES);
    assert_eq!(week_64.capacity() * week_64.tick_bytes(), 87_091_200);

    // A 250 ms cadence at 30 hops needs 2.4M ticks for seven days, so the
    // fixed 96 MiB budget caps it first.
    let quarter = Timeline::new(168, 250, 30);
    assert_eq!(quarter.capacity(), RING_BUDGET_BYTES / 76);
    assert!((quarter.capacity() as u64) * 250 < 7 * MS_PER_DAY);

    // 100 ms would need 6M ticks; the packed byte budget caps it first.
    let fast = Timeline::new(168, 100, 64);
    assert_eq!(fast.capacity(), RING_BUDGET_BYTES / 144);
    assert!(fast.capacity() < (7 * MS_PER_DAY / 100) as usize);

    println!(
        "perf_core: packed tick 30 hops=76 B, 64 hops=144 B; 7d/1s={} ticks; 250ms cap={} ticks; 100ms/64 cap={} ticks",
        week_30.capacity(),
        quarter.capacity(),
        fast.capacity()
    );
}

#[test]
fn perf_core_week_aggregation_is_well_under_budget() {
    let start = 1_700_000_000_000_u64;
    for hops in [HOPS, 64] {
        let mut timeline = Timeline::new(168, 1000, hops as u8);
        let began = Instant::now();
        for index in 0..WEEK_TICKS {
            timeline.push(synthetic_tick(start + index * 1000, index, hops));
        }
        let ingest = began.elapsed();
        assert_eq!(timeline.len() as u64, WEEK_TICKS);
        let retained = timeline.memory_used_bytes();
        assert_eq!(retained, WEEK_TICKS as usize * timeline.tick_bytes());
        assert!(retained <= RING_BUDGET_BYTES);

        let mut slowest = 0_u128;
        let mut total_samples = 0_u64;
        for _ in 0..3 {
            let began = Instant::now();
            let view = timeline.view(start, start + 7 * MS_PER_DAY, WIDTH);
            let elapsed = began.elapsed().as_millis();
            slowest = slowest.max(elapsed);
            assert_eq!(view.lanes.len(), hops);
            total_samples = view
                .lanes
                .iter()
                .flat_map(|lane| lane.iter().map(|bucket| u64::from(bucket.samples)))
                .sum();
        }
        assert_eq!(total_samples, WEEK_TICKS * hops as u64);
        println!(
            "perf_core: 7d/1s x {hops} hops = {} B/tick, {:.1} MB retained; ingest {} ms, {WIDTH}-column view slowest {slowest} ms",
            timeline.tick_bytes(),
            retained as f64 / 1_000_000.0,
            ingest.as_millis()
        );
        assert!(
            slowest < 2_000,
            "7d x {hops}-hop aggregation took {slowest} ms"
        );
    }
}

#[test]
fn perf_core_tick_ingest_and_eviction_are_bounded() {
    let mut timeline = Timeline::new(168, 1000, HOPS as u8);
    let single = synthetic_tick(0, 0, HOPS);
    let began = Instant::now();
    for index in 0..(WEEK_TICKS + 100_000) {
        let mut tick = single;
        tick.unix_ms = index * 1000;
        timeline.push(tick);
    }
    let elapsed = began.elapsed();
    println!(
        "perf_core: {} tick ingest/eviction took {} ms",
        WEEK_TICKS + 100_000,
        elapsed.as_millis()
    );
    assert_eq!(timeline.len() as u64, WEEK_TICKS);
    assert!(
        elapsed.as_millis() < 2_000,
        "700k tick ingest took {} ms",
        elapsed.as_millis()
    );
}

#[test]
fn perf_core_column_aligned_pan_reuses_the_cached_view() {
    let start = 1_700_000_000_000_u64;
    let mut timeline = Timeline::new(168, 1000, HOPS as u8);
    for index in 0..WEEK_TICKS {
        timeline.push(synthetic_tick(start + index * 1000, index, HOPS));
    }
    let width = WIDTH;
    let span = 7 * MS_PER_DAY;
    let column_ms = span / u64::from(width);
    assert_eq!(column_ms * u64::from(width), span);
    let old = timeline.view(start, start + span, width);

    // A 3-pixel drag of the whole week: the new window shares all but three
    // columns with the cached one.
    let new_t0 = start + 3 * column_ms;
    let new_t1 = new_t0 + span;
    let expected = timeline.view(new_t0, new_t1, width);

    let began = Instant::now();
    for _ in 0..3 {
        let view = timeline.view(new_t0, new_t1, width);
        assert_eq!(view.lanes.len(), HOPS);
    }
    let full = began.elapsed();

    let began = Instant::now();
    for _ in 0..10 {
        let view = timeline.view_reusing(&old, new_t0, new_t1, width);
        assert_eq!(view, expected);
    }
    let reused = began.elapsed();
    println!(
        "perf_core: 3-column 7d pan: 3 full views {full:?}, 10 reused views {reused:?} ({:.1}x)",
        full.as_secs_f64() * 10.0 / 3.0 / reused.as_secs_f64()
    );
    assert!(
        reused * 2 < full,
        "reused pan is not cheaper: {reused:?} vs {full:?}"
    );

    // A 602-pixel graph needs a slightly shorter span to be a whole number of
    // columns. This is the shape a real 7-day drag uses.
    let width = 602_u32;
    let column_ms = (604_800_000_u64 + u64::from(width) / 2) / u64::from(width);
    let span = column_ms * u64::from(width);
    let old_t0 = start + 2 * MS_PER_DAY;
    let new_t0 = old_t0 - 3 * column_ms;
    let old = timeline.view(old_t0, old_t0 + span, width);
    let expected = timeline.view(new_t0, new_t0 + span, width);

    let began = Instant::now();
    for _ in 0..3 {
        let view = timeline.view(new_t0, new_t0 + span, width);
        assert_eq!(view.lanes.len(), HOPS);
    }
    let full = began.elapsed();

    let began = Instant::now();
    for _ in 0..10 {
        let view = timeline.view_reusing(&old, new_t0, new_t0 + span, width);
        assert_eq!(view, expected);
    }
    let reused = began.elapsed();
    println!(
        "perf_core: 3-column 7d pan at 602 px: 3 full views {full:?}, 10 reused views {reused:?} ({:.1}x)",
        full.as_secs_f64() * 10.0 / 3.0 / reused.as_secs_f64()
    );
    assert!(
        reused * 2 < full,
        "reused 602-px pan is not cheaper: {reused:?} vs {full:?}"
    );
}

#[test]
fn perf_core_short_window_view_is_cheap_next_to_a_full_week() {
    let start = 1_700_000_000_000_u64;
    let mut timeline = Timeline::new(168, 1000, HOPS as u8);
    for index in 0..WEEK_TICKS {
        timeline.push(synthetic_tick(start + index * 1000, index, HOPS));
    }
    let end = start + (WEEK_TICKS - 1) * 1000;

    let began = Instant::now();
    for _ in 0..3 {
        let view = timeline.view(start, start + 7 * MS_PER_DAY, WIDTH);
        assert_eq!(view.lanes.len(), HOPS);
    }
    let full = began.elapsed();

    let began = Instant::now();
    for _ in 0..100 {
        let view = timeline.view(end - 60_000, end + 1, WIDTH);
        assert_eq!(view.lanes.len(), HOPS);
        assert_eq!(
            view.lanes[0]
                .iter()
                .map(|bucket| bucket.samples)
                .sum::<u32>(),
            61
        );
    }
    let short = began.elapsed();
    println!(
        "perf_core: 3 full-week views {full:?}; 100 one-minute views at the live edge {short:?}"
    );
    assert!(
        short * 2 < full,
        "short views are not proportional to the window: {short:?} vs {full:?}"
    );
}
