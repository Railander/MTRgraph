//! Windows `IcmpSendEcho` (IPv4) and `Icmp6SendEcho2` (IPv6) transport.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! The unsafe surface is limited to `iphlpapi` entry points called with
//! documented types: one per-worker `IcmpCreateFile` handle (plus a lazily
//! opened `Icmp6CreateFile` handle for IPv6 targets), a fixed 8-byte-aligned
//! 2048-byte reply buffer, an owned payload buffer (`16..=1472` bytes), and
//! `#[repr(C)]` `IP_OPTION_INFORMATION` / `SOCKADDR_IN6` / `ICMPV6_ECHO_REPLY`
//! matching the MSVC x86_64 ABI. All buffers outlive every call; handles are
//! closed exactly once in `Drop` and are never shared between threads.

#![allow(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{ProbeOutcome, ProbeStatus};

#[repr(C)]
#[allow(dead_code)]
struct IcmpEchoReply {
    address: u32,
    status: u32,
    round_trip_time: u32,
    data_size: u16,
    reserved: u16,
    data: *mut u8,
    options: IpOptionInformation,
}

#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct IpOptionInformation {
    ttl: u8,
    tos: u8,
    flags: u8,
    options_size: u8,
    options_data: *mut u8,
}

/// Windows `SOCKADDR_IN6` (`AF_INET6 = 23`), 28 bytes.
#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct WinSockAddrIn6 {
    family: u16,
    port: u16,
    flowinfo: u32,
    addr: [u8; 16],
    scope_id: u32,
}

/// Windows `IPV6_ADDRESS_EX` (`#pragma pack(push, 1)` in `ipexport.h`), 26 bytes.
#[repr(C, packed(1))]
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct Ipv6AddressEx {
    sin6_port: u16,
    sin6_flowinfo: u32,
    sin6_addr: [u8; 16],
    sin6_scope_id: u32,
}

/// Windows `ICMPV6_ECHO_REPLY_LH` (`ipexport.h`), 36 bytes (26-byte packed
/// `IPV6_ADDRESS_EX`, 2 bytes alignment padding, `Status` at offset 28,
/// `RoundTripTime` at offset 32). Echoed payload starts at offset 36.
#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct IcmpV6EchoReply {
    address: Ipv6AddressEx,
    status: u32,
    round_trip_time: u32,
}

const IP_SUCCESS: u32 = 0;
const IP_DEST_NET_UNREACHABLE: u32 = 11002;
const IP_DEST_HOST_UNREACHABLE: u32 = 11003;
const IP_DEST_PROT_UNREACHABLE: u32 = 11004;
const IP_DEST_PORT_UNREACHABLE: u32 = 11005;
const IP_PACKET_TOO_BIG: u32 = 11009;
const IP_REQ_TIMED_OUT: u32 = 11010;
const IP_BAD_ROUTE: u32 = 11012;
const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;
const IP_TTL_EXPIRED_REASSEM: u32 = 11014;
const IP_PARAM_PROBLEM: u32 = 11015;
const IP_BAD_DESTINATION: u32 = 11018;
const IP_DEST_SCOPE_MISMATCH: u32 = 11045;

/// Owned reply buffer size: holds `ICMP_ECHO_REPLY`/`ICMPV6_ECHO_REPLY` +
/// up to 1472 bytes of echoed payload + Windows error/IO_STATUS_BLOCK slack.
const REPLY_BUFFER_BYTES: usize = 2048;

/// Reply data must fit in the owned 2048-byte buffer after the reply header.
const MAX_REPLY_DATA: usize = REPLY_BUFFER_BYTES - std::mem::size_of::<IcmpEchoReply>();

/// Convert the network-order `IPAddr` value stored by `IcmpSendEcho`.
fn ipv4_from_network_u32(address: u32) -> Ipv4Addr {
    Ipv4Addr::from(address.to_ne_bytes())
}

fn clamp_rtt_tenths(rtt_tenths: u32) -> u16 {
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

fn known_status(status: u32) -> bool {
    matches!(
        status,
        IP_SUCCESS | IP_REQ_TIMED_OUT | IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM
    ) || unreachable_family(status)
}

/// Map an `ICMP_ECHO_REPLY.Status` / `ICMPV6_ECHO_REPLY.Status` (or
/// `GetLastError` after a zero return) to the platform-neutral outcome.
fn classify_status_ip(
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

fn classify_status(status: u32, address: u32, rtt_tenths: Option<u32>) -> ProbeOutcome {
    let responder = (address != 0).then(|| IpAddr::V4(ipv4_from_network_u32(address)));
    classify_status_ip(status, responder, rtt_tenths)
}

fn classify_status_v6(status: u32, addr: [u8; 16], rtt_tenths: Option<u32>) -> ProbeOutcome {
    let ip = Ipv6Addr::from(addr);
    let responder = (!ip.is_unspecified()).then_some(IpAddr::V6(ip));
    classify_status_ip(status, responder, rtt_tenths)
}

/// Copy the first 16 bytes of reply data after validating the declared size
/// and the pointer's position inside the owned reply buffer.
fn read_reply_token(data: *const u8, data_size: u16, buffer: &[u8]) -> Option<[u8; 16]> {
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
fn read_v6_reply_token(buffer: &[u8]) -> Option<[u8; 16]> {
    let start = std::mem::size_of::<IcmpV6EchoReply>();
    let bytes = buffer.get(start..start + 16)?;
    let mut token = [0_u8; 16];
    token.copy_from_slice(bytes);
    Some(token)
}

/// One `IcmpSendEcho` / `Icmp6SendEcho2` transport endpoint. Created per worker thread.
#[cfg(target_os = "windows")]
pub fn open() -> std::io::Result<Box<dyn super::Probe>> {
    imp::open()
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::io::{self, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::ptr;

    use crate::config::{MAX_DSCP, MAX_PACKET_SIZE, MIN_PACKET_SIZE};
    use crate::platform::random_u64;

    use super::{
        IP_REQ_TIMED_OUT, IP_SUCCESS, IP_TTL_EXPIRED_REASSEM, IP_TTL_EXPIRED_TRANSIT,
        IcmpEchoReply, IcmpV6EchoReply, IpOptionInformation, REPLY_BUFFER_BYTES, WinSockAddrIn6,
        classify_status, classify_status_v6, known_status, read_reply_token, read_v6_reply_token,
    };
    use crate::probe::{Probe, ProbeOutcome, ProbeRequest};

    const AF_INET6: u16 = 23;
    const MAX_PAYLOAD_LEN: usize = MAX_PACKET_SIZE as usize;

    /// A reply buffer whose alignment satisfies both `ICMP_ECHO_REPLY` and `ICMPV6_ECHO_REPLY`.
    #[repr(C, align(8))]
    struct ReplyBuffer([u8; REPLY_BUFFER_BYTES]);

    struct IcmpHandle(*mut c_void);

    // SAFETY: `IcmpHandle` is a raw `IcmpCreateFile` / `Icmp6CreateFile` handle.
    // The probe type is moved to one worker thread before use, and that thread
    // is the only one that calls `IcmpSendEcho`/`Icmp6SendEcho2` or closes it.
    unsafe impl Send for IcmpHandle {}

    impl Drop for IcmpHandle {
        fn drop(&mut self) {
            if self.0.is_null() || self.0 as isize == -1 {
                return;
            }
            // SAFETY: The handle came from IcmpCreateFile/Icmp6CreateFile and
            // is closed exactly once here, on the owning worker thread.
            unsafe {
                IcmpCloseHandle(self.0);
            }
        }
    }

    // SAFETY: The declarations below are the documented iphlpapi C-ABI entry
    // points. All pointers passed by this module refer to owned stack storage
    // that outlives each call.
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn IcmpCreateFile() -> *mut c_void;
        fn Icmp6CreateFile() -> *mut c_void;
        fn IcmpCloseHandle(handle: *mut c_void) -> i32;
        fn IcmpSendEcho(
            handle: *mut c_void,
            destination: u32,
            request_data: *const c_void,
            request_size: u16,
            request_options: *const IpOptionInformation,
            reply_buffer: *mut c_void,
            reply_size: u32,
            timeout_ms: u32,
        ) -> u32;
        fn Icmp6SendEcho2(
            handle: *mut c_void,
            event: *mut c_void,
            apc_routine: *const c_void,
            apc_context: *mut c_void,
            source_address: *const WinSockAddrIn6,
            destination_address: *const WinSockAddrIn6,
            request_data: *const c_void,
            request_size: u16,
            request_options: *const IpOptionInformation,
            reply_buffer: *mut c_void,
            reply_size: u32,
            timeout_ms: u32,
        ) -> u32;
    }

    pub(super) struct WinIcmpProbe {
        handle_v4: IcmpHandle,
        handle_v6: Option<IcmpHandle>,
        warned_unknown: bool,
    }

    pub(super) fn open() -> io::Result<Box<dyn Probe>> {
        // SAFETY: IcmpCreateFile takes no arguments and returns an owned handle
        // or INVALID_HANDLE_VALUE.
        let handle = unsafe { IcmpCreateFile() };
        if handle.is_null() || handle as isize == -1 {
            let error = io::Error::last_os_error();
            return Err(io::Error::new(
                error.kind(),
                format!("IcmpCreateFile failed: {error}"),
            ));
        }
        Ok(Box::new(WinIcmpProbe {
            handle_v4: IcmpHandle(handle),
            handle_v6: None,
            warned_unknown: false,
        }))
    }

    impl WinIcmpProbe {
        fn ensure_v6_handle(&mut self) -> Option<*mut c_void> {
            if self.handle_v6.is_none() {
                // SAFETY: Icmp6CreateFile takes no arguments and returns an
                // owned handle or INVALID_HANDLE_VALUE.
                let raw = unsafe { Icmp6CreateFile() };
                if raw.is_null() || raw as isize == -1 {
                    return None;
                }
                self.handle_v6 = Some(IcmpHandle(raw));
            }
            self.handle_v6.as_ref().map(|h| h.0)
        }

        fn build_payload(payload_len: u16) -> ([u8; MAX_PAYLOAD_LEN], [u8; 16], u16) {
            let len = payload_len.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE);
            let mut token = [0_u8; 16];
            token[..8].copy_from_slice(&random_u64().to_ne_bytes());
            token[8..].copy_from_slice(&random_u64().to_ne_bytes());
            let mut payload = [0_u8; MAX_PAYLOAD_LEN];
            payload[..16].copy_from_slice(&token);
            for (i, byte) in payload[16..usize::from(len)].iter_mut().enumerate() {
                *byte = (i & 0xff) as u8;
            }
            (payload, token, len)
        }

        fn probe_v4(&mut self, target: Ipv4Addr, request: ProbeRequest) -> ProbeOutcome {
            let (payload, token, len) = Self::build_payload(request.payload_len);
            let options = IpOptionInformation {
                ttl: request.ttl,
                tos: request.dscp.min(MAX_DSCP) << 2,
                flags: 0,
                options_size: 0,
                options_data: ptr::null_mut(),
            };
            let destination = u32::from_ne_bytes(target.octets());
            let timeout_ms = u32::try_from(request.timeout.as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            let mut reply = ReplyBuffer([0; REPLY_BUFFER_BYTES]);
            let sent_at = std::time::Instant::now();

            // SAFETY: The handle is owned by this probe and used on one thread;
            // `payload` and `options` are live stack values for the call; `reply`
            // is owned, 8-byte-aligned, zeroed, and 2048 bytes (larger than
            // ICMP_ECHO_REPLY + 1472 bytes of payload).
            let count = unsafe {
                IcmpSendEcho(
                    self.handle_v4.0,
                    destination,
                    payload.as_ptr().cast(),
                    len,
                    &options,
                    reply.0.as_mut_ptr().cast(),
                    REPLY_BUFFER_BYTES as u32,
                    timeout_ms,
                )
            };
            let elapsed_tenths = u32::from(crate::util::u16_tenths(sent_at.elapsed()));

            if count == 0 {
                let error = io::Error::last_os_error();
                let status = error.raw_os_error().unwrap_or(0) as u32;
                if status == IP_REQ_TIMED_OUT || status == 0 {
                    return ProbeOutcome::timeout();
                }
                let outcome = classify_status(status, 0, None);
                if !known_status(status) {
                    self.warn_unknown(status);
                }
                return outcome;
            }

            let reply_bytes = &reply.0;
            // SAFETY: A non-zero count means IcmpSendEcho wrote an
            // ICMP_ECHO_REPLY at the start of the owned, aligned reply buffer.
            let reply = unsafe { &*reply_bytes.as_ptr().cast::<IcmpEchoReply>() };
            let status = reply.status;
            match status {
                IP_SUCCESS => {
                    let token_ok =
                        read_reply_token(reply.data.cast(), reply.data_size, reply_bytes)
                            .is_some_and(|returned| returned == token);
                    if !token_ok {
                        return ProbeOutcome::timeout();
                    }
                    classify_status(status, reply.address, Some(elapsed_tenths))
                }
                IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM => {
                    classify_status(status, reply.address, Some(elapsed_tenths))
                }
                _ => {
                    if !known_status(status) {
                        self.warn_unknown(status);
                    }
                    let rtt = (reply.round_trip_time != 0).then_some(elapsed_tenths);
                    classify_status(status, reply.address, rtt)
                }
            }
        }

        fn probe_v6(&mut self, target: Ipv6Addr, request: ProbeRequest) -> ProbeOutcome {
            let Some(handle) = self.ensure_v6_handle() else {
                return ProbeOutcome::timeout();
            };
            let (payload, token, len) = Self::build_payload(request.payload_len);
            let options = IpOptionInformation {
                ttl: request.ttl,
                tos: request.dscp.min(MAX_DSCP) << 2,
                flags: 0,
                options_size: 0,
                options_data: ptr::null_mut(),
            };
            let source = WinSockAddrIn6 {
                family: AF_INET6,
                port: 0,
                flowinfo: 0,
                addr: [0; 16],
                scope_id: 0,
            };
            let destination = WinSockAddrIn6 {
                family: AF_INET6,
                port: 0,
                flowinfo: 0,
                addr: target.octets(),
                scope_id: 0,
            };
            let timeout_ms = u32::try_from(request.timeout.as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            let mut reply = ReplyBuffer([0; REPLY_BUFFER_BYTES]);
            let sent_at = std::time::Instant::now();

            // SAFETY: `handle` is an owned Icmp6CreateFile handle used only on
            // this thread; `source`, `destination`, `payload`, `options`, and
            // `reply` are initialized, owned stack values whose sizes satisfy
            // Icmp6SendEcho2's requirements (`36 + 1472 + 24 <= 2048`).
            let count = unsafe {
                Icmp6SendEcho2(
                    handle,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null_mut(),
                    &source,
                    &destination,
                    payload.as_ptr().cast(),
                    len,
                    &options,
                    reply.0.as_mut_ptr().cast(),
                    REPLY_BUFFER_BYTES as u32,
                    timeout_ms,
                )
            };
            let elapsed_tenths = u32::from(crate::util::u16_tenths(sent_at.elapsed()));

            if count == 0 {
                let error = io::Error::last_os_error();
                let status = error.raw_os_error().unwrap_or(0) as u32;
                if status == IP_REQ_TIMED_OUT || status == 0 {
                    return ProbeOutcome::timeout();
                }
                let outcome = classify_status_v6(status, [0; 16], None);
                if !known_status(status) {
                    self.warn_unknown(status);
                }
                return outcome;
            }

            let reply_bytes = &reply.0;
            // SAFETY: A non-zero count means synchronous Icmp6SendEcho2 parsed
            // an ICMPV6_ECHO_REPLY at the start of the owned, aligned buffer.
            let parsed =
                unsafe { ptr::read_unaligned(reply_bytes.as_ptr().cast::<IcmpV6EchoReply>()) };
            let status = parsed.status;
            let addr = parsed.address.sin6_addr;
            match status {
                IP_SUCCESS => {
                    let token_ok =
                        read_v6_reply_token(reply_bytes).is_some_and(|returned| returned == token);
                    if !token_ok {
                        return ProbeOutcome::timeout();
                    }
                    classify_status_v6(status, addr, Some(elapsed_tenths))
                }
                IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM => {
                    classify_status_v6(status, addr, Some(elapsed_tenths))
                }
                _ => {
                    if !known_status(status) {
                        self.warn_unknown(status);
                    }
                    let rtt = (parsed.round_trip_time != 0).then_some(elapsed_tenths);
                    classify_status_v6(status, addr, rtt)
                }
            }
        }

        fn warn_unknown(&mut self, status: u32) {
            if self.warned_unknown {
                return;
            }
            self.warned_unknown = true;
            let _ = writeln!(
                std::io::stderr(),
                "mtrg: IcmpSendEcho returned unexpected status {status}"
            );
        }
    }

    impl Probe for WinIcmpProbe {
        fn probe(&mut self, request: ProbeRequest) -> ProbeOutcome {
            if request.ttl == 0 {
                return ProbeOutcome::timeout();
            }
            match request.target {
                IpAddr::V4(v4) => self.probe_v4(v4, request),
                IpAddr::V6(v6) => self.probe_v6(v6, request),
            }
        }

        fn name(&self) -> &'static str {
            "IcmpSendEcho"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn network(address: [u8; 4]) -> u32 {
        u32::from_ne_bytes(address)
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

    #[test]
    fn ffi_structs_match_the_windows_abi() {
        assert_eq!(std::mem::size_of::<IpOptionInformation>(), 16);
        assert_eq!(std::mem::size_of::<IcmpEchoReply>(), 40);
        assert_eq!(std::mem::size_of::<WinSockAddrIn6>(), 28);
        assert_eq!(std::mem::size_of::<Ipv6AddressEx>(), 26);
        assert_eq!(std::mem::size_of::<IcmpV6EchoReply>(), 36);
        assert_eq!(std::mem::offset_of!(Ipv6AddressEx, sin6_addr), 6);
        assert_eq!(std::mem::offset_of!(IcmpV6EchoReply, status), 28);
        assert_eq!(std::mem::offset_of!(IcmpV6EchoReply, round_trip_time), 32);
    }
}
