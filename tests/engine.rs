//! Engine behaviour: deterministic demo, live tick ingest, route changes,
//! pause/resume, history failure modes, and replay round-trips.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use mtrg::config::{DEFAULT_HISTORY_MAX_MB, MIB_BYTES, MonitorConfig};
use mtrg::engine::Monitor;
use mtrg::history::{BlockKind, HistoryMeta, HistoryReader, HistoryWriter, MAX_BLOCK_PAYLOAD};
use mtrg::model::{MonitorSource, Route, RunState, Tick};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mtrg-engine-test-{}-{tag}-{serial}",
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

fn config(history: Option<PathBuf>, no_save: bool, interval_ms: u64) -> MonitorConfig {
    MonitorConfig {
        target: "demo".to_string(),
        interval_ms,
        timeout_ms: 1000,
        max_hops: 30,
        packet_size: mtrg::config::DEFAULT_PACKET_SIZE,
        dscp: mtrg::config::DEFAULT_DSCP,
        ip_version: mtrg::config::IpVersion::Auto,
        retain_hours: 1,
        history_path: history,
        no_save,
        history_max_bytes: DEFAULT_HISTORY_MAX_MB * MIB_BYTES,
        no_rdns: true,
        demo: true,
    }
}

fn wait_for<F: FnMut() -> bool>(timeout: Duration, mut check: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    check()
}

#[test]
fn start_with_a_demo_configuration_uses_the_synthetic_transport() {
    let monitor = Monitor::start(config(None, true, 100)).expect("demo start");
    let snapshot = monitor.snapshot();
    assert_eq!(snapshot.transport, "DEMO");
    assert_eq!(snapshot.state, RunState::Live);
    assert_eq!(snapshot.active_hops, 12);
    assert_eq!(snapshot.hops.len(), 12);
    assert!(snapshot.ticks >= 600);
    assert_eq!(snapshot.history_path, None);
    monitor.stop();
}

#[test]
fn demo_prefills_data_and_continues_live() {
    let temp = TempDir::new("demo-live");
    let path = temp.0.join("demo.mtrg");
    let monitor = Monitor::demo(config(Some(path.clone()), false, 100), 42).expect("demo");
    let first = monitor.snapshot();
    assert_eq!(first.state, RunState::Live);
    assert_eq!(first.transport, "DEMO");
    assert_eq!(first.route_len, 12);
    assert_eq!(first.active_hops, 12);
    assert_eq!(first.hops.len(), 12);
    assert!(first.ticks >= 600, "only {} prefilled ticks", first.ticks);
    assert!(first.span >= 59_000, "span {} ms", first.span);
    assert_eq!(first.history_path.as_deref(), Some(path.as_path()));
    assert!(first.history_bytes >= 128);
    assert_eq!(first.history_error, None);
    assert!(first.generation > 0);
    assert!(first.recent_loss_pct > 0.0 && first.recent_loss_pct <= 100.0);

    for (index, hop) in first.hops.iter().enumerate() {
        assert_eq!(hop.ttl, index as u8 + 1);
        assert!(hop.sent > 0);
        assert!(hop.loss_pct >= 0.0 && hop.loss_pct <= 100.0);
    }

    let view = monitor.view(
        first.now_unix_ms.saturating_sub(first.span),
        first.now_unix_ms.saturating_add(1),
        800,
    );
    assert_eq!(view.width, 800);
    assert_eq!(view.lanes.len(), 12);
    assert!(view.y_max_ms >= 10);
    assert!(view.lanes.iter().flatten().any(|bucket| bucket.replies > 0));
    assert!(view.lanes.iter().flatten().any(|bucket| bucket.is_loss()));

    thread::sleep(Duration::from_millis(250));
    let second = monitor.snapshot();
    assert!(second.ticks > first.ticks);
    assert!(second.now_unix_ms >= first.now_unix_ms);
    assert!(second.generation > first.generation);
    assert_eq!(second.state, RunState::Live);

    monitor.stop();
    assert_eq!(monitor.snapshot().state, RunState::Stopped);
}

#[test]
fn demo_route_change_loss_bursts_and_pause_resume() {
    let monitor = Monitor::demo(config(None, true, 100), 7).expect("demo");
    let snapshot = monitor.snapshot();
    let change = snapshot
        .route_events
        .iter()
        .find(|event| {
            event.ttl == 7 && event.old.is_some() && event.new.is_some() && event.old != event.new
        })
        .expect("demo route change");
    assert_eq!(change.old, Some("10.7.0.7".parse().expect("literal")));
    assert_eq!(change.new, Some("10.8.0.7".parse().expect("literal")));
    assert!(snapshot.hops[6].route_changes >= 1);
    assert!(snapshot.hops.iter().any(|hop| hop.loss_pct > 0.0));

    monitor.set_paused(true);
    thread::sleep(Duration::from_millis(60));
    let paused = monitor.snapshot();
    assert_eq!(paused.state, RunState::Paused);
    let ticks = paused.ticks;
    thread::sleep(Duration::from_millis(250));
    assert!(monitor.snapshot().ticks <= ticks + 1);

    monitor.set_paused(false);
    thread::sleep(Duration::from_millis(300));
    assert!(monitor.snapshot().ticks > ticks);
    assert_eq!(monitor.snapshot().state, RunState::Live);
    monitor.stop();
}

#[test]
fn interval_changes_apply_on_the_next_tick_and_validate_bounds() {
    let monitor = Monitor::demo(config(None, true, 100), 3).expect("demo");
    assert!(monitor.set_interval(99).is_err());
    assert!(monitor.set_interval(10_001).is_err());
    monitor.set_interval(500).expect("valid interval");
    assert!(
        wait_for(Duration::from_secs(2), || monitor.snapshot().interval_ms
            == 500),
        "interval never became 500 ms"
    );
    let snapshot = monitor.snapshot();
    assert_eq!(snapshot.interval_ms, 500);
    monitor.stop();
}

#[test]
fn interval_changes_and_route_blocks_are_recorded() {
    let temp = TempDir::new("interval-history");
    let path = temp.0.join("interval.mtrg");
    let monitor = Monitor::demo(config(Some(path.clone()), false, 100), 29).expect("demo");
    monitor.set_interval(500).expect("valid interval");
    assert!(
        wait_for(Duration::from_secs(2), || monitor.snapshot().interval_ms
            == 500),
        "interval was not applied"
    );
    thread::sleep(Duration::from_millis(200));
    monitor.stop();

    let mut reader = HistoryReader::open(&path).expect("reader");
    let loaded = reader.load(1).expect("load");
    assert!(loaded.events.iter().any(|event| matches!(
        event,
        mtrg::history::HistoryEvent::Interval {
            interval_ms: 500,
            ..
        }
    )));
    let route_blocks = loaded
        .events
        .iter()
        .filter(|event| matches!(event, mtrg::history::HistoryEvent::Route { .. }))
        .count();
    assert!(route_blocks >= 2, "only {route_blocks} route blocks");
}

#[test]
fn long_targets_are_bounded_in_history_metadata() {
    let temp = TempDir::new("long-target");
    let path = temp.0.join("long.mtrg");
    let mut cfg = config(Some(path.clone()), false, 100);
    cfg.target = "a".repeat(120);
    let monitor = Monitor::demo(cfg, 31).expect("demo");
    assert_eq!(monitor.snapshot().target.len(), 120);
    monitor.stop();
    let reader = HistoryReader::open(&path).expect("reader");
    assert_eq!(reader.meta().target.len(), 63);
}

#[test]
fn history_cap_stops_recording_but_keeps_monitoring() {
    let temp = TempDir::new("cap");
    let path = temp.0.join("cap.mtrg");
    let mut cfg = config(Some(path.clone()), false, 100);
    cfg.history_max_bytes = 300;
    let monitor = Monitor::demo(cfg, 1).expect("demo");
    assert!(
        wait_for(Duration::from_secs(3), || monitor
            .snapshot()
            .history_error
            .as_deref()
            .is_some_and(|error| error.contains("cap"))),
        "history cap error was not surfaced: {:?}",
        monitor.snapshot().history_error
    );
    let snapshot = monitor.snapshot();
    assert!(snapshot.ticks >= 600);
    assert_eq!(snapshot.history_path.as_deref(), Some(path.as_path()));
    monitor.stop();

    let mut reader = HistoryReader::open(&path).expect("reader");
    let loaded = reader.load(1).expect("load");
    assert!(loaded.meta.demo);
    assert_eq!(loaded.truncated_at, None);
    assert!(loaded.ticks.len() < 600);
    assert!(path.metadata().expect("metadata").len() <= 300 + 16);
}

#[test]
fn history_creation_failure_degrades_to_memory_only() {
    let temp = TempDir::new("failure");
    let path = temp.0.join("missing").join("session.mtrg");
    let mut cfg = config(Some(path), false, 100);
    cfg.history_max_bytes = 16 * MIB_BYTES;
    let monitor = Monitor::demo(cfg, 2).expect("demo should still start");
    let snapshot = monitor.snapshot();
    assert!(snapshot.ticks >= 600);
    assert!(snapshot.history_path.is_none());
    assert!(
        snapshot
            .history_error
            .as_deref()
            .is_some_and(|error| error.contains("cannot create history file"))
    );
    monitor.stop();
}

#[test]
fn no_save_keeps_everything_in_memory() {
    let monitor = Monitor::demo(config(None, true, 100), 5).expect("demo");
    let snapshot = monitor.snapshot();
    assert_eq!(snapshot.history_path, None);
    assert_eq!(snapshot.history_bytes, 0);
    assert_eq!(snapshot.history_error, None);
    assert!(snapshot.ticks >= 600);
    monitor.stop();
}

#[test]
fn default_recording_is_memory_only_and_explicit_history_is_opt_in() {
    let temp = TempDir::new("memory-only");
    let state_home = temp.0.join("state");

    // A default (no --history) headless demo must not resolve or create the
    // per-user state directory, and the header must say so.
    let output = Command::new(env!("CARGO_BIN_EXE_mtrg"))
        .args(["--demo", "--headless", "--duration-secs", "1"])
        .env("XDG_STATE_HOME", &state_home)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("run the mtrg binary");
    assert!(
        output.status.success(),
        "headless demo failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("history=not recording"),
        "headless header did not report memory-only history: {stdout}"
    );
    assert!(
        !state_home.exists(),
        "default recording created a state directory"
    );

    // The engine path is shared by live and demo modes: no explicit path means
    // no history writer, no file, and no history error.
    let monitor = Monitor::demo(config(None, false, 100), 17).expect("demo");
    let snapshot = monitor.snapshot();
    assert_eq!(snapshot.history_path, None);
    assert_eq!(snapshot.history_bytes, 0);
    assert_eq!(snapshot.history_error, None);
    assert!(snapshot.ticks >= 600);
    monitor.stop();
    assert!(!state_home.exists(), "monitor created a state directory");

    // An explicit --history path still records exactly as before.
    let path = temp.0.join("explicit.mtrg");
    let explicit = Monitor::demo(config(Some(path.clone()), false, 100), 17).expect("demo");
    let snapshot = explicit.snapshot();
    assert_eq!(snapshot.history_path.as_deref(), Some(path.as_path()));
    assert!(snapshot.history_bytes >= 128);
    assert_eq!(snapshot.history_error, None);
    explicit.stop();
    assert!(path.is_file(), "explicit history file was not created");
}

#[test]
fn replay_round_trip() {
    let temp = TempDir::new("replay");
    let path = temp.0.join("session.mtrg");
    let demo = Monitor::demo(config(Some(path.clone()), false, 100), 11).expect("demo");
    thread::sleep(Duration::from_millis(300));
    let before = demo.snapshot();
    demo.stop();
    demo.stop();
    let after = demo.snapshot();
    assert_eq!(after.state, RunState::Stopped);
    assert!(after.ticks >= before.ticks);
    assert_eq!(after.route_len, 12);
    assert!(path.metadata().expect("metadata").len() > 128);

    let replay = Monitor::replay(&path, 1).expect("replay");
    let snapshot = replay.snapshot();
    assert_eq!(snapshot.state, RunState::Replay);
    assert!(replay.is_replay());
    assert_eq!(snapshot.ticks, after.ticks);
    assert_eq!(snapshot.route_len, 12);
    assert_eq!(snapshot.active_hops, 12);
    assert_eq!(snapshot.hops.len(), 12);
    assert_eq!(snapshot.history_path.as_deref(), Some(path.as_path()));
    assert!(snapshot.history_bytes > 128);
    assert_eq!(snapshot.history_error, None);
    assert_eq!(snapshot.transport, "REPLAY");
    assert_eq!(snapshot.interval_ms, 100);
    assert!(snapshot.hops.iter().any(|hop| hop.sent > 0));
    assert!(
        snapshot
            .route_events
            .iter()
            .any(|event| event.ttl == 7 && event.old != event.new)
    );

    let view = replay.view(
        snapshot.now_unix_ms.saturating_sub(snapshot.span),
        snapshot.now_unix_ms.saturating_add(1),
        400,
    );
    assert_eq!(view.lanes.len(), 12);
    assert!(view.lanes.iter().flatten().any(|bucket| bucket.replies > 0));

    assert!(replay.set_interval(500).is_err());
    replay.set_paused(true);
    assert_eq!(replay.snapshot().state, RunState::Replay);
    replay.stop();
    assert_eq!(replay.snapshot().state, RunState::Replay);
}

#[test]
fn replay_uses_last_route_length_for_current_lanes() {
    let temp = TempDir::new("replay-lanes");
    let path = temp.0.join("lanes.mtrg");
    let start = 1_700_000_000_000_u64;
    let target: std::net::IpAddr = "192.0.2.99".parse().expect("literal");
    let max_hops = 30_u8;
    let mask = (1_u64 << max_hops) - 1;
    let mut writer = HistoryWriter::create(
        &path,
        &HistoryMeta::new(max_hops, false, 1000, start, "192.0.2.99"),
    )
    .expect("writer");

    // The trace probes all 30 hops before the target is discovered.
    for index in 0..3_u64 {
        let mut tick = Tick {
            unix_ms: start + index * 1000,
            active_mask: mask,
            ..Tick::default()
        };
        for (slot, rtt) in tick
            .rtt_tenths
            .iter_mut()
            .enumerate()
            .take(usize::from(max_hops))
        {
            *rtt = slot as u16 + 1;
        }
        writer.write_tick(&tick).expect("pre-discovery tick");
    }
    let mut route = Route::default();
    route.set(1, Some(target));
    writer
        .write_route(start + 3000, 1, &route)
        .expect("route shrink");
    // The discovery tick can still carry the old 30-hop mask.
    let mut discovery_tick = Tick {
        unix_ms: start + 3000,
        active_mask: mask,
        ..Tick::default()
    };
    discovery_tick.set_rtt(1, Some(5));
    writer.write_tick(&discovery_tick).expect("discovery tick");
    writer.finish(start + 4000).expect("finish");
    drop(writer);

    let replay = Monitor::replay(&path, 24).expect("replay");
    let snapshot = replay.snapshot();
    assert_eq!(snapshot.state, RunState::Replay);
    assert_eq!(snapshot.route_len, 1);
    assert_eq!(snapshot.active_hops, 1);
    assert_eq!(snapshot.hops.len(), 1);
    assert_eq!(snapshot.hops[0].ttl, 1);
    assert_eq!(snapshot.hops[0].addr, Some(target));

    // Historical masks remain available to the graph aggregation.
    let view = replay.view(start, start + 4001, 100);
    assert_eq!(view.lanes.len(), 30);
    assert!(view.lanes[0].iter().any(|bucket| bucket.replies > 0));
    replay.stop();
}

#[test]
fn replay_clamps_retention_to_the_documented_range() {
    let temp = TempDir::new("replay-retain");
    let path = temp.0.join("two-hours.mtrg");
    let start = 1_700_000_000_000_u64;
    let mut writer =
        HistoryWriter::create(&path, &HistoryMeta::new(1, false, 1000, start, "192.0.2.7"))
            .expect("writer");
    for index in 0..7_200_u64 {
        let mut tick = Tick {
            unix_ms: start + index * 1000,
            active_mask: 1,
            ..Tick::default()
        };
        tick.set_rtt(1, Some(5));
        writer.write_tick(&tick).expect("tick");
    }
    writer.finish(start + 7_200_000).expect("finish");
    drop(writer);

    // Zero is outside the CLI range; the loader and the packed ring must still
    // agree on a one-hour window instead of loading everything and then
    // trimming only the graph.
    let replay = Monitor::replay(&path, 0).expect("replay");
    let snapshot = replay.snapshot();
    assert_eq!(snapshot.state, RunState::Replay);
    assert!(
        (3_600..=3_601).contains(&snapshot.ticks),
        "retention 0 loaded {} ticks",
        snapshot.ticks
    );
    assert!(
        snapshot.span <= 3_600_000,
        "retention 0 span was {} ms",
        snapshot.span
    );
    replay.stop();
}

#[test]
fn replay_tolerates_a_truncated_tail() {
    let temp = TempDir::new("truncated");
    let path = temp.0.join("session.mtrg");
    let demo = Monitor::demo(config(Some(path.clone()), false, 100), 13).expect("demo");
    demo.stop();
    let bytes = fs::read(&path).expect("read");
    let truncated = temp.0.join("truncated.mtrg");
    fs::write(&truncated, &bytes[..bytes.len() - 20]).expect("write truncated");

    let replay = Monitor::replay(&truncated, 1).expect("truncated replay");
    let snapshot = replay.snapshot();
    assert_eq!(snapshot.state, RunState::Replay);
    assert!(snapshot.ticks > 0);
    assert!(
        snapshot
            .history_error
            .as_deref()
            .is_some_and(|error| error.contains("truncated"))
    );
    replay.stop();
}

#[test]
fn replay_rejects_missing_or_invalid_files() {
    let temp = TempDir::new("invalid");
    let missing = temp.0.join("missing.mtrg");
    assert!(Monitor::replay(&missing, 1).is_err());

    let invalid = temp.0.join("invalid.mtrg");
    fs::write(&invalid, b"not an mtrg file at all").expect("write");
    assert!(Monitor::replay(&invalid, 1).is_err());
}

#[test]
fn snapshot_invariants_hold() {
    let monitor = Monitor::demo(config(None, true, 100), 17).expect("demo");
    let generation = monitor.generation();
    let snapshot = monitor.snapshot();
    assert!(snapshot.now_unix_ms >= snapshot.started_unix_ms);
    assert_eq!(snapshot.hops.len(), usize::from(snapshot.active_hops));
    assert!(snapshot.span <= snapshot.now_unix_ms - snapshot.started_unix_ms);
    assert!(snapshot.generation >= generation);
    assert!(snapshot.recent_loss_pct.is_finite());
    assert!(snapshot.recent_loss_pct >= 0.0 && snapshot.recent_loss_pct <= 100.0);
    for (index, hop) in snapshot.hops.iter().enumerate() {
        assert_eq!(hop.ttl, index as u8 + 1);
        assert!(hop.recv <= hop.sent);
        assert!(hop.loss_pct >= 0.0 && hop.loss_pct <= 100.0);
        if let (Some(min), Some(max)) = (hop.min_ms, hop.max_ms) {
            assert!(min <= max);
        }
        if let (Some(min), Some(max), Some(avg)) = (hop.min_ms, hop.max_ms, hop.avg_ms) {
            assert!(avg + 0.001 >= min);
            assert!(avg <= max + 0.001);
        }
    }
    assert!(
        snapshot
            .route_events
            .windows(2)
            .all(|pair| pair[0].unix_ms <= pair[1].unix_ms)
    );
    monitor.stop();
}

#[test]
fn monitor_source_trait_object_can_be_shared() {
    let monitor = Monitor::demo(config(None, true, 100), 19).expect("demo");
    let source: Arc<dyn MonitorSource> = Arc::clone(&monitor) as Arc<dyn MonitorSource>;
    assert!(source.snapshot().ticks >= 600);
    assert!(source.generation() > 0);
    assert_eq!(source.history_path(), None);
    source.stop();
}

#[test]
fn empty_ranges_produce_an_empty_view() {
    let monitor = Monitor::demo(config(None, true, 100), 23).expect("demo");
    let view = monitor.view(100, 100, 80);
    assert_eq!(view.t0_ms, 100);
    assert_eq!(view.t1_ms, 100);
    assert!(view.lanes.is_empty());
    assert_eq!(view.y_max_ms, 10);
    monitor.stop();
}

#[cfg(target_os = "linux")]
#[test]
fn live_engine_traces_loopback_when_network_tests_are_enabled() {
    if std::env::var("MTRG_NET_TESTS").as_deref() != Ok("1") {
        eprintln!("skipped: set MTRG_NET_TESTS=1 to run the live loopback trace");
        return;
    }
    let mut cfg = config(None, true, 200);
    cfg.target = "127.0.0.1".to_string();
    cfg.max_hops = 4;
    cfg.timeout_ms = 200;
    cfg.demo = false;
    let monitor = match Monitor::start(cfg) {
        Ok(monitor) => monitor,
        Err(error) => {
            eprintln!("skipped: cannot open a ping socket: {error}");
            return;
        }
    };
    let observed = wait_for(Duration::from_secs(4), || monitor.snapshot().ticks >= 1);
    if !observed {
        eprintln!("skipped: loopback probes did not complete in this environment");
        monitor.stop();
        return;
    }
    let snapshot = monitor.snapshot();
    assert_eq!(snapshot.state, RunState::Live);
    assert_eq!(
        snapshot.resolved,
        Some("127.0.0.1".parse().expect("literal"))
    );
    assert_eq!(snapshot.route_len, 1);
    assert_eq!(snapshot.active_hops, 1);
    assert_eq!(snapshot.hops.len(), 1);
    assert!(snapshot.hops[0].recv > 0);
    assert!(
        snapshot
            .route_events
            .iter()
            .any(|event| event.ttl == 1 && event.new == snapshot.resolved)
    );
    let before = snapshot.ticks;
    thread::sleep(Duration::from_millis(500));
    assert!(monitor.snapshot().ticks > before);
    monitor.set_interval(100).expect("valid interval");
    monitor.set_paused(true);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(monitor.snapshot().state, RunState::Paused);
    monitor.set_paused(false);
    monitor.stop();
    monitor.stop();
}

#[cfg(target_os = "linux")]
#[test]
fn live_history_and_replay_round_trip_when_network_tests_are_enabled() {
    if std::env::var("MTRG_NET_TESTS").as_deref() != Ok("1") {
        eprintln!("skipped: set MTRG_NET_TESTS=1 to run the live history round-trip");
        return;
    }
    let temp = TempDir::new("live-history");
    let path = temp.0.join("live.mtrg");
    let mut cfg = config(Some(path.clone()), false, 200);
    cfg.target = "127.0.0.1".to_string();
    cfg.max_hops = 4;
    cfg.timeout_ms = 200;
    cfg.demo = false;
    let monitor = match Monitor::start(cfg) {
        Ok(monitor) => monitor,
        Err(error) => {
            eprintln!("skipped: cannot open a ping socket: {error}");
            return;
        }
    };
    if !wait_for(Duration::from_secs(4), || monitor.snapshot().ticks >= 3) {
        eprintln!("skipped: loopback probes did not complete in this environment");
        monitor.stop();
        return;
    }
    let live = monitor.snapshot();
    monitor.stop();
    assert_eq!(live.route_len, 1);
    assert_eq!(live.active_hops, 1);

    let mut reader = HistoryReader::open(&path).expect("reader");
    let loaded = reader.load(1).expect("load");
    assert!(loaded.ticks.len() >= 3);
    assert!(
        loaded
            .events
            .iter()
            .any(|event| matches!(event, mtrg::history::HistoryEvent::Route { .. }))
    );

    let replay = Monitor::replay(&path, 1).expect("replay");
    let snapshot = replay.snapshot();
    assert_eq!(snapshot.state, RunState::Replay);
    assert_eq!(snapshot.route_len, 1);
    assert_eq!(snapshot.active_hops, 1);
    assert_eq!(snapshot.hops.len(), 1);
    assert!(snapshot.hops[0].recv > 0);
    replay.stop();
}

#[test]
fn block_constants_are_stable_for_replay_tests() {
    // Keep the format module and this integration suite wired together.
    assert_eq!(BlockKind::End.as_u8(), 4);
    assert_eq!(MAX_BLOCK_PAYLOAD, 2048);
    let _ = Path::new("noop");
}
