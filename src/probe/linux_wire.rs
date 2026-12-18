//! Safe ICMP/ICMPv6 packet encoding and untrusted reply / `IP_RECVERR` parsing
//! for the Linux ping-socket transport.
//!
//! Extracted from `src/probe/linux.rs` so all untrusted wire-byte parsing
//! compiles under `#![deny(unsafe_code)]`.

use std::ffi::c_int;
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::ProbeStatus;
use crate::config::{MAX_PACKET_SIZE, MIN_PACKET_SIZE};

pub(super) const AF_INET: c_int = 2;
pub(super) const AF_INET6: c_int = 10;
pub(super) const IPPROTO_IP: c_int = 0;
pub(super) const IPPROTO_IPV6: c_int = 41;
pub(super) const IP_RECVERR: c_int = 11;
pub(super) const IPV6_RECVERR: c_int = 25;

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

pub(super) const ICMP_HEADER_LEN: usize = 8;
pub(super) const MIN_PAYLOAD_LEN: usize = MIN_PACKET_SIZE as usize;
pub(super) const MAX_PAYLOAD_LEN: usize = MAX_PACKET_SIZE as usize;
pub(super) const MIN_PACKET_LEN: usize = ICMP_HEADER_LEN + MIN_PAYLOAD_LEN;
pub(super) const MAX_PACKET_LEN: usize = ICMP_HEADER_LEN + MAX_PAYLOAD_LEN;
const PAYLOAD_MAGIC: [u8; 4] = *b"MTRG";

pub(super) const NAME_BUFFER_LEN: usize = 28;

// Portable Linux `struct cmsghdr` layout: `cmsg_len: usize`, `cmsg_level: i32`,
// `cmsg_type: i32` (16 bytes on 64-bit, 12 bytes on 32-bit; aligned to
// `size_of::<usize>()`).
const USIZE_BYTES: usize = size_of::<usize>();
const CMSG_HEADER_LEN: usize = USIZE_BYTES + 8;
const SOCK_EXTENDED_ERR_LEN: usize = 16;
const IP_RECVERR_DATA_LEN: usize = SOCK_EXTENDED_ERR_LEN + 16;
const IPV6_RECVERR_DATA_LEN: usize = SOCK_EXTENDED_ERR_LEN + 28;

/// IPv4 or IPv6 address from a `sockaddr_in` / `sockaddr_in6` byte buffer.
pub(super) fn sockaddr_address(bytes: &[u8; NAME_BUFFER_LEN], len: usize) -> Option<IpAddr> {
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
pub(super) struct RecvErr {
    pub(super) origin: u8,
    pub(super) icmp_type: u8,
    pub(super) icmp_code: u8,
    pub(super) router: Option<IpAddr>,
}

/// Classify a queued error only when its origin and type/code are trustworthy.
pub(super) fn recv_err_status(error: &RecvErr) -> Option<ProbeStatus> {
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
pub(super) fn parse_recverr(control: &[u8]) -> Option<RecvErr> {
    let align_mask = USIZE_BYTES - 1;
    let mut offset = 0;
    while offset + CMSG_HEADER_LEN <= control.len() {
        let cmsg_len = usize::from_ne_bytes(control[offset..offset + USIZE_BYTES].try_into().ok()?);
        if cmsg_len < CMSG_HEADER_LEN || cmsg_len > control.len() - offset {
            return None;
        }
        let level_off = offset + USIZE_BYTES;
        let level = i32::from_ne_bytes([
            control[level_off],
            control[level_off + 1],
            control[level_off + 2],
            control[level_off + 3],
        ]);
        let kind = i32::from_ne_bytes([
            control[level_off + 4],
            control[level_off + 5],
            control[level_off + 6],
            control[level_off + 7],
        ]);
        if level == IPPROTO_IP && kind == IP_RECVERR {
            let data = control.get(offset + CMSG_HEADER_LEN..offset + cmsg_len)?;
            if data.len() < IP_RECVERR_DATA_LEN {
                return None;
            }
            let family = u16::from_ne_bytes([data[16], data[17]]);
            if family != AF_INET as u16 {
                return None;
            }
            let router = Ipv4Addr::new(data[20], data[21], data[22], data[23]);
            return Some(RecvErr {
                origin: data[4],
                icmp_type: data[5],
                icmp_code: data[6],
                router: Some(IpAddr::V4(router)),
            });
        }
        if level == IPPROTO_IPV6 && kind == IPV6_RECVERR {
            let data = control.get(offset + CMSG_HEADER_LEN..offset + cmsg_len)?;
            if data.len() < IPV6_RECVERR_DATA_LEN {
                return None;
            }
            let family = u16::from_ne_bytes([data[16], data[17]]);
            if family != AF_INET6 as u16 {
                return None;
            }
            let mut octets = [0_u8; 16];
            octets.copy_from_slice(&data[24..40]);
            return Some(RecvErr {
                origin: data[4],
                icmp_type: data[5],
                icmp_code: data[6],
                router: Some(IpAddr::V6(Ipv6Addr::from(octets))),
            });
        }
        let aligned = cmsg_len.checked_add(align_mask)? & !align_mask;
        if aligned == 0 {
            return None;
        }
        offset = offset.checked_add(aligned)?;
    }
    None
}

/// Extract `(identifier, sequence)` from the packet quoted by an ICMP/ICMPv6 error.
pub(super) fn parse_quoted_echo(data: &[u8], is_v6: bool) -> Option<(u16, u16)> {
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
pub(super) fn parse_echo_reply(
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

/// Initialize the reusable echo request buffer once with static magic + padding.
pub(super) fn init_echo_buffer() -> Box<[u8; MAX_PACKET_LEN]> {
    let mut buf = Box::new([0_u8; MAX_PACKET_LEN]);
    buf[8..12].copy_from_slice(&PAYLOAD_MAGIC);
    for (i, byte) in buf[MIN_PACKET_LEN..].iter_mut().enumerate() {
        *byte = (i & 0xff) as u8;
    }
    buf
}

/// Update header/sequence/token fields of a pre-initialized echo buffer in place.
pub(super) fn write_echo_request(
    buf: &mut [u8; MAX_PACKET_LEN],
    is_v6: bool,
    sequence: u16,
    token: u64,
    payload_len: u16,
) -> usize {
    let payload_len = usize::from(payload_len.clamp(MIN_PACKET_SIZE, MAX_PACKET_SIZE));
    let total_len = ICMP_HEADER_LEN + payload_len;
    let packet = &mut buf[..total_len];
    packet[0] = if is_v6 {
        ICMPV6_ECHO_REQUEST
    } else {
        ICMP_ECHO_REQUEST
    };
    packet[1] = 0;
    packet[2] = 0;
    packet[3] = 0;
    packet[4] = 0;
    packet[5] = 0;
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    packet[8..12].copy_from_slice(&PAYLOAD_MAGIC);
    packet[12..14].copy_from_slice(&sequence.to_le_bytes());
    packet[14..22].copy_from_slice(&token.to_le_bytes());
    packet[22] = 0;
    packet[23] = 0;
    if !is_v6 {
        let checksum = internet_checksum(packet);
        packet[2..4].copy_from_slice(&checksum.to_be_bytes());
    }
    total_len
}

/// Standard one's-complement Internet checksum.
pub(super) fn internet_checksum(data: &[u8]) -> u16 {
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
        let align_mask = USIZE_BYTES - 1;
        let mut control = vec![0_u8; (cmsg_len + align_mask) & !align_mask];
        control[0..USIZE_BYTES].copy_from_slice(&cmsg_len.to_ne_bytes());
        control[USIZE_BYTES..USIZE_BYTES + 4].copy_from_slice(&level.to_ne_bytes());
        control[USIZE_BYTES + 4..USIZE_BYTES + 8].copy_from_slice(&kind.to_ne_bytes());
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
        let align_mask = USIZE_BYTES - 1;
        let mut control = vec![0_u8; (cmsg_len + align_mask) & !align_mask];
        control[0..USIZE_BYTES].copy_from_slice(&cmsg_len.to_ne_bytes());
        control[USIZE_BYTES..USIZE_BYTES + 4].copy_from_slice(&IPPROTO_IPV6.to_ne_bytes());
        control[USIZE_BYTES + 4..USIZE_BYTES + 8].copy_from_slice(&IPV6_RECVERR.to_ne_bytes());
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
        let mut buf = init_echo_buffer();
        let len = write_echo_request(&mut buf, false, 7, 0x1122_3344_5566_7788, 16);
        assert_eq!(len, 24);
        assert_eq!(buf[0], ICMP_ECHO_REQUEST);
        assert_eq!(internet_checksum(&buf[..len]), 0);
        assert_eq!(&buf[8..12], b"MTRG");
        assert_eq!(u16::from_le_bytes([buf[12], buf[13]]), 7);
        assert_eq!(
            u64::from_le_bytes(buf[14..22].try_into().expect("token")),
            0x1122_3344_5566_7788
        );

        let large_len = write_echo_request(&mut buf, false, 9, 0xaaaa_bbbb, 1472);
        assert_eq!(large_len, MAX_PACKET_LEN);
        assert_eq!(internet_checksum(&buf[..large_len]), 0);

        let v6_len = write_echo_request(&mut buf, true, 12, 0x5555, 64);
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
        let mut buf = init_echo_buffer();
        let len = write_echo_request(&mut buf, false, 11, 1, 16);
        assert_eq!(parse_quoted_echo(&buf[..len], false), Some((0, 11)));

        let mut prefixed = vec![0_u8; 20];
        prefixed[0] = 0x45;
        prefixed.extend_from_slice(&buf[..len]);
        assert_eq!(parse_quoted_echo(&prefixed, false), Some((0, 11)));

        let v6_len = write_echo_request(&mut buf, true, 22, 2, 16);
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
