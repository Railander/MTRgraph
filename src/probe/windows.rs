//! Windows `IcmpSendEcho` transport.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! The unsafe surface is limited to `iphlpapi` entry points called with
//! documented types: one process/worker `IcmpCreateFile` handle, a fixed
//! 8-byte-aligned 512-byte reply buffer, a 16-byte token payload, and a
//! `#[repr(C)]` `IP_OPTION_INFORMATION`. The reply buffer and payload outlive
//! every call; the handle is closed exactly once in `Drop` and is never shared
//! between threads. Status and payload are validated before a result is
//! reported.

#![allow(unsafe_code)]

use std::net::Ipv4Addr;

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

const IP_SUCCESS: u32 = 0;
const IP_DEST_NET_UNREACHABLE: u32 = 11002;
const IP_DEST_HOST_UNREACHABLE: u32 = 11003;
const IP_DEST_PROT_UNREACHABLE: u32 = 11004;
const IP_DEST_PORT_UNREACHABLE: u32 = 11005;
const IP_REQ_TIMED_OUT: u32 = 11010;
const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;
const IP_TTL_EXPIRED_REASSEM: u32 = 11014;
const IP_BAD_DESTINATION: u32 = 11018;

/// Reply data must fit in the owned 512-byte buffer after the reply header.
const MAX_REPLY_DATA: usize = 512 - std::mem::size_of::<IcmpEchoReply>();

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
            | IP_BAD_DESTINATION
    )
}

fn known_status(status: u32) -> bool {
    matches!(
        status,
        IP_SUCCESS | IP_REQ_TIMED_OUT | IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM
    ) || unreachable_family(status)
}

/// Map an `ICMP_ECHO_REPLY.Status` (or `GetLastError` after a zero return) to
/// the platform-neutral outcome. `rtt_tenths` is `None` when `IcmpSendEcho`
/// returned 0 replies so no RTT is fabricated.
fn classify_status(status: u32, address: u32, rtt_tenths: Option<u32>) -> ProbeOutcome {
    let responder = (address != 0).then(|| ipv4_from_network_u32(address));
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
///
/// Returns `None` for a null or out-of-buffer pointer, a short payload, or a
/// size beyond the owned reply buffer. The buffer is a safe byte slice, so the
/// copy itself needs no `unsafe` and is bounded to exactly 16 bytes.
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

/// One `IcmpSendEcho` transport endpoint. Created per worker thread.
#[cfg(target_os = "windows")]
pub fn open() -> std::io::Result<Box<dyn super::Probe>> {
    imp::open()
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::io::{self, Write};
    use std::net::Ipv4Addr;
    use std::ptr;
    use std::time::Duration;

    use crate::platform::random_u64;

    use super::{
        IP_REQ_TIMED_OUT, IP_SUCCESS, IP_TTL_EXPIRED_REASSEM, IP_TTL_EXPIRED_TRANSIT,
        IcmpEchoReply, IpOptionInformation, classify_status, known_status, read_reply_token,
    };
    use crate::probe::{Probe, ProbeOutcome};

    const TOKEN_LEN: usize = 16;
    const REPLY_BUFFER_BYTES: usize = 512;

    /// A reply buffer whose alignment satisfies `ICMP_ECHO_REPLY`.
    #[repr(C, align(8))]
    struct ReplyBuffer([u8; REPLY_BUFFER_BYTES]);

    struct IcmpHandle(*mut c_void);

    // SAFETY: `IcmpHandle` is a raw `IcmpCreateFile` handle. The probe type is
    // moved to one worker thread before use, and that thread is the only one
    // that calls `IcmpSendEcho` or closes the handle. Windows ICMP handles are
    // not thread-affine, but the single-owner rule is what makes the `Send`
    // implementation sound; no clone or shared reference exists.
    unsafe impl Send for IcmpHandle {}

    impl Drop for IcmpHandle {
        fn drop(&mut self) {
            if self.0.is_null() || self.0 as isize == -1 {
                return;
            }
            // SAFETY: The handle came from IcmpCreateFile and is closed
            // exactly once here, on the owning worker thread.
            unsafe {
                IcmpCloseHandle(self.0);
            }
        }
    }

    // SAFETY: The declarations below are the documented iphlpapi C-ABI entry
    // points. All pointers passed by this module refer to owned stack storage
    // that outlives each call; `IcmpSendEcho`'s reply buffer is a fixed,
    // 8-byte-aligned 512-byte array.
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn IcmpCreateFile() -> *mut c_void;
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
    }

    pub(super) struct WinIcmpProbe {
        handle: IcmpHandle,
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
            handle: IcmpHandle(handle),
            warned_unknown: false,
        }))
    }

    impl Probe for WinIcmpProbe {
        fn probe(&mut self, target: Ipv4Addr, ttl: u8, timeout: Duration) -> ProbeOutcome {
            if ttl == 0 {
                return ProbeOutcome::timeout();
            }
            let mut token = [0_u8; TOKEN_LEN];
            token[..8].copy_from_slice(&random_u64().to_ne_bytes());
            token[8..].copy_from_slice(&random_u64().to_ne_bytes());
            let options = IpOptionInformation {
                ttl,
                tos: 0,
                flags: 0,
                options_size: 0,
                options_data: ptr::null_mut(),
            };
            let destination = u32::from_ne_bytes(target.octets());
            let timeout_ms = u32::try_from(timeout.as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            let mut reply = ReplyBuffer([0; REPLY_BUFFER_BYTES]);
            let sent_at = std::time::Instant::now();

            // SAFETY: The handle is owned by this probe and used on one thread;
            // the token and options are live stack values for the call; the
            // reply buffer is owned, 8-byte-aligned, zeroed, and 512 bytes
            // (larger than ICMP_ECHO_REPLY + 16 bytes of data).
            let count = unsafe {
                IcmpSendEcho(
                    self.handle.0,
                    destination,
                    token.as_ptr().cast(),
                    TOKEN_LEN as u16,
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

            // SAFETY: A non-zero count means IcmpSendEcho wrote an
            // ICMP_ECHO_REPLY at the start of the owned, correctly aligned
            // 512-byte reply buffer.
            let reply_bytes = &reply.0;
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
                    // TTL-expired and unreachable replies come from routers;
                    // Windows may report DataSize 0 for those, so only a
                    // successful echo reply is token-validated. The status and
                    // address still come from the OS ICMP helper.
                    if !known_status(status) {
                        self.warn_unknown(status);
                    }
                    let rtt = (reply.round_trip_time != 0).then_some(elapsed_tenths);
                    classify_status(status, reply.address, rtt)
                }
            }
        }

        fn name(&self) -> &'static str {
            "IcmpSendEcho"
        }
    }

    impl WinIcmpProbe {
        fn warn_unknown(&mut self, status: u32) {
            if self.warned_unknown {
                return;
            }
            self.warned_unknown = true;
            // A closed or full stderr must not panic the probe worker; the
            // warning is best effort and still emitted at most once.
            let _ = writeln!(
                std::io::stderr(),
                "mtrg: IcmpSendEcho returned unexpected status {status}"
            );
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
        assert_eq!(outcome.responder, Some(Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(outcome.rtt_tenths, Some(74));
    }

    #[test]
    fn ttl_expiry_maps_to_time_exceeded_with_router() {
        for status in [IP_TTL_EXPIRED_TRANSIT, IP_TTL_EXPIRED_REASSEM] {
            let outcome = classify_status(status, network([10, 0, 0, 1]), Some(35));
            assert_eq!(outcome.status, ProbeStatus::TimeExceeded);
            assert_eq!(outcome.responder, Some(Ipv4Addr::new(10, 0, 0, 1)));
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
        assert_eq!(outcome.responder, Some(Ipv4Addr::new(192, 0, 2, 2)));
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
        // A pointer at the very end of the declared buffer would read out of
        // bounds and must be rejected. Address arithmetic through `usize`
        // keeps the test in safe Rust; the pointer is only an address value.
        let near_end = (longer_base as usize + longer.len() - 8) as *const u8;
        assert_eq!(read_reply_token(near_end, 16, &longer), None);
        // A pointer before the buffer is equally invalid.
        let before = (longer_base as usize - 1) as *const u8;
        assert_eq!(read_reply_token(before, 16, &longer), None);
    }

    #[test]
    fn ffi_structs_match_the_windows_abi() {
        assert_eq!(std::mem::size_of::<IpOptionInformation>(), 16);
        assert_eq!(std::mem::size_of::<IcmpEchoReply>(), 40);
    }
}
