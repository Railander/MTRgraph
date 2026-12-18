//! Windows `IcmpSendEcho` (IPv4) and `Icmp6SendEcho2` (IPv6) transport.
//!
//! # Safety
//!
//! This module is on the crate's `unsafe` allowlist (see `PURPOSE.md` §9).
//! The unsafe surface is limited to `iphlpapi` entry points called with
//! documented types: one per-worker `IcmpCreateFile` / `Icmp6CreateFile`
//! handle, a reusable 8-byte-aligned 2048-byte reply buffer, an owned payload
//! buffer (`16..=1472` bytes), and `#[repr(C)]` `IP_OPTION_INFORMATION` /
//! `SOCKADDR_IN6` / `ICMPV6_ECHO_REPLY` matching the MSVC x86_64 ABI. All
//! status classification and token checks live in safe `windows_status`.

#![allow(unsafe_code)]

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

/// Windows `ICMPV6_ECHO_REPLY_LH` (`ipexport.h`), 36 bytes.
#[repr(C)]
#[allow(dead_code)]
#[derive(Clone, Copy)]
struct IcmpV6EchoReply {
    address: Ipv6AddressEx,
    status: u32,
    round_trip_time: u32,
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
    use crate::probe::windows_status::{
        ICMP_V6_REPLY_HEADER_BYTES, IP_REQ_TIMED_OUT, IP_SUCCESS, IP_TTL_EXPIRED_REASSEM,
        IP_TTL_EXPIRED_TRANSIT, REPLY_BUFFER_BYTES, classify_status_ip, ipv4_from_network_u32,
        known_status, read_reply_token, read_v6_reply_token,
    };
    use crate::probe::{Probe, ProbeOutcome, ProbeRequest};

    use super::{IcmpEchoReply, IcmpV6EchoReply, IpOptionInformation, WinSockAddrIn6};

    const AF_INET6: u16 = 23;
    const MAX_PAYLOAD_LEN: usize = MAX_PACKET_SIZE as usize;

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
    // points. All pointers passed by this module refer to owned buffers that
    // outlive each call.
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

    fn open_v4_handle() -> Option<IcmpHandle> {
        // SAFETY: IcmpCreateFile takes no arguments and returns an owned handle
        // or INVALID_HANDLE_VALUE.
        let handle = unsafe { IcmpCreateFile() };
        (!handle.is_null() && handle as isize != -1).then_some(IcmpHandle(handle))
    }

    fn open_v6_handle() -> Option<IcmpHandle> {
        // SAFETY: Icmp6CreateFile takes no arguments and returns an owned handle
        // or INVALID_HANDLE_VALUE.
        let handle = unsafe { Icmp6CreateFile() };
        (!handle.is_null() && handle as isize != -1).then_some(IcmpHandle(handle))
    }

    pub(super) struct WinIcmpProbe {
        handle_v4: Option<IcmpHandle>,
        handle_v6: Option<IcmpHandle>,
        payload: Box<[u8; MAX_PAYLOAD_LEN]>,
        reply: Box<ReplyBuffer>,
        token_state: u64,
        warned_unknown: bool,
    }

    pub(super) fn open() -> io::Result<Box<dyn Probe>> {
        let (handle_v4, handle_v6) = match open_v4_handle() {
            Some(v4) => (Some(v4), None),
            None => {
                let error = io::Error::last_os_error();
                match open_v6_handle() {
                    Some(v6) => (None, Some(v6)),
                    None => {
                        return Err(io::Error::new(
                            error.kind(),
                            format!("IcmpCreateFile failed: {error}"),
                        ));
                    }
                }
            }
        };
        let mut payload = Box::new([0_u8; MAX_PAYLOAD_LEN]);
        for (i, byte) in payload[16..].iter_mut().enumerate() {
            *byte = (i & 0xff) as u8;
        }
        Ok(Box::new(WinIcmpProbe {
            handle_v4,
            handle_v6,
            payload,
            reply: Box::new(ReplyBuffer([0; REPLY_BUFFER_BYTES])),
            token_state: random_u64() | 1,
            warned_unknown: false,
        }))
    }

    impl WinIcmpProbe {
        fn next_u64(&mut self) -> u64 {
            self.token_state = self.token_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.token_state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            (z ^ (z >> 31)) | 1
        }

        fn prepare_request(
            &mut self,
            request: ProbeRequest,
        ) -> ([u8; 16], u16, IpOptionInformation, u32) {
            let len = request.payload_len.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE);
            let mut token = [0_u8; 16];
            token[..8].copy_from_slice(&self.next_u64().to_ne_bytes());
            token[8..].copy_from_slice(&self.next_u64().to_ne_bytes());
            self.payload[..16].copy_from_slice(&token);
            let options = IpOptionInformation {
                ttl: request.ttl,
                tos: request.dscp.min(MAX_DSCP) << 2,
                flags: 0,
                options_size: 0,
                options_data: ptr::null_mut(),
            };
            let timeout_ms = u32::try_from(request.timeout.as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            (token, len, options, timeout_ms)
        }

        fn handle_zero_count(&mut self) -> ProbeOutcome {
            let status = io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            if status == IP_REQ_TIMED_OUT || status == 0 {
                return ProbeOutcome::timeout();
            }
            if !known_status(status) {
                self.warn_unknown(status);
            }
            classify_status_ip(status, None, None)
        }

        fn finish_reply(
            &mut self,
            status: u32,
            responder: Option<IpAddr>,
            reported_rtt: u32,
            elapsed_tenths: u32,
            token_ok: bool,
        ) -> ProbeOutcome {
            match status {
                IP_SUCCESS => {
                    if !token_ok {
                        return ProbeOutcome::timeout();
                    }
                    classify_status_ip(status, responder, Some(elapsed_tenths))
                }
                IP_TTL_EXPIRED_TRANSIT | IP_TTL_EXPIRED_REASSEM => {
                    classify_status_ip(status, responder, Some(elapsed_tenths))
                }
                _ => {
                    if !known_status(status) {
                        self.warn_unknown(status);
                    }
                    let rtt = (reported_rtt != 0).then_some(elapsed_tenths);
                    classify_status_ip(status, responder, rtt)
                }
            }
        }

        fn probe_v4(&mut self, target: Ipv4Addr, request: ProbeRequest) -> ProbeOutcome {
            if self.handle_v4.is_none() {
                self.handle_v4 = open_v4_handle();
            }
            let Some(handle) = self.handle_v4.as_ref().map(|h| h.0) else {
                return ProbeOutcome::timeout();
            };
            let (token, len, options, timeout_ms) = self.prepare_request(request);
            let destination = u32::from_ne_bytes(target.octets());
            let sent_at = std::time::Instant::now();

            // SAFETY: `handle` is owned by this probe and used on one thread;
            // `self.payload`, `options`, and 8-byte-aligned `self.reply` (2048 B)
            // outlive the call.
            let count = unsafe {
                IcmpSendEcho(
                    handle,
                    destination,
                    self.payload.as_ptr().cast(),
                    len,
                    &options,
                    self.reply.0.as_mut_ptr().cast(),
                    REPLY_BUFFER_BYTES as u32,
                    timeout_ms,
                )
            };
            let elapsed_tenths = u32::from(crate::util::u16_tenths(sent_at.elapsed()));
            if count == 0 {
                return self.handle_zero_count();
            }

            let (status, address, rtt, token_ok) = {
                let reply_bytes = &self.reply.0;
                // SAFETY: A non-zero count means IcmpSendEcho wrote an
                // ICMP_ECHO_REPLY at the start of the owned, aligned buffer.
                let reply = unsafe { &*reply_bytes.as_ptr().cast::<IcmpEchoReply>() };
                let ok = reply.status != IP_SUCCESS
                    || read_reply_token(reply.data.cast(), reply.data_size, reply_bytes)
                        .is_some_and(|returned| returned == token);
                (reply.status, reply.address, reply.round_trip_time, ok)
            };
            let responder = (address != 0).then(|| IpAddr::V4(ipv4_from_network_u32(address)));
            self.finish_reply(status, responder, rtt, elapsed_tenths, token_ok)
        }

        fn probe_v6(&mut self, target: Ipv6Addr, request: ProbeRequest) -> ProbeOutcome {
            if self.handle_v6.is_none() {
                self.handle_v6 = open_v6_handle();
            }
            let Some(handle) = self.handle_v6.as_ref().map(|h| h.0) else {
                return ProbeOutcome::timeout();
            };
            let (token, len, options, timeout_ms) = self.prepare_request(request);
            // Zero the echoed-token slot before reuse so a short reply cannot
            // match a leftover token from a previous probe.
            self.reply.0[ICMP_V6_REPLY_HEADER_BYTES..ICMP_V6_REPLY_HEADER_BYTES + 16].fill(0);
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
            let sent_at = std::time::Instant::now();

            // SAFETY: `handle` is an owned Icmp6CreateFile handle used only on
            // this thread; `source`, `destination`, `self.payload`, `options`,
            // and 2048-byte `self.reply` outlive the call.
            let count = unsafe {
                Icmp6SendEcho2(
                    handle,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null_mut(),
                    &source,
                    &destination,
                    self.payload.as_ptr().cast(),
                    len,
                    &options,
                    self.reply.0.as_mut_ptr().cast(),
                    REPLY_BUFFER_BYTES as u32,
                    timeout_ms,
                )
            };
            let elapsed_tenths = u32::from(crate::util::u16_tenths(sent_at.elapsed()));
            if count == 0 {
                return self.handle_zero_count();
            }

            let (status, addr, rtt, token_ok) = {
                let reply_bytes = &self.reply.0;
                // SAFETY: A non-zero count means synchronous Icmp6SendEcho2
                // wrote an ICMPV6_ECHO_REPLY at the start of the owned buffer.
                let parsed =
                    unsafe { ptr::read_unaligned(reply_bytes.as_ptr().cast::<IcmpV6EchoReply>()) };
                let ok = parsed.status != IP_SUCCESS
                    || read_v6_reply_token(reply_bytes).is_some_and(|returned| returned == token);
                (
                    parsed.status,
                    parsed.address.sin6_addr,
                    parsed.round_trip_time,
                    ok,
                )
            };
            let ip = Ipv6Addr::from(addr);
            let responder = (!ip.is_unspecified()).then_some(IpAddr::V6(ip));
            self.finish_reply(status, responder, rtt, elapsed_tenths, token_ok)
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
    use crate::probe::windows_status::{ICMP_V4_REPLY_HEADER_BYTES, ICMP_V6_REPLY_HEADER_BYTES};

    #[test]
    fn ffi_structs_match_the_windows_abi() {
        assert_eq!(std::mem::size_of::<IpOptionInformation>(), 16);
        assert_eq!(
            std::mem::size_of::<IcmpEchoReply>(),
            ICMP_V4_REPLY_HEADER_BYTES
        );
        assert_eq!(std::mem::size_of::<WinSockAddrIn6>(), 28);
        assert_eq!(std::mem::size_of::<Ipv6AddressEx>(), 26);
        assert_eq!(
            std::mem::size_of::<IcmpV6EchoReply>(),
            ICMP_V6_REPLY_HEADER_BYTES
        );
        assert_eq!(std::mem::offset_of!(Ipv6AddressEx, sin6_addr), 6);
        assert_eq!(std::mem::offset_of!(IcmpV6EchoReply, status), 28);
        assert_eq!(std::mem::offset_of!(IcmpV6EchoReply, round_trip_time), 32);
    }
}
