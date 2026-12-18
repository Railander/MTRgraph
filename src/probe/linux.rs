//! Linux unprivileged ICMP/ICMPv6 ping sockets (`SOCK_DGRAM`, `IPPROTO_ICMP` /
//! `IPPROTO_ICMPV6`).
//!
//! # Safety justification
//!
//! This is one of the allowlisted OS-boundary modules from `PURPOSE.md` §9.
//! It opts into `unsafe` only to call the stable C socket ABI that `std` does
//! not expose: `socket`, `setsockopt`, `getsockname`, `sendto`, `recvmsg`, and
//! `poll`. Every call uses `#[repr(C)]` values matching the Linux ABI, pointers
//! to owned buffers that outlive the call, and lengths derived from those
//! buffers. File descriptors are owned by [`OwnedFd`]. All untrusted packet
//! parsing lives in the safe sibling module `linux_wire`.

#![allow(unsafe_code)]

use std::ffi::{c_int, c_short, c_ulong, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Instant;

use super::linux_wire::{
    AF_INET, AF_INET6, IP_RECVERR, IPPROTO_IP, IPPROTO_IPV6, IPV6_RECVERR, MAX_PACKET_LEN,
    NAME_BUFFER_LEN, init_echo_buffer, parse_echo_reply, parse_quoted_echo, parse_recverr,
    recv_err_status, sockaddr_address, write_echo_request,
};
use super::{Probe, ProbeOutcome, ProbeRequest, ProbeStatus};
use crate::config::MAX_DSCP;
use crate::util::u16_tenths;

const SOCK_DGRAM: c_int = 2;
const SOCK_CLOEXEC: c_int = 0o2000000;
const IPPROTO_ICMP: c_int = 1;
const IPPROTO_ICMPV6: c_int = 58;
const IP_TOS: c_int = 1;
const IP_TTL: c_int = 2;
const IPV6_UNICAST_HOPS: c_int = 16;
const IPV6_TCLASS: c_int = 67;
const MSG_ERRQUEUE: c_int = 0x2000;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_TRUNC: c_int = 0x20;
const MSG_CTRUNC: c_int = 0x08;
const POLLIN: c_short = 0x0001;
const POLLERR: c_short = 0x0008;
const POLLHUP: c_short = 0x0010;
const POLLNVAL: c_short = 0x0020;
const EINTR: i32 = 4;
const EACCES: i32 = 13;
const EPERM: i32 = 1;

const RECV_BUFFER_LEN: usize = 4096;
const CONTROL_BUFFER_LEN: usize = 512;

#[repr(C)]
struct SockAddrIn {
    family: u16,
    port: u16,
    addr: [u8; 4],
    zero: [u8; 8],
}

impl SockAddrIn {
    fn new(address: Ipv4Addr) -> Self {
        Self {
            family: AF_INET as u16,
            port: 0,
            addr: address.octets(),
            zero: [0; 8],
        }
    }
}

#[repr(C)]
struct SockAddrIn6 {
    family: u16,
    port: u16,
    flowinfo: u32,
    addr: [u8; 16],
    scope_id: u32,
}

impl SockAddrIn6 {
    fn new(address: Ipv6Addr) -> Self {
        Self {
            family: AF_INET6 as u16,
            port: 0,
            flowinfo: 0,
            addr: address.octets(),
            scope_id: 0,
        }
    }
}

#[repr(C)]
struct IoVec {
    base: *mut c_void,
    len: usize,
}

#[repr(C)]
struct MsgHdr {
    name: *mut c_void,
    namelen: u32,
    iov: *mut IoVec,
    iovlen: usize,
    control: *mut c_void,
    controllen: usize,
    flags: c_int,
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

/// 8-byte-aligned ancillary control buffer satisfying `struct cmsghdr`.
#[repr(C, align(8))]
struct ControlBuf([u8; CONTROL_BUFFER_LEN]);

// SAFETY: these are the documented Linux C socket entry points; every call
// site below validates pointer validity, buffer length, and ownership before
// invoking them.
unsafe extern "C" {
    fn socket(domain: c_int, socket_type: c_int, protocol: c_int) -> c_int;
    fn setsockopt(
        fd: c_int,
        level: c_int,
        option: c_int,
        value: *const c_void,
        length: u32,
    ) -> c_int;
    fn getsockname(fd: c_int, address: *mut c_void, length: *mut u32) -> c_int;
    fn sendto(
        fd: c_int,
        buffer: *const c_void,
        length: usize,
        flags: c_int,
        address: *const c_void,
        address_len: u32,
    ) -> isize;
    fn recvmsg(fd: c_int, message: *mut MsgHdr, flags: c_int) -> isize;
    fn poll(fds: *mut PollFd, count: c_ulong, timeout_ms: c_int) -> c_int;
}

struct FamilySocket {
    fd: OwnedFd,
    identifier: u16,
    last_ttl: Option<u8>,
    last_tos: u8,
    dirty: bool,
}

impl FamilySocket {
    fn new(fd: OwnedFd) -> Self {
        Self {
            fd,
            identifier: 0,
            last_ttl: None,
            // Kernel default IP_TOS / IPV6_TCLASS is 0; skip redundant setsockopt at startup.
            last_tos: 0,
            dirty: false,
        }
    }
}

/// Reusable heap scratch buffers owned per worker (avoids 20+ KiB/probe stack
/// zeroing and keeps 256 KiB worker stacks shallow).
struct ProbeScratch {
    tx_buf: Box<[u8; MAX_PACKET_LEN]>,
    recv_buf: Box<[u8; RECV_BUFFER_LEN]>,
    ctrl_buf: Box<ControlBuf>,
}

/// One Linux dual-stack ping-socket endpoint. Owns the file descriptors;
/// dropping closes them. One endpoint belongs to exactly one worker thread.
pub struct LinuxProbe {
    v4: Option<FamilySocket>,
    v6: Option<FamilySocket>,
    scratch: ProbeScratch,
    sequence: u16,
    token_state: u64,
}

/// Open one Linux ICMP endpoint (IPv4 eagerly, falling back to IPv6 if IPv4
/// is unavailable; the other family opens lazily when needed).
pub fn open() -> io::Result<Box<dyn Probe>> {
    let (v4, v6) = match open_socket(false) {
        Ok(fd) => (Some(FamilySocket::new(fd)), None),
        Err(v4_err) => match open_socket(true) {
            Ok(fd) => (None, Some(FamilySocket::new(fd))),
            Err(_) => return Err(v4_err),
        },
    };
    Ok(Box::new(LinuxProbe {
        v4,
        v6,
        scratch: ProbeScratch {
            tx_buf: init_echo_buffer(),
            recv_buf: Box::new([0_u8; RECV_BUFFER_LEN]),
            ctrl_buf: Box::new(ControlBuf([0_u8; CONTROL_BUFFER_LEN])),
        },
        sequence: 0,
        token_state: crate::platform::random_u64() | 1,
    }))
}

fn open_socket(is_v6: bool) -> io::Result<OwnedFd> {
    let (domain, proto, level, recverr, opt_name) = if is_v6 {
        (
            AF_INET6,
            IPPROTO_ICMPV6,
            IPPROTO_IPV6,
            IPV6_RECVERR,
            "IPV6_RECVERR",
        )
    } else {
        (AF_INET, IPPROTO_ICMP, IPPROTO_IP, IP_RECVERR, "IP_RECVERR")
    };
    // SAFETY: `socket` is called with documented Linux domain/type/protocol
    // constants and no pointers; a non-negative return is a fresh descriptor.
    let raw = unsafe { socket(domain, SOCK_DGRAM | SOCK_CLOEXEC, proto) };
    if raw < 0 {
        return Err(open_error(io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a fresh descriptor returned by `socket` above and is
    // owned exclusively by `OwnedFd`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let enable: c_int = 1;
    // SAFETY: `fd` is live and `enable` is an initialized stack `c_int` whose
    // size matches `length`.
    let result = unsafe {
        setsockopt(
            fd.as_raw_fd(),
            level,
            recverr,
            (&enable as *const c_int).cast::<c_void>(),
            std::mem::size_of::<c_int>() as u32,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("cannot enable {opt_name} on the ping socket: {error}"),
        ));
    }
    Ok(fd)
}

fn open_error(error: io::Error) -> io::Error {
    if matches!(error.raw_os_error(), Some(EACCES | EPERM)) {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "cannot open an unprivileged ICMP ping socket: {error}; \
                 check that net.ipv4.ping_group_range includes this user's group \
                 (sysctl net.ipv4.ping_group_range)"
            ),
        )
    } else {
        io::Error::new(
            error.kind(),
            format!("cannot open an unprivileged ICMP ping socket: {error}"),
        )
    }
}

impl FamilySocket {
    fn refresh_identifier(&mut self, is_v6: bool) {
        if is_v6 {
            let mut address = SockAddrIn6 {
                family: 0,
                port: 0,
                flowinfo: 0,
                addr: [0; 16],
                scope_id: 0,
            };
            let mut length = std::mem::size_of::<SockAddrIn6>() as u32;
            // SAFETY: `self.fd` is live, `address` is a writable `sockaddr_in6`
            // of the declared size, and `length` holds that size.
            let result = unsafe {
                getsockname(
                    self.fd.as_raw_fd(),
                    (&mut address as *mut SockAddrIn6).cast::<c_void>(),
                    &mut length,
                )
            };
            if result == 0 && address.family == AF_INET6 as u16 {
                self.identifier = u16::from_be(address.port);
            }
        } else {
            let mut address = SockAddrIn {
                family: 0,
                port: 0,
                addr: [0; 4],
                zero: [0; 8],
            };
            let mut length = std::mem::size_of::<SockAddrIn>() as u32;
            // SAFETY: `self.fd` is live, `address` is a writable `sockaddr_in`
            // of the declared size, and `length` holds that size.
            let result = unsafe {
                getsockname(
                    self.fd.as_raw_fd(),
                    (&mut address as *mut SockAddrIn).cast::<c_void>(),
                    &mut length,
                )
            };
            if result == 0 && address.family == AF_INET as u16 {
                self.identifier = u16::from_be(address.port);
            }
        }
    }

    fn set_ttl_and_tos(&mut self, is_v6: bool, ttl: u8, dscp: u8) -> bool {
        let (level, ttl_opt, tos_opt) = if is_v6 {
            (IPPROTO_IPV6, IPV6_UNICAST_HOPS, IPV6_TCLASS)
        } else {
            (IPPROTO_IP, IP_TTL, IP_TOS)
        };
        if self.last_ttl != Some(ttl) {
            let ttl_value = c_int::from(ttl);
            // SAFETY: `self.fd` is live and `ttl_value` is a valid `c_int`.
            let result = unsafe {
                setsockopt(
                    self.fd.as_raw_fd(),
                    level,
                    ttl_opt,
                    (&ttl_value as *const c_int).cast::<c_void>(),
                    std::mem::size_of::<c_int>() as u32,
                )
            };
            if result != 0 {
                return false;
            }
            self.last_ttl = Some(ttl);
        }
        let tos = dscp.min(MAX_DSCP) << 2;
        if self.last_tos != tos {
            let tos_value = c_int::from(tos);
            // SAFETY: `self.fd` is live and `tos_value` is a valid `c_int`.
            let _ = unsafe {
                setsockopt(
                    self.fd.as_raw_fd(),
                    level,
                    tos_opt,
                    (&tos_value as *const c_int).cast::<c_void>(),
                    std::mem::size_of::<c_int>() as u32,
                )
            };
            // Cache attempted value so a disallowed TCLASS/TOS does not retry
            // a failing syscall on every tick.
            self.last_tos = tos;
        }
        true
    }

    /// Cheaply drain stale error-queue and receive-queue entries using a 1-byte
    /// `MSG_TRUNC | MSG_DONTWAIT` read so no 4 KiB buffer copy occurs.
    fn drain_queues(&mut self) {
        let mut tiny = [0_u8; 1];
        let mut name = [0_u8; NAME_BUFFER_LEN];
        let mut name_len = 0;
        let mut received_flags = 0;
        let mut control_len = 0;
        for flags in [
            MSG_ERRQUEUE | MSG_DONTWAIT | MSG_TRUNC,
            MSG_DONTWAIT | MSG_TRUNC,
        ] {
            for _ in 0..64 {
                if self.read_message(
                    &mut tiny,
                    &mut [],
                    &mut name,
                    &mut name_len,
                    flags,
                    &mut received_flags,
                    &mut control_len,
                ) < 0
                {
                    break;
                }
            }
        }
        self.dirty = false;
    }

    #[allow(clippy::too_many_arguments)]
    fn read_message(
        &self,
        buffer: &mut [u8],
        control: &mut [u8],
        name: &mut [u8; NAME_BUFFER_LEN],
        name_len: &mut u32,
        flags: c_int,
        received_flags: &mut c_int,
        control_len: &mut usize,
    ) -> isize {
        let mut iov = IoVec {
            base: buffer.as_mut_ptr().cast::<c_void>(),
            len: buffer.len(),
        };
        let mut message = MsgHdr {
            name: name.as_mut_ptr().cast::<c_void>(),
            namelen: name.len() as u32,
            iov: &mut iov,
            iovlen: 1,
            control: if control.is_empty() {
                std::ptr::null_mut()
            } else {
                control.as_mut_ptr().cast::<c_void>()
            },
            controllen: control.len(),
            flags: 0,
        };
        // SAFETY: all non-null pointers refer to live, writable buffers owned
        // by the caller for the duration of the call; `message` describes
        // their exact capacities.
        let result = unsafe { recvmsg(self.fd.as_raw_fd(), &mut message, flags) };
        if result >= 0 {
            *name_len = message.namelen.min(name.len() as u32);
            *received_flags = message.flags;
            *control_len = message.controllen.min(control.len());
        } else {
            *name_len = 0;
            *control_len = 0;
        }
        result
    }

    fn send_packet(&self, target: IpAddr, packet: &[u8]) -> isize {
        for _ in 0..4 {
            let sent = match target {
                IpAddr::V4(v4) => {
                    let destination = SockAddrIn::new(v4);
                    // SAFETY: `packet` and `destination` are initialized values
                    // that outlive the call; lengths match those buffers.
                    unsafe {
                        sendto(
                            self.fd.as_raw_fd(),
                            packet.as_ptr().cast::<c_void>(),
                            packet.len(),
                            MSG_DONTWAIT,
                            (&destination as *const SockAddrIn).cast::<c_void>(),
                            std::mem::size_of::<SockAddrIn>() as u32,
                        )
                    }
                }
                IpAddr::V6(v6) => {
                    let destination = SockAddrIn6::new(v6);
                    // SAFETY: `packet` and `destination` are initialized values
                    // that outlive the call; lengths match those buffers.
                    unsafe {
                        sendto(
                            self.fd.as_raw_fd(),
                            packet.as_ptr().cast::<c_void>(),
                            packet.len(),
                            MSG_DONTWAIT,
                            (&destination as *const SockAddrIn6).cast::<c_void>(),
                            std::mem::size_of::<SockAddrIn6>() as u32,
                        )
                    }
                }
            };
            if sent >= 0 || io::Error::last_os_error().raw_os_error() != Some(EINTR) {
                return sent;
            }
        }
        -1
    }

    fn take_error(
        &self,
        scratch: &mut ProbeScratch,
        is_v6: bool,
        sequence: u16,
        sent_at: Instant,
    ) -> Option<ProbeOutcome> {
        let mut name = [0_u8; NAME_BUFFER_LEN];
        let mut name_len = 0;
        let mut received_flags = 0;
        let mut control_len = 0;
        for _ in 0..8 {
            let read = self.read_message(
                scratch.recv_buf.as_mut_slice(),
                &mut scratch.ctrl_buf.0,
                &mut name,
                &mut name_len,
                MSG_ERRQUEUE | MSG_DONTWAIT,
                &mut received_flags,
                &mut control_len,
            );
            if read < 0 {
                return None;
            }
            if received_flags & (MSG_TRUNC | MSG_CTRUNC) != 0 {
                continue;
            }
            let read = read as usize;
            if read > scratch.recv_buf.len() || control_len > scratch.ctrl_buf.0.len() {
                continue;
            }
            let Some(error) = parse_recverr(&scratch.ctrl_buf.0[..control_len]) else {
                continue;
            };
            let Some(status) = recv_err_status(&error) else {
                continue;
            };
            let Some((quoted_id, quoted_sequence)) =
                parse_quoted_echo(&scratch.recv_buf[..read], is_v6)
            else {
                continue;
            };
            if self.identifier != 0 && quoted_id != self.identifier {
                continue;
            }
            if quoted_sequence != sequence {
                continue;
            }
            return Some(ProbeOutcome {
                status,
                responder: error.router.filter(|address| !address.is_unspecified()),
                rtt_tenths: Some(u16_tenths(sent_at.elapsed())),
            });
        }
        None
    }

    fn take_reply(
        &self,
        scratch: &mut ProbeScratch,
        target: IpAddr,
        sequence: u16,
        token: u64,
        sent_at: Instant,
    ) -> Option<ProbeOutcome> {
        let is_v6 = target.is_ipv6();
        let min_name = if is_v6 { 24 } else { 8 };
        let mut name = [0_u8; NAME_BUFFER_LEN];
        let mut name_len = 0;
        let mut received_flags = 0;
        let mut control_len = 0;
        for _ in 0..8 {
            name.fill(0);
            let read = self.read_message(
                scratch.recv_buf.as_mut_slice(),
                &mut [],
                &mut name,
                &mut name_len,
                MSG_DONTWAIT,
                &mut received_flags,
                &mut control_len,
            );
            if read < 0 {
                return None;
            }
            if received_flags & (MSG_TRUNC | MSG_CTRUNC) != 0 {
                continue;
            }
            let read = read as usize;
            if read > scratch.recv_buf.len() || (name_len as usize) < min_name {
                continue;
            }
            if !parse_echo_reply(
                &scratch.recv_buf[..read],
                is_v6,
                self.identifier,
                sequence,
                token,
            ) {
                continue;
            }
            let source = sockaddr_address(&name, name_len as usize);
            if source != Some(target) {
                continue;
            }
            return Some(ProbeOutcome {
                status: ProbeStatus::Reply,
                responder: source,
                rtt_tenths: Some(u16_tenths(sent_at.elapsed())),
            });
        }
        None
    }
}

impl LinuxProbe {
    fn next_token(&mut self) -> u64 {
        self.token_state = self.token_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.token_state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (value ^ (value >> 31)) | 1
    }

    fn ensure_socket(&mut self, is_v6: bool) -> bool {
        if is_v6 {
            if self.v6.is_none() {
                let Ok(fd) = open_socket(true) else {
                    return false;
                };
                self.v6 = Some(FamilySocket::new(fd));
            }
            true
        } else {
            if self.v4.is_none() {
                let Ok(fd) = open_socket(false) else {
                    return false;
                };
                self.v4 = Some(FamilySocket::new(fd));
            }
            true
        }
    }
}

impl Probe for LinuxProbe {
    fn probe(&mut self, request: ProbeRequest) -> ProbeOutcome {
        if request.ttl == 0 {
            return ProbeOutcome::timeout();
        }
        let is_v6 = request.target.is_ipv6();
        if !self.ensure_socket(is_v6) {
            return ProbeOutcome::timeout();
        }
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        let token = self.next_token();
        let packet_len = write_echo_request(
            &mut self.scratch.tx_buf,
            is_v6,
            sequence,
            token,
            request.payload_len,
        );

        let sock = if is_v6 {
            self.v6.as_mut().expect("v6 socket initialized")
        } else {
            self.v4.as_mut().expect("v4 socket initialized")
        };
        if !sock.set_ttl_and_tos(is_v6, request.ttl, request.dscp) {
            return ProbeOutcome::timeout();
        }
        if sock.dirty {
            sock.drain_queues();
        }

        let mut sent_at = Instant::now();
        let mut sent = sock.send_packet(request.target, &self.scratch.tx_buf[..packet_len]);
        if sent < 0 {
            // An async error sitting in MSG_ERRQUEUE can make sendto fail once;
            // drain it, check if it was already for this probe, otherwise retry.
            sock.refresh_identifier(is_v6);
            if let Some(outcome) = sock.take_error(&mut self.scratch, is_v6, sequence, sent_at) {
                return outcome;
            }
            sock.drain_queues();
            sent_at = Instant::now();
            sent = sock.send_packet(request.target, &self.scratch.tx_buf[..packet_len]);
            if sent < 0 {
                sock.dirty = true;
                return ProbeOutcome::timeout();
            }
        }

        if sock.identifier == 0 {
            sock.refresh_identifier(is_v6);
        }
        let deadline = sent_at.checked_add(request.timeout).unwrap_or(sent_at);

        for _ in 0..256 {
            let now = Instant::now();
            if now >= deadline {
                sock.dirty = true;
                return ProbeOutcome::timeout();
            }
            let remaining = deadline.saturating_duration_since(now);
            let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as c_int;
            let mut poll_fd = PollFd {
                fd: sock.fd.as_raw_fd(),
                events: POLLIN | POLLERR,
                revents: 0,
            };
            // SAFETY: `poll_fd` is one initialized writable entry and `count`
            // is 1; the kernel writes only `revents`.
            let ready = unsafe { poll(&mut poll_fd, 1, timeout_ms) };
            if ready < 0 {
                if io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                    continue;
                }
                sock.dirty = true;
                return ProbeOutcome::timeout();
            }
            if ready == 0 {
                sock.dirty = true;
                return ProbeOutcome::timeout();
            }
            if poll_fd.revents & (POLLHUP | POLLNVAL) != 0 {
                sock.dirty = true;
                return ProbeOutcome::timeout();
            }
            if poll_fd.revents & POLLERR != 0 {
                if let Some(outcome) = sock.take_error(&mut self.scratch, is_v6, sequence, sent_at)
                {
                    return outcome;
                }
            }
            if poll_fd.revents & POLLIN != 0 {
                if let Some(outcome) =
                    sock.take_reply(&mut self.scratch, request.target, sequence, token, sent_at)
                {
                    return outcome;
                }
            }
        }
        sock.dirty = true;
        ProbeOutcome::timeout()
    }

    fn name(&self) -> &'static str {
        "ICMP"
    }
}
