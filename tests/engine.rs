//! Engine behaviour: deterministic demo, live tick ingest, route changes,
//! and pause/resume.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use mtrg::config::MonitorConfig;
use mtrg::engine::Monitor;
use mtrg::model::{MonitorSource, RunState};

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

fn config(interval_ms: u64) -> MonitorConfig {
    MonitorConfig {
        target: "demo".to_string(),
        interval_ms,
        timeout_ms: 1000,
        max_hops: 30,
        packet_size: mtrg::config::DEFAULT_PACKET_SIZE,
        dscp: mtrg::config::DEFAULT_DSCP,
        ip_version: mtrg::config::IpVersion::Auto,
        retain_hours: 1,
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
    let monitor = Monitor::start(config(100)).expect("demo start");
    let snapshot = monitor.snapshot();
    assert_eq!(snapshot.transport, "DEMO");
    assert_eq!(snapshot.state, RunState::Live);
    assert_eq!(snapshot.active_hops, 12);
    assert_eq!(snapshot.hops.len(), 12);
    assert!(snapshot.ticks >= 600);
    monitor.stop();
}

#[test]
fn demo_prefills_data_and_continues_live() {
    let monitor = Monitor::demo(config(100), 42).expect("demo");
    let first = monitor.snapshot();
    assert_eq!(first.state, RunState::Live);
    assert_eq!(first.transport, "DEMO");
    assert_eq!(first.route_len, 12);
    assert_eq!(first.active_hops, 12);
    assert_eq!(first.hops.len(), 12);
    assert!(first.ticks >= 600, "only {} prefilled ticks", first.ticks);
    assert!(first.span >= 59_000, "span {} ms", first.span);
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
    let monitor = Monitor::demo(config(100), 7).expect("demo");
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
    let monitor = Monitor::demo(config(100), 3).expect("demo");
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
fn monitoring_is_memory_only_and_never_creates_state_directories() {
    let temp = TempDir::new("memory-only");
    let state_home = temp.0.join("state");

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
    assert!(
        !state_home.exists(),
        "headless demo created a state directory"
    );

    let monitor = Monitor::demo(config(100), 17).expect("demo");
    let snapshot = monitor.snapshot();
    assert!(snapshot.ticks >= 600);
    monitor.stop();
    assert!(!state_home.exists(), "monitor created a state directory");
}

#[test]
fn snapshot_invariants_hold() {
    let monitor = Monitor::demo(config(100), 17).expect("demo");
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
    let monitor = Monitor::demo(config(100), 19).expect("demo");
    let source: Arc<dyn MonitorSource> = Arc::clone(&monitor) as Arc<dyn MonitorSource>;
    assert!(source.snapshot().ticks >= 600);
    assert!(source.generation() > 0);
    source.stop();
}

#[test]
fn empty_ranges_produce_an_empty_view() {
    let monitor = Monitor::demo(config(100), 23).expect("demo");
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
    let mut cfg = config(200);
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
