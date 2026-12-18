//! Bounded in-memory tick ring and per-pixel aggregation.
//!
//! Ticks are packed into three parallel flat ring buffers: timestamps, active
//! masks, and a flattened RTT stride of `max_hops` slots per tick. One tick
//! costs `16 + 2 * max_hops` bytes (76 B at 30 hops, 144 B at 64), so the
//! documented 128 MiB budget holds a full seven days at the default 1 s cadence
//! for both shipped hop counts, and more than 24 hours even in the worst case
//! (64 hops at 100 ms).
//!
//! Because all three rings share one `(head, len)` circular index, a tick row
//! never wraps mid-row in `rtts`, binary searches run on at most two contiguous
//! slices, and `pop_front` is O(1) without draining RTT slots.

mod aggregate;
#[cfg(test)]
mod tests;

use std::mem::size_of;

use crate::config::{MAX_HOPS, RING_BUDGET_BYTES};
use crate::model::{NO_REPLY, Tick, hop_mask};
use crate::timefmt::MS_PER_HOUR;

/// Largest accepted view width, bounding per-view allocation.
pub const MAX_VIEW_WIDTH: u32 = 8192;

/// Number of recent active results tracked per hop for
/// [`Timeline::recent_loss_pct`].
const RECENT_LOSS_CAPACITY: usize = 64;

const _: () = assert!(RECENT_LOSS_CAPACITY <= u64::BITS as usize);

/// Bytes per packed tick that are not RTT slots (timestamp and active mask).
const TICK_OVERHEAD_BYTES: usize = 2 * size_of::<u64>();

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
    #[inline]
    fn push(&mut self, replied: bool) {
        self.results = (self.results << 1) | u64::from(replied);
        self.samples = self.samples.saturating_add(1);
    }

    #[inline]
    fn pop(&mut self) {
        if self.samples == 0 {
            return;
        }
        if self.samples <= RECENT_LOSS_CAPACITY as u64 {
            self.results &= !(1_u64 << (self.samples - 1));
        }
        self.samples -= 1;
    }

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

/// A borrowed, read-only row of the packed ring.
#[derive(Clone, Copy, Debug)]
pub struct TickView<'a> {
    /// Wall-clock timestamp of the tick.
    pub unix_ms: u64,
    /// Bit `i` set means TTL `i + 1` was probed.
    pub active_mask: u64,
    rtts: &'a [u16],
}

impl TickView<'_> {
    fn slot(&self, ttl: u8) -> Option<usize> {
        let slot = usize::from(ttl).checked_sub(1)?;
        (slot < self.rtts.len()).then_some(slot)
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
        match self.rtts.get(slot).copied().unwrap_or(NO_REPLY) {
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

/// A bounded, time-ordered circular ring of packed ticks.
///
/// Backing vectors are preallocated to `capacity` (`with_capacity`), and grow
/// lazily in `len` up to `capacity` before overwriting in circular order so
/// unused tail pages stay unmapped (demand-paged) until written.
#[derive(Debug)]
pub struct Timeline {
    times: Vec<u64>,
    masks: Vec<u64>,
    rtts: Vec<u16>,
    /// Physical index of the oldest live tick (`0..times.len()` when non-empty).
    head: usize,
    /// Number of live ticks currently retained (`0..=capacity`).
    len: usize,
    /// Per-hop rolling recent results for [`Self::recent_loss_pct`].
    recent: Vec<RecentLoss>,
    capacity: usize,
    retain_ms: u64,
    max_hops: usize,
}

impl Timeline {
    /// Create a ring for `retain_hours` at up to `interval_ms` cadence.
    pub fn new(retain_hours: u32, interval_ms: u64, max_hops: u8) -> Self {
        let max_hops = usize::from(max_hops).clamp(1, MAX_HOPS);
        let retain_ms = u64::from(retain_hours).saturating_mul(MS_PER_HOUR);
        let capacity = capacity_for(retain_ms, interval_ms, max_hops);
        Self {
            times: Vec::with_capacity(capacity),
            masks: Vec::with_capacity(capacity),
            rtts: Vec::with_capacity(capacity.saturating_mul(max_hops)),
            head: 0,
            len: 0,
            recent: vec![RecentLoss::default(); max_hops],
            capacity,
            retain_ms,
            max_hops,
        }
    }

    /// Recompute capacity after an interval change.
    ///
    /// A shorter interval grows capacity up to the fixed 128 MiB byte budget
    /// (linearizing a wrapped ring first). Slowing the interval keeps any
    /// already-retained within-retention ticks instead of discarding user
    /// history; future eviction still respects `retain_ms` and the byte cap.
    pub fn set_cadence(&mut self, interval_ms: u64) {
        let target_capacity = capacity_for(self.retain_ms, interval_ms, self.max_hops);
        // Never silently wipe valid ticks already retained within `retain_ms`
        // when the user slows the sampling interval; keep existing allocation.
        let new_capacity = target_capacity.max(self.len);
        if new_capacity > self.capacity {
            self.linearize();
            let rtt_slots = new_capacity * self.max_hops;
            if self.times.capacity() < new_capacity {
                self.times
                    .reserve_exact(new_capacity.saturating_sub(self.times.len()));
            }
            if self.masks.capacity() < new_capacity {
                self.masks
                    .reserve_exact(new_capacity.saturating_sub(self.masks.len()));
            }
            if self.rtts.capacity() < rtt_slots {
                self.rtts
                    .reserve_exact(rtt_slots.saturating_sub(self.rtts.len()));
            }
        }
        self.capacity = new_capacity;
    }

    /// Reorder a wrapped circular buffer so live ticks occupy `0..self.len`
    /// with `self.head == 0`, ready for linear appending up to a larger cap.
    fn linearize(&mut self) {
        let stride = self.max_hops;
        if self.len == 0 {
            self.times.clear();
            self.masks.clear();
            self.rtts.clear();
            self.head = 0;
            return;
        }
        if self.head > 0 {
            self.times.rotate_left(self.head);
            self.masks.rotate_left(self.head);
            self.rtts.rotate_left(self.head * stride);
            self.head = 0;
        }
        self.times.truncate(self.len);
        self.masks.truncate(self.len);
        self.rtts.truncate(self.len * stride);
    }

    /// Append a tick, evicting the oldest beyond the time and byte bounds.
    ///
    /// Timestamps must be non-decreasing.
    pub fn push(&mut self, tick: Tick) {
        if self.retain_ms > 0 {
            let cutoff = tick.unix_ms.saturating_sub(self.retain_ms);
            while self.len > 0 && self.times[self.head] < cutoff {
                self.pop_front();
            }
        }
        while self.len >= self.capacity {
            self.pop_front();
        }

        let stride = self.max_hops;
        let full_mask = hop_mask(stride as u8);
        let active_mask = tick.active_mask & full_mask;
        let row = &tick.rtt_tenths[..stride];

        if self.times.len() < self.capacity {
            if self.head == 0 && self.len == self.times.len() {
                self.times.push(tick.unix_ms);
                self.masks.push(active_mask);
                self.rtts.extend_from_slice(row);
            } else {
                let tail = self.head + self.len;
                if tail < self.times.len() {
                    self.times[tail] = tick.unix_ms;
                    self.masks[tail] = active_mask;
                    let base = tail * stride;
                    self.rtts[base..base + stride].copy_from_slice(row);
                } else if tail == self.times.len() {
                    self.times.push(tick.unix_ms);
                    self.masks.push(active_mask);
                    self.rtts.extend_from_slice(row);
                } else {
                    let wrapped = tail - self.times.len();
                    self.times[wrapped] = tick.unix_ms;
                    self.masks[wrapped] = active_mask;
                    let base = wrapped * stride;
                    self.rtts[base..base + stride].copy_from_slice(row);
                }
            }
        } else {
            let ring_len = self.times.len();
            let mut tail = self.head + self.len;
            if tail >= ring_len {
                tail -= ring_len;
            }
            self.times[tail] = tick.unix_ms;
            self.masks[tail] = active_mask;
            let base = tail * stride;
            self.rtts[base..base + stride].copy_from_slice(row);
        }
        self.len += 1;

        if active_mask == full_mask {
            for (recent, &rtt) in self.recent[..stride].iter_mut().zip(row.iter()) {
                recent.push(rtt != NO_REPLY);
            }
        } else {
            let mut bits = active_mask;
            while bits != 0 {
                let slot = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.recent[slot].push(row[slot] != NO_REPLY);
            }
        }
    }

    /// Number of ticks currently retained.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the ring is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Maximum number of ticks the ring will retain.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Packed bytes per retained tick (`16 + 2 * max_hops`).
    #[inline]
    pub fn tick_bytes(&self) -> usize {
        TICK_OVERHEAD_BYTES + 2 * self.max_hops
    }

    /// Bytes of packed tick data currently retained (`len * tick_bytes`).
    #[inline]
    pub fn memory_used_bytes(&self) -> usize {
        self.len * self.tick_bytes()
    }

    /// Oldest and newest retained timestamps, if any.
    pub fn span(&self) -> Option<(u64, u64)> {
        if self.len == 0 {
            return None;
        }
        let first = self.times[self.head];
        let last = self.times[self.phys_index(self.len - 1)];
        Some((first, last))
    }

    /// The oldest retained tick.
    pub fn oldest(&self) -> Option<TickView<'_>> {
        (self.len > 0).then(|| self.view_at(0))
    }

    /// The newest retained tick.
    pub fn newest(&self) -> Option<TickView<'_>> {
        self.len.checked_sub(1).map(|last| self.view_at(last))
    }

    /// Iterate over retained ticks in time order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = TickView<'_>> + ExactSizeIterator {
        (0..self.len).map(move |index| self.view_at(index))
    }

    #[inline]
    pub(super) fn phys_index(&self, logical: usize) -> usize {
        let ring_len = self.times.len();
        let idx = self.head + logical;
        if idx >= ring_len { idx - ring_len } else { idx }
    }

    /// Return the two contiguous physical chunks `(first, second)` covering
    /// logical ticks `start..self.len`. Each entry is `(times, masks, rtts)`.
    pub(super) fn chunks_from(&self, start: usize) -> [(&[u64], &[u64], &[u16]); 2] {
        if start >= self.len || self.times.is_empty() {
            return [(&[], &[], &[]), (&[], &[], &[])];
        }
        let stride = self.max_hops;
        let ring_len = self.times.len();
        let count = self.len - start;
        let phys_start = self.phys_index(start);
        let first_len = count.min(ring_len - phys_start);
        let second_len = count - first_len;

        let first = (
            &self.times[phys_start..phys_start + first_len],
            &self.masks[phys_start..phys_start + first_len],
            &self.rtts[phys_start * stride..(phys_start + first_len) * stride],
        );
        let second = if second_len > 0 {
            (
                &self.times[..second_len],
                &self.masks[..second_len],
                &self.rtts[..second_len * stride],
            )
        } else {
            (&[][..], &[][..], &[][..])
        };
        [first, second]
    }

    fn view_at(&self, logical: usize) -> TickView<'_> {
        let phys = self.phys_index(logical);
        let base = phys * self.max_hops;
        TickView {
            unix_ms: self.times[phys],
            active_mask: self.masks[phys],
            rtts: &self.rtts[base..base + self.max_hops],
        }
    }

    fn pop_front(&mut self) {
        if self.len == 0 {
            return;
        }
        let active_mask = self.masks[self.head];
        let full_mask = hop_mask(self.max_hops as u8);
        if active_mask == full_mask {
            for recent in &mut self.recent[..self.max_hops] {
                recent.pop();
            }
        } else {
            let mut bits = active_mask;
            while bits != 0 {
                let slot = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.recent[slot].pop();
            }
        }
        self.len -= 1;
        if self.len == 0 {
            self.head = 0;
        } else {
            self.head += 1;
            if self.head >= self.times.len() {
                self.head = 0;
            }
        }
    }

    /// Loss percentage for `ttl` over at most `max_ticks` active samples.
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

    /// Logical index of the first retained tick at or after `t0_ms`.
    pub(super) fn first_at_or_after(&self, t0_ms: u64) -> usize {
        if self.len == 0 {
            return 0;
        }
        let [(first, _, _), (second, _, _)] = self.chunks_from(0);
        if let Some(&last_first) = first.last() {
            if last_first < t0_ms {
                return first.len() + second.partition_point(|&tick_ms| tick_ms < t0_ms);
            }
        }
        first.partition_point(|&tick_ms| tick_ms < t0_ms)
    }
}

/// Capacity bounded by time retention and the packed byte budget.
fn capacity_for(retain_ms: u64, interval_ms: u64, max_hops: usize) -> usize {
    let interval = interval_ms.max(1);
    let by_time = (retain_ms / interval).max(1);
    let by_bytes = (RING_BUDGET_BYTES / (TICK_OVERHEAD_BYTES + 2 * max_hops)).max(1) as u64;
    by_time.min(by_bytes).min(usize::MAX as u64) as usize
}
