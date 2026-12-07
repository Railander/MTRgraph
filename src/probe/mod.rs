//! Probe transports.
//!
//! The transport contract is frozen in [`Probe`]. Linux ping sockets, Windows
//! `IcmpSendEcho`, and the deterministic demo probe each provide one instance
//! per worker thread.

use std::io;
use std::net::IpAddr;
use std::time::Duration;

use crate::config::{DEFAULT_DSCP, DEFAULT_PACKET_SIZE};

#[cfg(target_os = "linux")]
pub mod linux;

// `windows` is compiled for Windows and for the crate's unit-test harness so
// its pure status mapping can be tested on Linux; all FFI is gated inside the
// module.
#[cfg(any(target_os = "windows", test))]
pub mod windows;

pub mod demo;

/// Result classification for one echo probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProbeStatus {
    /// An echo reply from the target itself.
    Reply,
    /// A router reported TTL expiry.
    TimeExceeded,
    /// An ICMP destination-unreachable was received.
    Unreachable,
    /// No usable reply before the deadline.
    #[default]
    Timeout,
}

impl ProbeStatus {
    /// Short machine-readable label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::TimeExceeded => "time-exceeded",
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
        }
    }
}

/// Parameters for a single echo probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeRequest {
    /// Destination address (IPv4 or IPv6).
    pub target: IpAddr,
    /// 1-based hop limit / TTL (`1..=64`).
    pub ttl: u8,
    /// Maximum time to wait for a reply or ICMP error.
    pub timeout: Duration,
    /// Echo payload length in bytes (`16..=1472`).
    pub payload_len: u16,
    /// 6-bit DSCP code point (`0..=63`, placed in top 6 bits of ToS / Traffic Class).
    pub dscp: u8,
}

impl ProbeRequest {
    /// Build a probe request with default payload size and DSCP 0.
    pub const fn new(target: IpAddr, ttl: u8, timeout: Duration) -> Self {
        Self {
            target,
            ttl,
            timeout,
            payload_len: DEFAULT_PACKET_SIZE,
            dscp: DEFAULT_DSCP,
        }
    }
}

/// One probe result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeOutcome {
    /// Classification of the reply.
    pub status: ProbeStatus,
    /// Responder address when the protocol carried one.
    pub responder: Option<IpAddr>,
    /// Measured RTT in tenths of a millisecond (0.1 ms), if any.
    pub rtt_tenths: Option<u16>,
}

impl ProbeOutcome {
    /// A clean timeout with no responder or RTT.
    pub const fn timeout() -> Self {
        Self {
            status: ProbeStatus::Timeout,
            responder: None,
            rtt_tenths: None,
        }
    }
}

/// Blocking probe endpoint used from exactly one worker thread.
pub trait Probe: Send {
    /// Send one echo request and wait at most `request.timeout`.
    fn probe(&mut self, request: ProbeRequest) -> ProbeOutcome;

    /// Stable transport name for headers and history metadata.
    fn name(&self) -> &'static str;
}

/// Open a platform transport endpoint: Linux ping sockets or Windows
/// `IcmpSendEcho`. Other targets report an unsupported transport.
pub fn open() -> io::Result<Box<dyn Probe>> {
    #[cfg(target_os = "linux")]
    {
        linux::open()
    }
    #[cfg(target_os = "windows")]
    {
        windows::open()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(unsupported("ICMP transport"))
    }
}

/// Build the portable "not implemented" error used on hosts without a probe
/// backend.
#[allow(dead_code)]
pub(crate) fn unsupported(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} is not implemented yet"),
    )
}
