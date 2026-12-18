//! Opt-in Linux ICMP transport tests.
//!
//! The default suite is hermetic. Set `MTRG_NET_TESTS=1` to exercise the real
//! unprivileged ping socket against loopback and, when the local network allows
//! it, one TTL-expired probe toward 1.1.1.1.

#![cfg(target_os = "linux")]

use std::env;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use mtrg::probe::{ProbeRequest, ProbeStatus, open};

fn enabled() -> bool {
    env::var("MTRG_NET_TESTS").as_deref() == Ok("1")
}

#[test]
fn net_linux_loopback_and_ttl_one() {
    if !enabled() {
        eprintln!("skipped: set MTRG_NET_TESTS=1 to run Linux ICMP tests");
        return;
    }
    let mut probe = match open() {
        Ok(probe) => probe,
        Err(error) => {
            eprintln!("skipped: cannot open a ping socket in this environment: {error}");
            return;
        }
    };
    assert_eq!(probe.name(), "ICMP");

    let timeout = Duration::from_millis(900);
    let reply = probe.probe(ProbeRequest::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        64,
        timeout,
    ));
    if reply.status == ProbeStatus::Timeout {
        eprintln!("skipped: loopback ICMP is blocked in this environment");
        return;
    }
    assert_eq!(reply.status, ProbeStatus::Reply, "{reply:?}");
    assert_eq!(reply.responder, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(reply.rtt_tenths.is_some(), "{reply:?}");

    // TTL 1 toward loopback is delivered locally (no forwarding hop to expire
    // it), so either a reply or an ICMP error is a valid observation.
    let ttl_one = probe.probe(ProbeRequest::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        1,
        timeout,
    ));
    match ttl_one.status {
        ProbeStatus::Reply | ProbeStatus::TimeExceeded | ProbeStatus::Unreachable => {}
        ProbeStatus::Timeout => {
            eprintln!("skipped: TTL=1 loopback probe timed out in this environment");
            return;
        }
    }

    // Exercise the IP_RECVERR path when the network delivers a TTL expiry.
    let target = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
    let expired = probe.probe(ProbeRequest::new(target, 1, timeout));
    match expired.status {
        ProbeStatus::TimeExceeded | ProbeStatus::Unreachable => {
            assert!(
                expired.responder.is_some(),
                "an ICMP error should carry the router address: {expired:?}"
            );
        }
        ProbeStatus::Timeout | ProbeStatus::Reply => {
            eprintln!(
                "skipped: TTL=1 toward {target} produced {:?} (network policy)",
                expired.status
            );
        }
    }
}

#[test]
fn net_linux_ipv6_loopback() {
    if !enabled() {
        eprintln!("skipped: set MTRG_NET_TESTS=1 to run Linux ICMPv6 tests");
        return;
    }
    let mut probe = match open() {
        Ok(probe) => probe,
        Err(error) => {
            eprintln!("skipped: cannot open a ping socket in this environment: {error}");
            return;
        }
    };
    let reply = probe.probe(ProbeRequest::new(
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        64,
        Duration::from_millis(900),
    ));
    if reply.status == ProbeStatus::Timeout || reply.status == ProbeStatus::Unreachable {
        eprintln!(
            "skipped: IPv6 loopback probe returned {:?} (IPv6 may be disabled in this environment)",
            reply.status
        );
        return;
    }
    assert_eq!(reply.status, ProbeStatus::Reply, "{reply:?}");
    assert_eq!(reply.responder, Some(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(reply.rtt_tenths.is_some(), "{reply:?}");
}
