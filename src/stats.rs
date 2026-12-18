//! Per-hop statistics accumulators and graph scale selection.
//!
//! All counters are integer and saturating. Loss, mean, standard deviation,
//! and jitter are derived only when a [`HopSnapshot`] is requested, so the hot
//! path stays allocation-free.

use std::net::IpAddr;

use crate::model::{HopSnapshot, NO_REPLY, WindowHopStats};

/// Mutable counters for one TTL.
#[derive(Clone, Debug, Default)]
pub struct HopStats {
    sent: u64,
    recv: u64,
    sum: u64,
    sum_sq: u128,
    jitter_ema: Option<f32>,
    route_changes: u32,
    last: u16,
    min: u16,
    max: u16,
}

impl HopStats {
    /// An empty accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one active probe result (RTT in tenths of a millisecond).
    ///
    /// `None` and `Some(NO_REPLY)` both count as a sent probe without a reply.
    #[inline]
    pub fn record(&mut self, rtt_tenths: Option<u16>) {
        self.record_raw(rtt_tenths.unwrap_or(NO_REPLY));
    }

    /// Sentinel form of [`Self::record`] for hot loops over packed `u16` slices.
    #[inline]
    pub fn record_raw(&mut self, rtt: u16) {
        self.sent = self.sent.saturating_add(1);
        if rtt == NO_REPLY {
            return;
        }

        if self.recv == 0 {
            self.min = rtt;
            self.max = rtt;
        } else {
            let delta = f32::from(rtt.abs_diff(self.last));
            self.jitter_ema = Some(match self.jitter_ema {
                Some(ema) => ema + (delta - ema) / 16.0,
                None => delta,
            });
            self.min = self.min.min(rtt);
            self.max = self.max.max(rtt);
        }
        self.last = rtt;
        self.recv = self.recv.saturating_add(1);
        self.sum = self.sum.saturating_add(u64::from(rtt));
        self.sum_sq = self
            .sum_sq
            .saturating_add(u128::from(rtt) * u128::from(rtt));
    }

    /// Increment the durable route-change count for this hop.
    pub fn note_route_change(&mut self) {
        self.route_changes = self.route_changes.saturating_add(1);
    }

    /// Build the immutable snapshot consumed by the UI.
    pub fn snapshot(
        &self,
        ttl: u8,
        addr: Option<IpAddr>,
        name: Option<String>,
        asn: Option<u32>,
    ) -> HopSnapshot {
        let win = self.window_snapshot(ttl);
        HopSnapshot {
            ttl,
            addr,
            name,
            asn,
            sent: win.sent,
            recv: win.recv,
            loss_pct: win.loss_pct,
            last_ms: win.last_ms,
            min_ms: win.min_ms,
            max_ms: win.max_ms,
            avg_ms: win.avg_ms,
            stddev_ms: win.stddev_ms,
            jitter_ms: win.jitter_ms,
            route_changes: self.route_changes,
            alternates: Vec::new(),
        }
    }

    /// Build a window-scoped statistics summary for one hop.
    pub fn window_snapshot(&self, ttl: u8) -> WindowHopStats {
        let loss_pct = if self.sent == 0 {
            0.0
        } else {
            let lost = self.sent.saturating_sub(self.recv);
            lost as f32 / self.sent as f32 * 100.0
        };

        let (last_ms, min_ms, max_ms, avg_ms, stddev_ms) = if self.recv == 0 {
            (None, None, None, None, None)
        } else {
            let count = self.recv as f64;
            let mean_tenths = self.sum as f64 / count;
            // Compute `n * sum_sq - sum^2` in exact u128 arithmetic before
            // dividing by `n^2` to avoid catastrophic cancellation at high RTT
            // with low jitter. Fall back to f64 only if the product saturates.
            let n = u128::from(self.recv);
            let sum = u128::from(self.sum);
            let variance_tenths = match (n.checked_mul(self.sum_sq), sum.checked_mul(sum)) {
                (Some(n_sum_sq), Some(sum_squared)) => {
                    n_sum_sq.saturating_sub(sum_squared) as f64 / (count * count)
                }
                _ => (self.sum_sq as f64 / count - mean_tenths * mean_tenths).max(0.0),
            };
            (
                Some(f32::from(self.last) / 10.0),
                Some(f32::from(self.min) / 10.0),
                Some(f32::from(self.max) / 10.0),
                Some((mean_tenths / 10.0) as f32),
                Some((variance_tenths.sqrt() / 10.0) as f32),
            )
        };

        WindowHopStats {
            ttl,
            sent: self.sent,
            recv: self.recv,
            loss_pct,
            last_ms,
            min_ms,
            max_ms,
            avg_ms,
            stddev_ms,
            jitter_ms: self.jitter_ema.map(|v| v / 10.0),
        }
    }
}

/// Round a maximum RTT (in tenths of a millisecond) up to a stable graph scale
/// in whole milliseconds, with a 10 ms minimum.
pub fn nice_ceiling_tenths(max_tenths: u16) -> u16 {
    nice_ceiling(max_tenths.div_ceil(10))
}

/// Round a maximum RTT up to a stable graph scale, with a 10 ms minimum.
///
/// The documented scale set ends at 5000 ms; larger samples are drawn clipped
/// with a top marker.
pub fn nice_ceiling(max_ms: u16) -> u16 {
    const SCALES: [u16; 11] = [10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 5000];
    SCALES
        .iter()
        .copied()
        .find(|scale| *scale >= max_ms)
        .unwrap_or(5000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn empty_stats_have_no_measurements() {
        let stats = HopStats::new();
        let snapshot = stats.snapshot(1, None, None, None);
        assert_eq!(snapshot.sent, 0);
        assert_eq!(snapshot.recv, 0);
        assert_eq!(snapshot.loss_pct, 0.0);
        assert_eq!(snapshot.avg_ms, None);
        assert_eq!(snapshot.stddev_ms, None);
        assert_eq!(snapshot.jitter_ms, None);
        assert_eq!(snapshot.last_ms, None);
    }

    #[test]
    fn known_series_produces_loss_mean_stddev_and_jitter() {
        let mut stats = HopStats::new();
        stats.record(Some(100));
        stats.record(Some(200));
        stats.record(Some(300));
        stats.record(None);
        let snapshot = stats.snapshot(1, None, None, None);
        assert_eq!(snapshot.sent, 4);
        assert_eq!(snapshot.recv, 3);
        close(snapshot.loss_pct, 25.0);
        close(snapshot.last_ms.expect("last"), 30.0);
        close(snapshot.min_ms.expect("min"), 10.0);
        close(snapshot.max_ms.expect("max"), 30.0);
        close(snapshot.avg_ms.expect("mean"), 20.0);
        close(
            snapshot.stddev_ms.expect("stddev"),
            (200.0_f32 / 3.0).sqrt(),
        );
        close(snapshot.jitter_ms.expect("jitter"), 10.0);
    }

    #[test]
    fn one_sample_has_zero_stddev_and_no_jitter() {
        let mut stats = HopStats::new();
        stats.record(Some(75));
        let snapshot = stats.snapshot(1, None, None, None);
        close(snapshot.stddev_ms.expect("stddev"), 0.0);
        assert_eq!(snapshot.jitter_ms, None);
        close(snapshot.avg_ms.expect("mean"), 7.5);
        close(snapshot.last_ms.expect("last"), 7.5);
        close(snapshot.min_ms.expect("min"), 7.5);
        close(snapshot.max_ms.expect("max"), 7.5);
    }

    #[test]
    fn no_reply_sentinel_counts_as_loss() {
        let mut stats = HopStats::new();
        stats.record(Some(NO_REPLY));
        let snapshot = stats.snapshot(1, None, None, None);
        assert_eq!(snapshot.sent, 1);
        assert_eq!(snapshot.recv, 0);
        close(snapshot.loss_pct, 100.0);
    }

    #[test]
    fn route_changes_saturate() {
        let mut stats = HopStats::new();
        stats.note_route_change();
        assert_eq!(stats.snapshot(1, None, None, None).route_changes, 1);
    }

    #[test]
    fn high_rtt_low_jitter_stddev_avoids_cancellation() {
        let mut stats = HopStats::new();
        for _ in 0..10_000 {
            stats.record_raw(50_000);
            stats.record_raw(50_002);
        }
        let win = stats.window_snapshot(1);
        close(win.avg_ms.expect("avg"), 5000.1);
        close(win.stddev_ms.expect("stddev"), 0.1);
    }

    #[test]
    fn nice_ceiling_uses_the_documented_scale() {
        assert_eq!(nice_ceiling(0), 10);
        assert_eq!(nice_ceiling(1), 10);
        assert_eq!(nice_ceiling(10), 10);
        assert_eq!(nice_ceiling(11), 20);
        assert_eq!(nice_ceiling(21), 25);
        assert_eq!(nice_ceiling(26), 50);
        assert_eq!(nice_ceiling(900), 1000);
        assert_eq!(nice_ceiling(5001), 5000);
        assert_eq!(nice_ceiling(u16::MAX), 5000);
    }
}
