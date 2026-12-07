//! Monitoring limits, defaults, and the validated runtime configuration.

use std::path::PathBuf;

/// Maximum number of hops (TTLs) a trace can probe.
pub const MAX_HOPS: usize = 64;

/// Sentinel RTT meaning "the hop was active but produced no reply".
pub const NO_REPLY: u16 = u16::MAX;

/// Default sampling interval in milliseconds.
pub const DEFAULT_INTERVAL_MS: u64 = 1000;

/// Smallest accepted sampling interval (rate limit, `PURPOSE.md` §10).
pub const MIN_INTERVAL_MS: u64 = 100;

/// Largest accepted sampling interval.
pub const MAX_INTERVAL_MS: u64 = 10_000;

/// Default ICMP payload size in bytes (carries the 16-byte probe token).
pub const DEFAULT_PACKET_SIZE: u16 = 16;

/// Smallest accepted ICMP payload size in bytes (minimum for the 16-byte token).
pub const MIN_PACKET_SIZE: u16 = 16;

/// Largest accepted ICMP payload size in bytes (1500 MTU minus IPv4 + ICMP headers).
pub const MAX_PACKET_SIZE: u16 = 1472;

/// Default Differentiated Services Code Point (DSCP, 6-bit value `0..=63`).
pub const DEFAULT_DSCP: u8 = 0;

/// Largest accepted DSCP value (`0..=63`, shifted left 2 bits into IPv4 ToS / IPv6 TCLASS).
pub const MAX_DSCP: u8 = 63;

/// Preferred IP protocol family for resolving hostnames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IpVersion {
    /// Automatic selection (uses the OS order, preferring a routable address).
    #[default]
    Auto,
    /// Force IPv4 (`A` records / IPv4 literals).
    V4,
    /// Force IPv6 (`AAAA` records / IPv6 literals).
    V6,
}

impl IpVersion {
    /// Canonical lowercase representation used by CLI and `ui-state.conf`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::V4 => "ipv4",
            Self::V6 => "ipv6",
        }
    }

    /// Parse a CLI or config value (case-insensitive).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "ipv4" | "v4" | "4" => Some(Self::V4),
            "ipv6" | "v6" | "6" => Some(Self::V6),
            _ => None,
        }
    }
}

/// Default per-probe timeout before the interval-derived cap is applied.
///
/// Keep this above `999.9 ms`: a timeout of exactly 999 ms would make the
/// 999.n millisecond range unobservable, while the graph readout keeps one
/// decimal of precision.
pub const DEFAULT_TIMEOUT_MS: u64 = 1000;

/// Smallest accepted per-probe timeout.
pub const MIN_TIMEOUT_MS: u64 = 50;

/// Largest accepted per-probe timeout.
pub const MAX_TIMEOUT_MS: u64 = 10_000;

/// Default number of probed hops.
pub const DEFAULT_MAX_HOPS: u8 = 30;

/// Smallest accepted `--max-hops`.
pub const MIN_MAX_HOPS: u8 = 1;

/// Largest accepted `--max-hops` (also the data-model limit).
pub const MAX_MAX_HOPS: u8 = 64;

/// Default in-memory retention in hours (7 days).
pub const DEFAULT_RETAIN_HOURS: u32 = 168;

/// Smallest accepted `--retain-hours`.
pub const MIN_RETAIN_HOURS: u32 = 1;

/// Largest accepted `--retain-hours` (7 days).
pub const MAX_RETAIN_HOURS: u32 = 168;

/// Default history file cap in mebibytes.
pub const DEFAULT_HISTORY_MAX_MB: u64 = 512;

/// Smallest accepted `--history-max-mb`.
pub const MIN_HISTORY_MAX_MB: u64 = 16;

/// Largest accepted `--history-max-mb`.
pub const MAX_HISTORY_MAX_MB: u64 = 4096;

/// One mebibyte in bytes.
pub const MIB_BYTES: u64 = 1024 * 1024;

/// Hard per-host budget for the packed in-memory tick ring (96 MiB).
///
/// The timeline stores one timestamp, one active mask, and `max_hops` RTT
/// slots per tick: 76 B at 30 hops and 144 B at 64 hops. Seven days at the
/// default 1 s cadence therefore needs 45,964,800 B (about 44 MiB) at 30 hops
/// and 87,091,200 B (about 83 MiB) at 64 hops, both below this cap. Faster
/// cadences hit the cap first, which deliberately shortens the effective
/// retention because only whole ticks are stored.
pub const RING_BUDGET_BYTES: usize = 96 * 1024 * 1024;

/// Default screenshot/auto-exit deadline in milliseconds.
pub const DEFAULT_SCREENSHOT_EXIT_MS: u64 = 1500;

/// Number of consecutive target timeouts before route re-expansion.
pub const ROUTE_REACQUIRE_TICKS: u64 = 10;

/// Hops added beyond the known route length while re-expanding.
pub const ROUTE_EXPAND_EXTRA: u8 = 8;

/// Maximum number of ticks spent in a route re-expansion attempt.
pub const ROUTE_EXPAND_TICKS: u64 = 20;

/// Minimum delay between DNS re-resolution attempts.
pub const DNS_RETRY_INTERVAL_MS: u64 = 60_000;

/// Bounded history writer queue length, in ticks.
pub const HISTORY_QUEUE_CAPACITY: usize = 2048;

/// Interval between `fsync` calls on the history file.
pub const HISTORY_SYNC_INTERVAL_MS: u64 = 30_000;

/// Default window width in physical pixels.
pub const DEFAULT_WINDOW_WIDTH: u32 = 1280;

/// Default window height in physical pixels.
pub const DEFAULT_WINDOW_HEIGHT: u32 = 820;

/// Minimum supported window width.
pub const MIN_WINDOW_WIDTH: u32 = 900;

/// Minimum supported window height.
pub const MIN_WINDOW_HEIGHT: u32 = 600;

/// UI frame pacing target (about 30 Hz).
pub const UI_FRAME_MS: u64 = 33;

/// Longest target string accepted by the CLI and file format (ASCII bytes).
pub const MAX_TARGET_LEN: usize = 253;

/// Runtime configuration of one monitor.
///
/// The CLI constructs this type after validating user input. The engine treats
/// the limits as already checked, but [`MonitorConfig::effective_timeout_ms`]
/// still derives the probe timeout defensively.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorConfig {
    /// User-supplied target hostname or IP literal.
    pub target: String,
    /// Sampling period in milliseconds.
    pub interval_ms: u64,
    /// Configured per-probe timeout in milliseconds.
    pub timeout_ms: u64,
    /// Number of TTLs to probe at most.
    pub max_hops: u8,
    /// ICMP echo payload size in bytes (`16..=1472`).
    pub packet_size: u16,
    /// 6-bit DSCP code point (`0..=63`, placed in top 6 bits of ToS / Traffic Class).
    pub dscp: u8,
    /// Preferred IP protocol family when resolving hostnames.
    pub ip_version: IpVersion,
    /// In-memory retention in hours.
    pub retain_hours: u32,
    /// Explicit history path; `None` keeps the session memory-only.
    pub history_path: Option<PathBuf>,
    /// Disable history recording entirely (`--no-save`).
    pub no_save: bool,
    /// History file cap in bytes.
    pub history_max_bytes: u64,
    /// Disable reverse-DNS and ASN lookups.
    pub no_rdns: bool,
    /// Use the deterministic synthetic engine.
    pub demo: bool,
}

impl MonitorConfig {
    /// Probe timeout actually used for one hop in one tick.
    ///
    /// `min(timeout_ms, interval_ms * 0.9)`, clamped to
    /// `MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS`. At the defaults this is 900 ms; a
    /// 100 ms interval gives 90 ms. Explicitly configured timeouts below 50 ms
    /// are invalid, but if such a value is constructed directly the floor still
    /// applies. The engine scheduler uses the same function for interval
    /// changes that have not been written back to the config.
    pub fn effective_timeout_ms(&self) -> u64 {
        effective_timeout_ms(self.timeout_ms, self.interval_ms)
    }
}

/// Effective per-hop probe timeout for a configured timeout and interval.
///
/// This is the single implementation shared by [`MonitorConfig`] and the
/// engine scheduler, so an interval change cannot drift from the startup value.
pub(crate) fn effective_timeout_ms(config_timeout_ms: u64, interval_ms: u64) -> u64 {
    let interval_cap = interval_ms.saturating_mul(9) / 10;
    config_timeout_ms
        .min(interval_cap)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
}

/// Clamp a retained-hours request to the documented `1..=168` range.
///
/// The CLI rejects out-of-range values, but a library caller can construct a
/// [`MonitorConfig`] or call [`crate::engine::Monitor::replay`] directly. The
/// engine applies this clamp so a direct caller cannot allocate a ring larger
/// than the documented seven-day maximum.
pub fn clamp_retain_hours(retain_hours: u32) -> u32 {
    retain_hours.clamp(MIN_RETAIN_HOURS, MAX_RETAIN_HOURS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(interval_ms: u64, timeout_ms: u64) -> MonitorConfig {
        MonitorConfig {
            target: "example.com".to_string(),
            interval_ms,
            timeout_ms,
            max_hops: DEFAULT_MAX_HOPS,
            packet_size: DEFAULT_PACKET_SIZE,
            dscp: DEFAULT_DSCP,
            ip_version: IpVersion::Auto,
            retain_hours: DEFAULT_RETAIN_HOURS,
            history_path: None,
            no_save: false,
            history_max_bytes: DEFAULT_HISTORY_MAX_MB * MIB_BYTES,
            no_rdns: false,
            demo: false,
        }
    }

    #[test]
    fn documented_limits_are_consistent() {
        assert_eq!(MAX_HOPS, 64);
        assert_eq!(MAX_HOPS, usize::from(MAX_MAX_HOPS));
        assert_eq!(NO_REPLY, 0xffff);
        assert_eq!(DEFAULT_MAX_HOPS, 30);
        assert_eq!(DEFAULT_RETAIN_HOURS, 168);
        assert_eq!(MAX_RETAIN_HOURS, 168);
        assert_eq!(DEFAULT_HISTORY_MAX_MB, 512);
        assert_eq!(RING_BUDGET_BYTES, 96 * 1024 * 1024);
        const {
            assert!(MIN_INTERVAL_MS <= DEFAULT_INTERVAL_MS);
            assert!(DEFAULT_INTERVAL_MS <= MAX_INTERVAL_MS);
            assert!(MIN_TIMEOUT_MS <= DEFAULT_TIMEOUT_MS);
            assert!(DEFAULT_TIMEOUT_MS > 999);
            assert!(DEFAULT_TIMEOUT_MS <= MAX_TIMEOUT_MS);
            assert!(MIN_HISTORY_MAX_MB <= DEFAULT_HISTORY_MAX_MB);
            assert!(DEFAULT_HISTORY_MAX_MB <= MAX_HISTORY_MAX_MB);
            assert!(MIN_RETAIN_HOURS <= DEFAULT_RETAIN_HOURS);
            assert!(DEFAULT_RETAIN_HOURS <= MAX_RETAIN_HOURS);
        }
    }

    #[test]
    fn effective_timeout_uses_ninety_percent_of_interval() {
        assert_eq!(config(1000, 1000).effective_timeout_ms(), 900);
        assert_eq!(config(250, 1000).effective_timeout_ms(), 225);
        assert_eq!(config(100, 1000).effective_timeout_ms(), 90);
        assert_eq!(config(10_000, 1000).effective_timeout_ms(), 1000);
    }

    #[test]
    fn effective_timeout_has_a_fifty_millisecond_floor() {
        assert_eq!(config(100, 50).effective_timeout_ms(), 50);
        assert_eq!(config(0, 1000).effective_timeout_ms(), 50);
        assert_eq!(config(1000, 1).effective_timeout_ms(), 50);
    }

    #[test]
    fn effective_timeout_never_exceeds_configured_timeout() {
        for interval in [100, 250, 1000, 10_000] {
            for timeout in [50, 100, 1000, 10_000] {
                let effective = config(interval, timeout).effective_timeout_ms();
                assert!(effective <= timeout.max(MIN_TIMEOUT_MS));
            }
        }
        // Directly constructed out-of-contract timeouts are clamped to the
        // documented maximum instead of leaking an impossible value into the
        // scheduler.
        assert_eq!(
            config(20_000, 20_000).effective_timeout_ms(),
            MAX_TIMEOUT_MS
        );
    }

    #[test]
    fn retain_hours_are_clamped_to_the_documented_range() {
        assert_eq!(clamp_retain_hours(0), MIN_RETAIN_HOURS);
        assert_eq!(clamp_retain_hours(1), 1);
        assert_eq!(clamp_retain_hours(DEFAULT_RETAIN_HOURS), 168);
        assert_eq!(clamp_retain_hours(168), 168);
        assert_eq!(clamp_retain_hours(169), 168);
        assert_eq!(clamp_retain_hours(u32::MAX), MAX_RETAIN_HOURS);
    }
}
