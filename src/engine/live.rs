//! Live probing threads: scheduler, targeted-wakeup hop workers, collector,
//! inline fixed-capacity result board, and bounded shutdown.

use std::io;
use std::net::IpAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use crate::config::{MAX_HOPS, effective_timeout_ms};
use crate::model::hop_mask;
use crate::probe::{Probe, ProbeOutcome, ProbeRequest};
use crate::util::{lock_recover, wall_ms};

use super::path::HopPathState;
use super::{
    COLLECT_SLACK_MS, IDLE_WAKE_FALLBACK_MS, Inner, PLAN_QUEUE_CAPACITY, RESULT_WAIT_FALLBACK_MS,
    SHUTDOWN_JOIN_BUDGET, THREAD_STACK_BYTES,
};

/// Number of recent tick results retained per worker slot.
const RESULT_QUEUE_CAPACITY: usize = PLAN_QUEUE_CAPACITY + 1;

/// Number of recent ticks tracked in the completion bitmask table. Larger than
/// `RESULT_QUEUE_CAPACITY` and scanned by exact `tick_id` so modulo collisions
/// cannot drop a collector readiness mask.
const SIGNAL_RING_LEN: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(super) struct TickPlan {
    pub(super) tick_id: u64,
    pub(super) unix_ms: u64,
    pub(super) active_mask: u64,
    pub(super) target: IpAddr,
    pub(super) target_changed: bool,
    pub(super) timeout: Duration,
    pub(super) interval_ms: u64,
    pub(super) payload_len: u16,
    pub(super) dscp: u8,
    pub(super) published_at: Instant,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ResultEntry {
    pub(super) tick_id: u64,
    pub(super) outcome: ProbeOutcome,
}

/// Inline fixed-capacity per-TTL ring (zero per-slot heap allocations).
#[derive(Debug, Default)]
struct SlotRing {
    entries: [Option<ResultEntry>; RESULT_QUEUE_CAPACITY],
    len: usize,
}

impl SlotRing {
    fn push(&mut self, entry: ResultEntry) {
        if self.len > 0 && self.entries[self.len - 1].is_some_and(|e| e.tick_id == entry.tick_id) {
            self.entries[self.len - 1] = Some(entry);
            return;
        }
        if self.len >= RESULT_QUEUE_CAPACITY {
            self.entries.copy_within(1..RESULT_QUEUE_CAPACITY, 0);
            self.entries[RESULT_QUEUE_CAPACITY - 1] = Some(entry);
        } else {
            self.entries[self.len] = Some(entry);
            self.len += 1;
        }
    }

    fn take(&mut self, tick_id: u64) -> Option<ProbeOutcome> {
        let mut drop_prefix = 0;
        while drop_prefix < self.len
            && self.entries[drop_prefix].is_some_and(|e| e.tick_id < tick_id)
        {
            drop_prefix += 1;
        }
        if drop_prefix > 0 {
            self.entries.copy_within(drop_prefix..self.len, 0);
            for slot in &mut self.entries[self.len - drop_prefix..self.len] {
                *slot = None;
            }
            self.len -= drop_prefix;
        }
        for i in 0..self.len {
            if let Some(entry) = self.entries[i] {
                if entry.tick_id == tick_id {
                    self.entries.copy_within(i + 1..self.len, i);
                    self.len -= 1;
                    self.entries[self.len] = None;
                    return Some(entry.outcome);
                }
            }
        }
        None
    }

    #[cfg(test)]
    fn has_tick(&self, tick_id: u64) -> bool {
        self.entries[..self.len]
            .iter()
            .flatten()
            .any(|e| e.tick_id == tick_id)
    }
}

#[derive(Debug, Default)]
struct SignalState {
    masks: [(u64, u64); SIGNAL_RING_LEN],
    cursor: usize,
    /// `(tick_id, active_mask)` the collector is currently waiting on, if any.
    awaited: Option<(u64, u64)>,
}

impl SignalState {
    fn mark_ready(&mut self, tick_id: u64, slot: usize) -> bool {
        let bit = 1_u64 << slot;
        let ready_mask = if let Some(entry) = self.masks.iter_mut().find(|e| e.0 == tick_id) {
            entry.1 |= bit;
            entry.1
        } else {
            let idx = self.cursor;
            self.cursor = (self.cursor + 1) % SIGNAL_RING_LEN;
            self.masks[idx] = (tick_id, bit);
            bit
        };
        self.awaited
            .is_some_and(|(w_tick, w_mask)| w_tick == tick_id && (ready_mask & w_mask) == w_mask)
    }

    fn ready_mask(&self, tick_id: u64) -> u64 {
        self.masks
            .iter()
            .find(|e| e.0 == tick_id)
            .map_or(0, |e| e.1)
    }
}

/// Fixed per-TTL result queues with exact-tick completion signaling so the
/// collector wakes once per completed tick instead of once per hop.
#[derive(Debug)]
pub(super) struct ResultBoard {
    slots: Box<[Mutex<SlotRing>; MAX_HOPS]>,
    signal: Mutex<SignalState>,
    condvar: Condvar,
}

impl ResultBoard {
    pub(super) fn new() -> Self {
        Self {
            slots: Box::new(std::array::from_fn(|_| Mutex::new(SlotRing::default()))),
            signal: Mutex::new(SignalState::default()),
            condvar: Condvar::new(),
        }
    }

    pub(super) fn notify_all(&self) {
        let _guard = lock_recover(&self.signal);
        self.condvar.notify_all();
    }

    pub(super) fn store(&self, slot: usize, entry: ResultEntry) {
        let tick_id = entry.tick_id;
        if let Some(cell) = self.slots.get(slot) {
            lock_recover(cell).push(entry);
        }
        let mut signal = lock_recover(&self.signal);
        if slot < MAX_HOPS && signal.mark_ready(tick_id, slot) {
            self.condvar.notify_one();
        }
    }

    #[cfg(test)]
    pub(super) fn has_tick(&self, slot: usize, tick_id: u64) -> bool {
        self.slots
            .get(slot)
            .is_some_and(|cell| lock_recover(cell).has_tick(tick_id))
    }

    pub(super) fn take(&self, slot: usize, tick_id: u64) -> Option<ProbeOutcome> {
        let cell = self.slots.get(slot)?;
        lock_recover(cell).take(tick_id)
    }
}

/// Completion tracker for worker threads so normal idle shutdown joins
/// immediately via condvar instead of sleeping 5 ms in a polling loop.
#[derive(Default)]
pub(super) struct WorkerExitCounter {
    alive: Mutex<usize>,
    condvar: Condvar,
}

impl WorkerExitCounter {
    fn register(&self, count: usize) {
        *lock_recover(&self.alive) = count;
    }

    fn note_exit(&self) {
        let mut alive = lock_recover(&self.alive);
        *alive = alive.saturating_sub(1);
        if *alive == 0 {
            self.condvar.notify_all();
        }
    }

    fn wait_zero(&self, deadline: Instant) {
        let mut alive = lock_recover(&self.alive);
        while *alive > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, _) = self
                .condvar
                .wait_timeout(alive, deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner);
            alive = guard;
        }
    }
}

impl Inner {
    pub(super) fn publish_plan(&self, mut plan: TickPlan) {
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
            plan.published_at = Instant::now();
            *lock_recover(&self.latest_plan) = Some(plan);
            // Wake ONLY the workers whose TTL bit is set in `plan.active_mask`,
            // eliminating the inactive-worker thundering herd.
            let workers = lock_recover(&self.worker_threads);
            let mut bits = plan.active_mask & hop_mask(self.max_hops);
            while bits != 0 {
                let slot = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if let Some(thread) = workers.get(slot) {
                    thread.unpark();
                }
            }
            drop(workers);
            queue.push_back(plan);
            self.plan_condvar.notify_one();
        }
    }

    pub(super) fn wait_for_results(&self, plan: &TickPlan) -> [Option<ProbeOutcome>; MAX_HOPS] {
        let Some(results) = self.results.as_ref() else {
            return [None; MAX_HOPS];
        };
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

        if active_mask != 0 {
            let mut signal = lock_recover(&results.signal);
            signal.awaited = Some((plan.tick_id, active_mask));
            loop {
                let ready = (signal.ready_mask(plan.tick_id) & active_mask) == active_mask;
                if ready || self.stop.load(Ordering::SeqCst) {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let wait = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(RESULT_WAIT_FALLBACK_MS))
                    .max(Duration::from_millis(1));
                let (guard, _) = results
                    .condvar
                    .wait_timeout(signal, wait)
                    .unwrap_or_else(PoisonError::into_inner);
                signal = guard;
            }
            signal.awaited = None;
        }

        let mut outcomes = [None; MAX_HOPS];
        let mut bits = active_mask;
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            outcomes[slot] = results.take(slot, plan.tick_id);
        }
        outcomes
    }
}

pub(super) fn spawn_live_threads(
    inner: &Arc<Inner>,
    endpoints: Vec<Box<dyn Probe>>,
    config_timeout_ms: u64,
) -> io::Result<()> {
    let worker_count = endpoints.len();
    inner.worker_exits.register(worker_count);
    let mut handles = Vec::with_capacity(worker_count);
    let mut thread_refs: Vec<Thread> = Vec::with_capacity(worker_count);

    for (slot, endpoint) in endpoints.into_iter().enumerate() {
        let worker_inner = Arc::clone(inner);
        let handle = thread::Builder::new()
            .name(format!("mtrg-hop-{}", slot + 1))
            .stack_size(THREAD_STACK_BYTES)
            .spawn(move || worker_loop(worker_inner, endpoint, slot))?;
        thread_refs.push(handle.thread().clone());
        handles.push(handle);
    }
    *lock_recover(&inner.worker_threads) = thread_refs;
    lock_recover(&inner.threads).workers = handles;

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
    let mut last_tick_sent: Option<Instant> = None;
    let mut last_target: Option<IpAddr> = None;
    let mut tick_id = 0_u64;
    let mut was_paused = false;

    loop {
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

        if let Some(interval) = inner.take_pending_interval() {
            inner.interval_ms.store(interval, Ordering::SeqCst);
            let capped = Instant::now() + Duration::from_millis(interval);
            if let Some(deadline) = next_deadline {
                if deadline > capped {
                    next_deadline = Some(capped);
                }
            }
        }

        if was_paused {
            was_paused = false;
            let interval = Duration::from_millis(inner.interval_ms.load(Ordering::SeqCst));
            let now = Instant::now();
            // Probe immediately if at least one full interval elapsed while
            // paused, otherwise wait only the remaining rate-limit fraction.
            next_deadline = Some(last_tick_sent.map_or(now, |last| (last + interval).max(now)));
        }

        let address = lock_recover(&inner.target).address;
        let Some(address) = address else {
            next_deadline = None;
            last_target = None;
            // The resolver invokes `inner.waker.notify()` immediately when an
            // address arrives, so no 200 ms poll is needed.
            inner
                .waker
                .wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            continue;
        };

        // If the resolved IP changed (e.g. IPv4 <-> IPv6 switch), probe right
        // away instead of waiting up to 10 s for the previous cadence deadline.
        if last_target.is_some() && last_target != Some(address) {
            next_deadline = Some(Instant::now());
        }
        last_target = Some(address);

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
            published_at: Instant::now(),
        };
        inner.publish_plan(plan);
        last_tick_sent = Some(Instant::now());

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
    struct ExitGuard<'a>(&'a WorkerExitCounter);
    impl Drop for ExitGuard<'_> {
        fn drop(&mut self) {
            self.0.note_exit();
        }
    }
    let _exit_guard = ExitGuard(&inner.worker_exits);
    let my_bit = 1_u64 << slot;
    let mut seen_tick = 0_u64;

    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let next_plan = {
            let latest = lock_recover(&inner.latest_plan);
            latest.filter(|plan| plan.tick_id != seen_tick)
        };
        let Some(plan) = next_plan else {
            thread::park_timeout(Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            continue;
        };
        seen_tick = plan.tick_id;
        if plan.active_mask & my_bit == 0 {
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
        if let Some(results) = inner.results.as_ref() {
            results.store(
                slot,
                ResultEntry {
                    tick_id: plan.tick_id,
                    outcome,
                },
            );
        }
    }
}

fn collector_loop(inner: Arc<Inner>) {
    loop {
        let plan = {
            let mut queue = lock_recover(&inner.plan);
            loop {
                if inner.stop.load(Ordering::SeqCst) {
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

pub(super) fn shutdown(inner: &Arc<Inner>) {
    inner.signal_stop();
    let threads = lock_recover(&inner.threads).take();
    join_handle(inner, threads.scheduler);
    join_handle(inner, threads.demo);
    let worker_deadline = Instant::now() + SHUTDOWN_JOIN_BUDGET;
    inner.worker_exits.wait_zero(worker_deadline);
    for joined in join_workers_bounded(threads.workers, worker_deadline) {
        if !joined {
            inner.note_engine_error("a worker thread panicked");
        }
    }
    join_handle(inner, threads.collector);
    inner.bump();
}

fn join_handle(inner: &Arc<Inner>, handle: Option<JoinHandle<()>>) {
    if let Some(handle) = handle {
        if handle.join().is_err() {
            inner.note_engine_error("a monitor thread panicked");
        }
    }
}

/// Join finished worker handles within one shared `deadline`, detaching any
/// worker still blocked in an OS probe when the budget expires.
pub(super) fn join_workers_bounded(handles: Vec<JoinHandle<()>>, deadline: Instant) -> Vec<bool> {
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
