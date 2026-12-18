//! Deterministic synthetic demo monitor (`--demo`).

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::config::MAX_HOPS;
use crate::probe::{ProbeOutcome, ProbeStatus};
use crate::util::wall_ms;

use super::{IDLE_WAKE_FALLBACK_MS, Inner};

/// Ticks (at the default interval) pre-filled by the demo source.
pub(super) const DEMO_PREFILL_TICKS: u64 = 600;

/// Nominal demo prefill duration.
pub(super) const DEMO_PREFILL_MS: u64 = 10 * 60 * 1000;

/// Number of parallel hops in the deterministic demo route.
pub(super) const DEMO_HOPS: u8 = 12;

/// Documentation-range address used as the demo target.
pub(super) const DEMO_TARGET: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 12));

pub(super) fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

pub(super) fn demo_address(ttl: u8, index: u64, hops: u8) -> IpAddr {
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

pub(super) fn demo_frame(
    seed: u64,
    index: u64,
    hops: u8,
) -> (u64, [Option<ProbeOutcome>; MAX_HOPS]) {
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

pub(super) fn demo_loop(inner: Arc<Inner>, seed: u64, mut index: u64, hops: u8) {
    let mut last_tick_sent = Some(Instant::now());
    let mut next = Instant::now() + Duration::from_millis(inner.interval_ms.load(Ordering::SeqCst));
    let mut was_paused = false;

    loop {
        let observed = inner.waker.sequence();
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        if inner.paused.load(Ordering::SeqCst) {
            was_paused = true;
            inner
                .waker
                .wait(observed, Duration::from_millis(IDLE_WAKE_FALLBACK_MS));
            continue;
        }
        if let Some(new_interval) = inner.take_pending_interval() {
            inner.interval_ms.store(new_interval, Ordering::SeqCst);
            let capped = Instant::now() + Duration::from_millis(new_interval);
            if next > capped {
                next = capped;
            }
        }
        if was_paused {
            was_paused = false;
            let interval = Duration::from_millis(inner.interval_ms.load(Ordering::SeqCst));
            let now = Instant::now();
            next = last_tick_sent.map_or(now, |last| (last + interval).max(now));
        }

        let now = Instant::now();
        if now < next {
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
        last_tick_sent = Some(Instant::now());

        next = next
            .checked_add(Duration::from_millis(interval_ms))
            .unwrap_or_else(Instant::now);
        if next <= Instant::now() {
            next = Instant::now() + Duration::from_millis(interval_ms);
        }
    }
}
