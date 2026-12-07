//! Bounded in-memory tick ring and per-pixel aggregation.
//!
//! Ticks are packed into three parallel rings: timestamps, active masks, and a
//! flattened RTT stride of `max_hops` slots per tick. One tick costs
//! `16 + 2 * max_hops` bytes (76 B at 30 hops, 144 B at 64) instead of the
//! 144-byte [`Tick`] value array, so the documented 96 MiB budget holds a full
//! seven days at the default 1 s cadence for both shipped hop counts. Faster
//! cadences hit the byte budget first, which intentionally shortens the
//! effective retention because only whole ticks are stored.
//!
//! [`Timeline::view`] aggregates a requested time range into fixed-width pixel
//! columns in one pass per retained tick inside the range; a binary search
//! skips the retained prefix before the window, so a short live view over a
//! full week costs O(log n + window). Buckets distinguish a gap
//! (`samples == 0`) from packet loss (`samples > 0 && replies == 0`).

use std::collections::VecDeque;
use std::mem::size_of;

use crate::config::{MAX_HOPS, RING_BUDGET_BYTES};
use crate::model::{NO_REPLY, SampleAgg, Tick, ViewData, WindowHopStats, hop_mask};
use crate::stats::{HopStats, nice_ceiling_tenths};
use crate::timefmt::MS_PER_HOUR;

/// Largest accepted view width, bounding per-view allocation.
pub const MAX_VIEW_WIDTH: u32 = 8192;

/// Number of recent active results tracked per hop for
/// [`Timeline::recent_loss_pct`].
///
/// The engine asks for the most recent 60 active samples; 64 covers that and
/// fits one `u64` bit ring per hop. Tracking the results incrementally keeps
/// the header statistic O(1) even when a hop was last active long ago and the
/// backward scan would otherwise walk the whole retained week.
const RECENT_LOSS_CAPACITY: usize = 64;

const _: () = assert!(RECENT_LOSS_CAPACITY <= u64::BITS as usize);

/// Rolling record of one hop's most recent active results.
#[derive(Clone, Copy, Debug, Default)]
struct RecentLoss {
    /// Exact number of retained rows in which the hop was active.
    samples: u64,
    /// The newest `min(samples, RECENT_LOSS_CAPACITY)` results: bit 0 is the
    /// newest, a set bit means the hop produced an RTT.
    results: u64,
}

impl RecentLoss {
    /// Record one active row for this hop.
    fn push(&mut self, replied: bool) {
        // Shifting left drops the oldest result once the ring is full.
        self.results = (self.results << 1) | u64::from(replied);
        self.samples = self.samples.saturating_add(1);
    }

    /// Forget the oldest retained row for this hop.
    ///
    /// Once more than [`RECENT_LOSS_CAPACITY`] active rows are retained, the
    /// popped row is older than every tracked result, so only the exact
    /// counter changes.
    fn pop(&mut self) {
        if self.samples == 0 {
            return;
        }
        if self.samples <= RECENT_LOSS_CAPACITY as u64 {
            self.results &= !(1_u64 << (self.samples - 1));
        }
        self.samples -= 1;
    }

    /// Loss percentage over the newest `max_ticks` tracked results.
    fn loss_pct(&self, max_ticks: usize) -> f32 {
        let tracked = self.samples.min(RECENT_LOSS_CAPACITY as u64) as usize;
        let counted = max_ticks.min(tracked);
        if counted == 0 {
            return 0.0;
        }
        let mask = if counted == u64::BITS as usize {
            u64::MAX
        } else {
            (1_u64 << counted) - 1
        };
        let replies = (self.results & mask).count_ones() as usize;
        (counted - replies) as f32 / counted as f32 * 100.0
    }
}

/// Bytes per packed tick that are not RTT slots (timestamp and active mask).
const TICK_OVERHEAD_BYTES: usize = 2 * size_of::<u64>();

/// A borrowed, read-only row of the packed ring.
///
/// This is the lightweight alternative to [`Tick`] for callers that only need
/// to inspect retained samples: the RTT slots stay in the timeline's flat ring
/// and are read through the accessors. The active mask is already limited to
/// the timeline's configured stride.
#[derive(Clone, Copy, Debug)]
pub struct TickView<'a> {
    /// Wall-clock timestamp of the tick.
    pub unix_ms: u64,
    /// Bit `i` set means TTL `i + 1` was probed.
    pub active_mask: u64,
    rtts: &'a VecDeque<u16>,
    base: usize,
    max_hops: usize,
}

impl TickView<'_> {
    fn slot(&self, ttl: u8) -> Option<usize> {
        let slot = usize::from(ttl).checked_sub(1)?;
        (slot < self.max_hops).then_some(slot)
    }

    /// Whether TTL `ttl` was probed in this tick.
    pub fn active(&self, ttl: u8) -> bool {
        self.slot(ttl)
            .is_some_and(|slot| self.active_mask & (1_u64 << slot) != 0)
    }

    /// The RTT for TTL `ttl` if the hop was active and replied.
    pub fn rtt(&self, ttl: u8) -> Option<u16> {
        if !self.active(ttl) {
            return None;
        }
        let slot = usize::from(ttl) - 1;
        match self.rtts.get(self.base + slot).copied().unwrap_or(NO_REPLY) {
            NO_REPLY => None,
            rtt => Some(rtt),
        }
    }

    /// Whether TTL `ttl` was active and produced an RTT.
    pub fn has_reply(&self, ttl: u8) -> bool {
        self.rtt(ttl).is_some()
    }

    /// Number of active hop bits.
    pub fn active_hops(&self) -> u32 {
        self.active_mask.count_ones()
    }
}

/// A bounded, time-ordered ring of packed ticks.
#[derive(Debug)]
pub struct Timeline {
    times: VecDeque<u64>,
    masks: VecDeque<u64>,
    rtts: VecDeque<u16>,
    /// Per-hop rolling recent results for [`Self::recent_loss_pct`].
    recent: Vec<RecentLoss>,
    capacity: usize,
    retain_ms: u64,
    max_hops: usize,
}

impl Timeline {
    /// Create a ring for `retain_hours` at up to `interval_ms` cadence.
    ///
    /// Capacity is `min(retention / interval, RING_BUDGET_BYTES / tick size)`
    /// and is always at least one tick. `max_hops` is clamped to `1..=64`
    /// defensively; the engine has already validated it.
    ///
    /// All three rings are allocated up front at the bounded capacity
    /// (`capacity` timestamps and masks, `capacity * max_hops` RTT slots), so
    /// filling the ring never reallocates or copies rows. The allocation is
    /// therefore bounded by the 96 MiB hard budget; demand paging, not growth,
    /// accounts for the difference between the allocation and
    /// [`Self::memory_used_bytes`].
    pub fn new(retain_hours: u32, interval_ms: u64, max_hops: u8) -> Self {
        let max_hops = usize::from(max_hops).clamp(1, MAX_HOPS);
        let retain_ms = u64::from(retain_hours).saturating_mul(MS_PER_HOUR);
        let capacity = capacity_for(retain_ms, interval_ms, max_hops);
        Self::allocate(retain_ms, capacity, max_hops, capacity)
    }

    /// Allocate the three rings with space for `reserve_ticks` rows.
    ///
    /// `capacity` remains the eviction limit; live sessions reserve it all,
    /// while [`Self::adopt`] reserves only the rows it will actually keep.
    fn allocate(retain_ms: u64, capacity: usize, max_hops: usize, reserve_ticks: usize) -> Self {
        let reserve = reserve_ticks.min(capacity);
        Self {
            times: VecDeque::with_capacity(reserve),
            masks: VecDeque::with_capacity(reserve),
            rtts: VecDeque::with_capacity(reserve.saturating_mul(max_hops)),
            recent: (0..max_hops).map(|_| RecentLoss::default()).collect(),
            capacity,
            retain_ms,
            max_hops,
        }
    }

    /// Take ownership of already-validated ticks and pack them.
    ///
    /// Replay uses this after loading a history file: the input deque is moved
    /// (not cloned), trimmed to retention and capacity before packing, and
    /// dropped once the packed rows exist. Because replay never appends again,
    /// the rings reserve only the rows that survive trimming instead of the
    /// full live capacity; opening a short file must not allocate a week-sized
    /// ring.
    pub fn adopt(
        mut ticks: VecDeque<Tick>,
        retain_hours: u32,
        interval_ms: u64,
        max_hops: u8,
    ) -> Self {
        let max_hops = usize::from(max_hops).clamp(1, MAX_HOPS);
        let retain_ms = u64::from(retain_hours).saturating_mul(MS_PER_HOUR);
        let capacity = capacity_for(retain_ms, interval_ms, max_hops);
        if retain_ms > 0 {
            if let Some(last) = ticks.back() {
                let cutoff = last.unix_ms.saturating_sub(retain_ms);
                while ticks.front().is_some_and(|front| front.unix_ms < cutoff) {
                    ticks.pop_front();
                }
            }
        }
        let skip = ticks.len().saturating_sub(capacity);
        let keep = ticks.len() - skip;
        let mut timeline = Self::allocate(retain_ms, capacity, max_hops, keep);
        for tick in ticks.into_iter().skip(skip) {
            timeline.push(tick);
        }
        timeline
    }

    /// Recompute capacity after an interval change.
    ///
    /// A shorter interval needs more ticks for the same time window; capacity
    /// grows up to the fixed byte budget and existing old ticks are evicted if
    /// the interval became longer. The RTT stride is unchanged.
    ///
    /// Growth is the only operation that reallocates: each ring reserves the
    /// new bounded capacity once, still inside the 96 MiB budget. A shrink
    /// only drops rows and keeps the existing allocation, so returning to a
    /// longer interval later neither copies nor reallocates again.
    pub fn set_cadence(&mut self, interval_ms: u64) {
        let capacity = capacity_for(self.retain_ms, interval_ms, self.max_hops);
        if capacity > self.capacity {
            let rtt_slots = capacity * self.max_hops;
            if self.times.capacity() < capacity {
                self.times
                    .reserve_exact(capacity.saturating_sub(self.times.len()));
            }
            if self.masks.capacity() < capacity {
                self.masks
                    .reserve_exact(capacity.saturating_sub(self.masks.len()));
            }
            if self.rtts.capacity() < rtt_slots {
                self.rtts
                    .reserve_exact(rtt_slots.saturating_sub(self.rtts.len()));
            }
        }
        self.capacity = capacity;
        while self.times.len() > self.capacity {
            self.pop_front();
        }
    }

    /// Append a tick, evicting the oldest beyond the time and byte bounds.
    ///
    /// Timestamps must be non-decreasing. The engine clamps wall-clock jumps
    /// and replay rejects non-monotonic ticks, so the timeout-retention scan
    /// and [`Self::view`]'s binary search are valid; a caller that pushes an
    /// older timestamp invalidates that invariant.
    ///
    /// Only the first `max_hops` RTT slots are copied; active bits beyond the
    /// stride are ignored. [`NO_REPLY`] values are preserved as-is. The rings
    /// were allocated by [`Self::new`] (or grown once by [`Self::set_cadence`]),
    /// so a normal fill never reallocates.
    pub fn push(&mut self, tick: Tick) {
        if self.retain_ms > 0 {
            let cutoff = tick.unix_ms.saturating_sub(self.retain_ms);
            while self.times.front().is_some_and(|front| *front < cutoff) {
                self.pop_front();
            }
        }
        while self.times.len() >= self.capacity {
            self.pop_front();
        }
        let stride = self.max_hops;
        self.times.push_back(tick.unix_ms);
        let active_mask = tick.active_mask & hop_mask(stride as u8);
        self.masks.push_back(active_mask);
        self.rtts.extend(tick.rtt_tenths[..stride].iter().copied());
        for (slot, &rtt) in tick.rtt_tenths[..stride].iter().enumerate() {
            if active_mask & (1_u64 << slot) == 0 {
                continue;
            }
            if let Some(recent) = self.recent.get_mut(slot) {
                recent.push(rtt != NO_REPLY);
            }
        }
    }

    /// Number of ticks currently retained.
    pub fn len(&self) -> usize {
        self.times.len()
    }

    /// Whether the ring is empty.
    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }

    /// Maximum number of ticks the ring will retain.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Packed bytes per retained tick (`16 + 2 * max_hops`).
    pub fn tick_bytes(&self) -> usize {
        TICK_OVERHEAD_BYTES + 2 * self.max_hops
    }

    /// Bytes of packed tick data currently retained.
    ///
    /// This counts rows in use (`len * tick_bytes`) and excludes container
    /// slack, so it is the number the 96 MiB ring budget bounds.
    pub fn memory_used_bytes(&self) -> usize {
        self.len() * self.tick_bytes()
    }

    /// Oldest and newest retained timestamps, if any.
    pub fn span(&self) -> Option<(u64, u64)> {
        let first = self.times.front()?;
        let last = self.times.back()?;
        Some((*first, *last))
    }

    /// The oldest retained tick.
    pub fn oldest(&self) -> Option<TickView<'_>> {
        (!self.times.is_empty()).then(|| self.view_at(0))
    }

    /// The newest retained tick.
    pub fn newest(&self) -> Option<TickView<'_>> {
        self.times
            .len()
            .checked_sub(1)
            .map(|last| self.view_at(last))
    }

    /// Iterate over retained ticks in time order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = TickView<'_>> + ExactSizeIterator {
        (0..self.times.len()).map(move |index| self.view_at(index))
    }

    fn view_at(&self, index: usize) -> TickView<'_> {
        TickView {
            unix_ms: self.times.get(index).copied().unwrap_or(0),
            active_mask: self.masks.get(index).copied().unwrap_or(0),
            rtts: &self.rtts,
            base: index * self.max_hops,
            max_hops: self.max_hops,
        }
    }

    fn pop_front(&mut self) {
        if self.times.pop_front().is_none() {
            return;
        }
        let active_mask = self.masks.pop_front().unwrap_or(0);
        for (slot, recent) in self.recent.iter_mut().enumerate() {
            if active_mask & (1_u64 << slot) != 0 {
                recent.pop();
            }
        }
        let count = self.max_hops.min(self.rtts.len());
        if count > 0 {
            drop(self.rtts.drain(..count));
        }
    }

    /// Loss percentage for `ttl` over at most `max_ticks` active samples.
    ///
    /// Only ticks where the TTL was actually probed count; a hop beyond the
    /// current route is neither a reply nor a loss. Returns `0.0` when the hop
    /// was not active in the window.
    ///
    /// Each hop keeps a rolling record of its newest
    /// [`RECENT_LOSS_CAPACITY`] (64) active results, updated by
    /// [`Self::push`]/[`Self::pop_front`]/[`Self::adopt`], so this never scans
    /// the retained ring. `max_ticks` values above the capacity are treated as
    /// the capacity; the engine's 60-sample window is exact.
    pub fn recent_loss_pct(&self, ttl: u8, max_ticks: usize) -> f32 {
        if ttl == 0 || max_ticks == 0 {
            return 0.0;
        }
        let Some(slot) = usize::from(ttl)
            .checked_sub(1)
            .filter(|slot| *slot < self.max_hops)
        else {
            return 0.0;
        };
        self.recent
            .get(slot)
            .map_or(0.0, |recent| recent.loss_pct(max_ticks))
    }

    /// Index of the first retained tick at or after `t0_ms`.
    ///
    /// Timestamps are stored in non-decreasing order (the engine clamps them
    /// to a monotonic sequence and the history reader rejects backwards
    /// ticks), so a binary search skips the out-of-range prefix in `O(log n)`
    /// instead of walking every older tick. `partition_point` returns the
    /// first equal timestamp rather than an arbitrary duplicate, so a caller
    /// that supplies equal timestamps still gets every in-range tick.
    /// A `t0_ms` beyond the newest tick yields `len()`.
    fn first_at_or_after(&self, t0_ms: u64) -> usize {
        self.times.partition_point(|&tick_ms| tick_ms < t0_ms)
    }

    /// Aggregate `[t0_ms, t1_ms)` into `width` columns.
    ///
    /// Only ticks inside the range are visited: a binary search skips the
    /// retained prefix before `t0_ms`, so a short live window over a full week
    /// of history costs O(log n + window), not O(retained). A lane is created
    /// for each TTL that was active somewhere in the range; ticks outside the
    /// range are skipped, and the final column is clamped so a sample on the
    /// exclusive boundary can never index past the row.
    pub fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        let width = width.min(MAX_VIEW_WIDTH);
        if width == 0 || t1_ms <= t0_ms {
            return ViewData::empty(t0_ms, t1_ms, width);
        }
        let mut lanes: Vec<Vec<SampleAgg>> = Vec::new();
        let mut max_rtt = 0_u16;
        self.aggregate_into(t0_ms, t1_ms, width, t0_ms, t1_ms, &mut lanes, &mut max_rtt);
        ViewData {
            t0_ms,
            t1_ms,
            width,
            y_max_ms: nice_ceiling_tenths(max_rtt),
            lanes,
        }
    }

    /// Compute exact per-hop statistics strictly over ticks in `[t0_ms, t1_ms]`.
    pub fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Vec<WindowHopStats> {
        if t1_ms < t0_ms || self.times.is_empty() {
            return Vec::new();
        }
        let start = self.first_at_or_after(t0_ms);
        let (front, back) = self.rtts.as_slices();
        let front_len = front.len();
        let slot_count = front_len + back.len();
        let mut base = start.saturating_mul(self.max_hops);
        let mut accumulators: Vec<HopStats> = Vec::new();

        for (&unix_ms, &active_mask) in self.times.range(start..).zip(self.masks.range(start..)) {
            if unix_ms > t1_ms {
                break;
            }
            let needed = ((u64::BITS - active_mask.leading_zeros()) as usize).min(self.max_hops);
            if accumulators.len() < needed {
                accumulators.resize_with(needed, HopStats::new);
            }
            let end = base.saturating_add(needed).min(slot_count);
            let row_base = base.min(end);
            let (first, second): (&[u16], &[u16]) = if row_base >= front_len {
                let s = (row_base - front_len).min(back.len());
                let e = (end - front_len).min(back.len());
                (&back[s..e], &[])
            } else if end <= front_len {
                (&front[row_base..end], &[])
            } else {
                (
                    &front[row_base..front_len],
                    &back[..(end - front_len).min(back.len())],
                )
            };
            for (slot, &rtt) in first.iter().chain(second.iter()).enumerate() {
                if (active_mask & (1_u64 << slot)) != 0 {
                    let value = (rtt != NO_REPLY).then_some(rtt);
                    accumulators[slot].record(value);
                }
            }
            base = base.saturating_add(self.max_hops);
        }

        accumulators
            .iter()
            .enumerate()
            .map(|(idx, acc)| acc.window_snapshot((idx + 1) as u8))
            .collect()
    }

    /// Aggregate a view that moved by whole output columns, reusing `previous`.
    ///
    /// Panning, and live follow on long quantized spans, shift the window by
    /// an exact number of pixel columns. The overlapping buckets are still
    /// correct, so only the newly exposed left or right strip is scanned; a
    /// 7-day pan becomes a bounded memmove plus a few columns instead of
    /// re-aggregating all 604,800 retained ticks. A window that does not align
    /// to whole columns, changes span/width, or has no usable overlap falls
    /// back to [`Self::view`] and produces the identical result.
    pub fn view_reusing(
        &self,
        previous: &ViewData,
        t0_ms: u64,
        t1_ms: u64,
        width: u32,
    ) -> ViewData {
        let width = width.min(MAX_VIEW_WIDTH);
        if width == 0 || t1_ms <= t0_ms {
            return ViewData::empty(t0_ms, t1_ms, width);
        }
        let Some(shift) = reusable_column_shift(previous, t0_ms, t1_ms, width) else {
            return self.view(t0_ms, t1_ms, width);
        };
        let columns = width as usize;
        let shift_columns = shift.unsigned_abs() as usize;
        let old_width = previous.width as usize;
        debug_assert_eq!(old_width, columns);

        // New column `j` maps to old column `j + shift`. Copy the overlap into
        // fresh lanes (the caller still owns the cached data) and leave the
        // newly exposed strip zeroed for aggregation below.
        let (overlap_start, overlap_end) = if shift >= 0 {
            (0, columns.saturating_sub(shift_columns).min(old_width))
        } else {
            (
                shift_columns.min(columns),
                columns.min(old_width + shift_columns),
            )
        };
        let overlap_len = overlap_end.saturating_sub(overlap_start);
        let mut lanes: Vec<Vec<SampleAgg>> = Vec::with_capacity(previous.lanes.len());
        let mut max_rtt = 0_u16;
        for old_lane in &previous.lanes {
            let mut lane = vec![SampleAgg::default(); columns];
            if overlap_len > 0 && old_lane.len() == old_width {
                let old_start = (overlap_start as i64 + shift) as usize;
                let old_end = old_start + overlap_len;
                if let (Some(dst), Some(src)) = (
                    lane.get_mut(overlap_start..overlap_end),
                    old_lane.get(old_start..old_end),
                ) {
                    dst.copy_from_slice(src);
                    for bucket in src {
                        max_rtt = max_rtt.max(bucket.max_tenths);
                    }
                }
            }
            lanes.push(lane);
        }

        if shift > 0 {
            // Old right edge .. new right edge.
            let from = previous.t1_ms.min(t1_ms);
            self.aggregate_into(t0_ms, t1_ms, width, from, t1_ms, &mut lanes, &mut max_rtt);
        } else if shift < 0 {
            // New left edge .. old left edge.
            self.aggregate_into(
                t0_ms,
                t1_ms,
                width,
                t0_ms,
                previous.t0_ms.min(t1_ms),
                &mut lanes,
                &mut max_rtt,
            );
        }

        // A high lane that only had samples in the shifted-out strip no longer
        // exists in the new range; match `view` by dropping trailing empties.
        while lanes
            .last()
            .is_some_and(|lane| lane.iter().all(|bucket| bucket.samples == 0))
        {
            lanes.pop();
        }

        ViewData {
            t0_ms,
            t1_ms,
            width,
            y_max_ms: nice_ceiling_tenths(max_rtt),
            lanes,
        }
    }

    /// Aggregate ticks inside `[from_ms, to_ms)` into `lanes` for the global
    /// window `[t0_ms, t1_ms)` and `width` columns.
    ///
    /// `from_ms`/`to_ms` must lie inside the window. The shared core keeps
    /// [`Self::view`] and [`Self::view_reusing`] on one exact column formula.
    #[allow(clippy::too_many_arguments)]
    fn aggregate_into(
        &self,
        t0_ms: u64,
        t1_ms: u64,
        width: u32,
        from_ms: u64,
        to_ms: u64,
        lanes: &mut Vec<Vec<SampleAgg>>,
        max_rtt: &mut u16,
    ) {
        let span = t1_ms - t0_ms;
        let column_count = width as usize;
        let from_ms = from_ms.max(t0_ms);
        let to_ms = to_ms.min(t1_ms);
        if span == 0 || column_count == 0 || to_ms <= from_ms {
            return;
        }

        // The timestamps are non-decreasing (strictly increasing in normal
        // operation), so skip the prefix outside the strip with a binary
        // search instead of walking every retained tick. Without this, a
        // 5-minute live view late in a 7-day ring scans all 604,800 rows on
        // every redraw. `range` starts at the found index directly; `.skip`
        // on a full iterator would still walk the prefix.
        let start = self.first_at_or_after(from_ms);
        // Both deque slices stay valid for the whole immutable scan; hoisting
        // them out of the row loop avoids querying the ring once per tick.
        let (front, back) = self.rtts.as_slices();
        let front_len = front.len();
        let slot_count = front_len + back.len();
        let mut base = start.saturating_mul(self.max_hops);
        // Advance the column boundary once per output pixel instead of doing
        // a 64-bit division for every retained tick. Non-decreasing timestamps
        // mean the column never moves backwards, and the next column starts at
        // `ceil((column + 1) * span / width)` milliseconds after `t0_ms`.
        // u128 keeps the boundary exact (and overflow-free) for every accepted
        // width and timestamp, matching `floor(offset * width / span)`.
        let mut column = column_for_ms(t0_ms, span, width, from_ms);
        let mut boundary = column_boundary_ms(t0_ms, span, width, column + 1);
        for (&unix_ms, &active_mask) in self.times.range(start..).zip(self.masks.range(start..)) {
            if unix_ms >= to_ms {
                break;
            }
            while column + 1 < column_count && unix_ms >= boundary {
                column += 1;
                boundary = column_boundary_ms(t0_ms, span, width, column + 1);
            }
            let needed = (u64::BITS - active_mask.leading_zeros()) as usize;
            while lanes.len() < needed {
                lanes.push(vec![SampleAgg::default(); column_count]);
            }

            // Read this row's RTT slots as at most two contiguous slices of
            // the ring instead of a bounds-checked random access per sample.
            // Only a row that crosses the deque's wrap point uses the second
            // slice; `needed` is bounded by the stride, so the slices are
            // normally exact. Clamping is defensive only and keeps an
            // inconsistent ring from panicking.
            let end = base.saturating_add(needed).min(slot_count);
            let row_base = base.min(end);
            let (first, second): (&[u16], &[u16]) = if row_base >= front_len {
                let start = (row_base - front_len).min(back.len());
                let stop = (end - front_len).min(back.len());
                (&back[start..stop], &[])
            } else if end <= front_len {
                (&front[row_base..end], &[])
            } else {
                (
                    &front[row_base..front_len],
                    &back[..(end - front_len).min(back.len())],
                )
            };
            let mut slot = 0_usize;
            let full_mask = if needed == u64::BITS as usize {
                u64::MAX
            } else {
                (1_u64 << needed) - 1
            };
            if active_mask == full_mask {
                // Dense route: every slot in the row was probed, so skip the
                // per-sample bit test and walk the contiguous slices directly.
                for row in [first, second] {
                    for &rtt in row {
                        let bucket = &mut lanes[slot][column];
                        bucket.push_raw(rtt);
                        *max_rtt = (*max_rtt).max(bucket.max_tenths);
                        slot += 1;
                    }
                }
            } else {
                let mut bit = 1_u64;
                for row in [first, second] {
                    for &rtt in row {
                        if active_mask & bit != 0 {
                            // `needed` grows the lane list and every lane has
                            // `column_count` buckets, so both indexes are in
                            // range for a consistent ring. The bucket's own
                            // `max_tenths` folds into the shared Y scale without
                            // re-testing the sentinel here.
                            let bucket = &mut lanes[slot][column];
                            bucket.push_raw(rtt);
                            *max_rtt = (*max_rtt).max(bucket.max_tenths);
                        }
                        slot += 1;
                        bit <<= 1;
                    }
                }
            }
            base = base.saturating_add(self.max_hops);
        }
    }
}

/// Signed column shift that maps `previous` onto the new window exactly, or
/// `None` when the windows are not column-aligned.
fn reusable_column_shift(previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> Option<i64> {
    if previous.width != width
        || previous.lanes.len() > MAX_HOPS
        || previous
            .lanes
            .iter()
            .any(|lane| lane.len() != previous.width as usize)
    {
        return None;
    }
    let old_span = previous.t1_ms.checked_sub(previous.t0_ms)?;
    let span = t1_ms.checked_sub(t0_ms)?;
    if old_span != span || span == 0 {
        return None;
    }
    let delta = i128::from(t0_ms) - i128::from(previous.t0_ms);
    let scaled = delta * i128::from(width);
    if scaled % i128::from(span) != 0 {
        return None;
    }
    let shift = scaled / i128::from(span);
    // Reject `shift == 0`: if the caller missed its cache for the exact same
    // window, underlying ticks may have been pushed or evicted inside
    // `[t0_ms, t1_ms)`, so fall back to a full rebuild rather than returning
    // stale buckets.
    if shift == 0 || shift <= -i128::from(width) || shift >= i128::from(width) {
        return None;
    }
    i64::try_from(shift).ok()
}

/// Output column containing `unix_ms` for the global window.
fn column_for_ms(t0_ms: u64, span: u64, width: u32, unix_ms: u64) -> usize {
    let offset = u128::from(unix_ms.saturating_sub(t0_ms));
    let column = offset * u128::from(width) / u128::from(span);
    usize::try_from(column.min(u128::from(width.saturating_sub(1)))).unwrap_or(0)
}

/// First timestamp (relative to `t0_ms`, rounded up) that lands in output
/// column `column`.
///
/// Column `k` owns offsets where `floor(offset * width / span) == k`, so its
/// lower boundary is `ceil(k * span / width)`. The u128 product is exact for
/// every accepted width/timestamp and cannot overflow; saturating the final
/// sum keeps hostile inputs panic-free.
fn column_boundary_ms(t0_ms: u64, span: u64, width: u32, column: usize) -> u64 {
    let numerator = u128::from(span) * column as u128;
    let denominator = u128::from(width);
    let offset = numerator.div_ceil(denominator);
    let offset = offset.min(u128::from(u64::MAX)) as u64;
    t0_ms.saturating_add(offset)
}

/// Capacity bounded by time retention and the packed byte budget.
fn capacity_for(retain_ms: u64, interval_ms: u64, max_hops: usize) -> usize {
    let interval = interval_ms.max(1);
    let by_time = (retain_ms / interval).max(1);
    let by_bytes = (RING_BUDGET_BYTES / (TICK_OVERHEAD_BYTES + 2 * max_hops)).max(1) as u64;
    by_time.min(by_bytes).min(usize::MAX as u64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(unix_ms: u64, active: &[u8], rtts: &[Option<u16>]) -> Tick {
        let mut tick = Tick {
            unix_ms,
            ..Tick::default()
        };
        for (index, ttl) in active.iter().enumerate() {
            tick.set_active(*ttl, true);
            let value = rtts.get(index).copied().flatten();
            tick.set_rtt(*ttl, value);
        }
        tick
    }

    #[test]
    fn capacity_respects_time_and_byte_budgets() {
        let week = Timeline::new(168, 1000, 30);
        assert_eq!(week.capacity(), 604_800);
        assert_eq!(week.tick_bytes(), 76);
        assert!(week.capacity() * week.tick_bytes() <= RING_BUDGET_BYTES);

        let week_wide = Timeline::new(168, 1000, 64);
        assert_eq!(week_wide.capacity(), 604_800);
        assert_eq!(week_wide.tick_bytes(), 144);
        assert!(week_wide.capacity() * week_wide.tick_bytes() <= RING_BUDGET_BYTES);

        let fast = Timeline::new(168, 100, 30);
        assert_eq!(fast.capacity(), RING_BUDGET_BYTES / 76);

        let tiny = Timeline::new(1, 1000, 30);
        assert_eq!(tiny.capacity(), 3_600);
    }

    #[test]
    fn push_len_and_span_are_ordered() {
        let mut timeline = Timeline::new(1, 1000, 30);
        assert!(timeline.is_empty());
        assert_eq!(timeline.span(), None);

        timeline.push(tick(1000, &[], &[]));
        timeline.push(tick(2000, &[], &[]));
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline.span(), Some((1000, 2000)));
        assert_eq!(timeline.oldest().map(|tick| tick.unix_ms), Some(1000));
        assert_eq!(timeline.newest().map(|tick| tick.unix_ms), Some(2000));
        assert_eq!(timeline.iter().count(), 2);
        assert_eq!(timeline.memory_used_bytes(), 2 * 76);
    }

    #[test]
    fn byte_cap_evicts_the_oldest_ticks() {
        let mut timeline = Timeline::new(1, 100, 30);
        let limit = timeline.capacity();
        for index in 0..=limit {
            timeline.push(tick(index as u64, &[], &[]));
        }
        assert_eq!(timeline.len(), limit);
        assert_eq!(timeline.span(), Some((1, limit as u64)));
        assert!(timeline.memory_used_bytes() <= RING_BUDGET_BYTES);
    }

    #[test]
    fn view_aggregates_replies_loss_and_gaps() {
        let mut timeline = Timeline::new(1, 1000, 30);
        // Two ticks in the first half, one loss-only tick, one inactive tick.
        timeline.push(tick(1000, &[1, 2], &[Some(100), Some(200)]));
        timeline.push(tick(2000, &[1, 2], &[Some(200), None]));
        timeline.push(tick(3000, &[2], &[None]));
        timeline.push(tick(4000, &[], &[]));
        let view = timeline.view(0, 5000, 2);
        assert_eq!(view.width, 2);
        assert_eq!(view.lanes.len(), 2);
        assert_eq!(view.lanes[0][0].samples, 2);
        assert_eq!(view.lanes[0][0].replies, 2);
        assert_eq!(view.lanes[0][0].min_tenths, 100);
        assert_eq!(view.lanes[0][0].max_tenths, 200);
        assert_eq!(view.lanes[0][0].sum_tenths, 300);
        assert_eq!(view.lanes[1][0].samples, 2);
        assert_eq!(view.lanes[1][0].replies, 1);
        assert!(!view.lanes[1][0].is_loss());
        assert!(view.lanes[1][1].is_loss());
        assert_eq!(view.lanes[0][1].samples, 0);
        assert_eq!(view.y_max_ms, 20);
    }

    #[test]
    fn view_columns_match_the_exact_multiplication_definition() {
        // Irregular spans exercise the ceil() boundaries rather than only
        // exact pixel multiples. The last case sits near u64::MAX so the
        // boundary math cannot rely on unchecked addition.
        let cases = [
            (1_700_000_000_000_u64, 101_u64, 7_u32),
            (1_700_000_000_000_u64, 604_800_001, 1600),
            (1_700_000_000_000_u64, 999, 13),
            (u64::MAX - 5_000, 1_000, 17),
        ];
        for (t0, span, width) in cases {
            let t1 = t0 + span;
            let mut timeline = Timeline::new(1, 1, 3);

            // Non-decreasing, unevenly spaced ticks across the whole window.
            let mut offsets: Vec<u64> = (0..500_u64)
                .map(|index| (index.wrapping_mul(7919) + index / 3) % span)
                .collect();
            offsets.sort_unstable();
            offsets.dedup();
            for offset in offsets {
                let mut tick = Tick {
                    unix_ms: t0 + offset,
                    ..Tick::default()
                };
                for ttl in 1..=3_u8 {
                    tick.set_active(ttl, true);
                    tick.set_rtt(
                        ttl,
                        (offset % 7 != 0).then_some((offset as u16 + u16::from(ttl)) % 500 + 1),
                    );
                }
                timeline.push(tick);
            }

            let view = timeline.view(t0, t1, width);
            assert_eq!(view.lanes.len(), 3);
            let columns = width as usize;
            let mut expected_samples = vec![0_u32; columns];
            let mut expected_sum = vec![0_u64; columns];
            for tick in timeline.iter() {
                if tick.unix_ms < t0 || tick.unix_ms >= t1 {
                    continue;
                }
                let offset = u128::from(tick.unix_ms - t0);
                let column = (offset * u128::from(width) / u128::from(span)) as usize;
                expected_samples[column] += 1;
                if let Some(rtt) = tick.rtt(1) {
                    expected_sum[column] += u64::from(rtt);
                }
            }
            for column in 0..columns {
                assert_eq!(
                    view.lanes[0][column].samples, expected_samples[column],
                    "t0={t0} span={span} width={width} column={column}"
                );
                assert_eq!(
                    view.lanes[0][column].sum_tenths, expected_sum[column],
                    "t0={t0} span={span} width={width} column={column} sum"
                );
            }
        }
    }

    #[test]
    fn shifted_views_match_a_full_aggregation() {
        let start = 1_700_000_000_000_u64;
        let mut timeline = Timeline::new(1, 1000, 8);
        for index in 0..20_000_u64 {
            let mut tick = Tick {
                unix_ms: start + index * 1000,
                ..Tick::default()
            };
            // Vary the route length so lanes appear late, and sprinkle losses.
            let hops = if index % 97 == 0 {
                8
            } else {
                3 + (index % 5) as u8
            };
            for ttl in 1..=hops {
                tick.set_active(ttl, true);
                tick.set_rtt(
                    ttl,
                    ((index + u64::from(ttl)) % 31 != 0)
                        .then_some(((index * 7 + u64::from(ttl)) % 400) as u16 + 1),
                );
            }
            timeline.push(tick);
        }

        // Span/width pairs: one exact pixel multiple and one fractional span
        // whose 3-column shift is still exactly list-aligned (delta * width is
        // a multiple of span).
        let exact = (3_600_000_u64, 120_u32, 30_000_u64);
        for shift in [-17_i64, -1, 0, 1, 23] {
            let old_t0 = start + 4_000_000;
            let new_t0 = old_t0.wrapping_add_signed(shift * exact.2 as i64);
            let old = timeline.view(old_t0, old_t0 + exact.0, exact.1);
            let expected = timeline.view(new_t0, new_t0 + exact.0, exact.1);
            let reused = timeline.view_reusing(&old, new_t0, new_t0 + exact.0, exact.1);
            assert_eq!(reused, expected, "exact shifts: {shift} columns");
        }
        let fractional = (10_000_u64, 6_u32);
        for (shift, delta_ms) in [(-3_i64, -5_000_i64), (0, 0), (3, 5_000)] {
            let old_t0 = start + 4_000_000;
            let new_t0 = old_t0.wrapping_add_signed(delta_ms);
            let old = timeline.view(old_t0, old_t0 + fractional.0, fractional.1);
            let expected = timeline.view(new_t0, new_t0 + fractional.0, fractional.1);
            let reused = timeline.view_reusing(&old, new_t0, new_t0 + fractional.0, fractional.1);
            assert_eq!(
                reused, expected,
                "fractional span shifts: {shift} columns ({delta_ms} ms)"
            );
        }
        // Historical pan windows are rounded to whole columns in the UI, so
        // even a span that is not a pixel multiple reuses every overlap bucket.
        let panned = (299_796_u64, 602_u32, 498_u64);
        for shift in [-37_i64, -1, 0, 1, 41] {
            let old_t0 = start + 4_000_000;
            let new_t0 = old_t0.wrapping_add_signed(shift * panned.2 as i64);
            let old = timeline.view(old_t0, old_t0 + panned.0, panned.1);
            let expected = timeline.view(new_t0, new_t0 + panned.0, panned.1);
            let reused = timeline.view_reusing(&old, new_t0, new_t0 + panned.0, panned.1);
            assert_eq!(reused, expected, "column-aligned historical pan: {shift}");
        }

        // An unaligned one-millisecond shift has no reusable columns: the
        // fallback still returns the exact full aggregation.
        let span = 10_000_u64;
        let width = 6_u32;
        let old_t0 = start + 4_000_000;
        let old = timeline.view(old_t0, old_t0 + span, width);
        let new_t0 = old_t0 + 1;
        assert_eq!(
            timeline.view_reusing(&old, new_t0, new_t0 + span, width),
            timeline.view(new_t0, new_t0 + span, width)
        );
    }

    #[test]
    fn view_empty_ranges_are_empty_but_keep_shape() {
        let mut timeline = Timeline::new(1, 1000, 30);
        timeline.push(tick(5000, &[1], &[Some(4)]));
        for (t0, t1, width) in [(0, 0, 100), (10, 5, 100), (0, 10_000, 0)] {
            let view = timeline.view(t0, t1, width);
            assert_eq!(view.t0_ms, t0);
            assert_eq!(view.t1_ms, t1);
            assert!(view.lanes.is_empty());
            assert_eq!(view.y_max_ms, 10);
        }
        let view = timeline.view(0, 4000, 100);
        assert!(view.lanes.is_empty());
        let view = timeline.view(6000, 10_000, 100);
        assert!(view.lanes.is_empty());
    }

    #[test]
    fn recent_loss_only_counts_active_ticks() {
        let mut timeline = Timeline::new(1, 1000, 30);
        for index in 0..6 {
            let rtts = if index % 3 == 0 { [None] } else { [Some(5)] };
            timeline.push(tick(1000 + index, &[1], &rtts));
        }
        timeline.push(tick(2000, &[], &[]));
        let loss = timeline.recent_loss_pct(1, 60);
        assert!((loss - 33.333).abs() < 0.01);
        assert_eq!(timeline.recent_loss_pct(2, 60), 0.0);
        assert_eq!(timeline.recent_loss_pct(1, 0), 0.0);
    }

    /// Reference implementation: walk the retained rows backwards and stop
    /// once `max_ticks` active samples were counted.
    fn reference_recent_loss(timeline: &Timeline, ttl: u8, max_ticks: usize) -> f32 {
        let slot = usize::from(ttl) - 1;
        let mut active = 0_usize;
        let mut replies = 0_usize;
        for index in (0..timeline.times.len()).rev() {
            if timeline.masks[index] & (1_u64 << slot) == 0 {
                continue;
            }
            active += 1;
            if timeline.rtts[index * timeline.max_hops + slot] != NO_REPLY {
                replies += 1;
            }
            if active >= max_ticks {
                break;
            }
        }
        if active == 0 {
            0.0
        } else {
            (active - replies) as f32 / active as f32 * 100.0
        }
    }

    #[test]
    fn recent_loss_matches_the_backward_scan_across_sparse_masks_and_eviction() {
        let mut timeline = Timeline::new(1, 1000, 4);
        let capacity = timeline.capacity();
        for index in 0..(capacity as u64 + 250) {
            let mut tick = Tick {
                unix_ms: index * 1000,
                ..Tick::default()
            };
            if index % 3 == 0 {
                tick.set_active(1, true);
                tick.set_rtt(1, (index % 7 != 0).then_some((index % 50) as u16 + 1));
            }
            if index % 5 < 2 {
                tick.set_active(2, true);
                tick.set_rtt(2, (index % 11 != 0).then_some(100));
            }
            if index % 40 == 0 {
                tick.set_active(3, true);
                tick.set_rtt(3, ((index / 40) % 3 != 0).then_some(200));
            }
            if index % 90 == 0 {
                tick.set_active(4, true);
                tick.set_rtt(4, None);
            }
            timeline.push(tick);
        }

        let states = ["steady", "after cadence shrink"];
        for label in states {
            for ttl in 1..=4_u8 {
                for max_ticks in [1_usize, 2, 5, 60, 64] {
                    let actual = timeline.recent_loss_pct(ttl, max_ticks);
                    let expected = reference_recent_loss(&timeline, ttl, max_ticks);
                    assert!(
                        (actual - expected).abs() < 0.001,
                        "{label}: ttl {ttl} max_ticks {max_ticks}: {actual} != {expected}"
                    );
                }
            }
            // A cadence change evicts through `pop_front`; the rolling rings
            // must follow eviction exactly.
            timeline.set_cadence(10_000);
        }
    }

    #[test]
    fn recent_loss_is_bounded_to_the_tracked_window() {
        let mut timeline = Timeline::new(1, 1000, 1);
        // The oldest 36 samples are losses, then 64 replies fill the ring.
        for index in 0..36_u64 {
            timeline.push(tick(index, &[1], &[None]));
        }
        for index in 36..100_u64 {
            timeline.push(tick(index, &[1], &[Some(5)]));
        }
        assert_eq!(timeline.recent_loss_pct(1, 1000), 0.0);
        assert_eq!(
            timeline.recent_loss_pct(1, 1000),
            timeline.recent_loss_pct(1, 64)
        );

        // A ring that never filled reports its whole history.
        let mut small = Timeline::new(1, 1000, 1);
        small.push(tick(0, &[1], &[None]));
        small.push(tick(1, &[1], &[Some(1)]));
        assert!((small.recent_loss_pct(1, 60) - 50.0).abs() < 0.01);
        assert!((small.recent_loss_pct(1, 1000) - 50.0).abs() < 0.01);
    }

    #[test]
    fn adopt_builds_the_recent_loss_rings() {
        let mut ticks = VecDeque::new();
        for index in 0..100_u64 {
            ticks.push_back(tick(index, &[1], &[(index % 2 == 0).then_some(5)]));
        }
        let timeline = Timeline::adopt(ticks, 168, 1000, 4);
        assert!((timeline.recent_loss_pct(1, 60) - 50.0).abs() < 0.01);
        assert!((timeline.recent_loss_pct(1, 1000) - 50.0).abs() < 0.01);
    }

    #[test]
    fn view_width_is_bounded() {
        let timeline = Timeline::new(1, 1000, 30);
        let view = timeline.view(0, 1000, u32::MAX);
        assert_eq!(view.width, MAX_VIEW_WIDTH);
    }

    #[test]
    fn view_reads_rows_across_the_deque_wrap_point() {
        let mut timeline = Timeline::new(1, 1000, 3);
        let capacity = timeline.capacity();
        // Advance the head past zero so the ring is split into two slices and
        // at least one retained row crosses the physical wrap point.
        for index in 0..(capacity as u64 + 10) {
            let mut tick = Tick {
                unix_ms: index * 1000,
                ..Tick::default()
            };
            for ttl in 1..=3_u8 {
                tick.set_active(ttl, true);
                tick.set_rtt(
                    ttl,
                    ((index + u64::from(ttl)) % 5 != 0)
                        .then_some(u16::from(ttl) * 10 + (index % 7) as u16),
                );
            }
            timeline.push(tick);
        }
        let (front, back) = timeline.rtts.as_slices();
        assert!(
            !front.is_empty() && !back.is_empty(),
            "test must exercise the wrapped ring"
        );

        // Reference aggregation using the per-tick accessors, which read each
        // sample independently of the slice layout.
        let (t0, _) = timeline.span().expect("span");
        let t1 = t0 + 100_000;
        let width = 97_u32;
        let mut expected: Vec<Vec<SampleAgg>> = Vec::new();
        for view_tick in timeline.iter() {
            if view_tick.unix_ms < t0 || view_tick.unix_ms >= t1 {
                continue;
            }
            let needed = (u64::BITS - view_tick.active_mask.leading_zeros()) as usize;
            while expected.len() < needed {
                expected.push(vec![SampleAgg::default(); width as usize]);
            }
            let column = ((u128::from(view_tick.unix_ms - t0) * u128::from(width))
                / u128::from(t1 - t0)) as usize;
            for ttl in 1..=needed as u8 {
                if view_tick.active(ttl) {
                    expected[usize::from(ttl) - 1][column].push(view_tick.rtt(ttl));
                }
            }
        }

        let actual = timeline.view(t0, t1, width);
        assert_eq!(actual.lanes, expected);
    }

    #[test]
    fn column_math_uses_the_u128_fallback_on_overflow() {
        let mut timeline = Timeline::new(1, 1000, 1);
        let unix_ms = u64::MAX - 1;
        timeline.push(tick(unix_ms, &[1], &[Some(7)]));
        let width = MAX_VIEW_WIDTH;
        let view = timeline.view(0, u64::MAX, width);
        // `unix_ms * width` overflows u64 here, so this exercises the u128
        // fallback; it must land in the same column as the exact quotient.
        let expected = ((u128::from(unix_ms) * u128::from(width)) / u128::from(u64::MAX)) as usize;
        assert_eq!(view.lanes.len(), 1);
        assert_eq!(view.lanes[0][expected].samples, 1);
        assert_eq!(
            view.lanes[0]
                .iter()
                .map(|bucket| bucket.samples)
                .sum::<u32>(),
            1
        );
    }

    #[test]
    fn view_skips_the_out_of_range_prefix_exactly() {
        // 4,000 ticks at 10 ms: a tail view must not aggregate the 3,000 older
        // ticks and must not lose the samples inside the requested window.
        let mut timeline = Timeline::new(1, 10, 4);
        for index in 0..4_000_u64 {
            let unix_ms = index * 10;
            let first = (index % 7 != 0).then_some((index % 50) as u16);
            let second = (index % 11 != 0).then_some(100 + (index % 20) as u16);
            timeline.push(tick(unix_ms, &[1, 2], &[first, second]));
        }

        let cases = [
            (0_u64, 40_000_u64, 40_u32),
            (30_000, 40_000, 10),
            (30_001, 40_000, 7),
            (30_000, 30_500, 5),
            (39_990, 40_000, 4),
            (29_995, 30_005, 1),
        ];
        for (t0, t1, width) in cases {
            let view = timeline.view(t0, t1, width);
            assert_eq!(view.lanes.len(), 2, "range {t0}..{t1}");
            for (slot, lane) in view.lanes.iter().enumerate() {
                let mut expected = vec![SampleAgg::default(); width as usize];
                for index in 0..4_000_u64 {
                    let unix_ms = index * 10;
                    if unix_ms < t0 || unix_ms >= t1 {
                        continue;
                    }
                    let column = ((u128::from(unix_ms - t0) * u128::from(width))
                        / u128::from(t1 - t0)) as usize;
                    let value = match slot {
                        0 => (index % 7 != 0).then_some((index % 50) as u16),
                        _ => (index % 11 != 0).then_some(100 + (index % 20) as u16),
                    };
                    expected[column].push(value);
                }
                assert_eq!(lane, &expected, "range {t0}..{t1} slot {slot}");
            }
        }

        // A start beyond the newest tick and an end before the oldest both
        // produce no lanes, and a single-ms window on one tick stays exact.
        assert!(timeline.view(40_000, 50_000, 10).lanes.is_empty());
        assert!(timeline.view(1, 5, 10).lanes.is_empty());
        let one = timeline.view(39_990, 39_991, 1);
        assert_eq!(one.lanes.len(), 2);
        assert_eq!(one.lanes[0][0].samples, 1);
    }

    #[test]
    fn view_keeps_duplicate_timestamps_at_the_window_start() {
        // `Timeline::push` documents non-decreasing timestamps, not strictly
        // increasing ones. A binary search is allowed to land on any equal
        // element, which used to drop earlier ticks at the window boundary;
        // the partition search must start at the first equal timestamp.
        let mut timeline = Timeline::new(1, 1000, 1);
        timeline.push(tick(1000, &[1], &[Some(10)]));
        timeline.push(tick(1000, &[1], &[Some(20)]));
        timeline.push(tick(2000, &[1], &[Some(30)]));

        assert_eq!(timeline.first_at_or_after(1000), 0);
        assert_eq!(timeline.first_at_or_after(1001), 2);
        let view = timeline.view(1000, 3000, 2);
        let samples: u32 = view.lanes[0].iter().map(|bucket| bucket.samples).sum();
        assert_eq!(samples, 3);
        assert_eq!(view.lanes[0][0].min_tenths, 10);
        assert_eq!(view.lanes[0][0].max_tenths, 20);
    }

    #[test]
    fn rings_are_preallocated_and_never_grow_during_a_fill() {
        let mut timeline = Timeline::new(168, 1000, 64);
        let tick_bytes = timeline.tick_bytes();
        assert_eq!(timeline.capacity(), 604_800);
        assert!(timeline.capacity() * tick_bytes <= RING_BUDGET_BYTES);
        let allocated = |timeline: &Timeline| {
            timeline.times.capacity() * size_of::<u64>()
                + timeline.masks.capacity() * size_of::<u64>()
                + timeline.rtts.capacity() * size_of::<u16>()
        };
        let preallocated = allocated(&timeline);
        assert!(preallocated >= timeline.capacity() * tick_bytes);
        assert!(preallocated <= RING_BUDGET_BYTES);
        for index in 0..100_000_u64 {
            timeline.push(tick(index, &[], &[]));
        }
        assert_eq!(allocated(&timeline), preallocated, "rings grew during fill");
        assert_eq!(timeline.memory_used_bytes(), timeline.len() * tick_bytes);
        assert_eq!(timeline.rtts.len(), timeline.len() * 64);
    }

    #[test]
    fn cadence_growth_reserves_once_and_shrink_keeps_the_allocation() {
        let mut timeline = Timeline::new(168, 10_000, 30);
        assert_eq!(timeline.capacity(), 60_480);
        for index in 0..60_480_u64 {
            timeline.push(tick(index, &[], &[]));
        }
        timeline.set_cadence(1000);
        assert_eq!(timeline.capacity(), 604_800);
        assert_eq!(timeline.len(), 60_480);
        assert!(timeline.times.capacity() >= 604_800);
        assert!(timeline.rtts.capacity() >= 604_800 * 30);
        let grown = (
            timeline.times.capacity(),
            timeline.masks.capacity(),
            timeline.rtts.capacity(),
        );

        // A shrink keeps every allocation and only drops rows.
        timeline.set_cadence(10_000);
        assert_eq!(timeline.capacity(), 60_480);
        assert_eq!(timeline.len(), 60_480);
        assert_eq!(
            (
                timeline.times.capacity(),
                timeline.masks.capacity(),
                timeline.rtts.capacity(),
            ),
            grown
        );
    }

    #[test]
    fn view_window_boundaries_are_inclusive_start_exclusive_end() {
        let mut timeline = Timeline::new(1, 1000, 4);
        for index in 0..100_u64 {
            timeline.push(tick(index * 1000, &[1, 2], &[Some(3), Some(4)]));
        }
        let view = timeline.view(50_000, 55_000, 10);
        assert_eq!(view.lanes[0].iter().map(|agg| agg.samples).sum::<u32>(), 5);
        assert_eq!(view.lanes[1].iter().map(|agg| agg.samples).sum::<u32>(), 5);
        let narrow = timeline.view(49_500, 50_500, 10);
        assert_eq!(
            narrow.lanes[0].iter().map(|agg| agg.samples).sum::<u32>(),
            1
        );
        assert_eq!(narrow.lanes[0][5].samples, 1);
    }

    #[test]
    fn lane_growth_handles_late_discovery() {
        let mut timeline = Timeline::new(1, 1000, 30);
        timeline.push(tick(1000, &[1], &[Some(3)]));
        timeline.push(tick(2000, &[1, 2, 3], &[Some(4), Some(5), Some(6)]));
        let view = timeline.view(0, 4000, 20);
        assert_eq!(view.lanes.len(), 3);
        assert_eq!(view.lanes[2].iter().map(|agg| agg.samples).sum::<u32>(), 1);
        assert_eq!(view.lanes[0].iter().map(|agg| agg.samples).sum::<u32>(), 2);
        assert_eq!(view.lanes[0][0].samples, 0);
        assert_eq!(view.lanes[0][5].samples, 1);
        assert_eq!(MAX_HOPS, 64);
    }

    #[test]
    fn first_at_or_after_handles_prefixes_and_boundaries() {
        let mut timeline = Timeline::new(1, 1000, 30);
        for unix_ms in [100_u64, 200, 200, 300] {
            timeline.push(tick(unix_ms, &[1], &[Some(1)]));
        }
        assert_eq!(timeline.first_at_or_after(0), 0);
        assert_eq!(timeline.first_at_or_after(100), 0);
        assert_eq!(timeline.first_at_or_after(150), 1);
        assert_eq!(timeline.first_at_or_after(200), 1);
        assert_eq!(timeline.first_at_or_after(250), 3);
        assert_eq!(timeline.first_at_or_after(300), 3);
        assert_eq!(timeline.first_at_or_after(301), 4);
        assert_eq!(timeline.first_at_or_after(u64::MAX), 4);

        let empty = Timeline::new(1, 1000, 30);
        assert_eq!(empty.first_at_or_after(0), 0);
        assert_eq!(empty.first_at_or_after(u64::MAX), 0);
    }

    #[test]
    fn short_views_visit_only_ticks_inside_the_window() {
        let mut timeline = Timeline::new(168, 1000, 30);
        for index in 0..100_000_u64 {
            timeline.push(tick(1_000_000 + index, &[1], &[Some((index % 100) as u16)]));
        }
        // The window covers ten ticks at the live edge of a 100,000-tick ring.
        let t0 = 1_000_000 + 99_990;
        let view = timeline.view(t0, t0 + 10, 10);
        assert_eq!(view.lanes.len(), 1);
        assert_eq!(
            view.lanes[0]
                .iter()
                .map(|bucket| bucket.samples)
                .sum::<u32>(),
            10
        );
        for (column, bucket) in view.lanes[0].iter().enumerate() {
            assert_eq!(bucket.samples, 1, "column {column}");
        }
        // A window entirely after the retained range visits nothing and still
        // reports the requested shape.
        let after = timeline.view(2_000_000, 2_001_000, 8);
        assert!(after.lanes.is_empty());
        assert_eq!(after.width, 8);
        // An extreme caller-supplied span stays inside the u128 column math.
        let wide = timeline.view(0, u64::MAX, 16);
        assert_eq!(wide.lanes.len(), 1);
        assert_eq!(
            wide.lanes[0]
                .iter()
                .map(|bucket| bucket.samples)
                .sum::<u32>() as usize,
            timeline.len()
        );
    }

    #[test]
    fn adopt_reserves_only_the_rows_it_keeps() {
        let mut ticks = VecDeque::new();
        for index in 0..100_u64 {
            ticks.push_back(tick(index * 1000, &[1], &[Some(7)]));
        }
        let timeline = Timeline::adopt(ticks, 168, 1000, 64);
        assert_eq!(timeline.capacity(), 604_800);
        assert_eq!(timeline.len(), 100);
        assert_eq!(timeline.tick_bytes(), 144);
        assert!(
            timeline.times.capacity() < 1024,
            "adopt reserved the full live ring: {} rows",
            timeline.times.capacity()
        );
        assert!(timeline.rtts.capacity() < 100 * 64 * 2);

        let empty = Timeline::adopt(VecDeque::new(), 168, 1000, 64);
        assert_eq!(empty.capacity(), 604_800);
        assert!(empty.is_empty());
        assert_eq!(empty.times.capacity(), 0);
        assert_eq!(empty.rtts.capacity(), 0);
    }

    #[test]
    fn view_reusing_rebuilds_when_shift_is_zero() {
        let mut timeline = Timeline::new(1, 1000, 4);
        timeline.push(tick(10_000, &[1], &[Some(10)]));
        let first = timeline.view(0, 60_000, 60);
        assert_eq!(first.lanes[0][10].replies, 1);

        timeline.push(tick(20_000, &[1], &[Some(25)]));
        let second = timeline.view_reusing(&first, 0, 60_000, 60);
        assert_eq!(second.lanes[0][20].replies, 1);
        assert_eq!(second.lanes[0][20].max_tenths, 25);
    }

    #[test]
    fn window_stats_aggregates_only_ticks_inside_the_focus_range() {
        let mut timeline = Timeline::new(1, 1000, 4);
        // Outside left: low latency 1.0 ms (10 tenths)
        timeline.push(tick(1_000, &[1, 2], &[Some(10), Some(20)]));
        // Inside focus [2_000, 4_000]: 1 loss + 50.0 ms + 70.0 ms on hop 1; 3 replies on hop 2
        timeline.push(tick(2_000, &[1, 2], &[None, Some(100)]));
        timeline.push(tick(3_000, &[1, 2], &[Some(500), Some(120)]));
        timeline.push(tick(4_000, &[1, 2], &[Some(700), Some(140)]));
        // Outside right: low latency 2.0 ms
        timeline.push(tick(5_000, &[1, 2], &[Some(20), Some(30)]));

        let stats = timeline.window_stats(2_000, 4_000);
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].ttl, 1);
        assert_eq!(stats[0].sent, 3);
        assert_eq!(stats[0].recv, 2);
        assert!((stats[0].loss_pct - 33.333_33).abs() < 0.1);
        assert_eq!(stats[0].min_ms, Some(50.0));
        assert_eq!(stats[0].max_ms, Some(70.0));
        assert_eq!(stats[0].avg_ms, Some(60.0));

        assert_eq!(stats[1].ttl, 2);
        assert_eq!(stats[1].sent, 3);
        assert_eq!(stats[1].recv, 3);
        assert_eq!(stats[1].loss_pct, 0.0);
        assert_eq!(stats[1].min_ms, Some(10.0));
        assert_eq!(stats[1].max_ms, Some(14.0));
        assert_eq!(stats[1].avg_ms, Some(12.0));
    }
}
