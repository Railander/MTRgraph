//! Pure-safe Windows ICMP/ICMPv6 status classification and reply-token checks.
//!
//! Extracted from `src/probe/windows.rs` so all untrusted reply classification
//! compiles under `#![deny(unsafe_code)]` on every target.

use std::net::{IpAddr, Ipv4Addr};

use super::{ProbeOutcome, ProbeStatus};

pub(super) const IP_SUCCESS: u32 = 0;
const IP_DEST_NET_UNREACHABLE: u32 = 11002;
const IP_DEST_HOST_UNREACHABLE: u32 = 11003;
const IP_DEST_PROT_UNREACHABLE: u32 = 11004;
const IP_DEST_PORT_UNREACHABLE: u32 = 11005;
const IP_PACKET_TOO_BIG: u32 = 11009;
pub(super) const IP_REQ_TIMED_OUT: u32 = 11010;
const IP_BAD_ROUTE: u32 = 11012;
pub(super) const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;
pub(super) const IP_TTL_EXPIRED_REASSEM: u32 = 11014;
const IP_PARAM_PROBLEM: u32 = 11015;
const IP_BAD_DESTINATION: u32 = 11018;
const IP_DEST_SCOPE_MISMATCH: u32 = 11045;

/// Owned reply buffer size: holds `ICMP_ECHO_REPLY`/`ICMPV6_ECHO_REPLY` +
/// up to 1472 bytes of echoed payload + Windows error/IO_STATUS_BLOCK slack.
pub(super) const REPLY_BUFFER_BYTES: usize = 2048;

/// Size of Windows `ICMP_ECHO_REPLY` on x86_64 (40 bytes).
pub(super) const ICMP_V4_REPLY_HEADER_BYTES: usize = 40;

/// Size of Windows `ICMPV6_ECHO_REPLY_LH` (36 bytes).
pub(super) const ICMP_V6_REPLY_HEADER_BYTES: usize = 36;

/// Reply data must fit in the owned 2048-byte buffer after the reply header.
const MAX_REPLY_DATA: usize = REPLY_BUFFER_BYTES - ICMP_V4_REPLY_HEADER_BYTES;

/// Convert the network-order `IPAddr` value stored by `IcmpSendEcho`.
pub(super) fn ipv4_from_network_u32(address: u32) -> Ipv4Addr {
    Ipv4Addr::from(address.to_ne_bytes())
}

pub(super) fn clamp_rtt_tenths(rtt_tenths: u32) -> u16 {
    u16::try_from(rtt_tenths)
        .unwrap_or(u16::MAX - 1)
        .min(u16::MAX - 1)
}

fn unreachable_family(status: u32) -> bool {
    matches!(
        status,
        IP_DEST_NET_UNREACHABLE
            | IP_DEST_HOST_UNREACHABLE
            | IP_DEST_PROT_UNREACHABLE
            | IP_DEST_PORT_UNREACHABLE
            | IP_PACKET_TOO_BIG
            | IP_BAD_ROUTE
            | IP_PARAM_PROBLEM
            | IP_BAD_DESTINATION
            | IP_DEST_SCOPE_MISMATCH
    )
}

pub(super) fn known_status(status: u32) -> bool {
    matches!(
        status,
        IP_SUCCESS | IP_REQ_TIMED_OUT | IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM
    ) || unreachable_family(status)
}

/// Map an `ICMP_ECHO_REPLY.Status` / `ICMPV6_ECHO_REPLY.Status` (or
/// `GetLastError` after a zero return) to the platform-neutral outcome.
pub(super) fn classify_status_ip(
    status: u32,
    responder: Option<IpAddr>,
    rtt_tenths: Option<u32>,
) -> ProbeOutcome {
    let responder = responder.filter(|addr| !addr.is_unspecified());
    match status {
        IP_SUCCESS => ProbeOutcome {
            status: ProbeStatus::Reply,
            responder,
            rtt_tenths: rtt_tenths.map(clamp_rtt_tenths),
        },
        IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM => ProbeOutcome {
            status: ProbeStatus::TimeExceeded,
            responder,
            rtt_tenths: rtt_tenths.map(clamp_rtt_tenths),
        },
        IP_REQ_TIMED_OUT => ProbeOutcome::timeout(),
        status if unreachable_family(status) => ProbeOutcome {
            status: ProbeStatus::Unreachable,
            responder,
            rtt_tenths: rtt_tenths.filter(|&rtt| rtt != 0).map(clamp_rtt_tenths),
        },
        _ => ProbeOutcome {
            status: ProbeStatus::Unreachable,
            responder: None,
            rtt_tenths: None,
        },
    }
}

/// Copy the first 16 bytes of reply data after validating the declared size
/// and the pointer's position inside the owned reply buffer.
pub(super) fn read_reply_token(data: *const u8, data_size: u16, buffer: &[u8]) -> Option<[u8; 16]> {
    let size = usize::from(data_size);
    if data.is_null() || !(16..=MAX_REPLY_DATA).contains(&size) {
        return None;
    }
    let base = buffer.as_ptr() as usize;
    let probe = data as usize;
    let end_of_buffer = base.checked_add(buffer.len())?;
    let end_of_data = probe.checked_add(size)?;
    if probe < base || end_of_data > end_of_buffer || probe.checked_add(16)? > end_of_buffer {
        return None;
    }
    let offset = probe.checked_sub(base)?;
    let bytes = buffer.get(offset..offset + 16)?;
    let mut token = [0_u8; 16];
    token.copy_from_slice(bytes);
    Some(token)
}

/// Copy the first 16 bytes of echoed ICMPv6 payload immediately following
/// `ICMPV6_ECHO_REPLY` in `buffer`.
pub(super) fn read_v6_reply_token(buffer: &[u8]) -> Option<[u8; 16]> {
    let start = ICMP_V6_REPLY_HEADER_BYTES;
    let bytes = buffer.get(start..start + 16)?;
    let mut token = [0_u8; 16];
    token.copy_from_slice(bytes);
    Some(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;
    use std::ptr;

    fn network(address: [u8; 4]) -> u32 {
        u32::from_ne_bytes(address)
    }

    fn classify_status(status: u32, address: u32, rtt_tenths: Option<u32>) -> ProbeOutcome {
        let responder = (address != 0).then(|| IpAddr::V4(ipv4_from_network_u32(address)));
        classify_status_ip(status, responder, rtt_tenths)
    }

    fn classify_status_v6(status: u32, addr: [u8; 16], rtt_tenths: Option<u32>) -> ProbeOutcome {
        let ip = Ipv6Addr::from(addr);
        let responder = (!ip.is_unspecified()).then_some(IpAddr::V6(ip));
        classify_status_ip(status, responder, rtt_tenths)
    }

    #[test]
    fn success_maps_to_reply_with_responder_and_rtt() {
        let outcome = classify_status(IP_SUCCESS, network([192, 0, 2, 1]), Some(74));
        assert_eq!(outcome.status, ProbeStatus::Reply);
        assert_eq!(
            outcome.responder,
            Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))
        );
        assert_eq!(outcome.rtt_tenths, Some(74));
    }

    #[test]
    fn ipv6_status_and_payload_token_mapping() {
        let router: Ipv6Addr = "2001:db8::1".parse().expect("v6");
        let expired = classify_status_v6(IP_TTL_EXPIRED_TRANSIT, router.octets(), Some(42));
        assert_eq!(expired.status, ProbeStatus::TimeExceeded);
        assert_eq!(expired.responder, Some(IpAddr::V6(router)));
        assert_eq!(expired.rtt_tenths, Some(42));

        let mut buf = [0_u8; 64];
        let token = *b"0123456789abcdef";
        buf[36..52].copy_from_slice(&token);
        assert_eq!(read_v6_reply_token(&buf), Some(token));
        assert_eq!(read_v6_reply_token(&buf[..51]), None);
    }

    #[test]
    fn ttl_expiry_maps_to_time_exceeded_with_router() {
        for status in [IP_TTL_EXPIRED_TRANSIT, IP_TTL_EXPIRED_REASSEM] {
            let outcome = classify_status(status, network([10, 0, 0, 1]), Some(35));
            assert_eq!(outcome.status, ProbeStatus::TimeExceeded);
            assert_eq!(
                outcome.responder,
                Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)))
            );
            assert_eq!(outcome.rtt_tenths, Some(35));
        }
    }

    #[test]
    fn zero_reply_count_never_fabricates_rtt() {
        let outcome = classify_status(IP_TTL_EXPIRED_TRANSIT, 0, None);
        assert_eq!(outcome.status, ProbeStatus::TimeExceeded);
        assert_eq!(outcome.responder, None);
        assert_eq!(outcome.rtt_tenths, None);
    }

    #[test]
    fn timeout_has_no_responder_or_rtt() {
        let outcome = classify_status(IP_REQ_TIMED_OUT, network([192, 0, 2, 9]), Some(120));
        assert_eq!(outcome, ProbeOutcome::timeout());
    }

    #[test]
    fn unreachable_family_keeps_router_only_when_present() {
        let outcome = classify_status(IP_DEST_HOST_UNREACHABLE, network([192, 0, 2, 2]), Some(0));
        assert_eq!(outcome.status, ProbeStatus::Unreachable);
        assert_eq!(
            outcome.responder,
            Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2)))
        );
        assert_eq!(outcome.rtt_tenths, None);

        let zero = classify_status(IP_DEST_HOST_UNREACHABLE, 0, None);
        assert_eq!(zero.status, ProbeStatus::Unreachable);
        assert_eq!(zero.responder, None);
    }

    #[test]
    fn unknown_status_is_unreachable_without_details() {
        let outcome = classify_status(11050, network([192, 0, 2, 3]), Some(50));
        assert_eq!(outcome.status, ProbeStatus::Unreachable);
        assert_eq!(outcome.responder, None);
        assert_eq!(outcome.rtt_tenths, None);
    }

    #[test]
    fn known_status_rejects_unexpected_codes() {
        assert!(known_status(IP_SUCCESS));
        assert!(known_status(IP_REQ_TIMED_OUT));
        assert!(known_status(IP_TTL_EXPIRED_TRANSIT));
        assert!(known_status(IP_DEST_NET_UNREACHABLE));
        assert!(known_status(IP_PACKET_TOO_BIG));
        assert!(!known_status(11050));
        assert!(!known_status(11001));
    }

    #[test]
    fn rtt_saturates_below_the_no_reply_sentinel() {
        assert_eq!(clamp_rtt_tenths(0), 0);
        assert_eq!(clamp_rtt_tenths(420), 420);
        assert_eq!(clamp_rtt_tenths(65_535), 65_534);
        assert_eq!(clamp_rtt_tenths(u32::MAX), 65_534);
    }

    #[test]
    fn reply_tokens_are_size_checked_and_copied() {
        let token = *b"0123456789abcdef";
        let base = token.as_ptr();
        assert_eq!(read_reply_token(base, 16, &token), Some(token));
        assert_eq!(read_reply_token(base, 15, &token), None);
        assert_eq!(read_reply_token(ptr::null(), 16, &token), None);
        assert_eq!(read_reply_token(base, u16::MAX, &token), None);

        let longer = [7_u8; 32];
        let longer_base = longer.as_ptr();
        assert_eq!(
            read_reply_token(longer_base, longer.len() as u16, &longer),
            Some([7_u8; 16])
        );
        let near_end = (longer_base as usize + longer.len() - 8) as *const u8;
        assert_eq!(read_reply_token(near_end, 16, &longer), None);
        let before = (longer_base as usize - 1) as *const u8;
        assert_eq!(read_reply_token(before, 16, &longer), None);
    }
}
