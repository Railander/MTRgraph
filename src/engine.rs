//! The monitor engine: scheduler, hop workers, collector, history writer,
//! deterministic demo source, and read-only replay.
//!
//! The engine never blocks the UI on DNS, disk, or probes. Live probes use one
//! endpoint per worker; results move through a fixed result board, ticks are
//! assembled by one collector, and history writes go through a bounded channel
//! drained by a dedicated thread. Replay installs the same in-memory statistics
//! and timeline without starting any threads.

use std::collections::VecDeque;
use std::io::{self, Write as _};
use std::net::{IpAddr, Ipv4Addr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::config::{
    DEFAULT_DSCP, DEFAULT_PACKET_SIZE, HISTORY_QUEUE_CAPACITY, IpVersion, MAX_DSCP, MAX_HOPS,
    MAX_INTERVAL_MS, MAX_PACKET_SIZE, MAX_TARGET_LEN, MAX_TIMEOUT_MS, MIN_INTERVAL_MS,
    MIN_PACKET_SIZE, MIN_TIMEOUT_MS, MonitorConfig, ROUTE_EXPAND_EXTRA, ROUTE_EXPAND_TICKS,
    ROUTE_REACQUIRE_TICKS, clamp_retain_hours, effective_timeout_ms,
};
use crate::history::{
    HistoryError, HistoryEvent, HistoryMeta, HistoryReader, HistoryWriter,
    is_disallowed_target_char,
};
use crate::model::{
    HopSnapshot, MonitorSource, NO_REPLY, Route, RouteEvent, RunState, Snapshot, Tick, ViewData,
    WindowHopStats, hop_mask,
};
use crate::probe::{self, Probe, ProbeOutcome, ProbeRequest, ProbeStatus};
use crate::resolve::{
    AsnResolver, PtrResolver, ResolverStop, TargetResolution, decode_ip_version, encode_ip_version,
    start_target_resolver,
};
use crate::stats::HopStats;
use crate::timeline::Timeline;
use crate::util::{lock_recover, read_recover, wall_ms, write_recover};

/// Maximum number of route events retained for the UI and snapshots.
pub const ROUTE_EVENT_CAP: usize = 256;

/// Maximum number of tick plans waiting for the collector.
const PLAN_QUEUE_CAPACITY: usize = 4;

/// Ticks (at the default interval) pre-filled by the demo source.
const DEMO_PREFILL_TICKS: u64 = 600;

/// Nominal demo prefill duration.
const DEMO_PREFILL_MS: u64 = 10 * 60 * 1000;

/// Number of parallel hops in the deterministic demo route.
const DEMO_HOPS: u8 = 12;

/// Documentation-range address used as the demo target.
const DEMO_TARGET: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 12));

/// Extra slack past the probe timeout before the collector declares missing
/// results to be timeouts.
const COLLECT_SLACK_MS: u64 = 50;

/// Number of recent ticks used for the header's target-loss percentage.
const RECENT_LOSS_TICKS: usize = 60;

/// Fallback bound for an otherwise untimed engine wait.
///
/// Scheduler, worker, collector, and demo loops wait for notifications instead
/// of polling. This bound only guarantees that a notification bug can never
/// strand a thread forever; it is far longer than any real cadence, so it does
/// not wake an idle process.
const IDLE_WAKE_FALLBACK_MS: u64 = 30_000;

/// Fallback bound for the collector's wait on in-flight probe results.
///
/// The effective bound is the plan deadline (`published_at` plus the probe
/// timeout and slack, at most about 10 s); this only guards a missed result
/// notification so the collector cannot hang.
const RESULT_WAIT_FALLBACK_MS: u64 = 10_000;

/// Number of recent tick results retained per worker slot.
///
/// One more than the plan queue: the collector can be holding one plan while
/// the queue holds `PLAN_QUEUE_CAPACITY` newer ones, so this retains the tick
/// being collected even if every queued plan is probed before it is consumed.
const RESULT_QUEUE_CAPACITY: usize = PLAN_QUEUE_CAPACITY + 1;

/// Maximum time shutdown waits for a worker blocked in a probe.
const SHUTDOWN_JOIN_BUDGET: Duration = Duration::from_secs(2);

/// Stack size for engine worker threads.
///
/// Probes use a few KiB of stack; the default 2 MiB reservation times up to
/// 64 workers per tab (and eight tabs) is unnecessary address-space pressure.
const THREAD_STACK_BYTES: usize = 256 * 1024;

/// A wall-clock jump larger than this is treated as a clock change.
const CLOCK_BACKWARDS_THRESHOLD_MS: u64 = 1_000;

/// Minimum spacing between clock-change warnings on stderr.
const CLOCK_BACKWARDS_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Number of other recent responders retained per hop for multipath display.
const ROUTE_ALTERNATE_CAPACITY: usize = 4;

/// A hop's primary responder is replaced only after a different address has
/// been the sole observed responder for this long. Ordinary ECMP alternation
/// changes the responder again before the hold expires, so it never looks like
/// a route change. At the default cadence this is three ticks.
const ROUTE_SWITCH_HOLD_MS: u64 = 3_000;

/// How long an alternate responder remains visible in `+N` multipath counts.
const ROUTE_ALTERNATE_FRESH_MS: u64 = 60_000;

/// One challenger address for a hop whose responder changed or alternated.
#[derive(Clone, Copy, Debug)]
struct RouteCandidate {
    addr: IpAddr,
    last_seen_ms: u64,
}

/// Multipath state for one TTL.
///
/// ECMP can return a different responder for the same TTL on every probe.
/// Treating each answer as a fresh route would write a history ROUTE block per
/// tick and make labels flicker, so the engine keeps a stable primary and only
/// promotes a challenger after it has been the only address answering for
/// [`ROUTE_SWITCH_HOLD_MS`]. The alternates stay available for the table's
/// `+N` count.
#[derive(Clone, Copy, Debug, Default)]
struct HopPathState {
    /// The challenger being timed, and when its unbroken run began.
    challenger: Option<(IpAddr, u64)>,
    candidates: [Option<RouteCandidate>; ROUTE_ALTERNATE_CAPACITY],
}

impl HopPathState {
    /// Fold one active probe (`responder`, or `None` on timeout).
    ///
    /// Returns `true` when `current` should be replaced as the primary.
    fn observe(&mut self, current: Option<IpAddr>, responder: Option<IpAddr>, now_ms: u64) -> bool {
        let Some(addr) = responder else {
            // A timeout does not break a genuine path change; the hold is
            // measured in wall time, so an intermittently replying new path
            // still settles.
            return false;
        };
        if current.is_none() {
            self.note_candidate(addr, now_ms);
            self.challenger = None;
            return true;
        }
        if current == Some(addr) {
            self.challenger = None;
            return false;
        }
        let previous_seen = self
            .candidates
            .iter()
            .flatten()
            .find(|candidate| candidate.addr == addr)
            .map(|candidate| candidate.last_seen_ms);
        self.note_candidate(addr, now_ms);
        let since = match self.challenger {
            Some((challenger, since))
                if challenger == addr
                    && now_ms.saturating_sub(previous_seen.unwrap_or(0))
                        <= ROUTE_ALTERNATE_FRESH_MS =>
            {
                since
            }
            _ => now_ms,
        };
        if now_ms.saturating_sub(since) < ROUTE_SWITCH_HOLD_MS {
            self.challenger = Some((addr, since));
            return false;
        }
        self.challenger = None;
        if let Some(old) = current {
            self.note_candidate(old, now_ms);
        }
        true
    }

    /// Record one sighting of an alternate address.
    fn note_candidate(&mut self, addr: IpAddr, now_ms: u64) {
        if let Some(candidate) = self
            .candidates
            .iter_mut()
            .flatten()
            .find(|candidate| candidate.addr == addr)
        {
            candidate.last_seen_ms = now_ms;
            return;
        }
        let slot = self
            .candidates
            .iter()
            .position(Option::is_none)
            .unwrap_or_else(|| {
                self.candidates
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, candidate)| {
                        candidate.map_or(u64::MIN, |candidate| candidate.last_seen_ms)
                    })
                    .map_or(0, |(index, _)| index)
            });
        if let Some(slot) = self.candidates.get_mut(slot) {
            *slot = Some(RouteCandidate {
                addr,
                last_seen_ms: now_ms,
            });
        }
    }

    /// Fresh alternates other than `primary`, sorted for deterministic output.
    fn alternates(&self, primary: Option<IpAddr>, now_ms: u64) -> Vec<IpAddr> {
        let mut alternates: Vec<IpAddr> = self
            .candidates
            .iter()
            .flatten()
            .filter(|candidate| {
                Some(candidate.addr) != primary
                    && now_ms.saturating_sub(candidate.last_seen_ms) <= ROUTE_ALTERNATE_FRESH_MS
            })
            .map(|candidate| candidate.addr)
            .collect();
        alternates.sort_unstable();
        alternates
    }
}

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
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&config.interval_ms) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "interval must be within 100..=10000 ms",
        ));
    }
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&config.timeout_ms) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "timeout must be within 50..=10000 ms",
        ));
    }
    if config.max_hops == 0 || config.max_hops > MAX_HOPS as u8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "max_hops must be within 1..=64",
        ));
    }
    if !(MIN_PACKET_SIZE..=MAX_PACKET_SIZE).contains(&config.packet_size) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "packet_size must be within 16..=1472 bytes",
        ));
    }
    if config.dscp > MAX_DSCP {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dscp must be within 0..=63",
        ));
    }
    Ok(())
}

fn history_io(error: HistoryError) -> io::Error {
    match error {
        HistoryError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

/// The live monitor handle shared by the UI and shutdown path.
pub struct Monitor {
    inner: Arc<Inner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Live,
    Demo,
    Replay,
}

/// A wake-up signal used to interrupt scheduler/demo sleeps on stop, pause, or
/// an interval change.
#[derive(Debug, Default)]
struct Waker {
    sequence: Mutex<u64>,
    condvar: Condvar,
}

impl Waker {
    /// Read the current wake sequence before checking the state it guards.
    ///
    /// Callers snapshot this value *before* re-checking stop/pause/plan state
    /// and pass it to [`Self::wait`]. A notification that lands after the
    /// snapshot changes the sequence, so the wait cannot sleep through a state
    /// change that raced with the check.
    fn sequence(&self) -> u64 {
        *lock_recover(&self.sequence)
    }

    fn notify(&self) {
        // Increment and notify while holding the mutex. A waiter that acquires
        // the mutex after this point observes the new sequence instead of
        // sleeping through a missed notification.
        let mut sequence = lock_recover(&self.sequence);
        *sequence = sequence.wrapping_add(1);
        self.condvar.notify_all();
    }

    /// Wait for a notification newer than `observed`, or for `timeout`.
    fn wait(&self, observed: u64, timeout: Duration) {
        let sequence = lock_recover(&self.sequence);
        let _ = self
            .condvar
            .wait_timeout_while(sequence, timeout, |current| *current == observed)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

#[derive(Clone, Copy, Debug)]
struct TickPlan {
    tick_id: u64,
    unix_ms: u64,
    active_mask: u64,
    target: IpAddr,
    target_changed: bool,
    timeout: Duration,
    interval_ms: u64,
    payload_len: u16,
    dscp: u8,
    /// When the plan became visible to workers and the collector.
    ///
    /// Stamped by [`Inner::publish_plan`] after any queue-capacity wait, never
    /// by the builder, so the collector's result deadline measures probe time
    /// and not scheduler queueing.
    published_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct ResultEntry {
    tick_id: u64,
    outcome: ProbeOutcome,
}

/// Fixed per-TTL result queues, one writer (the worker) and one reader (the
/// collector). A small queue lets tick N+1 arrive before tick N is consumed;
/// the oldest entry is dropped if a worker gets further ahead than the bound.
#[derive(Debug)]
struct ResultBoard {
    slots: Vec<Mutex<VecDeque<ResultEntry>>>,
    /// Per-tick readiness bitmasks `(tick_id, ready_mask)` indexed by
    /// `tick_id % RESULT_QUEUE_CAPACITY`, allowing `wait_for_results` to check
    /// completion in O(1) without locking individual slot mutexes.
    signal: Mutex<[(u64, u64); RESULT_QUEUE_CAPACITY]>,
    condvar: Condvar,
}

impl ResultBoard {
    fn new() -> Self {
        Self {
            slots: (0..MAX_HOPS)
                .map(|_| Mutex::new(VecDeque::with_capacity(RESULT_QUEUE_CAPACITY)))
                .collect(),
            signal: Mutex::new([(0, 0); RESULT_QUEUE_CAPACITY]),
            condvar: Condvar::new(),
        }
    }

    fn store(&self, slot: usize, entry: ResultEntry) {
        let tick_id = entry.tick_id;
        if let Some(cell) = self.slots.get(slot) {
            let mut queue = lock_recover(cell);
            if queue
                .back()
                .is_some_and(|last| last.tick_id == entry.tick_id)
            {
                queue.pop_back();
            }
            while queue.len() >= RESULT_QUEUE_CAPACITY {
                queue.pop_front();
            }
            queue.push_back(entry);
        }
        let mut masks = lock_recover(&self.signal);
        if slot < MAX_HOPS {
            let bucket = &mut masks[(tick_id as usize) % RESULT_QUEUE_CAPACITY];
            if bucket.0 != tick_id {
                *bucket = (tick_id, 1_u64 << slot);
            } else {
                bucket.1 |= 1_u64 << slot;
            }
        }
        self.condvar.notify_all();
    }

    #[cfg(test)]
    fn has_tick(&self, slot: usize, tick_id: u64) -> bool {
        self.slots.get(slot).is_some_and(|cell| {
            lock_recover(cell)
                .iter()
                .any(|entry| entry.tick_id == tick_id)
        })
    }

    fn take(&self, slot: usize, tick_id: u64) -> Option<ProbeOutcome> {
        let cell = self.slots.get(slot)?;
        let mut queue = lock_recover(cell);
        // The collector only moves forward; anything older can never be used.
        while queue.front().is_some_and(|entry| entry.tick_id < tick_id) {
            queue.pop_front();
        }
        let index = queue.iter().position(|entry| entry.tick_id == tick_id)?;
        queue.remove(index).map(|entry| entry.outcome)
    }
}

#[derive(Debug)]
struct EngineState {
    resolved: Option<IpAddr>,
    interval_ms: u64,
    route: Route,
    route_len: u8,
    active_hops: u8,
    last_active_recorded: u8,
    target_ttl: Option<u8>,
    target_timeouts: u64,
    expand_left: u64,
    ticks: u64,
    last_tick_ms: Option<u64>,
    last_clock_log: Option<Instant>,
    hop_stats: [HopStats; MAX_HOPS],
    paths: [HopPathState; MAX_HOPS],
    route_events: VecDeque<RouteEvent>,
    last_interval_recorded: u32,
}

impl EngineState {
    fn new(max_hops: u8, interval_ms: u64) -> Self {
        Self {
            resolved: None,
            interval_ms,
            route: Route::default(),
            route_len: 0,
            active_hops: max_hops,
            last_active_recorded: max_hops,
            target_ttl: None,
            target_timeouts: 0,
            expand_left: 0,
            ticks: 0,
            last_tick_ms: None,
            last_clock_log: None,
            hop_stats: std::array::from_fn(|_| HopStats::new()),
            paths: std::array::from_fn(|_| HopPathState::default()),
            route_events: VecDeque::new(),
            last_interval_recorded: interval_ms.min(u64::from(u32::MAX)) as u32,
        }
    }

    fn note_route_event(&mut self, event: RouteEvent) {
        self.route_events.push_back(event);
        while self.route_events.len() > ROUTE_EVENT_CAP {
            self.route_events.pop_front();
        }
    }

    fn note_route_change(&mut self, ttl: u8) {
        if let Some(slot) = usize::from(ttl).checked_sub(1) {
            if let Some(stats) = self.hop_stats.get_mut(slot) {
                stats.note_route_change();
            }
        }
    }
}

/// Clamp a wall-clock sample to the monotonic tick timeline.
///
/// The second element is the backwards jump to log, or `None` when the clock
/// did not move far enough backwards or the warning is rate-limited.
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

/// Snapshot lane counts after applying the resolving-state rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SnapshotLanes {
    active_hops: u8,
    route_len: u8,
}

fn snapshot_lanes(
    mode: Mode,
    resolved: Option<IpAddr>,
    active_hops: u8,
    route_len: u8,
) -> SnapshotLanes {
    if mode != Mode::Replay && resolved.is_none() {
        SnapshotLanes {
            active_hops: 0,
            route_len: 0,
        }
    } else {
        SnapshotLanes {
            active_hops,
            route_len,
        }
    }
}

/// Build hop rows from the state lock without touching the resolver caches.
///
/// `name` and `asn` are left empty: the caller attaches them with
/// [`fill_hop_metadata`] after releasing the state lock, so a slow PTR/ASN
/// cache lock can never delay the collector behind a UI snapshot.
fn snapshot_hop_rows(
    state: &EngineState,
    mode: Mode,
    resolved: Option<IpAddr>,
    max_hops: u8,
) -> (u8, u8, Vec<HopSnapshot>) {
    let lanes = snapshot_lanes(
        mode,
        resolved,
        state.active_hops.min(max_hops),
        state.route_len,
    );
    let mut hops = Vec::with_capacity(usize::from(lanes.active_hops));
    for ttl in 1..=lanes.active_hops {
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
    (lanes.active_hops, lanes.route_len, hops)
}

/// Attach display-only resolver data to hop rows.
///
/// This runs after [`Monitor::snapshot`] has released the engine state lock;
/// `name_for`/`asn_for` take the PTR/ASN cache locks only for the hop address
/// being filled. Rows without an address keep empty metadata, matching the
/// pre-split behaviour of `HopStats::snapshot`.
fn fill_hop_metadata(
    hops: &mut [HopSnapshot],
    mut name_for: impl FnMut(IpAddr) -> Option<String>,
    mut asn_for: impl FnMut(IpAddr) -> Option<u32>,
) {
    for hop in hops {
        let Some(address) = hop.addr else {
            continue;
        };
        hop.name = name_for(address);
        hop.asn = asn_for(address);
    }
}

/// Publish stop while holding the mutex workers wait on.
///
/// Holding `latest` makes the stop store and notification atomic with respect
/// to a worker that is checking the predicate before `wait`: the worker either
/// sees the store first, or it is already waiting when the notification fires.
fn stop_worker_wait(stop: &AtomicBool, latest: &Mutex<Option<TickPlan>>, condvar: &Condvar) {
    let _latest = lock_recover(latest);
    stop.store(true, Ordering::SeqCst);
    condvar.notify_all();
}

/// Wait for a new tick plan or shutdown.
///
/// The wait has no poll slice: `stop_worker_wait` publishes the stop flag and
/// the notification while holding `latest`, so a waiter either observes the
/// flag before it sleeps or is already parked when the notification fires. The
/// long fallback is defense in depth only; a missed notification can delay a
/// worker by [`IDLE_WAKE_FALLBACK_MS`], never strand it forever.
fn wait_for_worker_plan(
    stop: &AtomicBool,
    latest: &Mutex<Option<TickPlan>>,
    condvar: &Condvar,
    seen_tick: u64,
) -> Option<TickPlan> {
    let mut latest = lock_recover(latest);
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(plan) = *latest {
            if plan.tick_id != seen_tick {
                return Some(plan);
            }
        }
        let (guard, _) = condvar
            .wait_timeout(latest, Duration::from_millis(IDLE_WAKE_FALLBACK_MS))
            .unwrap_or_else(PoisonError::into_inner);
        latest = guard;
    }
}

#[derive(Default)]
struct Threads {
    scheduler: Option<JoinHandle<()>>,
    collector: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    demo: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl Threads {
    fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}

enum HistoryMsg {
    Route {
        unix_ms: u64,
        active_hops: u8,
        route: Box<Route>,
    },
    Interval {
        unix_ms: u64,
        interval_ms: u32,
    },
    Tick(Tick),
    Finish,
}

struct Inner {
    mode: Mode,
    target_name: String,
    transport: String,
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
    latest_condvar: Condvar,
    results: ResultBoard,
    threads: Mutex<Threads>,
    history_tx: Mutex<Option<SyncSender<HistoryMsg>>>,
    history_bytes: AtomicU64,
    history_error: Mutex<Option<String>>,
    replay_history_error: Option<String>,
    history_path: Mutex<Option<PathBuf>>,
    engine_error: Mutex<Option<String>>,
    waker: Waker,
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
        stop_worker_wait(&self.stop, &self.latest_plan, &self.latest_condvar);
        self.waker.notify();
        {
            // Do not hold `latest_plan` here: `publish_plan` takes `plan` then
            // `latest_plan`, and a reverse order would deadlock.
            let _plan = lock_recover(&self.plan);
            self.plan_condvar.notify_all();
        }
        let _guard = lock_recover(&self.results.signal);
        self.results.condvar.notify_all();
    }

    fn set_history_error(&self, message: String) {
        let mut slot = lock_recover(&self.history_error);
        if slot.is_none() {
            *slot = Some(message);
            drop(slot);
            self.bump();
        }
    }

    fn note_engine_error(&self, message: impl Into<String>) {
        let mut slot = lock_recover(&self.engine_error);
        if slot.is_none() {
            *slot = Some(message.into());
            drop(slot);
            self.bump();
        }
    }

    fn recorded_history_error(&self) -> Option<String> {
        lock_recover(&self.history_error)
            .clone()
            .or_else(|| self.replay_history_error.clone())
    }

    fn send_history(&self, message: HistoryMsg) {
        let mut slot = lock_recover(&self.history_tx);
        let Some(sender) = slot.as_ref() else {
            return;
        };
        match sender.try_send(message) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                slot.take();
                drop(slot);
                self.set_history_error("history queue full; recording stopped".to_string());
            }
            Err(TrySendError::Disconnected(_)) => {
                slot.take();
                drop(slot);
                let mut error = lock_recover(&self.history_error);
                if error.is_none() {
                    *error = Some("history writer stopped; recording stopped".to_string());
                    drop(error);
                    self.bump();
                }
            }
        }
    }

    fn finish_recording(&self) {
        let mut slot = lock_recover(&self.history_tx);
        if let Some(sender) = slot.take() {
            let _ = sender.try_send(HistoryMsg::Finish);
            // Dropping the sender also lets the writer drain and finish if the
            // finish message could not be queued.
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

    fn publish_plan(&self, mut plan: TickPlan) {
        let mut queue = lock_recover(&self.plan);
        while queue.len() >= PLAN_QUEUE_CAPACITY
            && !self.stop.load(Ordering::SeqCst)
            && !self.paused.load(Ordering::SeqCst)
        {
            let (guard, _) = self
                .plan_condvar
                .wait_timeout(queue, Duration::from_millis(IDLE_WAKE_FALLBACK_MS))
                .unwrap_or_else(PoisonError::into_inner);
            queue = guard;
        }
        if !self.stop.load(Ordering::SeqCst) && !self.paused.load(Ordering::SeqCst) {
            // Stamp the publication time after any queue-capacity wait and
            // immediately before the plan becomes visible. Stamping earlier
            // would let a full queue push the collector's deadline into the
            // past, so every hop of a delivered tick would look like a
            // timeout.
            plan.published_at = Instant::now();
            *lock_recover(&self.latest_plan) = Some(plan);
            self.latest_condvar.notify_all();
            queue.push_back(plan);
            self.plan_condvar.notify_all();
        }
    }

    fn wait_for_results(&self, plan: &TickPlan) -> [Option<ProbeOutcome>; MAX_HOPS] {
        let timeout_ms = u64::try_from(plan.timeout.as_millis()).unwrap_or(u64::MAX);
        let slack_ms = plan
            .interval_ms
            .saturating_sub(timeout_ms)
            .saturating_sub(2)
            .min(COLLECT_SLACK_MS);
        let deadline = plan
            .published_at
            .checked_add(plan.timeout)
            .and_then(|instant| instant.checked_add(Duration::from_millis(slack_ms)))
            .unwrap_or(plan.published_at);
        let active_mask = plan.active_mask & hop_mask(self.max_hops);
        let bucket_index = (plan.tick_id as usize) % RESULT_QUEUE_CAPACITY;
        let mut signal = lock_recover(&self.results.signal);
        loop {
            let (mask_tick, ready_mask) = signal[bucket_index];
            let ready = active_mask == 0
                || (mask_tick == plan.tick_id && (ready_mask & active_mask) == active_mask);
            if ready || self.stop.load(Ordering::SeqCst) {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            // Every result store and the stop signal notify while holding
            // `results.signal`, so this wait cannot miss a wake-up. Sleep until
            // the plan deadline (bounded by the fallback) instead of polling in
            // short slices.
            let wait = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(RESULT_WAIT_FALLBACK_MS))
                .max(Duration::from_millis(1));
            let (guard, _) = self
                .results
                .condvar
                .wait_timeout(signal, wait)
                .unwrap_or_else(PoisonError::into_inner);
            signal = guard;
        }
        drop(signal);

        let mut outcomes = [None; MAX_HOPS];
        for (slot, outcome) in outcomes.iter_mut().enumerate() {
            if active_mask & (1_u64 << slot) != 0 {
                *outcome = self.results.take(slot, plan.tick_id);
            }
        }
        outcomes
    }

    /// Fold one assembled frame into statistics, route, timeline, and history.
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
        let mut history_route = None;
        let mut history_interval = None;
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
                    // A router's time-exceeded message carries a real RTT for
                    // that hop. A destination-unreachable is a loss: recording
                    // the ICMP error's round trip as a successful reply would
                    // hide the outage and diverge from the history format.
                    ProbeStatus::Reply | ProbeStatus::TimeExceeded => outcome.rtt_tenths,
                    ProbeStatus::Unreachable | ProbeStatus::Timeout => None,
                });
                let rtt = rtt.filter(|rtt| *rtt != NO_REPLY);
                tick.set_rtt(slot as u8 + 1, rtt);
                stats.record(rtt);
            }

            let mut route_dirty = false;
            if target_changed {
                // A DNS address change is a genuine new route: drop all
                // multipath candidates so old alternates cannot influence the
                // rebuilt path.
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
                        route_dirty = true;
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
                            route_dirty = true;
                        }
                    }
                }
            }

            if discovery {
                self.update_discovery(&mut state, active_mask, outcomes);
            }
            // Record the target route length, not the temporary expansion
            // window: replay uses this field to identify the target lane, and
            // writing the probed hop count would point it at a router during
            // route re-expansion.
            let recorded_hops = if state.route_len > 0 {
                state.route_len
            } else {
                state.active_hops
            }
            .clamp(1, self.max_hops);
            if recorded_hops != state.last_active_recorded {
                state.last_active_recorded = recorded_hops;
                route_dirty = true;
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

            if route_dirty && recorded_hops > 0 {
                history_route = Some((tick_ms, recorded_hops, Box::new(state.route.clone())));
            }
            let interval_ms = interval_ms.min(u64::from(u32::MAX)) as u32;
            if interval_ms != state.last_interval_recorded {
                history_interval = Some((tick_ms, interval_ms));
                state.last_interval_recorded = interval_ms;
            }
            state.ticks = state.ticks.saturating_add(1);
            (tick, backwards, interval_changed)
        };
        if let Some(backwards) = clock_backwards {
            // Best effort: a closed stderr must never panic the collector.
            let _ = writeln!(
                io::stderr(),
                "mtrg: system clock moved backwards by {backwards} ms; clamping timestamps"
            );
        }

        if let Some(ptr) = &self.ptr {
            for address in responders.iter().flatten() {
                ptr.request(*address);
            }
        }
        if let Some(asn) = &self.asn {
            for address in responders.iter().flatten() {
                asn.request(*address);
            }
        }
        if let Some((unix_ms, active_hops, route)) = history_route {
            self.send_history(HistoryMsg::Route {
                unix_ms,
                active_hops,
                route,
            });
        }
        if let Some((unix_ms, interval_ms)) = history_interval {
            self.send_history(HistoryMsg::Interval {
                unix_ms,
                interval_ms,
            });
        }
        self.send_history(HistoryMsg::Tick(tick));
        {
            let mut timeline = write_recover(&self.timeline);
            if interval_changed {
                timeline.set_cadence(interval_ms);
            }
            timeline.push(tick);
        }
        self.bump();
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
            let outcome = outcomes.get(slot).copied().flatten();
            if outcome.is_some_and(|outcome| {
                outcome.status == ProbeStatus::Reply && outcome.responder == state.resolved
            }) {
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

impl Monitor {
    /// Start a live monitor for `cfg`.
    ///
    /// A configuration with `demo = true` is routed to [`Self::demo`] with a
    /// fixed seed, so callers that only use `start` still get the synthetic
    /// transport and no sockets.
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
        let mut resolver_stop = None;
        if let Ok(address) = config.target.parse::<IpAddr>() {
            match (config.ip_version, address) {
                (IpVersion::V4, IpAddr::V6(_)) => {
                    lock_recover(&target).error = Some(format!(
                        "cannot resolve {}: IPv6 address rejected in IPv4-only mode",
                        config.target
                    ));
                }
                (IpVersion::V6, IpAddr::V4(_)) => {
                    lock_recover(&target).error = Some(format!(
                        "cannot resolve {}: IPv4 address rejected in IPv6-only mode",
                        config.target
                    ));
                }
                _ => {
                    lock_recover(&target).address = Some(address);
                }
            }
        } else {
            let stop = Arc::new(ResolverStop::new());
            start_target_resolver(
                config.target.clone(),
                Arc::clone(&ip_version),
                Arc::clone(&target),
                Arc::clone(&generation),
                Arc::clone(&stop),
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
            Some(PtrResolver::new(true))
        };
        let asn = if config.no_rdns {
            None
        } else {
            Some(AsnResolver::new(true))
        };
        let transport = endpoints
            .first()
            .map_or("ICMP", |endpoint| endpoint.name())
            .to_string();
        let inner = Arc::new(Inner {
            mode: Mode::Live,
            target_name: config.target.clone(),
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
            latest_condvar: Condvar::new(),
            results: ResultBoard::new(),
            threads: Mutex::new(Threads::default()),
            history_tx: Mutex::new(None),
            history_bytes: AtomicU64::new(0),
            history_error: Mutex::new(None),
            replay_history_error: None,
            history_path: Mutex::new(None),
            engine_error: Mutex::new(None),
            waker: Waker::default(),
        });

        setup_history(&inner, &config, started, false);
        if let Err(error) = spawn_live_threads(&inner, endpoints, config.timeout_ms) {
            shutdown(&inner);
            return Err(error);
        }
        Ok(Arc::new(Monitor { inner }))
    }

    /// Open a recorded session read-only.
    ///
    /// `retain_hours` is clamped to the documented 1..=168 range, so a direct
    /// caller cannot load more history than the live ring would retain.
    pub fn replay(path: &Path, retain_hours: u32) -> io::Result<Arc<Self>> {
        let retain_hours = clamp_retain_hours(retain_hours);
        let mut reader = HistoryReader::open(path).map_err(history_io)?;
        let meta = reader.meta().clone();
        let file_len = reader.file_len();
        let loaded = reader.load(retain_hours).map_err(history_io)?;
        let crate::history::LoadedHistory {
            meta: _,
            ticks,
            events,
            truncated_at,
            trailing_bytes,
        } = loaded;

        let mut state = EngineState::new(meta.max_hops, u64::from(meta.initial_interval_ms));
        let min_interval = events
            .iter()
            .filter_map(|event| match event {
                HistoryEvent::Interval { interval_ms, .. } => Some(u64::from(*interval_ms)),
                HistoryEvent::Route { .. } => None,
            })
            .min()
            .unwrap_or(u64::from(meta.initial_interval_ms))
            .min(u64::from(meta.initial_interval_ms));
        let mut route = Route::default();
        let mut interval_ms = u64::from(meta.initial_interval_ms);
        let mut event_index = 0;
        let mut last_mask = 0_u64;
        let mut last_tick_ms = None;
        for tick in &ticks {
            while event_index < events.len() {
                let event = &events[event_index];
                let event_ms = match event {
                    HistoryEvent::Route { unix_ms, .. }
                    | HistoryEvent::Interval { unix_ms, .. } => *unix_ms,
                };
                if event_ms > tick.unix_ms {
                    break;
                }
                apply_replay_event(
                    &mut state,
                    event,
                    &mut route,
                    &mut interval_ms,
                    meta.max_hops,
                );
                event_index += 1;
            }
            for (slot, stats) in state
                .hop_stats
                .iter_mut()
                .enumerate()
                .take(usize::from(meta.max_hops))
            {
                let ttl = slot as u8 + 1;
                if tick.active(ttl) {
                    stats.record(tick.rtt(ttl));
                }
            }
            state.ticks = state.ticks.saturating_add(1);
            state.last_tick_ms = Some(tick.unix_ms);
            last_mask = tick.active_mask;
            last_tick_ms = Some(tick.unix_ms);
        }
        while event_index < events.len() {
            apply_replay_event(
                &mut state,
                &events[event_index],
                &mut route,
                &mut interval_ms,
                meta.max_hops,
            );
            event_index += 1;
        }
        let timeline = Timeline::adopt(ticks, retain_hours, min_interval, meta.max_hops);
        state.route = route;
        state.interval_ms = interval_ms;
        state.last_interval_recorded = interval_ms.min(u64::from(u32::MAX)) as u32;

        // A file written by an older build may have stored the re-expansion
        // window instead of the target TTL. When the target is an IP literal,
        // recover the correct lane by finding that address in the final route.
        // Hostname targets cannot be recovered without a format change; newer
        // files record the target route length directly.
        if let Ok(target) = meta.target.parse::<IpAddr>() {
            if let Some(ttl) = (1..=meta.max_hops).find(|ttl| state.route.get(*ttl) == Some(target))
            {
                state.route_len = ttl;
                state.active_hops = ttl.max(1);
            }
        }
        let highest = (u64::BITS - last_mask.leading_zeros()) as u8;
        let resolved = meta
            .target
            .parse::<IpAddr>()
            .ok()
            .or_else(|| state.route.get(state.route_len));
        let target_ttl = (state.route_len > 0).then(|| state.route_len.min(meta.max_hops));
        state.active_hops = match target_ttl {
            Some(ttl) => ttl.max(1),
            None if last_tick_ms.is_some() => highest.min(meta.max_hops),
            None => 0,
        };
        state.last_active_recorded = state.active_hops;
        state.target_ttl = target_ttl;
        state.resolved = resolved;

        let mut warnings = Vec::new();
        if let Some(offset) = truncated_at {
            warnings.push(format!("history truncated at byte {offset}"));
        }
        if trailing_bytes > 0 {
            warnings.push(format!(
                "history has {trailing_bytes} trailing bytes after END"
            ));
        }
        let replay_error = if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("; "))
        };

        let generation = u64::from(state.ticks > 0);
        let target = Arc::new(Mutex::new(TargetResolution {
            address: state.resolved,
            error: None,
            attempts: 0,
        }));
        let inner = Arc::new(Inner {
            mode: Mode::Replay,
            target_name: meta.target.clone(),
            transport: "REPLAY".to_string(),
            max_hops: meta.max_hops,
            started_unix_ms: meta.created_unix_ms,
            state: Mutex::new(state),
            timeline: std::sync::RwLock::new(timeline),
            target,
            ptr: None,
            asn: None,
            resolver_stop: None,
            generation: Arc::new(AtomicU64::new(generation)),
            stop: AtomicBool::new(false),
            stop_done: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            interval_ms: AtomicU64::new(interval_ms),
            pending_interval_ms: AtomicU64::new(0),
            packet_size: AtomicU16::new(DEFAULT_PACKET_SIZE),
            dscp: AtomicU8::new(DEFAULT_DSCP),
            ip_version: Arc::new(AtomicU8::new(encode_ip_version(IpVersion::Auto))),
            plan: Mutex::new(VecDeque::new()),
            plan_condvar: Condvar::new(),
            latest_plan: Mutex::new(None),
            latest_condvar: Condvar::new(),
            results: ResultBoard::new(),
            threads: Mutex::new(Threads::default()),
            history_tx: Mutex::new(None),
            history_bytes: AtomicU64::new(file_len),
            history_error: Mutex::new(None),
            replay_history_error: replay_error,
            history_path: Mutex::new(Some(path.to_path_buf())),
            engine_error: Mutex::new(None),
            waker: Waker::default(),
        });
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
        let started = now.saturating_sub(prefill_count.saturating_mul(interval_ms));

        let mut state = EngineState::new(max_hops, interval_ms);
        state.resolved = Some(DEMO_TARGET);
        state.active_hops = hops;
        state.last_active_recorded = hops;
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
            attempts: 1,
        }));
        let demo_asn = AsnResolver::new(false);
        demo_asn.insert_static(DEMO_TARGET, 64512);
        let inner = Arc::new(Inner {
            mode: Mode::Demo,
            target_name: config.target.clone(),
            transport: "DEMO".to_string(),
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
            packet_size: AtomicU16::new(DEFAULT_PACKET_SIZE),
            dscp: AtomicU8::new(DEFAULT_DSCP),
            ip_version: Arc::new(AtomicU8::new(encode_ip_version(IpVersion::Auto))),
            plan: Mutex::new(VecDeque::new()),
            plan_condvar: Condvar::new(),
            latest_plan: Mutex::new(None),
            latest_condvar: Condvar::new(),
            results: ResultBoard::new(),
            threads: Mutex::new(Threads::default()),
            history_tx: Mutex::new(None),
            history_bytes: AtomicU64::new(0),
            history_error: Mutex::new(None),
            replay_history_error: None,
            history_path: Mutex::new(None),
            engine_error: Mutex::new(None),
            waker: Waker::default(),
        });

        setup_history(&inner, &config, started, true);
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
                inner.finish_recording();
                return Err(io::Error::new(
                    error.kind(),
                    format!("cannot start the demo thread: {error}"),
                ));
            }
        }
        Ok(Arc::new(Monitor { inner }))
    }
}

fn apply_replay_event(
    state: &mut EngineState,
    event: &HistoryEvent,
    route: &mut Route,
    interval_ms: &mut u64,
    max_hops: u8,
) {
    match event {
        HistoryEvent::Route {
            unix_ms,
            active_hops,
            route: new_route,
        } => {
            for slot in 0..usize::from(max_hops) {
                let ttl = slot as u8 + 1;
                let old = route.get(ttl);
                let new = if ttl <= *active_hops {
                    new_route.get(ttl)
                } else {
                    None
                };
                if old != new {
                    state.note_route_change(ttl);
                    state.note_route_event(RouteEvent {
                        unix_ms: *unix_ms,
                        ttl,
                        old,
                        new,
                    });
                }
            }
            *route = (**new_route).clone();
            state.route_len = *active_hops;
            state.active_hops = (*active_hops).min(max_hops).max(1);
        }
        HistoryEvent::Interval {
            interval_ms: new_interval,
            ..
        } => {
            *interval_ms = u64::from(*new_interval);
            state.interval_ms = u64::from(*new_interval);
            state.last_interval_recorded = *new_interval;
        }
    }
}

fn history_target(target: &str) -> String {
    let mut end = target.len().min(63);
    while !target.is_char_boundary(end) {
        end -= 1;
    }
    target[..end].to_string()
}

/// Start history recording only when the user asked for an explicit file.
///
/// Without `--history <PATH>` the session is memory-only: the engine resolves
/// no state directory, creates no directory, and spawns no writer thread.
/// `--no-save` still wins over an explicit path.
fn setup_history(inner: &Arc<Inner>, config: &MonitorConfig, created_unix_ms: u64, demo: bool) {
    if config.no_save {
        return;
    }
    let Some(path) = config.history_path.as_ref() else {
        return;
    };
    let meta = HistoryMeta::new(
        config.max_hops,
        demo,
        config.interval_ms.min(u64::from(u32::MAX)) as u32,
        created_unix_ms,
        history_target(&config.target),
    );

    let writer = match HistoryWriter::create_with_cap(path, &meta, config.history_max_bytes) {
        Ok(writer) => writer,
        Err(error) => {
            inner.set_history_error(format!(
                "cannot create history file {}: {error}",
                path.display()
            ));
            return;
        }
    };

    *lock_recover(&inner.history_path) = Some(path.clone());
    inner
        .history_bytes
        .store(writer.bytes_written(), Ordering::SeqCst);
    let (sender, receiver) = mpsc::sync_channel::<HistoryMsg>(HISTORY_QUEUE_CAPACITY);
    let writer_inner = Arc::clone(inner);
    let spawned = thread::Builder::new()
        .name("mtrg-history".to_string())
        .stack_size(THREAD_STACK_BYTES)
        .spawn(move || writer_loop(receiver, writer, writer_inner));
    match spawned {
        Ok(handle) => {
            *lock_recover(&inner.history_tx) = Some(sender);
            lock_recover(&inner.threads).writer = Some(handle);
        }
        Err(error) => {
            inner.set_history_error(format!("cannot start the history writer thread: {error}"));
        }
    }
}

fn spawn_live_threads(
    inner: &Arc<Inner>,
    endpoints: Vec<Box<dyn Probe>>,
    config_timeout_ms: u64,
) -> io::Result<()> {
    for (slot, endpoint) in endpoints.into_iter().enumerate() {
        let worker_inner = Arc::clone(inner);
        let handle = thread::Builder::new()
            .name(format!("mtrg-hop-{}", slot + 1))
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || worker_loop(worker_inner, endpoint, slot))?;
        lock_recover(&inner.threads).workers.push(handle);
    }

    let collector_inner = Arc::clone(inner);
    let collector_guard = Arc::clone(inner);
    let collector = thread::Builder::new()
        .name("mtrg-collector".to_string())
        .stack_size(THREAD_STACK_BYTES)
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| collector_loop(collector_inner)));
            if outcome.is_err() {
                collector_guard.note_engine_error("collector thread panicked");
                collector_guard.signal_stop();
            }
        })?;
    lock_recover(&inner.threads).collector = Some(collector);

    let scheduler_inner = Arc::clone(inner);
    let scheduler = thread::Builder::new()
        .name("mtrg-scheduler".to_string())
        .stack_size(THREAD_STACK_BYTES)
        .spawn(move || {
            let guard = Arc::clone(&scheduler_inner);
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                scheduler_loop(scheduler_inner, config_timeout_ms);
            }));
            if outcome.is_err() {
                guard.note_engine_error("scheduler thread panicked");
                guard.signal_stop();
            }
        })?;
    lock_recover(&inner.threads).scheduler = Some(scheduler);
    Ok(())
}

fn scheduler_loop(inner: Arc<Inner>, config_timeout_ms: u64) {
    let mut next_deadline: Option<Instant> = None;
    let mut tick_id = 0_u64;
    let mut was_paused = false;
    loop {
        // Snapshot the wake sequence before checking the state it guards. A
        // stop/pause/plan notification that races with the checks below changes
        // the sequence, so the wait returns immediately instead of sleeping
        // until the next deadline (up to a 10 s interval).
        let observed = inner.waker.sequence();
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        if inner.paused.load(Ordering::SeqCst) {
            next_deadline = None;
            was_paused = true;
            inner
                .waker
                .wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            continue;
        }
        if was_paused {
            was_paused = false;
            let interval = inner.interval_ms.load(Ordering::SeqCst);
            next_deadline = Some(Instant::now() + Duration::from_millis(interval));
        }

        let address = lock_recover(&inner.target).address;
        let Some(address) = address else {
            next_deadline = None;
            // The target resolver has no waker, so a short poll is the only way
            // to notice a first successful resolution. It runs only while the
            // target is unresolved and stops once an address is published.
            inner.waker.wait(observed, Duration::from_millis(200));
            continue;
        };

        if let Some(interval) = inner.take_pending_interval() {
            inner.interval_ms.store(interval, Ordering::SeqCst);
            let now = Instant::now();
            let capped = now + Duration::from_millis(interval);
            if let Some(deadline) = next_deadline {
                if deadline > capped {
                    next_deadline = Some(capped);
                }
            }
        }

        let now = Instant::now();
        let deadline = next_deadline.unwrap_or(now);
        if now < deadline {
            inner
                .waker
                .wait(observed, deadline.saturating_duration_since(now));
            continue;
        }

        let (active_mask, target_changed) = {
            let mut state = lock_recover(&inner.state);
            let changed = state.resolved != Some(address);
            if changed {
                state.resolved = Some(address);
                state.route_len = 0;
                state.active_hops = inner.max_hops;
                state.target_ttl = None;
                state.target_timeouts = 0;
                state.expand_left = 0;
                for path in &mut state.paths {
                    *path = HopPathState::default();
                }
            }
            let hops = state.active_hops.clamp(1, inner.max_hops);
            (hop_mask(hops), changed)
        };

        let interval = inner.interval_ms.load(Ordering::SeqCst);
        let timeout = effective_timeout_ms(config_timeout_ms, interval);
        tick_id = tick_id.wrapping_add(1);
        let plan = TickPlan {
            tick_id,
            unix_ms: wall_ms(),
            active_mask,
            target: address,
            target_changed,
            timeout: Duration::from_millis(timeout),
            interval_ms: interval,
            payload_len: inner.packet_size.load(Ordering::Relaxed),
            dscp: inner.dscp.load(Ordering::Relaxed),
            // Re-stamped by `publish_plan` after any queue-capacity wait.
            published_at: Instant::now(),
        };
        inner.publish_plan(plan);

        let mut next = deadline
            .checked_add(Duration::from_millis(interval))
            .unwrap_or_else(Instant::now);
        if next <= Instant::now() {
            next = Instant::now() + Duration::from_millis(interval);
        }
        next_deadline = Some(next);
    }
}

fn worker_loop(inner: Arc<Inner>, mut endpoint: Box<dyn Probe>, slot: usize) {
    let mut seen_tick = 0_u64;
    loop {
        let Some(plan) = wait_for_worker_plan(
            &inner.stop,
            &inner.latest_plan,
            &inner.latest_condvar,
            seen_tick,
        ) else {
            return;
        };
        seen_tick = plan.tick_id;
        if plan.active_mask & (1_u64 << slot) == 0 {
            continue;
        }
        let ttl = (slot + 1) as u8;
        let outcome = match catch_unwind(AssertUnwindSafe(|| {
            endpoint.probe(ProbeRequest {
                target: plan.target,
                ttl,
                timeout: plan.timeout,
                payload_len: plan.payload_len,
                dscp: plan.dscp,
            })
        })) {
            Ok(outcome) => outcome,
            Err(_) => {
                inner.note_engine_error(format!("probe worker for hop {ttl} panicked"));
                ProbeOutcome::timeout()
            }
        };
        inner.results.store(
            slot,
            ResultEntry {
                tick_id: plan.tick_id,
                outcome,
            },
        );
    }
}

fn collector_loop(inner: Arc<Inner>) {
    loop {
        let plan = {
            let mut queue = lock_recover(&inner.plan);
            loop {
                if inner.stop.load(Ordering::SeqCst) {
                    inner.finish_recording();
                    return;
                }
                if let Some(plan) = queue.pop_front() {
                    inner.plan_condvar.notify_all();
                    break plan;
                }
                let (guard, _) = inner
                    .plan_condvar
                    .wait_timeout(queue, Duration::from_millis(IDLE_WAKE_FALLBACK_MS))
                    .unwrap_or_else(PoisonError::into_inner);
                queue = guard;
            }
        };
        let outcomes = inner.wait_for_results(&plan);
        if inner.stop.load(Ordering::SeqCst) {
            inner.finish_recording();
            return;
        }
        inner.ingest_frame(
            plan.unix_ms,
            plan.active_mask,
            &outcomes,
            plan.interval_ms,
            plan.target_changed,
            true,
        );
    }
}

fn writer_loop(receiver: Receiver<HistoryMsg>, mut writer: HistoryWriter, inner: Arc<Inner>) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        loop {
            match receiver.recv() {
                Ok(HistoryMsg::Route {
                    unix_ms,
                    active_hops,
                    route,
                }) => {
                    if let Err(error) = writer.write_route(unix_ms, active_hops, &route) {
                        inner.set_history_error(error.to_string());
                        let _ = writer.finish(wall_ms());
                        break;
                    }
                }
                Ok(HistoryMsg::Interval {
                    unix_ms,
                    interval_ms,
                }) => {
                    if let Err(error) = writer.write_interval(unix_ms, interval_ms) {
                        inner.set_history_error(error.to_string());
                        let _ = writer.finish(wall_ms());
                        break;
                    }
                }
                Ok(HistoryMsg::Tick(tick)) => {
                    if let Err(error) = writer.write_tick(&tick) {
                        inner.set_history_error(error.to_string());
                        let _ = writer.finish(wall_ms());
                        break;
                    }
                }
                Ok(HistoryMsg::Finish) | Err(mpsc::RecvError) => {
                    if let Err(error) = writer.finish(wall_ms()) {
                        inner.set_history_error(error.to_string());
                    }
                    break;
                }
            }
            inner
                .history_bytes
                .store(writer.bytes_written(), Ordering::SeqCst);
        }
    }));
    if result.is_err() {
        inner.set_history_error("history writer thread panicked".to_string());
    }
    inner
        .history_bytes
        .store(writer.bytes_written(), Ordering::SeqCst);
}

fn shutdown(inner: &Arc<Inner>) {
    inner.signal_stop();
    let threads = lock_recover(&inner.threads).take();
    join_handle(inner, threads.scheduler);
    join_handle(inner, threads.demo);
    // One deadline covers the whole worker set: blocked probes must not add up
    // to N × budget when many hops are in flight.
    let worker_deadline = Instant::now() + SHUTDOWN_JOIN_BUDGET;
    for joined in join_workers_bounded(threads.workers, worker_deadline) {
        if !joined {
            inner.note_engine_error("a worker thread panicked");
        }
    }
    join_handle(inner, threads.collector);
    inner.finish_recording();
    join_writer_bounded(inner, threads.writer, Instant::now() + SHUTDOWN_JOIN_BUDGET);
    inner.bump();
}

/// Join the history writer under the shutdown budget.
///
/// A writer blocked in `flush`/`sync_all` (a stalled network mount or full
/// disk) must not hang process exit. It is detached at the deadline; the file
/// remains readable to its last complete block.
fn join_writer_bounded(inner: &Arc<Inner>, handle: Option<JoinHandle<()>>, deadline: Instant) {
    let Some(handle) = handle else {
        return;
    };
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    if handle.join().is_err() {
        inner.note_engine_error("the history writer thread panicked");
    }
}

fn join_handle(inner: &Arc<Inner>, handle: Option<JoinHandle<()>>) {
    if let Some(handle) = handle {
        if handle.join().is_err() {
            inner.note_engine_error("a monitor thread panicked");
        }
    }
}

/// Join the worker set under one shared `deadline`.
///
/// Polls `is_finished()` across all remaining handles so a single blocked
/// probe cannot head-of-line block joining faster workers or hide their
/// panics. Any worker still running at `deadline` is detached.
fn join_workers_bounded(handles: Vec<JoinHandle<()>>, deadline: Instant) -> Vec<bool> {
    let mut results = Vec::with_capacity(handles.len());
    let mut pending = handles;
    loop {
        let mut i = 0;
        while i < pending.len() {
            if pending[i].is_finished() {
                let handle = pending.swap_remove(i);
                results.push(handle.join().is_ok());
            } else {
                i += 1;
            }
        }
        if pending.is_empty() || Instant::now() >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    results
}

// ---------------------------------------------------------------------------
// Demo synthesis
// ---------------------------------------------------------------------------

fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

fn demo_address(ttl: u8, index: u64, hops: u8) -> IpAddr {
    if ttl == hops {
        return DEMO_TARGET;
    }
    let v4 = match ttl {
        1 => Ipv4Addr::new(192, 168, 1, 1),
        2 => Ipv4Addr::new(10, 0, 0, 1),
        7 => {
            if index >= 240 {
                Ipv4Addr::new(10, 8, 0, 7)
            } else {
                Ipv4Addr::new(10, 7, 0, 7)
            }
        }
        _ => Ipv4Addr::new(10, 0, 0, ttl),
    };
    IpAddr::V4(v4)
}

fn demo_loss(index: u64, ttl: u8, hops: u8) -> bool {
    let target_burst =
        ttl == hops && ((420..432).contains(&(index % 600)) || (570..582).contains(&(index % 600)));
    let hop_burst = ttl == 7 && (100..112).contains(&(index % 240));
    let third_burst = ttl == 3 && (60..68).contains(&(index % 480));
    target_burst || hop_burst || third_burst
}

fn demo_frame(seed: u64, index: u64, hops: u8) -> (u64, [Option<ProbeOutcome>; MAX_HOPS]) {
    let mut mask = 0_u64;
    let mut outcomes = [None; MAX_HOPS];
    for ttl in 1..=hops {
        let slot = usize::from(ttl - 1);
        mask |= 1_u64 << slot;
        if demo_loss(index, ttl, hops) {
            outcomes[slot] = Some(ProbeOutcome::timeout());
            continue;
        }
        let base_tenths = 20_i32 + i32::from(ttl) * 20;
        let phase = index as f64 * 0.11 + f64::from(ttl) * 0.7;
        let wave_tenths = (phase.sin() * 20.0).round() as i32;
        let jitter_tenths =
            (splitmix64(seed ^ index.wrapping_mul(0xD6E8_FEB8_6659_FD93) ^ u64::from(ttl)) % 25)
                as i32;
        let rtt =
            (base_tenths + wave_tenths + jitter_tenths).clamp(1, i32::from(u16::MAX - 1)) as u16;
        outcomes[slot] = Some(ProbeOutcome {
            status: if ttl == hops {
                ProbeStatus::Reply
            } else {
                ProbeStatus::TimeExceeded
            },
            responder: Some(demo_address(ttl, index, hops)),
            rtt_tenths: Some(rtt),
        });
    }
    (mask, outcomes)
}

fn demo_loop(inner: Arc<Inner>, seed: u64, mut index: u64, hops: u8) {
    let interval = Duration::from_millis(inner.interval_ms.load(Ordering::SeqCst));
    let mut next = Instant::now() + interval;
    loop {
        let observed = inner.waker.sequence();
        if inner.stop.load(Ordering::SeqCst) {
            inner.finish_recording();
            return;
        }
        if inner.paused.load(Ordering::SeqCst) {
            next = Instant::now() + Duration::from_millis(inner.interval_ms.load(Ordering::SeqCst));
            inner
                .waker
                .wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            continue;
        }
        if let Some(new_interval) = inner.take_pending_interval() {
            inner.interval_ms.store(new_interval, Ordering::SeqCst);
            let now = Instant::now();
            let capped = now + Duration::from_millis(new_interval);
            if next > capped {
                next = capped;
            }
        }
        let now = Instant::now();
        if now < next {
            // Sleep for the actual remaining time. Pause, stop, and interval
            // notifications go through `Waker`, so there is nothing to poll
            // for; the fallback only bounds a missed notification.
            let wait = next
                .saturating_duration_since(now)
                .min(Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            inner.waker.wait(observed, wait);
            continue;
        }

        let interval_ms = inner.interval_ms.load(Ordering::SeqCst);
        let unix_ms = wall_ms();
        let (mask, outcomes) = demo_frame(seed, index, hops);
        inner.ingest_frame(unix_ms, mask, &outcomes, interval_ms, false, false);
        index = index.wrapping_add(1);

        next = next
            .checked_add(Duration::from_millis(interval_ms))
            .unwrap_or_else(Instant::now);
        if next <= Instant::now() {
            next = Instant::now() + Duration::from_millis(interval_ms);
        }
    }
}

impl MonitorSource for Monitor {
    fn snapshot(&self) -> Snapshot {
        let inner = &self.inner;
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
            let resolved = target_address.or(state.resolved);
            let (active_hops, route_len, hops) =
                snapshot_hop_rows(&state, inner.mode, resolved, inner.max_hops);
            (
                resolved,
                state.interval_ms,
                route_len,
                active_hops,
                state.ticks,
                state.last_tick_ms,
                state.route_events.iter().cloned().collect::<Vec<_>>(),
                hops,
                state.target_ttl,
            )
        };
        // The state lock is released above. Fill display-only resolver data and
        // read the timeline under their own locks, never while holding `state`,
        // so a slow PTR/ASN cache lock cannot block the collector behind a UI
        // snapshot.
        fill_hop_metadata(
            &mut hops,
            |address| inner.ptr.as_ref().and_then(|ptr| ptr.lookup(address)),
            |address| inner.asn.as_ref().and_then(|asn| asn.lookup(address)),
        );
        let resolving = inner.mode != Mode::Replay && resolved.is_none();
        let target_ttl = if resolving { None } else { target_ttl };

        let (span, recent_loss_pct) = {
            let timeline = read_recover(&inner.timeline);
            let span = timeline
                .span()
                .map(|(first, last)| last.saturating_sub(first))
                .unwrap_or(0);
            let ttl = target_ttl.or(if route_len > 0 { Some(route_len) } else { None });
            let loss = ttl.map_or(0.0, |ttl| timeline.recent_loss_pct(ttl, RECENT_LOSS_TICKS));
            (span, loss)
        };

        let state = match inner.mode {
            Mode::Replay => RunState::Replay,
            Mode::Live | Mode::Demo if inner.stop.load(Ordering::SeqCst) => RunState::Stopped,
            Mode::Live | Mode::Demo if resolved.is_none() => RunState::Resolving,
            Mode::Live | Mode::Demo if inner.paused.load(Ordering::SeqCst) => RunState::Paused,
            Mode::Live | Mode::Demo => RunState::Live,
        };
        let history_path = lock_recover(&inner.history_path).clone();
        let history_bytes = inner.history_bytes.load(Ordering::SeqCst);
        let history_error = inner.recorded_history_error();
        let resolution_error = target_error.or_else(|| lock_recover(&inner.engine_error).clone());

        Snapshot {
            target: inner.target_name.clone(),
            resolved,
            transport: inner.transport.clone(),
            state,
            interval_ms,
            packet_size: inner.packet_size.load(Ordering::Relaxed),
            dscp: inner.dscp.load(Ordering::Relaxed),
            ip_version: decode_ip_version(inner.ip_version.load(Ordering::Relaxed)),
            max_hops: inner.max_hops,
            started_unix_ms: inner.started_unix_ms,
            now_unix_ms: last_tick_ms.unwrap_or(inner.started_unix_ms),
            ticks,
            active_hops,
            route_len,
            hops,
            span,
            recent_loss_pct,
            history_path,
            history_bytes,
            history_error,
            resolution_error,
            route_events,
            generation: inner.generation.load(Ordering::SeqCst),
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
        if inner.mode == Mode::Replay {
            return;
        }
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
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&interval_ms) {
            return Err(format!(
                "interval must be within {MIN_INTERVAL_MS}..={MAX_INTERVAL_MS} ms"
            ));
        }
        if self.inner.mode == Mode::Replay {
            return Err("cannot change the interval while replaying".to_string());
        }
        if self.inner.stop.load(Ordering::SeqCst) {
            return Err("monitor is stopped".to_string());
        }
        self.inner
            .pending_interval_ms
            .store(interval_ms, Ordering::SeqCst);
        self.inner.waker.notify();
        Ok(())
    }

    fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Option<Vec<WindowHopStats>> {
        Some(read_recover(&self.inner.timeline).window_stats(t0_ms, t1_ms))
    }

    fn set_packet_size(&self, packet_size: u16) -> Result<(), String> {
        if !(MIN_PACKET_SIZE..=MAX_PACKET_SIZE).contains(&packet_size) {
            return Err(format!(
                "packet size must be within {MIN_PACKET_SIZE}..={MAX_PACKET_SIZE} B"
            ));
        }
        if self.inner.mode == Mode::Replay {
            return Err("cannot change packet size while replaying".to_string());
        }
        if self.inner.stop.load(Ordering::SeqCst) {
            return Err("monitor is stopped".to_string());
        }
        if self.inner.packet_size.swap(packet_size, Ordering::SeqCst) != packet_size {
            self.inner.bump();
        }
        Ok(())
    }

    fn set_dscp(&self, dscp: u8) -> Result<(), String> {
        if dscp > MAX_DSCP {
            return Err(format!("DSCP must be within 0..={MAX_DSCP}"));
        }
        if self.inner.mode == Mode::Replay {
            return Err("cannot change DSCP while replaying".to_string());
        }
        if self.inner.stop.load(Ordering::SeqCst) {
            return Err("monitor is stopped".to_string());
        }
        if self.inner.dscp.swap(dscp, Ordering::SeqCst) != dscp {
            self.inner.bump();
        }
        Ok(())
    }

    fn set_ip_version(&self, ip_version: IpVersion) {
        if self.inner.mode != Mode::Live || self.inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let encoded = encode_ip_version(ip_version);
        if self.inner.ip_version.swap(encoded, Ordering::SeqCst) == encoded {
            return;
        }
        if let Some(stop) = &self.inner.resolver_stop {
            stop.wake();
        }
        self.inner.bump();
    }

    fn history_path(&self) -> Option<PathBuf> {
        lock_recover(&self.inner.history_path).clone()
    }

    fn stop(&self) {
        if self.inner.mode == Mode::Replay {
            self.inner.stop.store(true, Ordering::SeqCst);
            return;
        }
        if self.inner.stop_done.swap(true, Ordering::SeqCst) {
            return;
        }
        shutdown(&self.inner);
    }

    fn is_replay(&self) -> bool {
        self.inner.mode == Mode::Replay
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        for mode in [Mode::Live, Mode::Demo] {
            let (active_hops, route_len, hops) = snapshot_hop_rows(&state, mode, None, 30);
            assert_eq!((active_hops, route_len, hops.len()), (0, 0, 0));
        }

        state.active_hops = 12;
        state.route_len = 12;
        let (active_hops, route_len, hops) =
            snapshot_hop_rows(&state, Mode::Live, Some(address), 30);
        assert_eq!((active_hops, route_len), (12, 12));
        assert_eq!(hops.len(), 12);
        assert_eq!(hops[11].ttl, 12);

        // Replay still shows recorded lanes even when the target name was not
        // resolved from the file metadata.
        assert_eq!(
            snapshot_lanes(Mode::Replay, None, 30, 0),
            SnapshotLanes {
                active_hops: 30,
                route_len: 0,
            }
        );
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

        let (active_hops, route_len, hops) = snapshot_hop_rows(&state, Mode::Live, Some(target), 3);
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
                .all(|hop| hop.name.is_none() && hop.asn.is_none()),
            "resolver data must be attached only after the state lock"
        );
    }

    #[test]
    fn resolver_metadata_is_filled_from_the_hop_address() {
        let first = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let second = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        let mut hops = vec![
            HopStats::new().snapshot(1, Some(first), None, None),
            HopStats::new().snapshot(2, Some(second), None, None),
            HopStats::new().snapshot(3, None, None, None),
        ];
        fill_hop_metadata(
            &mut hops,
            |address| (address == first).then_some("router.lan".to_string()),
            |address| (address == second).then_some(64512),
        );
        assert_eq!(hops[0].name.as_deref(), Some("router.lan"));
        assert_eq!(hops[0].asn, None);
        assert_eq!(hops[1].name, None);
        assert_eq!(hops[1].asn, Some(64512));
        assert_eq!(hops[2].name, None);
        assert_eq!(hops[2].asn, None);
    }

    #[test]
    fn demo_clamps_retention_and_snapshot_keeps_resolved_metadata() {
        let config = MonitorConfig {
            target: "demo".to_string(),
            interval_ms: 1000,
            timeout_ms: 1000,
            max_hops: 30,
            packet_size: crate::config::DEFAULT_PACKET_SIZE,
            dscp: crate::config::DEFAULT_DSCP,
            ip_version: crate::config::IpVersion::Auto,
            retain_hours: u32::MAX,
            history_path: None,
            no_save: true,
            history_max_bytes: 0,
            no_rdns: true,
            demo: true,
        };
        let monitor = Monitor::demo(config, 0x4D54_5247_0000_0002).expect("demo monitor");
        let capacity = read_recover(&monitor.inner.timeline).capacity();
        let snapshot = monitor.snapshot();
        drop(monitor);

        assert_eq!(capacity, 604_800, "retention was not clamped to 168 h");
        assert_eq!(snapshot.state, RunState::Live);
        assert_eq!(snapshot.hops.len(), usize::from(DEMO_HOPS));
        let target = snapshot.hops.last().expect("target hop");
        assert_eq!(target.ttl, DEMO_HOPS);
        assert_eq!(target.addr, Some(DEMO_TARGET));
        assert_eq!(target.asn, Some(64512), "resolved ASN metadata was lost");
        assert!(target.name.is_none(), "the demo has no PTR resolver");
        assert!(
            snapshot.hops[..snapshot.hops.len() - 1]
                .iter()
                .all(|hop| hop.asn.is_none()),
            "only the demo target has a static ASN"
        );
    }

    #[test]
    fn config_rejects_control_and_bidi_characters_in_target() {
        for target in ["bad\nname", "bad\u{202E}name", "bad\u{2028}name"] {
            let config = MonitorConfig {
                target: target.to_string(),
                interval_ms: 1000,
                timeout_ms: 1000,
                max_hops: 30,
                packet_size: crate::config::DEFAULT_PACKET_SIZE,
                dscp: crate::config::DEFAULT_DSCP,
                ip_version: crate::config::IpVersion::Auto,
                retain_hours: 1,
                history_path: None,
                no_save: true,
                history_max_bytes: 0,
                no_rdns: true,
                demo: false,
            };
            assert!(validate_config(&config).is_err(), "accepted {target:?}");
        }
    }

    #[test]
    fn config_rejects_an_oversized_target() {
        let mut config = MonitorConfig {
            target: "a".repeat(MAX_TARGET_LEN + 1),
            interval_ms: 1000,
            timeout_ms: 1000,
            max_hops: 30,
            packet_size: crate::config::DEFAULT_PACKET_SIZE,
            dscp: crate::config::DEFAULT_DSCP,
            ip_version: crate::config::IpVersion::Auto,
            retain_hours: 1,
            history_path: None,
            no_save: true,
            history_max_bytes: 0,
            no_rdns: true,
            demo: false,
        };
        assert!(validate_config(&config).is_err());
        config.target = "a".repeat(MAX_TARGET_LEN);
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn worker_wait_cannot_miss_shutdown() {
        for _ in 0..100 {
            let stop = AtomicBool::new(false);
            let latest = Mutex::new(None);
            let condvar = Condvar::new();
            thread::scope(|scope| {
                let waiter = scope.spawn(|| wait_for_worker_plan(&stop, &latest, &condvar, 0));
                thread::sleep(Duration::from_millis(1));
                stop_worker_wait(&stop, &latest, &condvar);
                assert!(waiter.join().expect("worker waiter").is_none());
            });
        }
    }

    #[test]
    fn worker_waiter_wakes_promptly_on_a_new_plan() {
        let stop = AtomicBool::new(false);
        let latest = Mutex::new(None);
        let condvar = Condvar::new();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| wait_for_worker_plan(&stop, &latest, &condvar, 0));
            thread::sleep(Duration::from_millis(10));
            let plan = TickPlan {
                tick_id: 7,
                unix_ms: 1_000,
                active_mask: 1,
                target: IpAddr::V4(Ipv4Addr::LOCALHOST),
                target_changed: false,
                timeout: Duration::from_millis(1),
                interval_ms: 1_000,
                payload_len: DEFAULT_PACKET_SIZE,
                dscp: DEFAULT_DSCP,
                published_at: Instant::now(),
            };
            let began = Instant::now();
            {
                *lock_recover(&latest) = Some(plan);
                condvar.notify_all();
            }
            let seen = waiter.join().expect("worker waiter");
            assert_eq!(seen.map(|plan| plan.tick_id), Some(7));
            // The waiter's only timeout is the 30 s fallback, so returning
            // promptly here proves the plan notification did the waking.
            assert!(
                began.elapsed() < Duration::from_secs(1),
                "plan notification took {:?}",
                began.elapsed()
            );
        });
    }

    #[test]
    fn waker_notification_before_wait_is_not_lost() {
        let waker = Waker::default();
        for _ in 0..20 {
            let observed = waker.sequence();
            waker.notify();
            let began = Instant::now();
            waker.wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            assert!(
                began.elapsed() < Duration::from_millis(100),
                "wait slept through an already-published notification"
            );
        }
    }

    #[test]
    fn waker_wakes_a_sleeping_waiter() {
        // Pause, interval, and stop notifications all go through `Waker`; a
        // 30 s fallback must never be what releases this wait.
        let waker = Arc::new(Waker::default());
        let observed = waker.sequence();
        let (sender, receiver) = mpsc::channel();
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
        assert!(results.is_empty(), "blocked workers reported as joined");
        assert!(
            elapsed < Duration::from_millis(160),
            "five workers took {elapsed:?}, not one 40 ms budget"
        );

        let quick = thread::spawn(|| {});
        assert_eq!(
            join_workers_bounded(vec![quick], Instant::now() + Duration::from_secs(1)),
            vec![true]
        );
    }

    #[test]
    fn result_board_keeps_out_of_order_ticks() {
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

        // Exactly one second back is clamped without a warning.
        assert_eq!(
            clamp_tick_time(&mut state, start.saturating_sub(500)),
            (start + 501, None)
        );

        // More than one second back warns once, then stays rate-limited.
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
            assert!(
                !path.observe(Some(a), Some(responder), 2_000 + tick),
                "ordinary ECMP alternation must not look like a route change"
            );
        }
        assert_eq!(path.alternates(Some(a), 2_020), vec![b]);
        assert!(
            path.alternates(Some(a), 2_020 + ROUTE_ALTERNATE_FRESH_MS + 1)
                .is_empty(),
            "stale alternates expire"
        );
    }

    #[test]
    fn sustained_new_path_promotes_once() {
        let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
        let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
        let mut path = HopPathState::default();
        assert!(path.observe(None, Some(a), 1_000));
        assert!(!path.observe(Some(a), Some(b), 1_100));
        assert!(!path.observe(Some(a), Some(b), 2_100));
        assert!(!path.observe(Some(a), Some(b), 3_100));
        assert!(
            path.observe(Some(a), Some(b), 4_100),
            "three seconds of the same sole responder is a route change"
        );
        assert!(
            !path.observe(Some(b), Some(b), 4_200),
            "the promoted address does not promote twice"
        );
        assert_eq!(path.alternates(Some(b), 4_200), vec![a]);
    }

    #[test]
    fn timeouts_do_not_promote_a_single_stale_candidate() {
        let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
        let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
        let mut path = HopPathState::default();
        assert!(path.observe(None, Some(a), 1_000));
        // B appears once, then the path is silent: a lone sighting must not be
        // enough to replace A no matter how long A times out.
        assert!(!path.observe(Some(a), Some(b), 1_100));
        for tick in 0..10_u64 {
            assert!(!path.observe(Some(a), None, 1_200 + tick));
        }
        assert!(!path.observe(Some(a), Some(b), 1_300));
        assert!(
            path.observe(Some(a), Some(b), 4_200),
            "a returning challenger that holds for three seconds wins"
        );
    }

    #[test]
    fn changing_challengers_do_not_promote() {
        let a = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
        let b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));
        let c = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12));
        let mut path = HopPathState::default();
        assert!(path.observe(None, Some(a), 1_000));
        for (tick, address) in [(1_100, b), (2_100, c), (3_100, b), (4_100, c), (5_100, b)] {
            assert!(
                !path.observe(Some(a), Some(address), tick),
                "a different address each tick is multipath, not a route change"
            );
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
}
