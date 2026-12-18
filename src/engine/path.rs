//! Per-TTL ECMP multipath state machine and durable route-change detection.

use std::net::IpAddr;

/// Number of other recent responders retained per hop for multipath display.
const ROUTE_ALTERNATE_CAPACITY: usize = 4;

/// A hop's primary responder is replaced only after a different address has
/// been the sole observed responder for both [`ROUTE_SWITCH_HOLD_MS`] and at
/// least [`ROUTE_SWITCH_MIN_HITS`] consecutive non-timeout replies.
pub(super) const ROUTE_SWITCH_HOLD_MS: u64 = 3_000;
const ROUTE_SWITCH_MIN_HITS: u32 = 3;

/// How long an alternate responder remains visible in `+N` multipath counts.
pub(super) const ROUTE_ALTERNATE_FRESH_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug)]
struct RouteCandidate {
    addr: IpAddr,
    last_seen_ms: u64,
}

/// Multipath state for one TTL.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct HopPathState {
    /// Active challenger: `(addr, first_seen_ms, consecutive_hits)`.
    challenger: Option<(IpAddr, u64, u32)>,
    candidates: [Option<RouteCandidate>; ROUTE_ALTERNATE_CAPACITY],
}

impl HopPathState {
    /// Fold one active probe (`responder`, or `None` on timeout).
    ///
    /// Returns `true` when `current` should be replaced as the primary.
    pub(super) fn observe(
        &mut self,
        current: Option<IpAddr>,
        responder: Option<IpAddr>,
        now_ms: u64,
    ) -> bool {
        let Some(addr) = responder else {
            return false;
        };
        if current.is_none() {
            self.note_candidate(addr, now_ms);
            self.challenger = None;
            return true;
        }
        if current == Some(addr) {
            self.note_candidate(addr, now_ms);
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

        let (since, hits) = match self.challenger {
            Some((challenger, since, hits))
                if challenger == addr
                    && now_ms.saturating_sub(previous_seen.unwrap_or(0))
                        <= ROUTE_ALTERNATE_FRESH_MS =>
            {
                (since, hits.saturating_add(1))
            }
            _ => (now_ms, 1),
        };
        if now_ms.saturating_sub(since) < ROUTE_SWITCH_HOLD_MS || hits < ROUTE_SWITCH_MIN_HITS {
            self.challenger = Some((addr, since, hits));
            return false;
        }
        self.challenger = None;
        // Preserve the evicted primary's true `last_seen_ms` instead of
        // fabricating a fresh timestamp at `now_ms`.
        if let Some(old) = current {
            if !self
                .candidates
                .iter()
                .flatten()
                .any(|candidate| candidate.addr == old)
            {
                self.note_candidate(old, now_ms);
            }
        }
        true
    }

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
    pub(super) fn alternates(&self, primary: Option<IpAddr>, now_ms: u64) -> Vec<IpAddr> {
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
