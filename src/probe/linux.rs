//! Linux unprivileged ICMP/ICMPv6 ping sockets (`SOCK_DGRAM`, `IPPROTO_ICMP` /
//! `IPPROTO_ICMPV6`).
//!
//! # Safety justification
//!
//! This is one of the allowlisted OS-boundary modules from `PURPOSE.md` §9.
//! It opts into `unsafe` only to call the stable C socket ABI that `std` does
//! not expose: `socket`, `setsockopt`, `getsockname`, `sendto`, `recvmsg`, and
//! `poll`. Every call uses `#[repr(C)]` values that match the Linux ABI,
//! pointers to owned stack or heap buffers that outlive the call, and lengths
//! derived from those buffers. File descriptors are owned by [`OwnedFd`],
//! which closes each exactly once. No raw sockets, capabilities, or elevation
//! are used. All received bytes are untrusted and are parsed with checked
//! slices; malformed packets are ignored.

#![allow(unsafe_code)]

use std::ffi::{c_int, c_short, c_ulong, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Instant;

use super::{Probe, ProbeOutcome, ProbeRequest, ProbeStatus};
use crate::config::{MAX_DSCP, MAX_PACKET_SIZE, MIN_PACKET_SIZE};
use crate::util::u16_tenths;

const AF_INET: c_int = 2;
const AF_INET6: c_int = 10;
const SOCK_DGRAM: c_int = 2;
const SOCK_CLOEXEC: c_int = 0o2000000;
const IPPROTO_IP: c_int = 0;
const IPPROTO_ICMP: c_int = 1;
const IPPROTO_IPV6: c_int = 41;
const IPPROTO_ICMPV6: c_int = 58;
const IP_TOS: c_int = 1;
const IP_TTL: c_int = 2;
const IP_RECVERR: c_int = 11;
const IPV6_UNICAST_HOPS: c_int = 16;
const IPV6_RECVERR: c_int = 25;
const IPV6_TCLASS: c_int = 67;
const MSG_ERRQUEUE: c_int = 0x2000;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_TRUNC: c_int = 0x20;
const MSG_CTRUNC: c_int = 0x08;
const POLLIN: c_short = 0x0001;
const POLLERR: c_short = 0x0008;
const EINTR: i32 = 4;
const EACCES: i32 = 13;
const EPERM: i32 = 1;

const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_DEST_UNREACH: u8 = 3;
const ICMP_TIME_EXCEEDED: u8 = 11;
const ICMP_PARAM_PROBLEM: u8 = 12;

const ICMPV6_DEST_UNREACH: u8 = 1;
const ICMPV6_PACKET_TOO_BIG: u8 = 2;
const ICMPV6_TIME_EXCEEDED: u8 = 3;
const ICMPV6_PARAM_PROBLEM: u8 = 4;
const ICMPV6_ECHO_REQUEST: u8 = 128;
const ICMPV6_ECHO_REPLY: u8 = 129;

const SO_EE_ORIGIN_ICMP: u8 = 2;
const SO_EE_ORIGIN_ICMP6: u8 = 3;

const ICMP_HEADER_LEN: usize = 8;
const MIN_PAYLOAD_LEN: usize = MIN_PACKET_SIZE as usize;
const MAX_PAYLOAD_LEN: usize = MAX_PACKET_SIZE as usize;
const MIN_PACKET_LEN: usize = ICMP_HEADER_LEN + MIN_PAYLOAD_LEN;
const MAX_PACKET_LEN: usize = ICMP_HEADER_LEN + MAX_PAYLOAD_LEN;
const PAYLOAD_MAGIC: [u8; 4] = *b"MTRG";

const RECV_BUFFER_LEN: usize = 4096;
const CONTROL_BUFFER_LEN: usize = 512;
const CMSG_HEADER_LEN: usize = 16;
const SOCK_EXTENDED_ERR_LEN: usize = 16;
const IP_RECVERR_DATA_LEN: usize = SOCK_EXTENDED_ERR_LEN + 16;
const IPV6_RECVERR_DATA_LEN: usize = SOCK_EXTENDED_ERR_LEN + 28;
const NAME_BUFFER_LEN: usize = 28;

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

#[derive(Debug)]
struct FamilySocket {
    fd: OwnedFd,
    identifier: u16,
    last_ttl: Option<u8>,
    last_tos: Option<u8>,
}

/// One Linux dual-stack ping-socket endpoint. Owns the file descriptors;
/// dropping closes them. One endpoint belongs to exactly one worker thread.
#[derive(Debug)]
pub struct LinuxProbe {
    v4: Option<FamilySocket>,
    v6: Option<FamilySocket>,
    sequence: u16,
    token_state: u64,
}

/// Open one Linux ICMP endpoint (IPv4 eagerly, falling back to IPv6 if IPv4
/// is unavailable; the other family opens lazily when needed).
pub fn open() -> io::Result<Box<dyn Probe>> {
    let (v4, v6) = match open_v4_socket() {
        Ok(fd) => (
            Some(FamilySocket {
                fd,
                identifier: 0,
                last_ttl: None,
                last_tos: None,
            }),
            None,
        ),
        Err(v4_err) => match open_v6_socket() {
            Ok(fd) => (
                None,
                Some(FamilySocket {
                    fd,
                    identifier: 0,
                    last_ttl: None,
                    last_tos: None,
                }),
            ),
            Err(_) => return Err(v4_err),
        },
    };
    Ok(Box::new(LinuxProbe {
        v4,
        v6,
        sequence: 0,
        token_state: crate::platform::random_u64() | 1,
    }))
}

fn open_v4_socket() -> io::Result<OwnedFd> {
    // SAFETY: `socket` is called with the documented Linux constants and no
    // pointers; a non-negative return is a newly owned file descriptor, which
    // `OwnedFd` takes responsibility for closing exactly once.
    let raw = unsafe { socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, IPPROTO_ICMP) };
    if raw < 0 {
        return Err(open_error(io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a fresh descriptor returned by `socket` above, is not
    // used anywhere else, and ownership is transferred to `OwnedFd` exactly
    // once.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let enable: c_int = 1;
    // SAFETY: `fd` is a live socket, `enable` is a valid `c_int`, and the
    // length matches its size. The kernel only reads `enable` during the call.
    let result = unsafe {
        setsockopt(
            fd.as_raw_fd(),
            IPPROTO_IP,
            IP_RECVERR,
            (&enable as *const c_int).cast::<c_void>(),
            std::mem::size_of::<c_int>() as u32,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("cannot enable IP_RECVERR on the ping socket: {error}"),
        ));
    }
    Ok(fd)
}

fn open_v6_socket() -> io::Result<OwnedFd> {
    // SAFETY: `socket` is called with the documented Linux AF_INET6/ICMPV6
    // constants; ownership of the fresh descriptor transfers to `OwnedFd`.
    let raw = unsafe { socket(AF_INET6, SOCK_DGRAM | SOCK_CLOEXEC, IPPROTO_ICMPV6) };
    if raw < 0 {
        return Err(open_error(io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a fresh descriptor returned by `socket` above and is
    // owned solely by `OwnedFd`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };

    let enable: c_int = 1;
    // SAFETY: `fd` is live and `enable` is a valid stack `c_int` of the
    // declared size.
    let result = unsafe {
        setsockopt(
            fd.as_raw_fd(),
            IPPROTO_IPV6,
            IPV6_RECVERR,
            (&enable as *const c_int).cast::<c_void>(),
            std::mem::size_of::<c_int>() as u32,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("cannot enable IPV6_RECVERR on the ping socket: {error}"),
        ));
    }
    Ok(fd)
}

fn open_error(error: io::Error) -> io::Error {
    let permission = matches!(error.raw_os_error(), Some(EACCES | EPERM));
    if permission {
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
            // SAFETY: `self.fd` is live for the duration of the call, `address` is
            // a writable `sockaddr_in` of the declared length, and `length` points
            // to that initialized size.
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
            // SAFETY: the socket is live, `ttl_value` is a valid `c_int`, and
            // the length equals its size.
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
        if self.last_tos != Some(tos) {
            let tos_value = c_int::from(tos);
            // SAFETY: the socket is live, `tos_value` is a valid `c_int`, and
            // the length equals its size.
            let result = unsafe {
                setsockopt(
                    self.fd.as_raw_fd(),
                    level,
                    tos_opt,
                    (&tos_value as *const c_int).cast::<c_void>(),
                    std::mem::size_of::<c_int>() as u32,
                )
            };
            if result == 0 {
                self.last_tos = Some(tos);
            }
        }
        true
    }

    fn drain_queues(&self) {
        let mut buffer = [0_u8; RECV_BUFFER_LEN];
        let mut control = ControlBuf([0_u8; CONTROL_BUFFER_LEN]);
        let mut name = [0_u8; NAME_BUFFER_LEN];
        let mut name_len = 0;
        let mut received_flags = 0;
        let mut control_len = 0;
        for _ in 0..64 {
            if self.read_message(
                &mut buffer,
                &mut control.0,
                &mut name,
                &mut name_len,
                MSG_ERRQUEUE | MSG_DONTWAIT,
                &mut received_flags,
                &mut control_len,
            ) < 0
            {
                break;
            }
        }
        for _ in 0..64 {
            if self.read_message(
                &mut buffer,
                &mut control.0,
                &mut name,
                &mut name_len,
                MSG_DONTWAIT,
                &mut received_flags,
                &mut control_len,
            ) < 0
            {
                break;
            }
        }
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
            control: control.as_mut_ptr().cast::<c_void>(),
            controllen: control.len(),
            flags: 0,
        };
        // SAFETY: all pointers refer to live, writable buffers owned by the
        // caller for the duration of the call; `message` describes exactly one
        // iovec and the control/name capacities. The kernel only writes within
        // those lengths.
        let result = unsafe { recvmsg(self.fd.as_raw_fd(), &mut message, flags) };
        if result >= 0 {
            *name_len = message.namelen.min(name.len() as u32);
            *received_flags = message.flags;
            *control_len = message.controllen.min(control.len());
        } else {
            *name_len = 0;
        }
        result
    }

    fn take_error(&self, is_v6: bool, sequence: u16, sent_at: Instant) -> Option<ProbeOutcome> {
        let mut buffer = [0_u8; RECV_BUFFER_LEN];
        let mut control = ControlBuf([0_u8; CONTROL_BUFFER_LEN]);
        let mut name = [0_u8; NAME_BUFFER_LEN];
        let mut name_len = 0;
        let mut received_flags = 0;
        let mut control_len = 0;
        for _ in 0..8 {
            let read = self.read_message(
                &mut buffer,
                &mut control.0,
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
            if read > buffer.len() || control_len > control.0.len() {
                continue;
            }
            let Some(error) = parse_recverr(&control.0[..control_len]) else {
                continue;
            };
            let Some(status) = recv_err_status(&error) else {
                continue;
            };
            let Some((quoted_id, quoted_sequence)) = parse_quoted_echo(&buffer[..read], is_v6)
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
        target: IpAddr,
        sequence: u16,
        token: u64,
        sent_at: Instant,
    ) -> Option<ProbeOutcome> {
        let is_v6 = target.is_ipv6();
        let mut buffer = [0_u8; RECV_BUFFER_LEN];
        let mut control = ControlBuf([0_u8; CONTROL_BUFFER_LEN]);
        let mut name = [0_u8; NAME_BUFFER_LEN];
        let mut name_len = 0;
        let mut received_flags = 0;
        let mut control_len = 0;
        for _ in 0..8 {
            name.fill(0);
            let read = self.read_message(
                &mut buffer,
                &mut control.0,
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
            let min_name = if is_v6 { 24 } else { 8 };
            if read > buffer.len() || (name_len as usize) < min_name {
                continue;
            }
            let Some(packet) = buffer.get(..read) else {
                continue;
            };
            if !parse_echo_reply(packet, is_v6, self.identifier, sequence, token) {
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
        // SplitMix64: deterministic from the OS-seeded state, cheap enough for
        // one call per probe, and never zero.
        self.token_state = self.token_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.token_state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (value ^ (value >> 31)) | 1
    }

    fn socket_for(&mut self, is_v6: bool) -> Option<&mut FamilySocket> {
        if is_v6 {
            if self.v6.is_none() {
                let fd = open_v6_socket().ok()?;
                self.v6 = Some(FamilySocket {
                    fd,
                    identifier: 0,
                    last_ttl: None,
                    last_tos: None,
                });
            }
            self.v6.as_mut()
        } else {
            if self.v4.is_none() {
                let fd = open_v4_socket().ok()?;
                self.v4 = Some(FamilySocket {
                    fd,
                    identifier: 0,
                    last_ttl: None,
                    last_tos: None,
                });
            }
            self.v4.as_mut()
        }
    }
}

impl Probe for LinuxProbe {
    fn probe(&mut self, request: ProbeRequest) -> ProbeOutcome {
        if request.ttl == 0 {
            return ProbeOutcome::timeout();
        }
        let is_v6 = request.target.is_ipv6();
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        let token = self.next_token();
        let mut packet = [0_u8; MAX_PACKET_LEN];
        let packet_len =
            build_echo_request_into(&mut packet, is_v6, sequence, token, request.payload_len);

        let Some(sock) = self.socket_for(is_v6) else {
            return ProbeOutcome::timeout();
        };
        if !sock.set_ttl_and_tos(is_v6, request.ttl, request.dscp) {
            return ProbeOutcome::timeout();
        }

        sock.drain_queues();
        let sent_at = Instant::now();
        let sent = match request.target {
            IpAddr::V4(v4) => {
                let destination = SockAddrIn::new(v4);
                // SAFETY: `packet` and `destination` are initialized stack values
                // that outlive the call; their lengths match the buffers passed
                // to `sendto`.
                unsafe {
                    sendto(
                        sock.fd.as_raw_fd(),
                        packet.as_ptr().cast::<c_void>(),
                        packet_len,
                        MSG_DONTWAIT,
                        (&destination as *const SockAddrIn).cast::<c_void>(),
                        std::mem::size_of::<SockAddrIn>() as u32,
                    )
                }
            }
            IpAddr::V6(v6) => {
                let destination = SockAddrIn6::new(v6);
                // SAFETY: `packet` and `destination` are initialized stack values
                // that outlive the call; their lengths match the buffers passed
                // to `sendto`.
                unsafe {
                    sendto(
                        sock.fd.as_raw_fd(),
                        packet.as_ptr().cast::<c_void>(),
                        packet_len,
                        MSG_DONTWAIT,
                        (&destination as *const SockAddrIn6).cast::<c_void>(),
                        std::mem::size_of::<SockAddrIn6>() as u32,
                    )
                }
            }
        };
        if sent < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(EINTR) {
                return ProbeOutcome::timeout();
            }
            sock.refresh_identifier(is_v6);
            if let Some(outcome) = sock.take_error(is_v6, sequence, sent_at) {
                return outcome;
            }
            return ProbeOutcome::timeout();
        }

        if sock.identifier == 0 {
            sock.refresh_identifier(is_v6);
        }
        let deadline = sent_at.checked_add(request.timeout).unwrap_or(sent_at);

        for iteration in 0..256 {
            if let Some(outcome) = sock.take_error(is_v6, sequence, sent_at) {
                return outcome;
            }
            if let Some(outcome) = sock.take_reply(request.target, sequence, token, sent_at) {
                return outcome;
            }
            if iteration > 0 {
                std::thread::yield_now();
            }

            let now = Instant::now();
            if now >= deadline {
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
            // is its element count; the kernel writes only `revents`.
            let ready = unsafe { poll(&mut poll_fd, 1, timeout_ms) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return ProbeOutcome::timeout();
            }
            if ready == 0 {
                return ProbeOutcome::timeout();
            }
        }
        ProbeOutcome::timeout()
    }

    fn name(&self) -> &'static str {
        "ICMP"
    }
}

/// 8-byte-aligned ancillary control buffer satisfying `struct cmsghdr`.
#[repr(C, align(8))]
struct ControlBuf([u8; CONTROL_BUFFER_LEN]);

/// IPv4 or IPv6 address from a `sockaddr_in` / `sockaddr_in6` byte buffer.
fn sockaddr_address(bytes: &[u8; NAME_BUFFER_LEN], len: usize) -> Option<IpAddr> {
    if len < 8 {
        return None;
    }
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]);
    if family == AF_INET as u16 {
        Some(IpAddr::V4(Ipv4Addr::new(
            bytes[4], bytes[5], bytes[6], bytes[7],
        )))
    } else if family == AF_INET6 as u16 && len >= 24 {
        let mut octets = [0_u8; 16];
        octets.copy_from_slice(&bytes[8..24]);
        Some(IpAddr::V6(Ipv6Addr::from(octets)))
    } else {
        None
    }
}

/// Parsed `IP_RECVERR` / `IPV6_RECVERR` control data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecvErr {
    origin: u8,
    icmp_type: u8,
    icmp_code: u8,
    router: Option<IpAddr>,
}

/// Classify a queued error only when its origin and type/code are trustworthy.
fn recv_err_status(error: &RecvErr) -> Option<ProbeStatus> {
    match error.origin {
        SO_EE_ORIGIN_ICMP => match error.icmp_type {
            ICMP_TIME_EXCEEDED if error.icmp_code == 0 => Some(ProbeStatus::TimeExceeded),
            ICMP_DEST_UNREACH | ICMP_PARAM_PROBLEM => Some(ProbeStatus::Unreachable),
            _ => None,
        },
        SO_EE_ORIGIN_ICMP6 => match error.icmp_type {
            ICMPV6_TIME_EXCEEDED if error.icmp_code == 0 => Some(ProbeStatus::TimeExceeded),
            ICMPV6_DEST_UNREACH | ICMPV6_PACKET_TOO_BIG | ICMPV6_PARAM_PROBLEM => {
                Some(ProbeStatus::Unreachable)
            }
            _ => None,
        },
        _ => None,
    }
}

/// Parse a control buffer for an `IP_RECVERR` or `IPV6_RECVERR` message.
fn parse_recverr(control: &[u8]) -> Option<RecvErr> {
    let mut offset = 0;
    while offset + CMSG_HEADER_LEN <= control.len() {
        let cmsg_len = u64::from_ne_bytes([
            control[offset],
            control[offset + 1],
            control[offset + 2],
            control[offset + 3],
            control[offset + 4],
            control[offset + 5],
            control[offset + 6],
            control[offset + 7],
        ]) as usize;
        if cmsg_len < CMSG_HEADER_LEN || cmsg_len > control.len() - offset {
            return None;
        }
        let level = i32::from_ne_bytes([
            control[offset + 8],
            control[offset + 9],
            control[offset + 10],
            control[offset + 11],
        ]);
        let kind = i32::from_ne_bytes([
            control[offset + 12],
            control[offset + 13],
            control[offset + 14],
            control[offset + 15],
        ]);
        if level == IPPROTO_IP && kind == IP_RECVERR {
            let data = control.get(offset + CMSG_HEADER_LEN..offset + cmsg_len)?;
            if data.len() < IP_RECVERR_DATA_LEN {
                return None;
            }
            let origin = data[4];
            let icmp_type = data[5];
            let icmp_code = data[6];
            let family = u16::from_ne_bytes([data[16], data[17]]);
            if family != AF_INET as u16 {
                return None;
            }
            let router = Ipv4Addr::new(data[20], data[21], data[22], data[23]);
            return Some(RecvErr {
                origin,
                icmp_type,
                icmp_code,
                router: Some(IpAddr::V4(router)),
            });
        }
        if level == IPPROTO_IPV6 && kind == IPV6_RECVERR {
            let data = control.get(offset + CMSG_HEADER_LEN..offset + cmsg_len)?;
            if data.len() < IPV6_RECVERR_DATA_LEN {
                return None;
            }
            let origin = data[4];
            let icmp_type = data[5];
            let icmp_code = data[6];
            let family = u16::from_ne_bytes([data[16], data[17]]);
            if family != AF_INET6 as u16 {
                return None;
            }
            let mut octets = [0_u8; 16];
            octets.copy_from_slice(&data[24..40]);
            let router = Ipv6Addr::from(octets);
            return Some(RecvErr {
                origin,
                icmp_type,
                icmp_code,
                router: Some(IpAddr::V6(router)),
            });
        }
        let aligned = (cmsg_len + 7) & !7;
        if aligned == 0 {
            return None;
        }
        offset += aligned;
    }
    None
}

/// Extract `(identifier, sequence)` from the packet quoted by an ICMP/ICMPv6 error.
fn parse_quoted_echo(data: &[u8], is_v6: bool) -> Option<(u16, u16)> {
    let expected_type = if is_v6 {
        ICMPV6_ECHO_REQUEST
    } else {
        ICMP_ECHO_REQUEST
    };
    let start = if is_v6 {
        match data.first() {
            Some(first) if *first == ICMPV6_ECHO_REQUEST => 0,
            Some(first) if first >> 4 == 6 && data.len() >= 40 + ICMP_HEADER_LEN => 40,
            Some(_) => 0,
            None => return None,
        }
    } else {
        match data.first() {
            Some(first) if first >> 4 == 4 => {
                let header_len = usize::from(first & 0x0f) * 4;
                if header_len < 20 {
                    return None;
                }
                header_len
            }
            Some(_) => 0,
            None => return None,
        }
    };
    let header = data.get(start..start + ICMP_HEADER_LEN)?;
    if header[0] != expected_type || header[1] != 0 {
        return None;
    }
    let identifier = u16::from_be_bytes([header[4], header[5]]);
    let sequence = u16::from_be_bytes([header[6], header[7]]);
    Some((identifier, sequence))
}

/// Validate an echo reply against the socket identifier, sequence, and token.
fn parse_echo_reply(
    packet: &[u8],
    is_v6: bool,
    identifier: u16,
    sequence: u16,
    token: u64,
) -> bool {
    if packet.len() < MIN_PACKET_LEN {
        return false;
    }
    let expected_type = if is_v6 {
        ICMPV6_ECHO_REPLY
    } else {
        ICMP_ECHO_REPLY
    };
    if packet[0] != expected_type || packet[1] != 0 {
        return false;
    }
    if identifier != 0 && u16::from_be_bytes([packet[4], packet[5]]) != identifier {
        return false;
    }
    if u16::from_be_bytes([packet[6], packet[7]]) != sequence {
        return false;
    }
    if packet[8..12] != PAYLOAD_MAGIC {
        return false;
    }
    if u16::from_le_bytes([packet[12], packet[13]]) != sequence {
        return false;
    }
    let mut token_bytes = [0_u8; 8];
    token_bytes.copy_from_slice(&packet[14..22]);
    u64::from_le_bytes(token_bytes) == token
}

/// Build an ICMP/ICMPv6 echo request into `buf`, returning the packet byte length.
fn build_echo_request_into(
    buf: &mut [u8; MAX_PACKET_LEN],
    is_v6: bool,
    sequence: u16,
    token: u64,
    payload_len: u16,
) -> usize {
    let payload_len = usize::from(payload_len.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE));
    let total_len = ICMP_HEADER_LEN + payload_len;
    let packet = &mut buf[..total_len];
    packet.fill(0);
    packet[0] = if is_v6 {
        ICMPV6_ECHO_REQUEST
    } else {
        ICMP_ECHO_REQUEST
    };
    packet[1] = 0;
    // Bytes 4..6 carry the identifier on the wire; the kernel rewrites them.
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    packet[8..12].copy_from_slice(&PAYLOAD_MAGIC);
    packet[12..14].copy_from_slice(&sequence.to_le_bytes());
    packet[14..22].copy_from_slice(&token.to_le_bytes());
    if total_len > MIN_PACKET_LEN {
        for (i, byte) in packet[MIN_PACKET_LEN..].iter_mut().enumerate() {
            *byte = (i & 0xff) as u8;
        }
    }
    if !is_v6 {
        let checksum = internet_checksum(packet);
        packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    }
    total_len
}

/// Standard one's-complement Internet checksum.
fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum = 0_u32;
    let mut chunks = data.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
    }
    if let Some(byte) = chunks.remainder().first() {
        sum += u32::from(*byte) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo_reply(is_v6: bool, identifier: u16, sequence: u16, token: u64) -> [u8; MIN_PACKET_LEN] {
        let mut packet = [0_u8; MIN_PACKET_LEN];
        packet[0] = if is_v6 {
            ICMPV6_ECHO_REPLY
        } else {
            ICMP_ECHO_REPLY
        };
        packet[4..6].copy_from_slice(&identifier.to_be_bytes());
        packet[6..8].copy_from_slice(&sequence.to_be_bytes());
        packet[8..12].copy_from_slice(&PAYLOAD_MAGIC);
        packet[12..14].copy_from_slice(&sequence.to_le_bytes());
        packet[14..22].copy_from_slice(&token.to_le_bytes());
        packet
    }

    fn recverr_origin_code(origin: u8, icmp_type: u8, icmp_code: u8) -> Vec<u8> {
        let mut control = recverr_control(IPPROTO_IP, IP_RECVERR, icmp_type, AF_INET as u16);
        let data = &mut control[CMSG_HEADER_LEN..CMSG_HEADER_LEN + IP_RECVERR_DATA_LEN];
        data[4] = origin;
        data[6] = icmp_code;
        control
    }

    fn recverr_control(level: i32, kind: i32, icmp_type: u8, family: u16) -> Vec<u8> {
        let data_len = IP_RECVERR_DATA_LEN;
        let cmsg_len = CMSG_HEADER_LEN + data_len;
        let mut control = vec![0_u8; (cmsg_len + 7) & !7];
        control[0..8].copy_from_slice(&(cmsg_len as u64).to_ne_bytes());
        control[8..12].copy_from_slice(&level.to_ne_bytes());
        control[12..16].copy_from_slice(&kind.to_ne_bytes());
        let data = &mut control[CMSG_HEADER_LEN..CMSG_HEADER_LEN + data_len];
        data[0..4].copy_from_slice(&113_u32.to_le_bytes());
        data[4] = SO_EE_ORIGIN_ICMP;
        data[5] = icmp_type;
        data[6] = 0;
        data[16..18].copy_from_slice(&family.to_ne_bytes());
        data[20..24].copy_from_slice(&[172, 23, 64, 1]);
        control
    }

    fn recverr_v6_control(icmp_type: u8, icmp_code: u8, router: Ipv6Addr) -> Vec<u8> {
        let data_len = IPV6_RECVERR_DATA_LEN;
        let cmsg_len = CMSG_HEADER_LEN + data_len;
        let mut control = vec![0_u8; (cmsg_len + 7) & !7];
        control[0..8].copy_from_slice(&(cmsg_len as u64).to_ne_bytes());
        control[8..12].copy_from_slice(&IPPROTO_IPV6.to_ne_bytes());
        control[12..16].copy_from_slice(&IPV6_RECVERR.to_ne_bytes());
        let data = &mut control[CMSG_HEADER_LEN..CMSG_HEADER_LEN + data_len];
        data[0..4].copy_from_slice(&113_u32.to_le_bytes());
        data[4] = SO_EE_ORIGIN_ICMP6;
        data[5] = icmp_type;
        data[6] = icmp_code;
        data[16..18].copy_from_slice(&(AF_INET6 as u16).to_ne_bytes());
        data[24..40].copy_from_slice(&router.octets());
        control
    }

    #[test]
    fn echo_request_supports_v4_v6_and_variable_payload_sizes() {
        let mut buf = [0_u8; MAX_PACKET_LEN];
        let len = build_echo_request_into(&mut buf, false, 7, 0x1122_3344_5566_7788, 16);
        assert_eq!(len, 24);
        assert_eq!(buf[0], ICMP_ECHO_REQUEST);
        assert_eq!(internet_checksum(&buf[..len]), 0);
        assert_eq!(&buf[8..12], b"MTRG");
        assert_eq!(u16::from_le_bytes([buf[12], buf[13]]), 7);
        assert_eq!(
            u64::from_le_bytes(buf[14..22].try_into().expect("token")),
            0x1122_3344_5566_7788
        );

        let large_len = build_echo_request_into(&mut buf, false, 9, 0xaaaa_bbbb, 1472);
        assert_eq!(large_len, MAX_PACKET_LEN);
        assert_eq!(internet_checksum(&buf[..large_len]), 0);

        let v6_len = build_echo_request_into(&mut buf, true, 12, 0x5555, 64);
        assert_eq!(v6_len, ICMP_HEADER_LEN + 64);
        assert_eq!(buf[0], ICMPV6_ECHO_REQUEST);
    }

    #[test]
    fn echo_reply_validates_v4_and_v6_identifier_sequence_and_token() {
        for is_v6 in [false, true] {
            let packet = echo_reply(is_v6, 4242, 9, 0xdead_beef_cafe_f00d);
            assert!(parse_echo_reply(
                &packet,
                is_v6,
                4242,
                9,
                0xdead_beef_cafe_f00d
            ));
            assert!(!parse_echo_reply(
                &packet,
                !is_v6,
                4242,
                9,
                0xdead_beef_cafe_f00d
            ));
            assert!(!parse_echo_reply(
                &packet,
                is_v6,
                4243,
                9,
                0xdead_beef_cafe_f00d
            ));
            assert!(!parse_echo_reply(
                &packet,
                is_v6,
                4242,
                10,
                0xdead_beef_cafe_f00d
            ));
            assert!(!parse_echo_reply(
                &packet,
                is_v6,
                4242,
                9,
                0xdead_beef_cafe_f00e
            ));
            assert!(parse_echo_reply(
                &packet,
                is_v6,
                0,
                9,
                0xdead_beef_cafe_f00d
            ));

            for length in 0..MIN_PACKET_LEN {
                assert!(!parse_echo_reply(
                    &packet[..length],
                    is_v6,
                    4242,
                    9,
                    0xdead_beef_cafe_f00d
                ));
            }
        }
    }

    #[test]
    fn recverr_parses_v4_and_v6_routers_and_rejects_malformed_control() {
        let control = recverr_control(IPPROTO_IP, IP_RECVERR, ICMP_TIME_EXCEEDED, AF_INET as u16);
        let error = parse_recverr(&control).expect("valid control");
        assert_eq!(error.origin, SO_EE_ORIGIN_ICMP);
        assert_eq!(error.icmp_type, ICMP_TIME_EXCEEDED);
        assert_eq!(error.icmp_code, 0);
        assert_eq!(
            error.router,
            Some(IpAddr::V4(Ipv4Addr::new(172, 23, 64, 1)))
        );

        let v6_router: Ipv6Addr = "2001:db8::cafe".parse().expect("v6");
        let v6_ctrl = recverr_v6_control(ICMPV6_TIME_EXCEEDED, 0, v6_router);
        let v6_err = parse_recverr(&v6_ctrl).expect("valid v6 control");
        assert_eq!(v6_err.origin, SO_EE_ORIGIN_ICMP6);
        assert_eq!(v6_err.router, Some(IpAddr::V6(v6_router)));
        assert_eq!(recv_err_status(&v6_err), Some(ProbeStatus::TimeExceeded));

        let v6_unreach = parse_recverr(&recverr_v6_control(ICMPV6_DEST_UNREACH, 0, v6_router))
            .expect("valid v6 unreach");
        assert_eq!(recv_err_status(&v6_unreach), Some(ProbeStatus::Unreachable));

        assert_eq!(
            parse_recverr(&recverr_control(
                6,
                IP_RECVERR,
                ICMP_TIME_EXCEEDED,
                AF_INET as u16
            )),
            None
        );
        for length in 0..v6_ctrl.len() {
            let _ = parse_recverr(&v6_ctrl[..length]);
        }
    }

    #[test]
    fn recv_err_origin_and_time_exceeded_code_are_validated() {
        let icmp = parse_recverr(&recverr_origin_code(
            SO_EE_ORIGIN_ICMP,
            ICMP_TIME_EXCEEDED,
            0,
        ))
        .expect("valid ICMP origin");
        assert_eq!(recv_err_status(&icmp), Some(ProbeStatus::TimeExceeded));

        for origin in [0_u8, 1, 4, 255] {
            let error =
                parse_recverr(&recverr_origin_code(origin, ICMP_TIME_EXCEEDED, 0)).expect("parse");
            assert_eq!(recv_err_status(&error), None, "origin {origin}");
        }

        let bad_code = parse_recverr(&recverr_origin_code(
            SO_EE_ORIGIN_ICMP,
            ICMP_TIME_EXCEEDED,
            1,
        ))
        .expect("parse");
        assert_eq!(recv_err_status(&bad_code), None);
    }

    #[test]
    fn quoted_echo_handles_v4_and_v6_quotes() {
        let mut buf = [0_u8; MAX_PACKET_LEN];
        let len = build_echo_request_into(&mut buf, false, 11, 1, 16);
        assert_eq!(parse_quoted_echo(&buf[..len], false), Some((0, 11)));

        let mut prefixed = vec![0_u8; 20];
        prefixed[0] = 0x45;
        prefixed.extend_from_slice(&buf[..len]);
        assert_eq!(parse_quoted_echo(&prefixed, false), Some((0, 11)));

        let v6_len = build_echo_request_into(&mut buf, true, 22, 2, 16);
        assert_eq!(parse_quoted_echo(&buf[..v6_len], true), Some((0, 22)));
        let mut v6_prefixed = vec![0_u8; 40];
        v6_prefixed[0] = 0x60;
        v6_prefixed.extend_from_slice(&buf[..v6_len]);
        assert_eq!(parse_quoted_echo(&v6_prefixed, true), Some((0, 22)));

        assert_eq!(parse_quoted_echo(&[], false), None);
        assert_eq!(parse_quoted_echo(&[], true), None);
    }

    #[test]
    fn deterministic_fuzz_parsers_never_panic() {
        let mut state = 0x1234_5678_9abc_def0_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..10_000 {
            let len = (next() as usize) % 160;
            let mut bytes = vec![0_u8; len];
            for byte in &mut bytes {
                *byte = (next() >> 24) as u8;
            }
            let identifier = next() as u16;
            let sequence = next() as u16;
            let token = next();
            let _ = parse_echo_reply(&bytes, false, identifier, sequence, token);
            let _ = parse_echo_reply(&bytes, true, identifier, sequence, token);
            let _ = parse_recverr(&bytes);
            let _ = parse_quoted_echo(&bytes, false);
            let _ = parse_quoted_echo(&bytes, true);
            let _ = internet_checksum(&bytes);
        }
    }
}
