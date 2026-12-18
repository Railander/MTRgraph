//! Non-blocking monitor startup for GUI tabs.
//!
//! Opening a live tab can require creating up to 64 ICMP endpoints and worker
//! threads. [`DeferredSource`] starts the real monitor on one named background
//! thread and presents a resolving snapshot until it is ready. Once published,
//! the underlying source lives in a lock-free [`OnceLock`] so polling
//! `generation()`, `snapshot()`, and `view()` takes zero locks or `Arc` clones.

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use crate::config::{
    IpVersion, MonitorConfig, validate_dscp, validate_interval_ms, validate_packet_size,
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
            started_unix_ms: wall_ms(),
        }
    }
}

/// Settings mutated by the UI before the background starter publishes the
/// underlying monitor. Guarded by `DeferredSource::pending` so publication and
/// concurrent UI mutations are strictly linearized with zero lost or reordered
/// updates.
#[derive(Default)]
struct PendingSettings {
    paused: Option<bool>,
    interval_ms: Option<u64>,
    packet_size: Option<u16>,
    dscp: Option<u8>,
    ip_version: Option<IpVersion>,
}

/// A monitor source that becomes available after a background start.
pub struct DeferredSource {
    info: DeferredInfo,
    lang: Lang,
    /// Set once by the starter thread: `Ok(source)` or `Err(message)`.
    published: OnceLock<Result<Arc<dyn MonitorSource>, String>>,
    pending: Mutex<PendingSettings>,
    stop_requested: AtomicBool,
    starter: Mutex<Option<JoinHandle<()>>>,
}

impl DeferredSource {
    /// Start a live monitor in the background.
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
            published: OnceLock::new(),
            pending: Mutex::new(PendingSettings::default()),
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

        // Hold `pending` while applying queued UI changes and publishing to
        // `OnceLock`, guaranteeing no concurrent `set_*` call can be reordered
        // ahead of a stale pending value.
        let mut pending = lock_recover(&self.pending);
        if let Some(paused) = pending.paused.take() {
            source.set_paused(paused);
        }
        if let Some(interval_ms) = pending.interval_ms.take() {
            let _ = source.set_interval(interval_ms);
        }
        if let Some(size) = pending.packet_size.take() {
            let _ = source.set_packet_size(size);
        }
        if let Some(dscp) = pending.dscp.take() {
            let _ = source.set_dscp(dscp);
        }
        if let Some(ip_version) = pending.ip_version.take() {
            source.set_ip_version(ip_version);
        }
        let _ = self.published.set(Ok(source));
    }

    fn publish_error(&self, message: String) {
        let _guard = lock_recover(&self.pending);
        let _ = self.published.set(Err(message));
    }

    #[inline]
    fn ready_source(&self) -> Option<&Arc<dyn MonitorSource>> {
        self.published.get().and_then(|res| res.as_ref().ok())
    }

    fn apply_or_queue<R>(
        &self,
        apply_live: impl FnOnce(&dyn MonitorSource) -> R,
        queue_pending: impl FnOnce(&mut PendingSettings) -> R,
    ) -> R {
        if let Some(source) = self.ready_source() {
            return apply_live(source.as_ref());
        }
        let mut pending = lock_recover(&self.pending);
        if let Some(source) = self.ready_source() {
            drop(pending);
            return apply_live(source.as_ref());
        }
        queue_pending(&mut pending)
    }

    fn placeholder_snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::empty();
        snapshot.target.clone_from(&self.info.target);
        {
            let pending = lock_recover(&self.pending);
            snapshot.interval_ms = pending.interval_ms.unwrap_or(self.info.interval_ms);
            snapshot.packet_size = pending.packet_size.unwrap_or(self.info.packet_size);
            snapshot.dscp = pending.dscp.unwrap_or(self.info.dscp);
            snapshot.ip_version = pending.ip_version.unwrap_or(self.info.ip_version);
        }
        snapshot.max_hops = self.info.max_hops;
        snapshot.started_unix_ms = self.info.started_unix_ms;
        snapshot.now_unix_ms = wall_ms().max(self.info.started_unix_ms);
        snapshot.generation = self.generation();
        if let Some(Err(error)) = self.published.get() {
            snapshot.state = RunState::Stopped;
            snapshot.resolution_error = Some(error.clone());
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
        match self.ready_source() {
            Some(source) => {
                let mut snapshot = source.snapshot();
                snapshot.generation = 1_u64.saturating_add(snapshot.generation);
                snapshot
            }
            None => self.placeholder_snapshot(),
        }
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        match self.ready_source() {
            Some(source) => source.view(t0_ms, t1_ms, width),
            None => ViewData::empty(t0_ms, t1_ms, width),
        }
    }

    fn view_reusing(&self, previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        match self.ready_source() {
            Some(source) => source.view_reusing(previous, t0_ms, t1_ms, width),
            None => ViewData::empty(t0_ms, t1_ms, width),
        }
    }

    fn generation(&self) -> u64 {
        match self.published.get() {
            None => 0,
            Some(Ok(source)) => 1_u64.saturating_add(source.generation()),
            Some(Err(_)) => 1,
        }
    }

    fn set_paused(&self, paused: bool) {
        self.apply_or_queue(
            |source| source.set_paused(paused),
            |pending| pending.paused = Some(paused),
        );
    }

    fn set_interval(&self, interval_ms: u64) -> Result<(), String> {
        validate_interval_ms(interval_ms)?;
        self.apply_or_queue(
            |source| source.set_interval(interval_ms),
            |pending| {
                pending.interval_ms = Some(interval_ms);
                Ok(())
            },
        )
    }

    fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Option<Vec<WindowHopStats>> {
        self.ready_source()
            .and_then(|source| source.window_stats(t0_ms, t1_ms))
    }

    fn set_packet_size(&self, packet_size: u16) -> Result<(), String> {
        validate_packet_size(packet_size)?;
        self.apply_or_queue(
            |source| source.set_packet_size(packet_size),
            |pending| {
                pending.packet_size = Some(packet_size);
                Ok(())
            },
        )
    }

    fn set_dscp(&self, dscp: u8) -> Result<(), String> {
        validate_dscp(dscp)?;
        self.apply_or_queue(
            |source| source.set_dscp(dscp),
            |pending| {
                pending.dscp = Some(dscp);
                Ok(())
            },
        )
    }

    fn set_ip_version(&self, ip_version: IpVersion) {
        self.apply_or_queue(
            |source| source.set_ip_version(ip_version),
            |pending| pending.ip_version = Some(ip_version),
        );
    }

    fn stop(&self) {
        if self.stop_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let stopped_early = if let Some(source) = self.ready_source() {
            source.stop();
            true
        } else {
            false
        };
        if let Some(starter) = lock_recover(&self.starter).take() {
            let _ = starter.join();
        }
        if !stopped_early {
            if let Some(source) = self.ready_source() {
                source.stop();
            }
        }
    }
}

impl Drop for DeferredSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU64};
    use std::time::{Duration, Instant};

    struct StaticSource {
        snapshot: Snapshot,
        generation: AtomicU64,
        paused: AtomicBool,
        stopped: AtomicBool,
        interval_ms: AtomicU64,
        packet_size: AtomicU16,
        dscp: AtomicU8,
        ip_version: AtomicU8,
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
                packet_size: AtomicU16::new(crate::config::DEFAULT_PACKET_SIZE),
                dscp: AtomicU8::new(crate::config::DEFAULT_DSCP),
                ip_version: AtomicU8::new(crate::resolve::encode_ip_version(IpVersion::Auto)),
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
            snapshot.packet_size = self.packet_size.load(Ordering::Relaxed);
            snapshot.dscp = self.dscp.load(Ordering::Relaxed);
            snapshot.ip_version =
                crate::resolve::decode_ip_version(self.ip_version.load(Ordering::Relaxed));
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

        fn set_packet_size(&self, packet_size: u16) -> Result<(), String> {
            self.packet_size.store(packet_size, Ordering::Relaxed);
            Ok(())
        }

        fn set_dscp(&self, dscp: u8) -> Result<(), String> {
            self.dscp.store(dscp, Ordering::Relaxed);
            Ok(())
        }

        fn set_ip_version(&self, ip_version: IpVersion) {
            self.ip_version.store(
                crate::resolve::encode_ip_version(ip_version),
                Ordering::Relaxed,
            );
        }

        fn window_stats(&self, _t0_ms: u64, _t1_ms: u64) -> Option<Vec<WindowHopStats>> {
            Some(vec![WindowHopStats {
                ttl: 1,
                sent: 5,
                recv: 5,
                ..WindowHopStats::default()
            }])
        }

        fn stop(&self) {
            self.stopped.store(true, Ordering::Relaxed);
            self.stops.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn info(target: &str) -> DeferredInfo {
        DeferredInfo {
            target: target.to_string(),
            interval_ms: 1000,
            max_hops: 30,
            packet_size: crate::config::DEFAULT_PACKET_SIZE,
            dscp: crate::config::DEFAULT_DSCP,
            ip_version: IpVersion::Auto,
            started_unix_ms: 1_000,
        }
    }

    fn wait_ready(source: &DeferredSource) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while source.published.get().is_none() {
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
        assert!(started.elapsed() < Duration::from_millis(60));
        assert_eq!(snapshot.state, RunState::Resolving);
        assert_eq!(snapshot.target, "slow.example");
        assert_eq!(deferred.generation(), 0);
        assert!(deferred.window_stats(0, 1000).is_none());

        wait_ready(&deferred);
        assert_eq!(deferred.snapshot().state, RunState::Live);
        assert_eq!(deferred.generation(), 8);
        assert_eq!(deferred.window_stats(0, 1000).map(|v| v.len()), Some(1));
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
        assert!(deferred.set_packet_size(512).is_ok());
        assert!(deferred.set_packet_size(8).is_err());
        assert!(deferred.set_dscp(46).is_ok());
        assert!(deferred.set_dscp(64).is_err());
        deferred.set_ip_version(IpVersion::V6);
        deferred.set_paused(true);

        wait_ready(&deferred);
        let snapshot = deferred.snapshot();
        assert_eq!(snapshot.state, RunState::Paused);
        assert_eq!(snapshot.interval_ms, 250);
        assert_eq!(snapshot.packet_size, 512);
        assert_eq!(snapshot.dscp, 46);
        assert_eq!(snapshot.ip_version, IpVersion::V6);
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
        started_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("starter did not begin");
        deferred.stop();
        assert_eq!(stops.load(Ordering::Relaxed), 1);
        assert_eq!(deferred.snapshot().state, RunState::Stopped);
    }
}
