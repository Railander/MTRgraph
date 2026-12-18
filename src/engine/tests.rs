use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{
    DEFAULT_DSCP, DEFAULT_PACKET_SIZE, IpVersion, MAX_TARGET_LEN, MonitorConfig,
    effective_timeout_ms,
};
use crate::model::{MonitorSource, RunState, hop_mask};
use crate::probe::{ProbeOutcome, ProbeStatus};
use crate::util::read_recover;

use super::demo::{DEMO_HOPS, DEMO_TARGET, demo_address, demo_frame, splitmix64};
use super::live::{ResultBoard, ResultEntry, join_workers_bounded};
use super::path::{HopPathState, ROUTE_ALTERNATE_FRESH_MS};
use super::{
    EngineState, IDLE_WAKE_FALLBACK_MS, Monitor, Waker, clamp_tick_time, snapshot_hop_rows,
    validate_config,
};

#[test]
fn effective_timeout_respects_interval_and_bounds() {
    assert_eq!(effective_timeout_ms(1000, 1000), 900);
    assert_eq!(effective_timeout_ms(1000, 10_000), 1000);
    assert_eq!(effective_timeout_ms(1000, 100), 90);
    assert_eq!(effective_timeout_ms(1, 100), 50);
    assert_eq!(effective_timeout_ms(20_000, 10_000), 9000);
}

#[test]
fn masks_cover_the_documented_hop_range() {
    assert_eq!(hop_mask(0), 0);
    assert_eq!(hop_mask(1), 1);
    assert_eq!(hop_mask(30), (1_u64 << 30) - 1);
    assert_eq!(hop_mask(64), u64::MAX);
}

#[test]
fn resolving_state_does_not_fabricate_lanes() {
    let address = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    let mut state = EngineState::new(30, 1000);
    state.active_hops = 30;

    let (active_hops, route_len, hops) = snapshot_hop_rows(&state, None, 30);
    assert_eq!((active_hops, route_len, hops.len()), (0, 0, 0));

    state.active_hops = 12;
    state.route_len = 12;
    let (active_hops, route_len, hops) = snapshot_hop_rows(&state, Some(address), 30);
    assert_eq!((active_hops, route_len), (12, 12));
    assert_eq!(hops.len(), 12);
    assert_eq!(hops[11].ttl, 12);
}

#[test]
fn state_copy_keeps_hop_stats_and_alternates_without_resolver_data() {
    let first = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    let alternate = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
    let target = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));
    let mut state = EngineState::new(3, 1000);
    state.active_hops = 2;
    state.route.set(1, Some(first));
    state.route.set(2, Some(target));
    state.hop_stats[0].record(Some(7));
    state.hop_stats[1].record(None);
    assert!(state.paths[0].observe(None, Some(first), 5_000));
    assert!(!state.paths[0].observe(Some(first), Some(alternate), 5_100));
    state.last_tick_ms = Some(5_100);

    let (active_hops, route_len, hops) = snapshot_hop_rows(&state, Some(target), 3);
    assert_eq!((active_hops, route_len), (2, 0));
    assert_eq!(hops.len(), 2);
    assert_eq!(hops[0].addr, Some(first));
    assert_eq!((hops[0].sent, hops[0].recv), (1, 1));
    assert_eq!(hops[0].alternates, vec![alternate]);
    assert_eq!(hops[1].addr, Some(target));
    assert_eq!((hops[1].sent, hops[1].recv), (1, 0));
    assert!(hops[1].alternates.is_empty());
    assert!(
        hops.iter()
            .all(|hop| hop.name.is_none() && hop.asn.is_none())
    );
}

#[test]
fn demo_clamps_retention_preserves_params_and_supports_runtime_mutations() {
    let config = MonitorConfig {
        target: "demo".to_string(),
        interval_ms: 1000,
        timeout_ms: 1000,
        max_hops: 30,
        packet_size: 256,
        dscp: 46,
        ip_version: IpVersion::V4,
        retain_hours: 168,
        no_rdns: true,
        demo: true,
    };
    let monitor = Monitor::demo(config, 0x4D54_5247_0000_0002).expect("demo monitor");
    let capacity = read_recover(&monitor.inner.timeline).capacity();
    let snapshot = monitor.snapshot();

    assert_eq!(capacity, 604_800);
    assert_eq!(snapshot.state, RunState::Live);
    assert_eq!(snapshot.packet_size, 256);
    assert_eq!(snapshot.dscp, 46);
    assert_eq!(snapshot.ip_version, IpVersion::V4);
    assert_eq!(snapshot.hops.len(), usize::from(DEMO_HOPS));
    let target = snapshot.hops.last().expect("target hop");
    assert_eq!(target.ttl, DEMO_HOPS);
    assert_eq!(target.addr, Some(DEMO_TARGET));
    assert_eq!(target.asn, Some(64512));
    assert!(target.name.is_none());

    // Runtime parameter mutations immediately reflect in Snapshot and reject bad bounds.
    assert!(monitor.set_packet_size(1400).is_ok());
    assert!(monitor.set_packet_size(8).is_err());
    assert!(monitor.set_dscp(10).is_ok());
    assert!(monitor.set_dscp(64).is_err());
    assert!(monitor.set_interval(500).is_ok());
    assert!(monitor.set_interval(50).is_err());
    let updated = monitor.snapshot();
    assert_eq!(updated.packet_size, 1400);
    assert_eq!(updated.dscp, 10);
    assert_eq!(updated.interval_ms, 500);

    // Focus-window statistics are available on Monitor.
    let win = monitor
        .window_stats(snapshot.started_unix_ms, snapshot.now_unix_ms)
        .expect("window_stats");
    assert_eq!(win.len(), usize::from(DEMO_HOPS));
    assert!(win[0].sent > 0);
}

#[test]
fn config_rejects_control_bidi_and_oversized_targets() {
    for target in ["bad\nname", "bad\u{202E}name", "bad\u{2028}name"] {
        let config = MonitorConfig {
            target: target.to_string(),
            interval_ms: 1000,
            timeout_ms: 1000,
            max_hops: 30,
            packet_size: DEFAULT_PACKET_SIZE,
            dscp: DEFAULT_DSCP,
            ip_version: IpVersion::Auto,
            retain_hours: 1,
            no_rdns: true,
            demo: false,
        };
        assert!(validate_config(&config).is_err(), "accepted {target:?}");
    }
    let mut config = MonitorConfig {
        target: "a".repeat(MAX_TARGET_LEN + 1),
        interval_ms: 1000,
        timeout_ms: 1000,
        max_hops: 30,
        packet_size: DEFAULT_PACKET_SIZE,
        dscp: DEFAULT_DSCP,
        ip_version: IpVersion::Auto,
        retain_hours: 1,
        no_rdns: true,
        demo: false,
    };
    assert!(validate_config(&config).is_err());
    config.target = "a".repeat(MAX_TARGET_LEN);
    assert!(validate_config(&config).is_ok());
}

#[test]
fn waker_notification_before_wait_is_not_lost() {
    let waker = Waker::default();
    for _ in 0..20 {
        let observed = waker.sequence();
        waker.notify();
        let began = Instant::now();
        waker.wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
        assert!(began.elapsed() < Duration::from_millis(100));
    }
}

#[test]
fn waker_wakes_a_sleeping_waiter() {
    let waker = Arc::new(Waker::default());
    let observed = waker.sequence();
    let (sender, receiver) = std::sync::mpsc::channel();
    let waiter = Arc::clone(&waker);
    thread::scope(|scope| {
        scope.spawn(move || {
            waiter.wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            let _ = sender.send(());
        });
        thread::sleep(Duration::from_millis(10));
        let began = Instant::now();
        waker.notify();
        receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("the waiter was not woken");
        assert!(began.elapsed() < Duration::from_millis(500));
    });
}

#[test]
fn worker_joins_share_one_deadline() {
    let handles: Vec<_> = (0..5)
        .map(|_| thread::spawn(|| thread::sleep(Duration::from_millis(500))))
        .collect();
    let began = Instant::now();
    let deadline = began + Duration::from_millis(40);
    let results = join_workers_bounded(handles, deadline);
    let elapsed = began.elapsed();
    assert!(results.is_empty());
    assert!(elapsed < Duration::from_millis(160));

    let quick = thread::spawn(|| {});
    assert_eq!(
        join_workers_bounded(vec![quick], Instant::now() + Duration::from_secs(1)),
        vec![true]
    );
}

#[test]
fn result_board_keeps_out_of_order_ticks_without_modulo_collisions() {
    let board = ResultBoard::new();
    let outcome = ProbeOutcome {
        status: ProbeStatus::Reply,
        responder: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        rtt_tenths: Some(74),
    };
    board.store(
        0,
        ResultEntry {
            tick_id: 1,
            outcome,
        },
    );
    board.store(
        0,
        ResultEntry {
            tick_id: 2,
            outcome,
        },
    );
    assert!(board.has_tick(0, 1));
    assert!(board.has_tick(0, 2));
    assert_eq!(board.take(0, 1), Some(outcome));
    assert_eq!(board.take(0, 2), Some(outcome));
    assert_eq!(board.take(0, 1), None);

    for tick_id in 3..=8 {
        board.store(0, ResultEntry { tick_id, outcome });
    }
    assert!(!board.has_tick(0, 3));
    assert!(board.has_tick(0, 8));
    assert_eq!(board.take(0, 8), Some(outcome));
}

#[test]
fn clock_rollback_clamps_and_rate_limits_the_warning() {
    let mut state = EngineState::new(1, 1000);
    let start = 10_000_000;
    assert_eq!(clamp_tick_time(&mut state, start), (start, None));
    assert_eq!(
        clamp_tick_time(&mut state, start + 500),
        (start + 500, None)
    );
    assert_eq!(
        clamp_tick_time(&mut state, start.saturating_sub(500)),
        (start + 501, None)
    );
    assert_eq!(
        clamp_tick_time(&mut state, start.saturating_sub(2_000)),
        (start + 502, Some(2_501))
    );
    assert_eq!(
        clamp_tick_time(&mut state, start.saturating_sub(3_000)),
        (start + 503, None)
    );
}

#[test]
fn splitmix_is_deterministic_and_changes() {
    assert_eq!(splitmix64(7), splitmix64(7));
    assert_ne!(splitmix64(7), splitmix64(8));
}

#[test]
fn ecmp_alternation_keeps_a_stable_primary_and_lists_alternates() {
    let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
    let mut path = HopPathState::default();
    assert!(path.observe(None, Some(a), 1_000), "first address wins");
    for tick in 0..20_u64 {
        let responder = if tick % 2 == 0 { a } else { b };
        assert!(!path.observe(Some(a), Some(responder), 2_000 + tick));
    }
    assert_eq!(path.alternates(Some(a), 2_020), vec![b]);
    assert!(
        path.alternates(Some(a), 2_020 + ROUTE_ALTERNATE_FRESH_MS + 1)
            .is_empty()
    );
}

#[test]
fn sustained_new_path_requires_hold_time_and_minimum_hits() {
    let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
    let mut path = HopPathState::default();
    assert!(path.observe(None, Some(a), 1_000));
    // Two hits 10 s apart (e.g. slow 10 s interval ECMP) must NOT promote.
    assert!(!path.observe(Some(a), Some(b), 1_100));
    assert!(!path.observe(Some(a), Some(b), 11_100));
    // Third consecutive hit >= 3 s after first promotes cleanly.
    assert!(path.observe(Some(a), Some(b), 21_100));
    assert!(!path.observe(Some(b), Some(b), 21_200));
    // Old primary keeps its real sighting time (1_000), still < 60 s old at 21_200.
    assert_eq!(path.alternates(Some(b), 21_200), vec![a]);
    // By 61_001 ms (60 s after 1_000), old primary naturally expires instead of
    // being artificially kept alive for 60 s after promotion.
    assert!(path.alternates(Some(b), 61_001).is_empty());
}

#[test]
fn timeouts_do_not_promote_a_single_stale_candidate() {
    let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
    let mut path = HopPathState::default();
    assert!(path.observe(None, Some(a), 1_000));
    assert!(!path.observe(Some(a), Some(b), 1_100));
    for tick in 0..10_u64 {
        assert!(!path.observe(Some(a), None, 1_200 + tick));
    }
    assert!(!path.observe(Some(a), Some(b), 1_300));
    assert!(path.observe(Some(a), Some(b), 4_200));
}

#[test]
fn changing_challengers_do_not_promote() {
    let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
    let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
    let c = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12));
    let mut path = HopPathState::default();
    assert!(path.observe(None, Some(a), 1_000));
    for (tick, address) in [(1_100, b), (2_100, c), (3_100, b), (4_100, c), (5_100, b)] {
        assert!(!path.observe(Some(a), Some(address), tick));
    }
}

#[test]
fn demo_frames_are_deterministic_and_include_a_route_change() {
    let (mask_a, outcomes_a) = demo_frame(11, 10, 12);
    let (mask_b, outcomes_b) = demo_frame(11, 10, 12);
    assert_eq!(mask_a, mask_b);
    assert_eq!(outcomes_a, outcomes_b);
    assert_eq!(mask_a, (1_u64 << 12) - 1);
    assert_eq!(
        outcomes_a[11].map(|outcome| outcome.status),
        Some(ProbeStatus::Reply)
    );
    let before = demo_address(7, 239, 12);
    let after = demo_address(7, 240, 12);
    assert_ne!(before, after);
}
