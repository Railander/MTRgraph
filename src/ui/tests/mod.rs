use super::*;
use crate::model::{RunState, Snapshot, ViewData};

mod input_clipboard;
mod layout;
mod perf;
mod settings_overlays;
mod state_persistence;
mod tabs;
mod view_zoom;

struct StaticSource {
    snapshot: Snapshot,
}

impl MonitorSource for StaticSource {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        0
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

/// Mutable source used by the frozen-view and refresh-parity tests.
struct MutableViewSource {
    snapshot: std::sync::Mutex<Snapshot>,
    generation: std::sync::atomic::AtomicU64,
    views: std::sync::atomic::AtomicU64,
}

impl MutableViewSource {
    fn new(snapshot: Snapshot) -> Self {
        Self {
            snapshot: std::sync::Mutex::new(snapshot),
            generation: std::sync::atomic::AtomicU64::new(0),
            views: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn set_snapshot(&self, snapshot: Snapshot) {
        *crate::util::lock_recover(&self.snapshot) = snapshot;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn set_now(&self, now_unix_ms: u64) {
        crate::util::lock_recover(&self.snapshot).now_unix_ms = now_unix_ms;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn view_calls(&self) -> u64 {
        self.views.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl MonitorSource for MutableViewSource {
    fn snapshot(&self) -> Snapshot {
        crate::util::lock_recover(&self.snapshot).clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        self.views
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

fn app_with_target(target: &str) -> UiApp {
    let mut snapshot = Snapshot::empty();
    snapshot.target = target.to_string();
    UiApp::new(Arc::new(StaticSource { snapshot }), UiOptions::default())
}

struct StateTestDir(PathBuf);

impl StateTestDir {
    fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "mtrg-ui-state-{label}-{}-{serial}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("create state test directory");
        Self(directory)
    }

    fn file(&self) -> PathBuf {
        self.0.join(crate::state::FILE_NAME)
    }
}

impl Drop for StateTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn source(target: &str) -> Arc<dyn MonitorSource> {
    let mut snapshot = Snapshot::empty();
    snapshot.target = target.to_string();
    Arc::new(StaticSource { snapshot })
}

fn snapshot_with_hops(count: usize) -> Snapshot {
    let mut snapshot = Snapshot::empty();
    snapshot.target = "example.com".to_string();
    snapshot.state = RunState::Live;
    snapshot.started_unix_ms = 1_000;
    snapshot.now_unix_ms = 10_000;
    snapshot.route_len = count as u8;
    for ttl in 1..=count {
        let mut hop = crate::model::HopSnapshot::empty(ttl as u8);
        hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 0, 2, ttl as u8,
        )));
        snapshot.hops.push(hop);
    }
    snapshot
}

struct CountingSource {
    snapshot: Snapshot,
    generation: std::sync::atomic::AtomicU64,
    stops: Arc<std::sync::atomic::AtomicU64>,
    stop_delay: Duration,
}

impl MonitorSource for CountingSource {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        ViewData::empty(t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {
        if !self.stop_delay.is_zero() {
            std::thread::sleep(self.stop_delay);
        }
        self.stops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

fn counting_factory(fail: bool) -> (HostFactory, Arc<std::sync::atomic::AtomicU64>) {
    counting_factory_with_delay(fail, Duration::ZERO)
}

fn counting_factory_with_delay(
    fail: bool,
    stop_delay: Duration,
) -> (HostFactory, Arc<std::sync::atomic::AtomicU64>) {
    let stops = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counter = Arc::clone(&stops);
    let factory: HostFactory = Arc::new(move |host: &str| {
        if fail && host.starts_with("fail") {
            return Err("no route to host".to_string());
        }
        let mut snapshot = Snapshot::empty();
        snapshot.target = host.to_string();
        snapshot.state = RunState::Live;
        snapshot.started_unix_ms = 1_000;
        snapshot.now_unix_ms = 10_000;
        let source: Arc<dyn MonitorSource> = Arc::new(CountingSource {
            snapshot,
            generation: std::sync::atomic::AtomicU64::new(0),
            stops: Arc::clone(&counter),
            stop_delay,
        });
        Ok(source)
    });
    (factory, stops)
}

fn type_host(app: &mut UiApp, host: &str) {
    for character in host.chars() {
        assert!(app.handle(UiEvent::Key {
            key: Key::Char(character)
        }));
    }
}

fn tab_targets(app: &UiApp) -> Vec<&str> {
    app.tabs
        .iter()
        .map(|tab| tab.snapshot.target.as_str())
        .collect()
}
