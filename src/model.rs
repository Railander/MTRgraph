//! The frozen data model shared by the engine, history, UI, and tests.
//!
//! All types here are plain values: no I/O, no clocks, no locks. The engine
//! fills them; the UI and history layers consume them.

use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;

pub use crate::config::{IpVersion, MAX_HOPS, NO_REPLY};

/// Mask with the low `hops` bits set; `64` selects every bit.
///
/// This is the one place that performs the shift, so the `hops == 64` case
/// cannot overflow. It is used for the active-hop mask, route length, and the
/// packed timeline stride.
pub const fn hop_mask(hops: u8) -> u64 {
    if hops >= MAX_HOPS as u8 {
        u64::MAX
    } else if hops == 0 {
        0
    } else {
        (1_u64 << hops) - 1
    }
}

/// One sampling interval for every hop.
///
/// `active_mask` is the authority on whether a slot was probed: bit `i` means
/// TTL `i + 1` was active. An inactive slot is conventionally [`NO_REPLY`] but
/// readers must ignore it either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// Wall-clock timestamp, clamped monotonically by the engine.
    pub unix_ms: u64,
    /// Bit `i` set means TTL `i + 1` was probed.
    pub active_mask: u64,
    /// RTT per TTL in tenths of a millisecond (0.1 ms); [`NO_REPLY`] means no RTT.
    pub rtt_tenths: [u16; MAX_HOPS],
}

impl Default for Tick {
    fn default() -> Self {
        Self {
            unix_ms: 0,
            active_mask: 0,
            rtt_tenths: [NO_REPLY; MAX_HOPS],
        }
    }
}

impl Tick {
    /// Return the zero-based slot for a 1-based TTL, if it is in range.
    fn slot(ttl: u8) -> Option<usize> {
        if (1..=MAX_HOPS).contains(&usize::from(ttl)) {
            Some(usize::from(ttl) - 1)
        } else {
            None
        }
    }

    /// Whether TTL `ttl` was probed in this tick.
    pub fn active(&self, ttl: u8) -> bool {
        Self::slot(ttl).is_some_and(|slot| self.active_mask & (1 << slot) != 0)
    }

    /// Set or clear the active bit for TTL `ttl`.
    ///
    /// Deactivating a hop also clears its RTT to [`NO_REPLY`]. TTLs outside
    /// `1..=64` are ignored.
    pub fn set_active(&mut self, ttl: u8, active: bool) {
        if let Some(slot) = Self::slot(ttl) {
            let bit = 1_u64 << slot;
            if active {
                self.active_mask |= bit;
            } else {
                self.active_mask &= !bit;
                self.rtt_tenths[slot] = NO_REPLY;
            }
        }
    }

    /// The RTT for TTL `ttl` in tenths of a millisecond if the hop was active and replied.
    pub fn rtt(&self, ttl: u8) -> Option<u16> {
        let slot = Self::slot(ttl)?;
        if self.active_mask & (1 << slot) == 0 {
            return None;
        }
        match self.rtt_tenths[slot] {
            NO_REPLY => None,
            rtt => Some(rtt),
        }
    }

    /// Whether TTL `ttl` was active and produced an RTT.
    pub fn has_reply(&self, ttl: u8) -> bool {
        self.rtt(ttl).is_some()
    }

    /// Store an RTT in tenths of a millisecond for TTL `ttl`; `None` stores [`NO_REPLY`].
    ///
    /// This does not change the active mask. TTLs outside `1..=64` and
    /// `Some(NO_REPLY)` are normalized safely.
    pub fn set_rtt(&mut self, ttl: u8, rtt_tenths: Option<u16>) {
        if let Some(slot) = Self::slot(ttl) {
            self.rtt_tenths[slot] = match rtt_tenths {
                Some(NO_REPLY) | None => NO_REPLY,
                Some(rtt) => rtt,
            };
        }
    }

    /// Number of active hop bits.
    pub fn active_hops(&self) -> u32 {
        self.active_mask.count_ones()
    }
}

/// Known responder addresses, indexed by TTL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// `addr[i]` is the known responder for TTL `i + 1`.
    pub addr: [Option<IpAddr>; MAX_HOPS],
}

impl Default for Route {
    fn default() -> Self {
        Self {
            addr: [None; MAX_HOPS],
        }
    }
}

impl Route {
    /// Return the responder for 1-based TTL `ttl`.
    pub fn get(&self, ttl: u8) -> Option<IpAddr> {
        let slot = usize::from(ttl).checked_sub(1)?;
        self.addr.get(slot).copied().flatten()
    }

    /// Set the responder for 1-based TTL `ttl`; returns whether it changed.
    ///
    /// TTLs outside `1..=64` are ignored.
    pub fn set(&mut self, ttl: u8, addr: Option<IpAddr>) -> bool {
        let Some(slot) = usize::from(ttl).checked_sub(1) else {
            return false;
        };
        let Some(existing) = self.addr.get_mut(slot) else {
            return false;
        };
        if *existing == addr {
            false
        } else {
            *existing = addr;
            true
        }
    }

    /// One past the highest TTL with a known responder, or 0 when empty.
    pub fn known_len(&self) -> u8 {
        self.addr
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |index| index as u8 + 1)
    }
}

/// A durable responder change at one TTL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEvent {
    /// Wall-clock time of the change.
    pub unix_ms: u64,
    /// 1-based TTL whose responder changed.
    pub ttl: u8,
    /// Previous responder, if any.
    pub old: Option<IpAddr>,
    /// New responder, if any.
    pub new: Option<IpAddr>,
}

/// High-level state of a monitor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    /// Waiting for the target name to resolve.
    #[default]
    Resolving,
    /// Sampling live.
    Live,
    /// Sampling paused; existing data remains visible.
    Paused,
    /// Browsing a recorded session; no probes are sent.
    Replay,
    /// Monitoring has stopped.
    Stopped,
}

impl RunState {
    /// Uppercase label used in the header.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resolving => "RESOLVING",
            Self::Live => "LIVE",
            Self::Paused => "PAUSED",
            Self::Replay => "REPLAY",
            Self::Stopped => "STOPPED",
        }
    }

    /// Whether this is a recorded-session state.
    pub fn is_replay(self) -> bool {
        matches!(self, Self::Replay)
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Per-hop view of the statistics accumulated so far.
#[derive(Clone, Debug, PartialEq)]
pub struct HopSnapshot {
    /// 1-based TTL of this hop.
    pub ttl: u8,
    /// Last known responder address.
    pub addr: Option<IpAddr>,
    /// Reverse-DNS name, display-only and control-character stripped.
    pub name: Option<String>,
    /// Autonomous System Number (e.g. `15169` for `AS15169`), if known.
    pub asn: Option<u32>,
    /// Active probes sent.
    pub sent: u64,
    /// Probes that produced an RTT.
    pub recv: u64,
    /// `(sent - recv) / sent`, in percent; zero when no probe was sent.
    pub loss_pct: f32,
    /// Most recent RTT in milliseconds (0.1 ms resolution).
    pub last_ms: Option<f32>,
    /// Smallest observed RTT in milliseconds (0.1 ms resolution).
    pub min_ms: Option<f32>,
    /// Largest observed RTT in milliseconds (0.1 ms resolution).
    pub max_ms: Option<f32>,
    /// Mean RTT over received samples.
    pub avg_ms: Option<f32>,
    /// Population standard deviation over received samples.
    pub stddev_ms: Option<f32>,
    /// Exponentially weighted mean absolute RTT difference.
    pub jitter_ms: Option<f32>,
    /// Number of durable responder changes at this TTL.
    pub route_changes: u32,
    /// Other responders recently seen at this TTL (multipath/ECMP), excluding
    /// `addr`. Bounded by the engine; empty for replay sessions.
    pub alternates: Vec<IpAddr>,
}

impl HopSnapshot {
    /// An all-zero snapshot for a hop that has never been probed.
    pub fn empty(ttl: u8) -> Self {
        Self {
            ttl,
            addr: None,
            name: None,
            asn: None,
            sent: 0,
            recv: 0,
            loss_pct: 0.0,
            last_ms: None,
            min_ms: None,
            max_ms: None,
            avg_ms: None,
            stddev_ms: None,
            jitter_ms: None,
            route_changes: 0,
            alternates: Vec::new(),
        }
    }
}

/// Per-hop statistics computed over a focused time window `[t0_ms, t1_ms]`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowHopStats {
    /// 1-based TTL of this hop.
    pub ttl: u8,
    /// Active probes sent inside the focus window.
    pub sent: u64,
    /// Probes that produced an RTT inside the focus window.
    pub recv: u64,
    /// `(sent - recv) / sent` in percent; zero when `sent == 0`.
    pub loss_pct: f32,
    /// Most recent RTT inside the window in ms.
    pub last_ms: Option<f32>,
    /// Minimum RTT inside the window in ms.
    pub min_ms: Option<f32>,
    /// Maximum RTT inside the window in ms.
    pub max_ms: Option<f32>,
    /// Mean RTT inside the window in ms.
    pub avg_ms: Option<f32>,
    /// Population standard deviation inside the window in ms.
    pub stddev_ms: Option<f32>,
    /// Jitter inside the window in ms.
    pub jitter_ms: Option<f32>,
}

/// Immutable report cloned by the UI once per frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// User-supplied target string.
    pub target: String,
    /// Current resolved IP address (IPv4 or IPv6).
    pub resolved: Option<IpAddr>,
    /// Human-readable transport, e.g. `ICMP`, `IcmpSendEcho`, or `DEMO`.
    pub transport: String,
    /// High-level run state.
    pub state: RunState,
    /// Current sampling interval.
    pub interval_ms: u64,
    /// Current ICMP payload size in bytes (`16..=1472`).
    pub packet_size: u16,
    /// Current 6-bit DSCP code point (`0..=63`).
    pub dscp: u8,
    /// Configured IP protocol preference.
    pub ip_version: IpVersion,
    /// Configured maximum hops.
    pub max_hops: u8,
    /// Wall-clock start of the session.
    pub started_unix_ms: u64,
    /// Wall-clock time of the newest sample.
    pub now_unix_ms: u64,
    /// Number of ticks ingested.
    pub ticks: u64,
    /// Number of hops currently being probed.
    pub active_hops: u8,
    /// Known target route length, or 0 while unknown.
    pub route_len: u8,
    /// One entry per TTL, in stable TTL order.
    pub hops: Vec<HopSnapshot>,
    /// Milliseconds covered by the retained samples.
    pub span: u64,
    /// Target-hop loss over the recent window, in percent.
    pub recent_loss_pct: f32,
    /// History file currently being written or replayed.
    pub history_path: Option<PathBuf>,
    /// Current history file size in bytes.
    pub history_bytes: u64,
    /// Non-fatal recording error shown in the footer.
    pub history_error: Option<String>,
    /// Non-fatal resolution error shown in the header.
    pub resolution_error: Option<String>,
    /// Chronological route-change events; the engine caps the list.
    pub route_events: Vec<RouteEvent>,
    /// Monotonic data generation used by UI caches.
    pub generation: u64,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            target: String::new(),
            resolved: None,
            transport: String::new(),
            state: RunState::Stopped,
            interval_ms: crate::config::DEFAULT_INTERVAL_MS,
            packet_size: crate::config::DEFAULT_PACKET_SIZE,
            dscp: crate::config::DEFAULT_DSCP,
            ip_version: IpVersion::Auto,
            max_hops: crate::config::DEFAULT_MAX_HOPS,
            started_unix_ms: 0,
            now_unix_ms: 0,
            ticks: 0,
            active_hops: 0,
            route_len: 0,
            hops: Vec::new(),
            span: 0,
            recent_loss_pct: 0.0,
            history_path: None,
            history_bytes: 0,
            history_error: None,
            resolution_error: None,
            route_events: Vec::new(),
            generation: 0,
        }
    }
}

impl Snapshot {
    /// An empty, stopped snapshot with valid default limits.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Zero-based index of the current target hop.
    ///
    /// A resolving session and a recorded route with no matching row both
    /// return `None`; the engine never reports a route length beyond the row
    /// list, but callers may still hold a snapshot from an earlier frame.
    pub fn target_index(&self) -> Option<usize> {
        if self.route_len == 0 {
            return None;
        }
        let index = usize::from(self.route_len) - 1;
        (index < self.hops.len()).then_some(index)
    }
}

/// Per-pixel-column aggregation for one hop (values in tenths of a millisecond).
///
/// `samples` counts active probes in the bucket; `replies` counts those with
/// an RTT. A bucket with `samples == 0` is a gap, while
/// `samples > 0 && replies == 0` is packet loss.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampleAgg {
    /// Smallest RTT in tenths of a millisecond, meaningful when `replies > 0`.
    pub min_tenths: u16,
    /// Largest RTT in tenths of a millisecond, meaningful when `replies > 0`.
    pub max_tenths: u16,
    /// Sum of RTTs in tenths of a millisecond.
    pub sum_tenths: u64,
    /// Replies in the bucket.
    pub replies: u32,
    /// Active samples in the bucket.
    pub samples: u32,
}

impl SampleAgg {
    /// Fold one active probe (tenths of a millisecond) into the aggregate.
    pub fn push(&mut self, rtt_tenths: Option<u16>) {
        self.push_raw(rtt_tenths.unwrap_or(NO_REPLY));
    }

    /// Sentinel form of [`Self::push`] used by the timeline's aggregation
    /// loop: `NO_REPLY` counts as an active loss, any other value as a reply
    /// in tenths of a millisecond.
    ///
    /// The counters are plain additions because one bucket can only receive
    /// as many pushes as there are retained ticks (bounded by the ring
    /// budget), far below `u32::MAX`. Keeping the branch-free form avoids two
    /// saturating checks per sample in the hot path.
    #[inline]
    pub(crate) fn push_raw(&mut self, rtt: u16) {
        self.samples += 1;
        if rtt == NO_REPLY {
            return;
        }
        if self.replies == 0 {
            self.min_tenths = rtt;
            self.max_tenths = rtt;
        } else {
            self.min_tenths = self.min_tenths.min(rtt);
            self.max_tenths = self.max_tenths.max(rtt);
        }
        self.replies += 1;
        self.sum_tenths += u64::from(rtt);
    }

    /// Merge another bucket with identical column semantics.
    pub fn merge(&mut self, other: &Self) {
        if other.samples == 0 {
            return;
        }
        if other.replies > 0 {
            if self.replies == 0 {
                self.min_tenths = other.min_tenths;
                self.max_tenths = other.max_tenths;
            } else {
                self.min_tenths = self.min_tenths.min(other.min_tenths);
                self.max_tenths = self.max_tenths.max(other.max_tenths);
            }
            self.sum_tenths = self.sum_tenths.saturating_add(other.sum_tenths);
        }
        self.replies = self.replies.saturating_add(other.replies);
        self.samples = self.samples.saturating_add(other.samples);
    }

    /// Mean RTT in tenths of a millisecond (rounded), if there was at least one reply.
    pub fn avg_tenths(&self) -> Option<u64> {
        if self.replies == 0 {
            None
        } else {
            let replies = u64::from(self.replies);
            Some((self.sum_tenths + replies / 2) / replies)
        }
    }

    /// Mean RTT in milliseconds, if there was at least one reply.
    pub fn avg_ms(&self) -> Option<f32> {
        if self.replies == 0 {
            None
        } else {
            Some(self.sum_tenths as f32 / (self.replies as f32 * 10.0))
        }
    }

    /// Whether this bucket is a loss mark rather than an empty gap.
    pub fn is_loss(&self) -> bool {
        self.samples > 0 && self.replies == 0
    }
}

/// Aggregated data for the currently visible time range.
///
/// `lanes[hop][column]` is a fixed-width grid; every lane has `width` columns
/// when the view was produced by the real timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewData {
    /// Inclusive start of the view range (Unix ms).
    pub t0_ms: u64,
    /// Exclusive end of the view range (Unix ms).
    pub t1_ms: u64,
    /// Number of pixel columns requested.
    pub width: u32,
    /// Shared Y scale in milliseconds (nice rounded ceiling).
    pub y_max_ms: u16,
    /// One lane per TTL, each with `width` buckets.
    pub lanes: Vec<Vec<SampleAgg>>,
}

impl ViewData {
    /// An empty view (no lanes) with the minimum 10 ms scale.
    pub fn empty(t0_ms: u64, t1_ms: u64, width: u32) -> Self {
        Self {
            t0_ms,
            t1_ms,
            width,
            y_max_ms: 10,
            lanes: Vec::new(),
        }
    }

    /// Number of hop lanes in the view.
    pub fn hop_count(&self) -> usize {
        self.lanes.len()
    }
}

/// Read-only interface the UI and tests use to observe a monitor.
pub trait MonitorSource: Send + Sync {
    /// Clone a compact report of the current state.
    fn snapshot(&self) -> Snapshot;

    /// Aggregate `[t0_ms, t1_ms)` into `width` pixel columns.
    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData;

    /// Aggregate a window that moved by whole columns, reusing `previous`.
    ///
    /// The default implementation ignores the cache; sources that can shift
    /// cached buckets (the packed timeline) override it to keep panning and
    /// long live-follow views cheap. Implementations must return exactly the
    /// same buckets as [`Self::view`] for the new window.
    fn view_reusing(&self, previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        let _ = previous;
        self.view(t0_ms, t1_ms, width)
    }

    /// Monotonic counter bumped whenever visible data changes.
    fn generation(&self) -> u64;

    /// Pause or resume sampling; no history is discarded.
    fn set_paused(&self, paused: bool);

    /// Change the sampling interval, validating the documented bounds.
    fn set_interval(&self, interval_ms: u64) -> Result<(), String>;

    /// Compute exact per-hop statistics strictly over `[t0_ms, t1_ms]`.
    fn window_stats(&self, _t0_ms: u64, _t1_ms: u64) -> Option<Vec<WindowHopStats>> {
        None
    }

    /// Change the ICMP payload size in bytes (`16..=1472`).
    fn set_packet_size(&self, _packet_size: u16) -> Result<(), String> {
        Ok(())
    }

    /// Change the 6-bit DSCP code point (`0..=63`).
    fn set_dscp(&self, _dscp: u8) -> Result<(), String> {
        Ok(())
    }

    /// Update the preferred IP protocol family for hostname resolution.
    fn set_ip_version(&self, _ip_version: IpVersion) {}

    /// Path of the current history file, if recording or replaying.
    fn history_path(&self) -> Option<PathBuf>;

    /// Stop sampling and finalize recording. Idempotent.
    fn stop(&self);

    /// Whether this monitor is replaying a file.
    fn is_replay(&self) -> bool;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tick_uses_no_reply_slots() {
        let tick = Tick::default();
        assert_eq!(tick.active_mask, 0);
        assert!(tick.rtt_tenths.iter().all(|rtt| *rtt == NO_REPLY));
        assert_eq!(tick.active_hops(), 0);
    }

    #[test]
    fn tick_helpers_respect_active_mask_and_bounds() {
        let mut tick = Tick::default();
        tick.set_active(3, true);
        tick.set_rtt(3, Some(42));
        assert!(tick.active(3));
        assert_eq!(tick.rtt(3), Some(42));
        assert_eq!(tick.active_hops(), 1);
        assert!(!tick.active(0));
        assert!(!tick.active(65));
        assert_eq!(tick.rtt(0), None);
        assert_eq!(tick.rtt(65), None);
        tick.set_active(3, false);
        assert_eq!(tick.rtt(3), None);
        assert_eq!(tick.rtt_tenths[2], NO_REPLY);
    }

    #[test]
    fn route_set_reports_changes_and_ignores_bad_ttls() {
        let mut route = Route::default();
        let first: IpAddr = "192.0.2.1".parse().expect("literal");
        let second: IpAddr = "2001:db8::2".parse().expect("literal");
        assert!(route.set(1, Some(first)));
        assert!(!route.set(1, Some(first)));
        assert_eq!(route.get(1), Some(first));
        assert!(route.set(1, Some(second)));
        assert_eq!(route.known_len(), 1);
        assert!(!route.set(0, Some(first)));
        assert!(!route.set(65, Some(first)));
        assert_eq!(route.get(0), None);
        assert_eq!(route.get(65), None);
    }

    #[test]
    fn sample_aggregation_distinguishes_gap_from_loss() {
        let mut agg = SampleAgg::default();
        assert!(!agg.is_loss());
        assert_eq!(agg.avg_ms(), None);
        agg.push(None);
        assert!(agg.is_loss());
        assert_eq!(agg.samples, 1);
        agg.push(Some(100));
        agg.push(Some(200));
        assert_eq!(agg.replies, 2);
        assert_eq!(agg.min_tenths, 100);
        assert_eq!(agg.max_tenths, 200);
        assert_eq!(agg.avg_ms(), Some(15.0));
        assert!(!agg.is_loss());
    }

    #[test]
    fn snapshot_target_index_requires_a_matching_row() {
        let mut snapshot = Snapshot::empty();
        assert_eq!(snapshot.target_index(), None);
        snapshot.route_len = 3;
        assert_eq!(snapshot.target_index(), None, "no hop rows yet");
        snapshot.hops = vec![
            HopSnapshot::empty(1),
            HopSnapshot::empty(2),
            HopSnapshot::empty(3),
        ];
        assert_eq!(snapshot.target_index(), Some(2));
        snapshot.route_len = 4;
        assert_eq!(snapshot.target_index(), None, "route beyond the rows");
    }

    #[test]
    fn hop_mask_handles_zero_and_all_sixty_four_bits() {
        assert_eq!(hop_mask(0), 0);
        assert_eq!(hop_mask(1), 1);
        assert_eq!(hop_mask(30), (1_u64 << 30) - 1);
        assert_eq!(hop_mask(64), u64::MAX);
        assert_eq!(hop_mask(65), u64::MAX);
    }

    #[test]
    fn snapshot_default_has_route_events_field() {
        let snapshot = Snapshot::empty();
        assert!(snapshot.route_events.is_empty());
        assert_eq!(snapshot.state, RunState::Stopped);
        assert_eq!(snapshot.max_hops, crate::config::DEFAULT_MAX_HOPS);
    }
}
