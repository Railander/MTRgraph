//! Linux unprivileged ICMP ping sockets (`SOCK_DGRAM`, `IPPROTO_ICMP`).
//!
//! # Safety justification
//!
//! This is one of the allowlisted OS-boundary modules from `PURPOSE.md` §9.
//! It opts into `unsafe` only to call the stable C socket ABI that `std` does
//! not expose: `socket`, `setsockopt`, `getsockname`, `sendto`, `recvmsg`, and
//! `poll`. Every call uses `#[repr(C)]` values that match the Linux ABI,
//! pointers to owned stack or heap buffers that outlive the call, and lengths
//! derived from those buffers. The file descriptor is owned by [`OwnedFd`],
//! which closes it exactly once. No raw sockets, capabilities, or elevation
//! are used. All received bytes are untrusted and are parsed with checked
//! slices; malformed packets are ignored.

#![allow(unsafe_code)]

use std::ffi::{c_int, c_short, c_ulong, c_void};
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use super::{Probe, ProbeOutcome, ProbeStatus};
use crate::util::u16_tenths;

const AF_INET: c_int = 2;
const SOCK_DGRAM: c_int = 2;
const SOCK_CLOEXEC: c_int = 0o2000000;
const IPPROTO_ICMP: c_int = 1;
const IPPROTO_IP: c_int = 0;
const IP_TTL: c_int = 2;
const IP_RECVERR: c_int = 11;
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
const SO_EE_ORIGIN_ICMP: u8 = 2;

const ICMP_HEADER_LEN: usize = 8;
const PAYLOAD_LEN: usize = 16;
const PACKET_LEN: usize = ICMP_HEADER_LEN + PAYLOAD_LEN;
const PAYLOAD_MAGIC: [u8; 4] = *b"MTRG";

const RECV_BUFFER_LEN: usize = 2048;
const CONTROL_BUFFER_LEN: usize = 512;
const CMSG_HEADER_LEN: usize = 16;
const SOCK_EXTENDED_ERR_LEN: usize = 16;
const IP_RECVERR_DATA_LEN: usize = SOCK_EXTENDED_ERR_LEN + 16;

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

/// One Linux ping-socket endpoint. Owns the file descriptor; dropping closes
/// it. One endpoint belongs to exactly one worker thread.
#[derive(Debug)]
pub struct LinuxProbe {
    fd: OwnedFd,
    identifier: u16,
    sequence: u16,
    token_state: u64,
    /// Most recent TTL programmed on the socket. Each worker owns one probe
    /// with a fixed TTL, so the steady state avoids a `setsockopt` per probe.
    last_ttl: Option<u8>,
}

/// Open one Linux ICMP endpoint.
pub fn open() -> io::Result<Box<dyn Probe>> {
    let fd = open_socket()?;
    let probe = LinuxProbe {
        fd,
        identifier: 0,
        sequence: 0,
        token_state: crate::platform::random_u64() | 1,
        last_ttl: None,
    };
    Ok(Box::new(probe))
}

fn open_socket() -> io::Result<OwnedFd> {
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

impl LinuxProbe {
    fn refresh_identifier(&mut self) {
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

    fn next_token(&mut self) -> u64 {
        // SplitMix64: deterministic from the OS-seeded state, cheap enough for
        // one call per probe, and never zero.
        self.token_state = self.token_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.token_state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (value ^ (value >> 31)) | 1
    }

    fn drain_queues(&self) {
        let mut buffer = [0_u8; RECV_BUFFER_LEN];
        let mut control = ControlBuf([0_u8; CONTROL_BUFFER_LEN]);
        let mut name = [0_u8; 16];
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

    /// One `recvmsg` into the supplied buffers. Returns the byte count, or a
    /// negative OS result after storing `errno` in `io::Error::last_os_error`.
    #[allow(clippy::too_many_arguments)]
    fn read_message(
        &self,
        buffer: &mut [u8],
        control: &mut [u8],
        name: &mut [u8; 16],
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

    fn take_error(&mut self, sequence: u16, sent_at: Instant) -> Option<ProbeOutcome> {
        let mut buffer = [0_u8; RECV_BUFFER_LEN];
        let mut control = ControlBuf([0_u8; CONTROL_BUFFER_LEN]);
        let mut name = [0_u8; 16];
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
            let Some((quoted_id, quoted_sequence)) = parse_quoted_echo(&buffer[..read]) else {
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
        target: Ipv4Addr,
        sequence: u16,
        token: u64,
        sent_at: Instant,
    ) -> Option<ProbeOutcome> {
        let mut buffer = [0_u8; RECV_BUFFER_LEN];
        let mut control = ControlBuf([0_u8; CONTROL_BUFFER_LEN]);
        let mut name = [0_u8; 16];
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
            if read > buffer.len() || (name_len as usize) < 8 {
                continue;
            }
            let Some(packet) = buffer.get(..read) else {
                continue;
            };
            if !parse_echo_reply(packet, self.identifier, sequence, token) {
                continue;
            }
            let source = sockaddr_address(&name);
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

impl Probe for LinuxProbe {
    fn probe(&mut self, target: Ipv4Addr, ttl: u8, timeout: Duration) -> ProbeOutcome {
        if ttl == 0 {
            return ProbeOutcome::timeout();
        }
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        let token = self.next_token();
        let packet = build_echo_request(sequence, token);

        let ttl_value = c_int::from(ttl);
        if self.last_ttl != Some(ttl) {
            // SAFETY: the socket is live, `ttl_value` is a valid `c_int`, and
            // the length equals its size.
            let result = unsafe {
                setsockopt(
                    self.fd.as_raw_fd(),
                    IPPROTO_IP,
                    IP_TTL,
                    (&ttl_value as *const c_int).cast::<c_void>(),
                    std::mem::size_of::<c_int>() as u32,
                )
            };
            if result != 0 {
                return ProbeOutcome::timeout();
            }
            self.last_ttl = Some(ttl);
        }

        self.drain_queues();
        let destination = SockAddrIn::new(target);
        let sent_at = Instant::now();
        // SAFETY: `packet` and `destination` are initialized stack values that
        // outlive the call; their lengths match the buffers passed to
        // `sendto`. The destination is an IPv4 sockaddr of the declared size.
        let sent = unsafe {
            sendto(
                self.fd.as_raw_fd(),
                packet.as_ptr().cast::<c_void>(),
                packet.len(),
                MSG_DONTWAIT,
                (&destination as *const SockAddrIn).cast::<c_void>(),
                std::mem::size_of::<SockAddrIn>() as u32,
            )
        };
        if sent < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(EINTR) {
                // A retry would send a second packet; treat it as a timeout.
                return ProbeOutcome::timeout();
            }
            // The kernel may have assigned the ping identifier even though the
            // send failed; refresh before matching the queued ICMP error.
            self.refresh_identifier();
            if let Some(outcome) = self.take_error(sequence, sent_at) {
                return outcome;
            }
            return ProbeOutcome::timeout();
        }

        // The kernel assigns the ping-socket identifier lazily on the first
        // send and keeps it for the socket's lifetime. Refresh only until it
        // is known; a failed send above still refreshes unconditionally.
        if self.identifier == 0 {
            self.refresh_identifier();
        }
        let deadline = sent_at.checked_add(timeout).unwrap_or(sent_at);

        for iteration in 0..256 {
            if let Some(outcome) = self.take_error(sequence, sent_at) {
                return outcome;
            }
            if let Some(outcome) = self.take_reply(target, sequence, token, sent_at) {
                return outcome;
            }
            if iteration > 0 {
                // The previous poll reported readiness, yet neither queue
                // yielded a matching packet (stale or spoofed data). Yield
                // before polling again so a noisy socket cannot spin the CPU.
                std::thread::yield_now();
            }

            let now = Instant::now();
            if now >= deadline {
                return ProbeOutcome::timeout();
            }
            let remaining = deadline.saturating_duration_since(now);
            let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as c_int;
            let mut poll_fd = PollFd {
                fd: self.fd.as_raw_fd(),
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

/// IPv4 address from a `sockaddr_in` byte buffer.
fn sockaddr_address(bytes: &[u8; 16]) -> Option<Ipv4Addr> {
    let family = u16::from_ne_bytes([bytes[0], bytes[1]]);
    if family != AF_INET as u16 {
        return None;
    }
    Some(Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]))
}

/// Parsed `IP_RECVERR` control data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecvErr {
    origin: u8,
    icmp_type: u8,
    icmp_code: u8,
    router: Option<Ipv4Addr>,
}

/// Classify a queued error only when its origin and type/code are trustworthy.
fn recv_err_status(error: &RecvErr) -> Option<ProbeStatus> {
    if error.origin != SO_EE_ORIGIN_ICMP {
        return None;
    }
    match error.icmp_type {
        ICMP_TIME_EXCEEDED if error.icmp_code == 0 => Some(ProbeStatus::TimeExceeded),
        ICMP_DEST_UNREACH | ICMP_PARAM_PROBLEM => Some(ProbeStatus::Unreachable),
        _ => None,
    }
}

/// Parse a control buffer for an `IPPROTO_IP`/`IP_RECVERR` message.
///
/// The accepted payload is exactly 16 bytes of `sock_extended_err` followed by
/// a 16-byte `sockaddr_in`; anything shorter, a non-AF_INET address, or an
/// unrelated cmsg is ignored.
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
                router: Some(router),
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

/// Extract `(identifier, sequence)` from the packet quoted by an ICMP error.
///
/// Linux ping sockets usually quote the ICMP header directly; some paths
/// prepend an IPv4 header. Both forms are recognized. The token is not part of
/// the quoted prefix, so the caller also validates the identifier and the
/// current sequence.
fn parse_quoted_echo(data: &[u8]) -> Option<(u16, u16)> {
    let start = match data.first() {
        Some(first) if first >> 4 == 4 => {
            let header_len = usize::from(first & 0x0f) * 4;
            if header_len < 20 {
                return None;
            }
            header_len
        }
        Some(_) => 0,
        None => return None,
    };
    let header = data.get(start..start + ICMP_HEADER_LEN)?;
    if header[0] != ICMP_ECHO_REQUEST || header[1] != 0 {
        return None;
    }
    let identifier = u16::from_be_bytes([header[4], header[5]]);
    let sequence = u16::from_be_bytes([header[6], header[7]]);
    Some((identifier, sequence))
}

/// Validate an echo reply against the socket identifier, sequence, and token.
fn parse_echo_reply(packet: &[u8], identifier: u16, sequence: u16, token: u64) -> bool {
    if packet.len() < PACKET_LEN {
        return false;
    }
    if packet[0] != ICMP_ECHO_REPLY || packet[1] != 0 {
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

/// Build a 24-byte ICMP echo request with magic, sequence, and token payload.
fn build_echo_request(sequence: u16, token: u64) -> [u8; PACKET_LEN] {
    let mut packet = [0_u8; PACKET_LEN];
    packet[0] = ICMP_ECHO_REQUEST;
    packet[1] = 0;
    // Bytes 4..6 carry the identifier on the wire; the kernel rewrites them.
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    packet[8..12].copy_from_slice(&PAYLOAD_MAGIC);
    packet[12..14].copy_from_slice(&sequence.to_le_bytes());
    packet[14..22].copy_from_slice(&token.to_le_bytes());
    let checksum = internet_checksum(&packet);
    packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    packet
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

    fn echo_reply(identifier: u16, sequence: u16, token: u64) -> [u8; PACKET_LEN] {
        let mut packet = [0_u8; PACKET_LEN];
        packet[0] = ICMP_ECHO_REPLY;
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
        data[0..4].copy_from_slice(&113_u32.to_le_bytes()); // EHOSTUNREACH
        data[4] = 2; // SO_EE_ORIGIN_ICMP
        data[5] = icmp_type;
        data[6] = 0;
        data[16..18].copy_from_slice(&family.to_ne_bytes());
        data[20..24].copy_from_slice(&[172, 23, 64, 1]);
        control
    }

    #[test]
    fn echo_request_has_a_valid_checksum_and_payload() {
        let packet = build_echo_request(7, 0x1122_3344_5566_7788);
        assert_eq!(packet[0], ICMP_ECHO_REQUEST);
        assert_eq!(internet_checksum(&packet), 0);
        assert_eq!(&packet[8..12], b"MTRG");
        assert_eq!(u16::from_le_bytes([packet[12], packet[13]]), 7);
        assert_eq!(
            u64::from_le_bytes(packet[14..22].try_into().expect("token")),
            0x1122_3344_5566_7788
        );
    }

    #[test]
    fn echo_reply_validates_identifier_sequence_and_token() {
        let packet = echo_reply(4242, 9, 0xdead_beef_cafe_f00d);
        assert!(parse_echo_reply(&packet, 4242, 9, 0xdead_beef_cafe_f00d));
        assert!(!parse_echo_reply(&packet, 4243, 9, 0xdead_beef_cafe_f00d));
        assert!(!parse_echo_reply(&packet, 4242, 10, 0xdead_beef_cafe_f00d));
        assert!(!parse_echo_reply(&packet, 4242, 9, 0xdead_beef_cafe_f00e));
        // An unknown kernel identifier (0) accepts any id but still checks the
        // sequence and token.
        assert!(parse_echo_reply(&packet, 0, 9, 0xdead_beef_cafe_f00d));

        let mut wrong_type = packet;
        wrong_type[0] = ICMP_ECHO_REQUEST;
        assert!(!parse_echo_reply(
            &wrong_type,
            4242,
            9,
            0xdead_beef_cafe_f00d
        ));
        let mut wrong_code = packet;
        wrong_code[1] = 1;
        assert!(!parse_echo_reply(
            &wrong_code,
            4242,
            9,
            0xdead_beef_cafe_f00d
        ));

        for length in 0..PACKET_LEN {
            assert!(!parse_echo_reply(
                &packet[..length],
                4242,
                9,
                0xdead_beef_cafe_f00d
            ));
        }
    }

    #[test]
    fn recverr_parses_router_and_rejects_malformed_control() {
        let control = recverr_control(IPPROTO_IP, IP_RECVERR, ICMP_TIME_EXCEEDED, AF_INET as u16);
        let error = parse_recverr(&control).expect("valid control");
        assert_eq!(error.origin, SO_EE_ORIGIN_ICMP);
        assert_eq!(error.icmp_type, ICMP_TIME_EXCEEDED);
        assert_eq!(error.icmp_code, 0);
        assert_eq!(error.router, Some(Ipv4Addr::new(172, 23, 64, 1)));

        assert_eq!(
            parse_recverr(&recverr_control(
                6,
                IP_RECVERR,
                ICMP_TIME_EXCEEDED,
                AF_INET as u16
            )),
            None
        );
        assert_eq!(
            parse_recverr(&recverr_control(
                IPPROTO_IP,
                12,
                ICMP_TIME_EXCEEDED,
                AF_INET as u16
            )),
            None
        );
        assert_eq!(
            parse_recverr(&recverr_control(
                IPPROTO_IP,
                IP_RECVERR,
                ICMP_TIME_EXCEEDED,
                10
            )),
            None
        );
        for length in 0..control.len() {
            let _ = parse_recverr(&control[..length]);
        }
        // A declared length larger than the buffer is rejected.
        let mut oversized = control.clone();
        oversized[0..8].copy_from_slice(&(999_u64).to_ne_bytes());
        assert_eq!(parse_recverr(&oversized), None);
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

        for origin in [0_u8, 1, 3, 4, 255] {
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

        let unreachable = parse_recverr(&recverr_origin_code(
            SO_EE_ORIGIN_ICMP,
            ICMP_DEST_UNREACH,
            1,
        ))
        .expect("parse");
        assert_eq!(
            recv_err_status(&unreachable),
            Some(ProbeStatus::Unreachable)
        );
    }

    #[test]
    fn quoted_echo_handles_icmp_only_and_ip_prefixed_quotes() {
        let mut request = build_echo_request(11, 1);
        request[0] = ICMP_ECHO_REQUEST;
        assert_eq!(parse_quoted_echo(&request), Some((0, 11)));

        let mut prefixed = vec![0_u8; 20];
        prefixed[0] = 0x45;
        prefixed.extend_from_slice(&request);
        assert_eq!(parse_quoted_echo(&prefixed), Some((0, 11)));

        assert_eq!(parse_quoted_echo(&[]), None);
        assert_eq!(parse_quoted_echo(&request[..7]), None);
        let mut wrong_type = request;
        wrong_type[0] = ICMP_ECHO_REPLY;
        assert_eq!(parse_quoted_echo(&wrong_type), None);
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
            let _ = parse_echo_reply(&bytes, identifier, sequence, token);
            let _ = parse_recverr(&bytes);
            let _ = parse_quoted_echo(&bytes);
            let _ = internet_checksum(&bytes);
        }
    }
}
