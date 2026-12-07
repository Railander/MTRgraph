//! Deterministic synthetic probe for worker-logic tests.
//!
//! The GUI demo engine does not use this module; it synthesizes ticks directly
//! so visual tests need no sockets. This probe exists so hop-worker and
//! collector tests can run against a transport-shaped object.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{Probe, ProbeOutcome, ProbeRequest, ProbeStatus};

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
    fn probe(&mut self, request: ProbeRequest) -> ProbeOutcome {
        let sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);

        if request.ttl == 0 || request.ttl > 12 {
            return ProbeOutcome::timeout();
        }
        if request.ttl == 12 {
            return ProbeOutcome {
                status: ProbeStatus::Reply,
                responder: Some(request.target),
                rtt_tenths: Some(200 + (sequence % 150)),
            };
        }

        let octet = 1 + (request.ttl % 250);
        let responder = match request.target {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::new(10, 0, 0, octet)),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::new(
                0x2001,
                0x0db8,
                0,
                0,
                0,
                0,
                0,
                u16::from(octet),
            )),
        };
        ProbeOutcome {
            status: ProbeStatus::TimeExceeded,
            responder: Some(responder),
            rtt_tenths: Some(30 + (sequence.wrapping_add(u16::from(request.ttl)) % 80)),
        }
    }

    fn name(&self) -> &'static str {
        "demo"
    }
}
