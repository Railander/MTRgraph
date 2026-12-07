//! Non-blocking monitor startup for GUI tabs.
//!
//! Opening a live tab can require creating up to 64 ICMP endpoints and worker
//! threads. Doing that on the UI thread delays the first frame and makes a new
//! tab feel sluggish. [`DeferredSource`] starts the real monitor on one named
//! background thread and presents a resolving snapshot until it is ready.
//!
//! Headless runs never use this wrapper: they must fail fast and report a
//! missing ping-socket permission before any status line is printed.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::config::{
    IpVersion, MAX_DSCP, MAX_INTERVAL_MS, MAX_PACKET_SIZE, MIN_INTERVAL_MS, MIN_PACKET_SIZE,
    MonitorConfig,
};
use crate::engine::Monitor;
use crate::i18n::{self, Lang};
use crate::model::{MonitorSource, RunState, Snapshot, ViewData, WindowHopStats};
use crate::util::{lock_recover, wall_ms};

/// Stack size for the monitor-start thread; the monitor spawns its own workers.
const STARTER_STACK_BYTES: usize = 256 * 1024;

/// Metadata needed to render a resolving tab before its monitor exists.
#[derive(Clone, Debug)]
struct DeferredInfo {
    target: String,
    interval_ms: u64,
    packet_size: u16,
    dscp: u8,
    ip_version: IpVersion,
    max_hops: u8,
    history_path: Option<PathBuf>,
    started_unix_ms: u64,
}

impl DeferredInfo {
    fn from_config(config: &MonitorConfig) -> Self {
        Self {
            target: config.target.clone(),
            interval_ms: config.interval_ms,
            packet_size: config.packet_size,
            dscp: config.dscp,
            ip_version: config.ip_version,
            max_hops: config.max_hops,
            history_path: config.history_path.clone(),
            started_unix_ms: wall_ms(),
        }
    }
}

/// The monitor once the background starter has produced it, or its error.
///
/// Pending pause/interval/probe requests live in the same lock so a UI change
/// made concurrently with publication can never be lost.
#[derive(Default)]
struct Ready {
    source: Option<Arc<dyn MonitorSource>>,
    error: Option<String>,
    pending_paused: Option<bool>,
    pending_interval: Option<u64>,
    pending_packet_size: Option<u16>,
    pending_dscp: Option<u8>,
    pending_ip_version: Option<IpVersion>,
}

/// A monitor source that becomes available after a background start.
pub struct DeferredSource {
    info: DeferredInfo,
    lang: Lang,
    ready: Mutex<Ready>,
    /// 0 while starting, 1 once a source or error is published.
    ready_generation: AtomicU64,
    stop_requested: AtomicBool,
    starter: Mutex<Option<JoinHandle<()>>>,
}

impl DeferredSource {
    /// Start a live monitor in the background.
    ///
    /// The caller gets a usable [`MonitorSource`] immediately. Endpoint and
    /// thread creation happen on the starter thread; a failure is surfaced in
    /// the tab's snapshot instead of failing tab creation.
    pub fn start_monitor(config: MonitorConfig, lang: Lang) -> Arc<Self> {
        Self::new(DeferredInfo::from_config(&config), lang, move || {
            Monitor::start(config).map(|monitor| monitor as Arc<dyn MonitorSource>)
        })
    }

    fn new(
        info: DeferredInfo,
        lang: Lang,
        factory: impl FnOnce() -> io::Result<Arc<dyn MonitorSource>> + Send + 'static,
    ) -> Arc<Self> {
        let source = Arc::new(Self {
            info,
            lang,
            ready: Mutex::new(Ready::default()),
            ready_generation: AtomicU64::new(0),
            stop_requested: AtomicBool::new(false),
            starter: Mutex::new(None),
        });
        let worker = Arc::clone(&source);
        if let Ok(handle) = thread::Builder::new()
            .name("mtrg-monitor-start".to_string())
            .stack_size(STARTER_STACK_BYTES)
            .spawn(move || worker.run_starter(factory))
        {
            *lock_recover(&source.starter) = Some(handle);
        } else {
            source.publish_error(i18n::DEFERRED_THREAD_FAILED.get(source.lang).to_string());
        }
        source
    }

    fn run_starter(
        &self,
        factory: impl FnOnce() -> io::Result<Arc<dyn MonitorSource>> + Send + 'static,
    ) {
        if self.stop_requested.load(Ordering::SeqCst) {
            self.publish_error(i18n::DEFERRED_STOPPED.get(self.lang).to_string());
            return;
        }
        let started = catch_unwind(AssertUnwindSafe(factory));
        let source = match started {
            Ok(Ok(source)) => source,
            Ok(Err(error)) => {
                self.publish_error(error.to_string());
                return;
            }
            Err(_) => {
                self.publish_error(i18n::DEFERRED_PANICKED.get(self.lang).to_string());
                return;
            }
        };

        let (
            pending_paused,
            pending_interval,
            pending_packet_size,
            pending_dscp,
            pending_ip_version,
        ) = {
            let mut ready = lock_recover(&self.ready);
            ready.source = Some(Arc::clone(&source));
            ready.error = None;
            (
                ready.pending_paused.take(),
                ready.pending_interval.take(),
                ready.pending_packet_size.take(),
                ready.pending_dscp.take(),
                ready.pending_ip_version.take(),
            )
        };
        if let Some(paused) = pending_paused {
            source.set_paused(paused);
        }
        if let Some(interval_ms) = pending_interval {
            let _ = source.set_interval(interval_ms);
        }
        if let Some(size) = pending_packet_size {
            let _ = source.set_packet_size(size);
        }
        if let Some(dscp) = pending_dscp {
            let _ = source.set_dscp(dscp);
        }
        if let Some(ip_version) = pending_ip_version {
            source.set_ip_version(ip_version);
        }
        // Publish after the source is visible so a reader that observes the
        // new generation cannot miss the monitor it belongs to.
        self.ready_generation.store(1, Ordering::SeqCst);
    }

    fn publish_error(&self, message: String) {
        {
            let mut ready = lock_recover(&self.ready);
            ready.source = None;
            ready.error = Some(message);
        }
        self.ready_generation.store(1, Ordering::SeqCst);
    }

    fn source(&self) -> Option<Arc<dyn MonitorSource>> {
        lock_recover(&self.ready).source.clone()
    }

    fn error(&self) -> Option<String> {
        lock_recover(&self.ready).error.clone()
    }

    fn placeholder_snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::empty();
        snapshot.target.clone_from(&self.info.target);
        let ready = lock_recover(&self.ready);
        snapshot.interval_ms = ready.pending_interval.unwrap_or(self.info.interval_ms);
        snapshot.packet_size = ready.pending_packet_size.unwrap_or(self.info.packet_size);
        snapshot.dscp = ready.pending_dscp.unwrap_or(self.info.dscp);
        snapshot.ip_version = ready.pending_ip_version.unwrap_or(self.info.ip_version);
        drop(ready);
        snapshot.max_hops = self.info.max_hops;
        snapshot.started_unix_ms = self.info.started_unix_ms;
        snapshot.now_unix_ms = wall_ms().max(self.info.started_unix_ms);
        snapshot.history_path.clone_from(&self.info.history_path);
        snapshot.generation = self.generation();
        if let Some(error) = self.error() {
            snapshot.state = RunState::Stopped;
            snapshot.resolution_error = Some(error);
        } else if self.stop_requested.load(Ordering::SeqCst) {
            snapshot.state = RunState::Stopped;
        } else {
            snapshot.state = RunState::Resolving;
        }
        snapshot
    }
}

impl MonitorSource for DeferredSource {
    fn snapshot(&self) -> Snapshot {
        match self.source() {
            Some(source) => {
                let mut snapshot = source.snapshot();
                snapshot.generation = 1_u64.saturating_add(snapshot.generation);
                snapshot
            }
            None => self.placeholder_snapshot(),
        }
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        match self.source() {
            Some(source) => source.view(t0_ms, t1_ms, width),
            None => ViewData::empty(t0_ms, t1_ms, width),
        }
    }

    fn view_reusing(&self, previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        match self.source() {
            Some(source) => source.view_reusing(previous, t0_ms, t1_ms, width),
            None => ViewData::empty(t0_ms, t1_ms, width),
        }
    }

    fn generation(&self) -> u64 {
        if self.ready_generation.load(Ordering::SeqCst) == 0 {
            return 0;
        }
        match self.source() {
            Some(source) => 1_u64.saturating_add(source.generation()),
            None => 1,
        }
    }

    fn set_paused(&self, paused: bool) {
        let published = {
            let mut ready = lock_recover(&self.ready);
            match &ready.source {
                Some(source) => Some(Arc::clone(source)),
                None => {
                    ready.pending_paused = Some(paused);
                    None
                }
            }
        };
        if let Some(source) = published {
            source.set_paused(paused);
        }
    }

    fn set_interval(&self, interval_ms: u64) -> Result<(), String> {
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms) {
            return Err(format!(
                "interval must be within {MIN_INTERVAL_MS}..={MAX_INTERVAL_MS} ms"
            ));
        }
        let published = {
            let mut ready = lock_recover(&self.ready);
            match &ready.source {
                Some(source) => Some(Arc::clone(source)),
                None => {
                    ready.pending_interval = Some(interval_ms);
                    None
                }
            }
        };
        match published {
            Some(source) => source.set_interval(interval_ms),
            None => Ok(()),
        }
    }

    fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Option<Vec<WindowHopStats>> {
        self.source()
            .and_then(|source| source.window_stats(t0_ms, t1_ms))
    }

    fn set_packet_size(&self, packet_size: u16) -> Result<(), String> {
        if !(MIN_PACKET_SIZE..=MAX_PACKET_SIZE).contains(&packet_size) {
            return Err(format!(
                "packet size must be within {MIN_PACKET_SIZE}..={MAX_PACKET_SIZE} B"
            ));
        }
        let published = {
            let mut ready = lock_recover(&self.ready);
            match &ready.source {
                Some(source) => Some(Arc::clone(source)),
                None => {
                    ready.pending_packet_size = Some(packet_size);
                    None
                }
            }
        };
        match published {
            Some(source) => source.set_packet_size(packet_size),
            None => Ok(()),
        }
    }

    fn set_dscp(&self, dscp: u8) -> Result<(), String> {
        if dscp > MAX_DSCP {
            return Err(format!("DSCP must be within 0..={MAX_DSCP}"));
        }
        let published = {
            let mut ready = lock_recover(&self.ready);
            match &ready.source {
                Some(source) => Some(Arc::clone(source)),
                None => {
                    ready.pending_dscp = Some(dscp);
                    None
                }
            }
        };
        match published {
            Some(source) => source.set_dscp(dscp),
            None => Ok(()),
        }
    }

    fn set_ip_version(&self, ip_version: IpVersion) {
        let published = {
            let mut ready = lock_recover(&self.ready);
            match &ready.source {
                Some(source) => Some(Arc::clone(source)),
                None => {
                    ready.pending_ip_version = Some(ip_version);
                    None
                }
            }
        };
        if let Some(source) = published {
            source.set_ip_version(ip_version);
        }
    }

    fn history_path(&self) -> Option<PathBuf> {
        match self.source() {
            Some(source) => source.history_path(),
            None => self.info.history_path.clone(),
        }
    }

    fn stop(&self) {
        if self.stop_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        // Stop a monitor that was already published, then wait for a starter
        // that is still running. A starter may publish between this first read
        // and the join, so re-check once the join proves no further publication
        // can happen. The initial source is only stopped once: the post-join
        // check runs only when there was nothing to stop before.
        let published = self.source();
        if let Some(source) = &published {
            source.stop();
        }
        let starter = lock_recover(&self.starter).take();
        if let Some(starter) = starter {
            let _ = starter.join();
        }
        if published.is_none() {
            if let Some(source) = self.source() {
                source.stop();
            }
        }
    }

    fn is_replay(&self) -> bool {
        false
    }
}

impl Drop for DeferredSource {
    fn drop(&mut self) {
        // A tab removed without an explicit stop must not leak a starting
        // monitor or its worker threads.
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    struct StaticSource {
        snapshot: Snapshot,
        generation: AtomicU64,
        paused: AtomicBool,
        stopped: AtomicBool,
        interval_ms: AtomicU64,
        stops: Arc<AtomicU64>,
    }

    impl StaticSource {
        fn new(target: &str, stops: Arc<AtomicU64>) -> Arc<Self> {
            let mut snapshot = Snapshot::empty();
            snapshot.target = target.to_string();
            snapshot.state = RunState::Live;
            snapshot.now_unix_ms = 10_000;
            Arc::new(Self {
                snapshot,
                generation: AtomicU64::new(7),
                paused: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                interval_ms: AtomicU64::new(1000),
                stops,
            })
        }
    }

    impl MonitorSource for StaticSource {
        fn snapshot(&self) -> Snapshot {
            let mut snapshot = self.snapshot.clone();
            snapshot.state = if self.stopped.load(Ordering::Relaxed) {
                RunState::Stopped
            } else if self.paused.load(Ordering::Relaxed) {
                RunState::Paused
            } else {
                RunState::Live
            };
            snapshot.interval_ms = self.interval_ms.load(Ordering::Relaxed);
            snapshot
        }

        fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
            ViewData::empty(t0_ms, t1_ms, width)
        }

        fn generation(&self) -> u64 {
            self.generation.load(Ordering::Relaxed)
        }

        fn set_paused(&self, paused: bool) {
            self.paused.store(paused, Ordering::Relaxed);
        }

        fn set_interval(&self, interval_ms: u64) -> Result<(), String> {
            self.interval_ms.store(interval_ms, Ordering::Relaxed);
            Ok(())
        }

        fn history_path(&self) -> Option<PathBuf> {
            None
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Relaxed);
            self.stops.fetch_add(1, Ordering::Relaxed);
        }

        fn is_replay(&self) -> bool {
            false
        }
    }

    fn info(target: &str) -> DeferredInfo {
        DeferredInfo {
            target: target.to_string(),
            interval_ms: 1000,
            max_hops: 30,
            packet_size: crate::config::DEFAULT_PACKET_SIZE,
            dscp: crate::config::DEFAULT_DSCP,
            ip_version: crate::config::IpVersion::Auto,
            history_path: None,
            started_unix_ms: 1_000,
        }
    }

    fn wait_ready(source: &DeferredSource) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while source.ready_generation.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "monitor did not become ready");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn snapshot_is_available_before_the_factory_finishes() {
        let stops = Arc::new(AtomicU64::new(0));
        let worker_stops = Arc::clone(&stops);
        let started = Instant::now();
        let deferred = DeferredSource::new(info("slow.example"), Lang::En, move || {
            thread::sleep(Duration::from_millis(80));
            Ok(StaticSource::new("slow.example", worker_stops) as Arc<dyn MonitorSource>)
        });
        let snapshot = deferred.snapshot();
        assert!(
            started.elapsed() < Duration::from_millis(60),
            "snapshot blocked on the factory"
        );
        assert_eq!(snapshot.state, RunState::Resolving);
        assert_eq!(snapshot.target, "slow.example");
        assert_eq!(deferred.generation(), 0);

        wait_ready(&deferred);
        assert_eq!(deferred.snapshot().state, RunState::Live);
        assert_eq!(deferred.generation(), 8);
        deferred.stop();
        assert_eq!(stops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_failed_start_is_surfaced_in_the_snapshot() {
        let deferred = DeferredSource::new(info("bad.example"), Lang::En, || {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "ping sockets are not permitted",
            ))
        });
        wait_ready(&deferred);
        let snapshot = deferred.snapshot();
        assert_eq!(snapshot.state, RunState::Stopped);
        assert!(
            snapshot
                .resolution_error
                .as_deref()
                .is_some_and(|error| error.contains("ping sockets"))
        );
    }

    #[test]
    fn pending_settings_are_applied_when_the_monitor_arrives() {
        let stops = Arc::new(AtomicU64::new(0));
        let worker_stops = Arc::clone(&stops);
        let deferred = DeferredSource::new(info("pending.example"), Lang::En, move || {
            thread::sleep(Duration::from_millis(30));
            Ok(StaticSource::new("pending.example", worker_stops) as Arc<dyn MonitorSource>)
        });
        assert!(deferred.set_interval(250).is_ok());
        assert!(deferred.set_interval(1).is_err());
        deferred.set_paused(true);
        wait_ready(&deferred);
        let snapshot = deferred.snapshot();
        assert_eq!(snapshot.state, RunState::Paused);
        assert_eq!(snapshot.interval_ms, 250);
        deferred.stop();
    }

    #[test]
    fn stop_before_ready_joins_the_starter_and_stops_the_late_monitor() {
        let stops = Arc::new(AtomicU64::new(0));
        let worker_stops = Arc::clone(&stops);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let deferred = DeferredSource::new(info("late.example"), Lang::En, move || {
            let _ = started_tx.send(());
            thread::sleep(Duration::from_millis(40));
            Ok(StaticSource::new("late.example", worker_stops) as Arc<dyn MonitorSource>)
        });
        // Wait until the factory is actually running; a stop before it starts
        // legitimately skips monitor creation entirely.
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("starter did not begin");
        deferred.stop();
        assert_eq!(stops.load(Ordering::Relaxed), 1);
        assert_eq!(deferred.snapshot().state, RunState::Stopped);
    }
}
