//! Deterministic synthetic probe for worker-logic tests.
//!
//! The GUI demo engine does not use this module; it synthesizes ticks directly
//! so visual tests need no sockets. This probe exists so hop-worker and
//! collector tests can run against a transport-shaped object.

use std::net::Ipv4Addr;
use std::time::Duration;

use super::{Probe, ProbeOutcome, ProbeStatus};

/// A twelve-hop deterministic path with a small pseudo-random RTT wobble.
#[derive(Debug, Default)]
pub struct DemoProbe {
    sequence: u16,
}

impl DemoProbe {
    /// Create a probe at sequence zero.
    pub const fn new() -> Self {
        Self { sequence: 0 }
    }
}

impl Probe for DemoProbe {
    fn probe(&mut self, target: Ipv4Addr, ttl: u8, _timeout: Duration) -> ProbeOutcome {
        let sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);

        if ttl == 0 || ttl > 12 {
            return ProbeOutcome::timeout();
        }
        if ttl == 12 {
            return ProbeOutcome {
                status: ProbeStatus::Reply,
                responder: Some(target),
                rtt_tenths: Some(200 + (sequence % 150)),
            };
        }

        let octet = 1 + (ttl % 250);
        ProbeOutcome {
            status: ProbeStatus::TimeExceeded,
            responder: Some(Ipv4Addr::new(10, 0, 0, octet)),
            rtt_tenths: Some(30 + (sequence.wrapping_add(u16::from(ttl)) % 80)),
        }
    }

    fn name(&self) -> &'static str {
        "demo"
    }
}
