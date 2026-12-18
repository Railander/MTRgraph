//! The monitor engine: scheduler, targeted-wakeup hop workers, collector, and
//! deterministic demo source.

mod demo;
mod live;
mod path;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::io::{self, Write as _};
use std::net::IpAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use crate::config::{
    IpVersion, MAX_HOPS, MAX_INTERVAL_MS, MAX_TARGET_LEN, MIN_INTERVAL_MS, MonitorConfig,
    ROUTE_EXPAND_EXTRA, ROUTE_EXPAND_TICKS, ROUTE_REACQUIRE_TICKS, clamp_retain_hours,
    validate_dscp, validate_interval_ms, validate_packet_size,
};
use crate::model::{
    HopSnapshot, MonitorSource, NO_REPLY, Route, RouteEvent, RunState, Snapshot, Tick, ViewData,
    WindowHopStats, hop_mask,
};
use crate::probe::{self, Probe, ProbeOutcome, ProbeStatus};
use crate::resolve::{
    AsnResolver, PtrResolver, ResolverStop, TargetResolution, check_literal_family,
    decode_ip_version, encode_ip_version, start_target_resolver,
};
use crate::stats::HopStats;
use crate::timeline::Timeline;
use crate::util::{is_disallowed_target_char, lock_recover, read_recover, wall_ms, write_recover};

use demo::{DEMO_HOPS, DEMO_PREFILL_MS, DEMO_PREFILL_TICKS, DEMO_TARGET, demo_frame, demo_loop};
use live::{ResultBoard, TickPlan, WorkerExitCounter, shutdown, spawn_live_threads};
use path::HopPathState;

/// Maximum number of route events retained for the UI and snapshots.
pub const ROUTE_EVENT_CAP: usize = 256;

const PLAN_QUEUE_CAPACITY: usize = 4;
const COLLECT_SLACK_MS: u64 = 50;
const RECENT_LOSS_TICKS: usize = 60;
const IDLE_WAKE_FALLBACK_MS: u64 = 30_000;
const RESULT_WAIT_FALLBACK_MS: u64 = 10_000;
const SHUTDOWN_JOIN_BUDGET: Duration = Duration::from_secs(2);
const THREAD_STACK_BYTES: usize = 256 * 1024;
const CLOCK_BACKWARDS_THRESHOLD_MS: u64 = 1_000;
const CLOCK_BACKWARDS_LOG_INTERVAL: Duration = Duration::from_secs(60);

fn validate_config(config: &MonitorConfig) -> io::Result<()> {
    if config.target.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target must not be empty",
        ));
    }
    if config.target.len() > MAX_TARGET_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target longer than 253 bytes",
        ));
    }
    if config.target.chars().any(is_disallowed_target_char) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target must not contain control or bidi characters",
        ));
    }
    config
        .validate()
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))
}

/// The live monitor handle shared by the UI and shutdown path.
pub struct Monitor {
    inner: Arc<Inner>,
}

/// A wake-up signal used to interrupt scheduler/demo sleeps on stop, pause,
/// DNS change, or an interval change.
#[derive(Debug, Default)]
struct Waker {
    sequence: Mutex<u64>,
    condvar: Condvar,
}

impl Waker {
    fn sequence(&self) -> u64 {
        *lock_recover(&self.sequence)
    }

    fn notify(&self) {
        let mut sequence = lock_recover(&self.sequence);
        *sequence = sequence.wrapping_add(1);
        self.condvar.notify_all();
    }

    fn wait(&self, observed: u64, timeout: Duration) {
        let sequence = lock_recover(&self.sequence);
        let _ = self
            .condvar
            .wait_timeout_while(sequence, timeout, |current| *current == observed)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

#[derive(Debug)]
struct EngineState {
    resolved: Option<IpAddr>,
    interval_ms: u64,
    route: Route,
    route_len: u8,
    active_hops: u8,
    target_ttl: Option<u8>,
    target_timeouts: u64,
    expand_left: u64,
    ticks: u64,
    last_tick_ms: Option<u64>,
    last_clock_log: Option<Instant>,
    hop_stats: [HopStats; MAX_HOPS],
    paths: [HopPathState; MAX_HOPS],
    route_events: VecDeque<RouteEvent>,
    route_events_cache: Arc<[RouteEvent]>,
}

impl EngineState {
    fn new(max_hops: u8, interval_ms: u64) -> Self {
        Self {
            resolved: None,
            interval_ms,
            route: Route::default(),
            route_len: 0,
            active_hops: max_hops,
            target_ttl: None,
            target_timeouts: 0,
            expand_left: 0,
            ticks: 0,
            last_tick_ms: None,
            last_clock_log: None,
            hop_stats: std::array::from_fn(|_| HopStats::new()),
            paths: std::array::from_fn(|_| HopPathState::default()),
            route_events: VecDeque::new(),
            route_events_cache: Arc::from([]),
        }
    }

    fn note_route_event(&mut self, event: RouteEvent) {
        self.route_events.push_back(event);
        while self.route_events.len() > ROUTE_EVENT_CAP {
            self.route_events.pop_front();
        }
        self.route_events_cache = self.route_events.iter().cloned().collect();
    }

    fn note_route_change(&mut self, ttl: u8) {
        if let Some(slot) = usize::from(ttl).checked_sub(1) {
            if let Some(stats) = self.hop_stats.get_mut(slot) {
                stats.note_route_change();
            }
        }
    }
}

fn clamp_tick_time(state: &mut EngineState, unix_ms: u64) -> (u64, Option<u64>) {
    let Some(previous) = state.last_tick_ms else {
        state.last_tick_ms = Some(unix_ms);
        return (unix_ms, None);
    };
    let backwards = previous.saturating_sub(unix_ms);
    let warning = if backwards > CLOCK_BACKWARDS_THRESHOLD_MS {
        let should_log = match state.last_clock_log {
            Some(last) => last.elapsed() >= CLOCK_BACKWARDS_LOG_INTERVAL,
            None => true,
        };
        if should_log {
            state.last_clock_log = Some(Instant::now());
            Some(backwards)
        } else {
            None
        }
    } else {
        None
    };
    let tick_ms = unix_ms.max(previous.saturating_add(1));
    state.last_tick_ms = Some(tick_ms);
    (tick_ms, warning)
}

fn snapshot_hop_rows(
    state: &EngineState,
    resolved: Option<IpAddr>,
    max_hops: u8,
) -> (u8, u8, Vec<HopSnapshot>) {
    if resolved.is_none() {
        return (0, 0, Vec::new());
    }
    let active_hops = state.active_hops.min(max_hops);
    let mut hops = Vec::with_capacity(usize::from(active_hops));
    for ttl in 1..=active_hops {
        let slot = usize::from(ttl - 1);
        let address = state.route.get(ttl);
        let mut stats = state.hop_stats.get(slot).map_or_else(
            || HopSnapshot::empty(ttl),
            |stats| stats.snapshot(ttl, address, None, None),
        );
        if let Some(path) = state.paths.get(slot) {
            stats.alternates = path.alternates(address, state.last_tick_ms.unwrap_or(0));
        }
        hops.push(stats);
    }
    (active_hops, state.route_len, hops)
}

#[derive(Default)]
struct Threads {
    scheduler: Option<JoinHandle<()>>,
    collector: Option<JoinHandle<()>>,
    demo: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl Threads {
    fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}

struct Inner {
    is_live: bool,
    target_name: String,
    target_literal: Option<IpAddr>,
    transport: &'static str,
    max_hops: u8,
    started_unix_ms: u64,
    state: Mutex<EngineState>,
    timeline: std::sync::RwLock<Timeline>,
    target: Arc<Mutex<TargetResolution>>,
    ptr: Option<PtrResolver>,
    asn: Option<AsnResolver>,
    resolver_stop: Option<Arc<ResolverStop>>,
    generation: Arc<AtomicU64>,
    stop: AtomicBool,
    stop_done: AtomicBool,
    paused: AtomicBool,
    interval_ms: AtomicU64,
    pending_interval_ms: AtomicU64,
    packet_size: AtomicU16,
    dscp: AtomicU8,
    ip_version: Arc<AtomicU8>,
    plan: Mutex<VecDeque<TickPlan>>,
    plan_condvar: Condvar,
    latest_plan: Mutex<Option<TickPlan>>,
    worker_threads: Mutex<Vec<Thread>>,
    worker_exits: WorkerExitCounter,
    results: Option<ResultBoard>,
    threads: Mutex<Threads>,
    has_engine_error: AtomicBool,
    engine_error: Mutex<Option<String>>,
    waker: Arc<Waker>,
}

impl Inner {
    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn signal_stop(&self) {
        if let Some(stop) = &self.resolver_stop {
            stop.stop();
        }
        if let Some(ptr) = &self.ptr {
            ptr.stop();
        }
        if let Some(asn) = &self.asn {
            asn.stop();
        }
        self.stop.store(true, Ordering::SeqCst);
        // Unpark every worker thread after setting `stop` so none stays parked.
        for thread in lock_recover(&self.worker_threads).iter() {
            thread.unpark();
        }
        self.waker.notify();
        {
            let _plan = lock_recover(&self.plan);
            self.plan_condvar.notify_all();
        }
        if let Some(results) = self.results.as_ref() {
            results.notify_all();
        }
    }

    fn note_engine_error(&self, message: impl Into<String>) {
        let mut slot = lock_recover(&self.engine_error);
        if slot.is_none() {
            *slot = Some(message.into());
            self.has_engine_error.store(true, Ordering::Release);
            drop(slot);
            self.bump();
        }
    }

    fn take_pending_interval(&self) -> Option<u64> {
        let pending = self.pending_interval_ms.swap(0, Ordering::SeqCst);
        if (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&pending) {
            Some(pending)
        } else {
            None
        }
    }

    fn ingest_frame(
        &self,
        unix_ms: u64,
        active_mask: u64,
        outcomes: &[Option<ProbeOutcome>; MAX_HOPS],
        interval_ms: u64,
        target_changed: bool,
        discovery: bool,
    ) -> Tick {
        let active_mask = active_mask & hop_mask(self.max_hops);
        let mut responders = [None; MAX_HOPS];

        let (tick, clock_backwards, interval_changed) = {
            let mut state = lock_recover(&self.state);
            let (tick_ms, backwards) = clamp_tick_time(&mut state, unix_ms);
            let interval_changed = state.interval_ms != interval_ms;
            state.interval_ms = interval_ms;

            let mut tick = Tick {
                unix_ms: tick_ms,
                active_mask,
                ..Tick::default()
            };
            for (slot, stats) in state
                .hop_stats
                .iter_mut()
                .enumerate()
                .take(usize::from(self.max_hops))
            {
                if active_mask & (1_u64 << slot) == 0 {
                    continue;
                }
                let outcome = outcomes.get(slot).copied().flatten();
                let rtt = outcome.and_then(|outcome| match outcome.status {
                    ProbeStatus::Reply | ProbeStatus::TimeExceeded => outcome.rtt_tenths,
                    ProbeStatus::Unreachable | ProbeStatus::Timeout => None,
                });
                let rtt = rtt.filter(|rtt| *rtt != NO_REPLY);
                tick.set_rtt(slot as u8 + 1, rtt);
                stats.record(rtt);
            }

            if target_changed {
                for path in &mut state.paths {
                    *path = HopPathState::default();
                }
            }
            for slot in 0..usize::from(self.max_hops) {
                let ttl = slot as u8 + 1;
                let outcome = outcomes.get(slot).copied().flatten();
                let responder = outcome.and_then(|outcome| {
                    if outcome.status == ProbeStatus::Timeout {
                        None
                    } else {
                        outcome.responder
                    }
                });
                let active = active_mask & (1_u64 << slot) != 0;

                if target_changed {
                    let old = state.route.get(ttl);
                    let new = responder.filter(|_| active);
                    if old != new {
                        state.route.set(ttl, new);
                        state.note_route_change(ttl);
                        state.note_route_event(RouteEvent {
                            unix_ms: tick_ms,
                            ttl,
                            old,
                            new,
                        });
                    }
                } else if active {
                    let old = state.route.get(ttl);
                    let promoted = state
                        .paths
                        .get_mut(slot)
                        .is_some_and(|path| path.observe(old, responder, tick_ms));
                    if promoted {
                        let new = responder;
                        if state.route.set(ttl, new) {
                            state.note_route_change(ttl);
                            state.note_route_event(RouteEvent {
                                unix_ms: tick_ms,
                                ttl,
                                old,
                                new,
                            });
                        }
                    }
                }
            }

            if discovery {
                self.update_discovery(&mut state, active_mask, outcomes);
            }

            for (slot, responder) in responders
                .iter_mut()
                .enumerate()
                .take(usize::from(state.active_hops.min(self.max_hops)))
            {
                if let Some(address) = state.route.get(slot as u8 + 1) {
                    *responder = Some(address);
                }
            }

            state.ticks = state.ticks.saturating_add(1);
            (tick, backwards, interval_changed)
        };

        // Commit timeline and bump generation BEFORE queueing best-effort PTR/ASN
        // lookups, minimizing the torn-read window between `state` and `timeline`.
        {
            let mut timeline = write_recover(&self.timeline);
            if interval_changed {
                timeline.set_cadence(interval_ms);
            }
            timeline.push(tick);
        }
        self.bump();

        if let Some(backwards) = clock_backwards {
            let _ = writeln!(
                io::stderr(),
                "mtrg: system clock moved backwards by {backwards} ms; clamping timestamps"
            );
        }
        if let Some(ptr) = &self.ptr {
            ptr.request_many(responders.iter().flatten().copied());
        }
        if let Some(asn) = &self.asn {
            asn.request_many(responders.iter().flatten().copied());
        }
        tick
    }

    fn update_discovery(
        &self,
        state: &mut EngineState,
        active_mask: u64,
        outcomes: &[Option<ProbeOutcome>; MAX_HOPS],
    ) {
        let mut target_reply = None;
        for slot in 0..usize::from(self.max_hops) {
            if active_mask & (1_u64 << slot) == 0 {
                continue;
            }
            // Any validated echo reply (matching our probe token) confirms we
            // reached the destination host even on multi-homed targets.
            let outcome = outcomes.get(slot).copied().flatten();
            if outcome.is_some_and(|outcome| outcome.status == ProbeStatus::Reply) {
                target_reply = Some(slot as u8 + 1);
                break;
            }
        }

        if let Some(ttl) = target_reply {
            state.route_len = ttl;
            state.target_ttl = Some(ttl);
            state.active_hops = ttl.max(1).min(self.max_hops);
            state.target_timeouts = 0;
            state.expand_left = 0;
            return;
        }

        let Some(target_ttl) = state.target_ttl else {
            state.active_hops = self.max_hops;
            return;
        };
        let target_active =
            target_ttl <= self.max_hops && active_mask & (1_u64 << (target_ttl - 1)) != 0;
        if !target_active {
            return;
        }
        state.target_timeouts = state.target_timeouts.saturating_add(1);
        if state.target_timeouts < ROUTE_REACQUIRE_TICKS {
            return;
        }
        if state.expand_left == 0 {
            state.active_hops = state
                .route_len
                .saturating_add(ROUTE_EXPAND_EXTRA)
                .min(self.max_hops)
                .max(1);
            state.expand_left = ROUTE_EXPAND_TICKS;
        } else {
            state.expand_left = state.expand_left.saturating_sub(1);
            if state.expand_left == 0 {
                state.active_hops = self.max_hops;
                state.route_len = 0;
                state.target_ttl = None;
                state.target_timeouts = 0;
            }
        }
    }
}

fn apply_literal_target(
    target_state: &Mutex<TargetResolution>,
    target_name: &str,
    literal: IpAddr,
    ip_version: IpVersion,
) {
    let mut shared = lock_recover(target_state);
    match check_literal_family(literal, ip_version) {
        Ok(addr) => {
            shared.address = Some(addr);
            shared.error = None;
        }
        Err(err) => {
            shared.address = None;
            shared.error = Some(format!("cannot resolve {target_name}: {err}"));
        }
    }
}

impl Monitor {
    /// Start a live monitor for `config`.
    pub fn start(config: MonitorConfig) -> io::Result<Arc<Self>> {
        if config.demo {
            return Self::demo(config, 0x4D54_5247_0000_0001);
        }
        validate_config(&config)?;
        let started = wall_ms();
        let max_hops = config.max_hops;

        let mut endpoints: Vec<Box<dyn Probe>> = Vec::with_capacity(usize::from(max_hops));
        for _ in 0..max_hops {
            endpoints.push(probe::open()?);
        }

        let target = Arc::new(Mutex::new(TargetResolution::default()));
        let generation = Arc::new(AtomicU64::new(0));
        let ip_version = Arc::new(AtomicU8::new(encode_ip_version(config.ip_version)));
        let waker = Arc::new(Waker::default());
        let mut resolver_stop = None;
        let target_literal = config.target.parse::<IpAddr>().ok();
        if let Some(address) = target_literal {
            apply_literal_target(&target, &config.target, address, config.ip_version);
        } else {
            let stop = Arc::new(ResolverStop::new());
            let wake_cb_waker = Arc::clone(&waker);
            start_target_resolver(
                config.target.clone(),
                Arc::clone(&ip_version),
                Arc::clone(&target),
                Arc::clone(&generation),
                Arc::clone(&stop),
                Some(Arc::new(move || wake_cb_waker.notify())),
            )?;
            resolver_stop = Some(stop);
        }

        let state = EngineState::new(max_hops, config.interval_ms);
        let timeline = Timeline::new(
            clamp_retain_hours(config.retain_hours),
            config.interval_ms,
            max_hops,
        );
        let ptr = if config.no_rdns {
            None
        } else {
            Some(PtrResolver::new(true, Some(Arc::clone(&generation))))
        };
        let asn = if config.no_rdns {
            None
        } else {
            Some(AsnResolver::new(true, Some(Arc::clone(&generation))))
        };
        let transport = endpoints.first().map_or("ICMP", |endpoint| endpoint.name());
        let inner = Arc::new(Inner {
            is_live: true,
            target_name: config.target.clone(),
            target_literal,
            transport,
            max_hops,
            started_unix_ms: started,
            state: Mutex::new(state),
            timeline: std::sync::RwLock::new(timeline),
            target,
            ptr,
            asn,
            resolver_stop,
            generation,
            stop: AtomicBool::new(false),
            stop_done: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            interval_ms: AtomicU64::new(config.interval_ms),
            pending_interval_ms: AtomicU64::new(0),
            packet_size: AtomicU16::new(config.packet_size),
            dscp: AtomicU8::new(config.dscp),
            ip_version,
            plan: Mutex::new(VecDeque::new()),
            plan_condvar: Condvar::new(),
            latest_plan: Mutex::new(None),
            worker_threads: Mutex::new(Vec::new()),
            worker_exits: WorkerExitCounter::default(),
            results: Some(ResultBoard::new()),
            threads: Mutex::new(Threads::default()),
            has_engine_error: AtomicBool::new(false),
            engine_error: Mutex::new(None),
            waker,
        });

        if let Err(error) = spawn_live_threads(&inner, endpoints, config.timeout_ms) {
            shutdown(&inner);
            return Err(error);
        }
        Ok(Arc::new(Monitor { inner }))
    }

    /// Start the deterministic synthetic engine.
    pub fn demo(config: MonitorConfig, seed: u64) -> io::Result<Arc<Self>> {
        validate_config(&config)?;
        let interval_ms = config.interval_ms;
        let max_hops = config.max_hops;
        let hops = DEMO_HOPS.min(max_hops).max(1);
        let prefill_count = (DEMO_PREFILL_MS / interval_ms).clamp(1, DEMO_PREFILL_TICKS);
        let now = wall_ms();
        // End the prefill at `now` so the first live tick lands exactly one
        // interval later instead of leaving a 2x interval gap.
        let started =
            now.saturating_sub(prefill_count.saturating_sub(1).saturating_mul(interval_ms));

        let mut state = EngineState::new(max_hops, interval_ms);
        state.resolved = Some(DEMO_TARGET);
        state.active_hops = hops;
        state.route_len = hops;
        state.target_ttl = Some(hops);
        let timeline = Timeline::new(
            clamp_retain_hours(config.retain_hours),
            interval_ms,
            max_hops,
        );
        let target = Arc::new(Mutex::new(TargetResolution {
            address: Some(DEMO_TARGET),
            error: None,
        }));
        let demo_asn = AsnResolver::new(false, None);
        demo_asn.insert_static(DEMO_TARGET, 64512);
        let inner = Arc::new(Inner {
            is_live: false,
            target_name: config.target.clone(),
            target_literal: Some(DEMO_TARGET),
            transport: "DEMO",
            max_hops,
            started_unix_ms: started,
            state: Mutex::new(state),
            timeline: std::sync::RwLock::new(timeline),
            target,
            ptr: None,
            asn: Some(demo_asn),
            resolver_stop: None,
            generation: Arc::new(AtomicU64::new(0)),
            stop: AtomicBool::new(false),
            stop_done: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            interval_ms: AtomicU64::new(interval_ms),
            pending_interval_ms: AtomicU64::new(0),
            packet_size: AtomicU16::new(config.packet_size),
            dscp: AtomicU8::new(config.dscp),
            ip_version: Arc::new(AtomicU8::new(encode_ip_version(config.ip_version))),
            plan: Mutex::new(VecDeque::new()),
            plan_condvar: Condvar::new(),
            latest_plan: Mutex::new(None),
            worker_threads: Mutex::new(Vec::new()),
            worker_exits: WorkerExitCounter::default(),
            results: None,
            threads: Mutex::new(Threads::default()),
            has_engine_error: AtomicBool::new(false),
            engine_error: Mutex::new(None),
            waker: Arc::new(Waker::default()),
        });

        for index in 0..prefill_count {
            let unix_ms = started.saturating_add(index.saturating_mul(interval_ms));
            let (mask, outcomes) = demo_frame(seed, index, hops);
            inner.ingest_frame(unix_ms, mask, &outcomes, interval_ms, false, false);
        }

        let demo_inner = Arc::clone(&inner);
        let demo_guard = Arc::clone(&inner);
        let spawned = thread::Builder::new()
            .name("mtrg-demo".to_string())
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    demo_loop(demo_inner, seed, prefill_count, hops);
                }));
                if result.is_err() {
                    demo_guard.note_engine_error("demo thread panicked");
                    demo_guard.signal_stop();
                }
            });
        match spawned {
            Ok(handle) => lock_recover(&inner.threads).demo = Some(handle),
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("cannot start the demo thread: {error}"),
                ));
            }
        }
        Ok(Arc::new(Monitor { inner }))
    }
}

impl MonitorSource for Monitor {
    fn snapshot(&self) -> Snapshot {
        let inner = &self.inner;
        // Sample generation BEFORE locking `state` so a concurrent tick never
        // tags older state with the newer generation.
        let generation = inner.generation.load(Ordering::SeqCst);
        let (target_address, target_error) = {
            let target = lock_recover(&inner.target);
            (target.address, target.error.clone())
        };
        let (
            resolved,
            interval_ms,
            route_len,
            active_hops,
            ticks,
            last_tick_ms,
            route_events,
            mut hops,
            target_ttl,
        ) = {
            let state = lock_recover(&inner.state);
            // If an explicit literal or IP-version switch cleared `target_address`,
            // respect `target_address` when `target_error` is active instead of
            // falling back to a stale `state.resolved`.
            let resolved = if target_address.is_none() && target_error.is_some() {
                None
            } else {
                target_address.or(state.resolved)
            };
            let (active_hops, route_len, hops) =
                snapshot_hop_rows(&state, resolved, inner.max_hops);
            (
                resolved,
                state.interval_ms,
                route_len,
                active_hops,
                state.ticks,
                state.last_tick_ms,
                Arc::clone(&state.route_events_cache),
                hops,
                state.target_ttl,
            )
        };

        // Attach display-only resolver metadata with 2 shared read locks total.
        if let Some(ptr) = inner.ptr.as_ref() {
            ptr.fill_hops(&mut hops);
        }
        if let Some(asn) = inner.asn.as_ref() {
            asn.fill_hops(&mut hops);
        }

        let target_ttl = if resolved.is_none() { None } else { target_ttl };
        let now_unix_ms = last_tick_ms.unwrap_or(inner.started_unix_ms);

        let (span, recent_loss_pct) = {
            let timeline = read_recover(&inner.timeline);
            let raw_span = timeline
                .span()
                .map(|(first, last)| last.saturating_sub(first))
                .unwrap_or(0);
            // Clamp against `now_unix_ms - started_unix_ms` so a concurrent tick
            // between releasing `state` and reading `timeline` cannot break the
            // monotonic span invariant.
            let span = raw_span.min(now_unix_ms.saturating_sub(inner.started_unix_ms));
            let ttl = target_ttl.or(if route_len > 0 { Some(route_len) } else { None });
            let loss = ttl.map_or(0.0, |ttl| timeline.recent_loss_pct(ttl, RECENT_LOSS_TICKS));
            (span, loss)
        };

        let state = if inner.stop.load(Ordering::SeqCst) {
            RunState::Stopped
        } else if resolved.is_none() {
            RunState::Resolving
        } else if inner.paused.load(Ordering::SeqCst) {
            RunState::Paused
        } else {
            RunState::Live
        };
        let resolution_error = target_error.or_else(|| {
            if inner.has_engine_error.load(Ordering::Acquire) {
                lock_recover(&inner.engine_error).clone()
            } else {
                None
            }
        });

        Snapshot {
            target: inner.target_name.clone(),
            resolved,
            transport: inner.transport,
            state,
            interval_ms,
            packet_size: inner.packet_size.load(Ordering::Relaxed),
            dscp: inner.dscp.load(Ordering::Relaxed),
            ip_version: decode_ip_version(inner.ip_version.load(Ordering::Relaxed)),
            max_hops: inner.max_hops,
            started_unix_ms: inner.started_unix_ms,
            now_unix_ms,
            ticks,
            active_hops,
            route_len,
            hops,
            span,
            recent_loss_pct,
            resolution_error,
            route_events,
            generation,
        }
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        read_recover(&self.inner.timeline).view(t0_ms, t1_ms, width)
    }

    fn view_reusing(&self, previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        read_recover(&self.inner.timeline).view_reusing(previous, t0_ms, t1_ms, width)
    }

    fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::SeqCst)
    }

    fn set_paused(&self, paused: bool) {
        let inner = &self.inner;
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        if inner.paused.swap(paused, Ordering::SeqCst) != paused {
            inner.bump();
            inner.waker.notify();
            let _plan = lock_recover(&inner.plan);
            inner.plan_condvar.notify_all();
        }
    }

    fn set_interval(&self, interval_ms: u64) -> Result<(), String> {
        validate_interval_ms(interval_ms)?;
        if self.inner.stop.load(Ordering::SeqCst) {
            return Err("monitor is stopped".to_string());
        }
        self.inner
            .pending_interval_ms
            .store(interval_ms, Ordering::SeqCst);
        self.inner.interval_ms.store(interval_ms, Ordering::SeqCst);
        {
            let mut state = lock_recover(&self.inner.state);
            state.interval_ms = interval_ms;
        }
        self.inner.bump();
        self.inner.waker.notify();
        Ok(())
    }

    fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Option<Vec<WindowHopStats>> {
        Some(read_recover(&self.inner.timeline).window_stats(t0_ms, t1_ms))
    }

    fn set_packet_size(&self, packet_size: u16) -> Result<(), String> {
        validate_packet_size(packet_size)?;
        if self.inner.stop.load(Ordering::SeqCst) {
            return Err("monitor is stopped".to_string());
        }
        if self.inner.packet_size.swap(packet_size, Ordering::SeqCst) != packet_size {
            self.inner.bump();
        }
        Ok(())
    }

    fn set_dscp(&self, dscp: u8) -> Result<(), String> {
        validate_dscp(dscp)?;
        if self.inner.stop.load(Ordering::SeqCst) {
            return Err("monitor is stopped".to_string());
        }
        if self.inner.dscp.swap(dscp, Ordering::SeqCst) != dscp {
            self.inner.bump();
        }
        Ok(())
    }

    fn set_ip_version(&self, ip_version: IpVersion) {
        if !self.inner.is_live || self.inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let encoded = encode_ip_version(ip_version);
        if self.inner.ip_version.swap(encoded, Ordering::SeqCst) == encoded {
            return;
        }
        if let Some(literal) = self.inner.target_literal {
            apply_literal_target(
                &self.inner.target,
                &self.inner.target_name,
                literal,
                ip_version,
            );
            self.inner.waker.notify();
        } else if let Some(stop) = &self.inner.resolver_stop {
            stop.wake();
        }
        self.inner.bump();
    }

    fn stop(&self) {
        if self.inner.stop_done.swap(true, Ordering::SeqCst) {
            return;
        }
        shutdown(&self.inner);
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop();
    }
}
