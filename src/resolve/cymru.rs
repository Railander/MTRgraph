//! Team Cymru DNS-TXT origin-ASN resolver (`origin.asn.cymru.com` /
//! `origin6.asn.cymru.com`) and public IP address filtering.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Maximum length of a Cymru DNS TXT query packet:
/// 12-byte header + 87-byte IPv6 QNAME wire form + 4-byte QTYPE/QCLASS = 103 B.
const MAX_QUERY_BYTES: usize = 128;

/// Whether `ip` is a globally routable IPv4 address worth querying for an ASN.
pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    if a == 0 || a == 10 || a == 127 || a >= 224 {
        return false; // this-network, RFC 1918, loopback, multicast/reserved
    }
    if a == 100 && (64..=127).contains(&b) {
        return false; // CGNAT RFC 6598
    }
    if a == 169 && b == 254 {
        return false; // link-local
    }
    if a == 172 && (16..=31).contains(&b) {
        return false; // RFC 1918
    }
    if a == 192 && ((b == 0 && (c == 0 || c == 2)) || b == 168) {
        return false; // RFC 1918, IETF protocol assignments, TEST-NET-1
    }
    if a == 192 && b == 88 && c == 99 {
        return false; // deprecated 6to4 relay anycast
    }
    if a == 198 && (b == 18 || b == 19) {
        return false; // benchmark RFC 2544
    }
    if a == 198 && b == 51 && c == 100 {
        return false; // TEST-NET-2
    }
    if a == 203 && b == 0 && c == 113 {
        return false; // TEST-NET-3
    }
    true
}

/// Whether `ip` is a globally routable IPv6 address worth querying for an ASN.
pub fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return false;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    // Link-local (fe80::/10) and ULA (fc00::/7).
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // Only global unicast (2000::/3).
    if (segs[0] & 0xe000) != 0x2000 {
        return false;
    }
    // Documentation: 2001:db8::/32 (RFC 3849) and 3fff::/20 (RFC 9637).
    if (segs[0] == 0x2001 && segs[1] == 0x0db8) || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0) {
        return false;
    }
    // Teredo (2001::/32), Benchmarking (2001:2::/48), ORCHID/ORCHIDv2 (2001:10::/28, 2001:20::/28).
    if segs[0] == 0x2001
        && (segs[1] == 0x0000
            || (segs[1] == 0x0002 && segs[2] == 0x0000)
            || (segs[1] & 0xfff0) == 0x0010
            || (segs[1] & 0xfff0) == 0x0020)
    {
        return false;
    }
    true
}

/// Whether `ip` is a globally routable IPv4 or IPv6 address.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

pub(super) fn make_worker() -> impl FnMut(IpAddr, &AtomicBool) -> Option<u32> {
    let mut servers = dns_servers();
    let mut refreshed_at = Instant::now();
    let mut sock_v4: Option<UdpSocket> = None;
    let mut sock_v6: Option<UdpSocket> = None;
    let mut rng_state = crate::platform::random_u64() | 1;

    move |address, stop| {
        if refreshed_at.elapsed() >= Duration::from_secs(60) {
            servers = dns_servers();
            refreshed_at = Instant::now();
        }
        query_cymru_asn(
            address,
            &servers,
            stop,
            &mut sock_v4,
            &mut sock_v6,
            &mut rng_state,
        )
    }
}

#[inline]
fn next_tx_id(state: &mut u64) -> u16 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) as u16).max(1)
}

fn dns_servers() -> Vec<SocketAddr> {
    let mut servers = Vec::with_capacity(6);
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("nameserver") {
                if let Some(token) = rest.split_whitespace().next() {
                    if let Ok(ip) = token.parse::<IpAddr>() {
                        let addr = SocketAddr::new(ip, 53);
                        if !servers.contains(&addr) {
                            servers.push(addr);
                            if servers.len() >= 3 {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    let fallbacks: [IpAddr; 4] = [
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
        IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888)),
    ];
    for fallback in fallbacks {
        let addr = SocketAddr::new(fallback, 53);
        if !servers.contains(&addr) {
            servers.push(addr);
        }
    }
    servers
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DnsTxtOutcome {
    Asn(u32),
    /// Authoritative negative answer (NXDOMAIN, NOERROR with no TXT, or unparseable TXT).
    NoRecord,
    /// Server returned an error RCODE (SERVFAIL, REFUSED, FORMERR) — fail over immediately.
    ServerError,
    /// Unmatched transaction ID or malformed datagram — keep listening for our reply.
    Mismatched,
}

fn query_cymru_asn(
    ip: IpAddr,
    servers: &[SocketAddr],
    stop: &AtomicBool,
    sock_v4: &mut Option<UdpSocket>,
    sock_v6: &mut Option<UdpSocket>,
    rng_state: &mut u64,
) -> Option<u32> {
    let mut query = [0_u8; MAX_QUERY_BYTES];
    let query_len = encode_cymru_query(ip, 1, &mut query)?;
    let mut buf = [0_u8; 512];

    for &server in servers {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        let socket = match server {
            SocketAddr::V4(_) => {
                if sock_v4.is_none() {
                    if let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
                        let _ = s.set_write_timeout(Some(Duration::from_millis(1000)));
                        *sock_v4 = Some(s);
                    }
                }
                match sock_v4.as_ref() {
                    Some(s) => s,
                    None => continue,
                }
            }
            SocketAddr::V6(_) => {
                if sock_v6.is_none() {
                    if let Ok(s) = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)) {
                        let _ = s.set_write_timeout(Some(Duration::from_millis(1000)));
                        *sock_v6 = Some(s);
                    }
                }
                match sock_v6.as_ref() {
                    Some(s) => s,
                    None => continue,
                }
            }
        };

        let tx_id = next_tx_id(rng_state);
        query[0..2].copy_from_slice(&tx_id.to_be_bytes());
        if socket.send_to(&query[..query_len], server).is_err() {
            continue;
        }

        let deadline = Instant::now() + Duration::from_millis(1500);
        for _ in 0..8 {
            if stop.load(Ordering::SeqCst) {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = socket.set_read_timeout(Some(remaining));
            let Ok((len, from)) = socket.recv_from(&mut buf) else {
                break;
            };
            if from != server {
                continue;
            }
            match parse_dns_txt_outcome(&buf[..len], tx_id) {
                DnsTxtOutcome::Asn(asn) => return Some(asn),
                DnsTxtOutcome::NoRecord => return None,
                DnsTxtOutcome::ServerError => break,
                DnsTxtOutcome::Mismatched => continue,
            }
        }
    }
    None
}

/// Encode the complete DNS TXT query for `ip` into `out`, returning its length.
pub(super) fn encode_cymru_query(ip: IpAddr, tx_id: u16, out: &mut [u8]) -> Option<usize> {
    if out.len() < 16 {
        return None;
    }
    let mut pos = 0_usize;
    let header: [u8; 12] = [
        (tx_id >> 8) as u8,
        tx_id as u8,
        0x01,
        0x00, // standard query, RD=1
        0x00,
        0x01, // QDCOUNT=1
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
        0x00,
    ];
    out[..12].copy_from_slice(&header);
    pos += 12;

    let mut push_label = |label: &[u8]| -> Option<()> {
        if label.is_empty() || label.len() > 63 || pos + 1 + label.len() > out.len() {
            return None;
        }
        out[pos] = label.len() as u8;
        pos += 1;
        out[pos..pos + label.len()].copy_from_slice(label);
        pos += label.len();
        Some(())
    };

    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let mut dec = [0_u8; 3];
            for &octet in octets.iter().rev() {
                let len = format_u8_decimal(octet, &mut dec);
                push_label(&dec[..len])?;
            }
            push_label(b"origin")?;
            push_label(b"asn")?;
            push_label(b"cymru")?;
            push_label(b"com")?;
        }
        IpAddr::V6(v6) => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            for &byte in v6.octets().iter().rev() {
                push_label(&[HEX[(byte & 0x0f) as usize]])?;
                push_label(&[HEX[(byte >> 4) as usize]])?;
            }
            push_label(b"origin6")?;
            push_label(b"asn")?;
            push_label(b"cymru")?;
            push_label(b"com")?;
        }
    }

    if pos + 5 > out.len() {
        return None;
    }
    out[pos] = 0; // root label
    out[pos + 1..pos + 3].copy_from_slice(&16_u16.to_be_bytes()); // QTYPE = TXT
    out[pos + 3..pos + 5].copy_from_slice(&1_u16.to_be_bytes()); // QCLASS = IN
    Some(pos + 5)
}

fn format_u8_decimal(value: u8, buf: &mut [u8; 3]) -> usize {
    if value >= 100 {
        buf[0] = b'0' + (value / 100);
        buf[1] = b'0' + ((value / 10) % 10);
        buf[2] = b'0' + (value % 10);
        3
    } else if value >= 10 {
        buf[0] = b'0' + (value / 10);
        buf[1] = b'0' + (value % 10);
        2
    } else {
        buf[0] = b'0' + value;
        1
    }
}

fn skip_dns_name(packet: &[u8], mut offset: usize) -> Option<usize> {
    let mut jumps = 0_u8;
    loop {
        let len = *packet.get(offset)?;
        if len == 0 {
            return Some(offset + 1);
        }
        if (len & 0xC0) == 0xC0 {
            packet.get(offset + 1)?;
            return Some(offset + 2);
        }
        if (len & 0xC0) != 0 {
            return None;
        }
        offset = offset.checked_add(1 + usize::from(len))?;
        if offset > packet.len() {
            return None;
        }
        jumps += 1;
        if jumps > 64 {
            return None;
        }
    }
}

pub(super) fn parse_dns_txt_outcome(packet: &[u8], expected_tx_id: u16) -> DnsTxtOutcome {
    if packet.len() < 12 {
        return DnsTxtOutcome::Mismatched;
    }
    let tx_id = u16::from_be_bytes([packet[0], packet[1]]);
    if tx_id != expected_tx_id {
        return DnsTxtOutcome::Mismatched;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) == 0 {
        return DnsTxtOutcome::Mismatched; // not a response
    }
    let rcode = flags & 0x000F;
    if rcode == 3 {
        return DnsTxtOutcome::NoRecord; // NXDOMAIN
    }
    if rcode != 0 {
        return DnsTxtOutcome::ServerError; // SERVFAIL / REFUSED / FORMERR
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    let ancount = u16::from_be_bytes([packet[6], packet[7]]);
    let mut offset = 12_usize;
    for _ in 0..qdcount {
        let Some(next) = skip_dns_name(packet, offset).and_then(|n| n.checked_add(4)) else {
            return DnsTxtOutcome::Mismatched;
        };
        if next > packet.len() {
            return DnsTxtOutcome::Mismatched;
        }
        offset = next;
    }
    for _ in 0..ancount {
        let Some(next) = skip_dns_name(packet, offset) else {
            return DnsTxtOutcome::Mismatched;
        };
        offset = next;
        let Some(header_end) = offset.checked_add(10) else {
            return DnsTxtOutcome::Mismatched;
        };
        let Some(header) = packet.get(offset..header_end) else {
            return DnsTxtOutcome::Mismatched;
        };
        let rtype = u16::from_be_bytes([header[0], header[1]]);
        let rclass = u16::from_be_bytes([header[2], header[3]]);
        let rdlen = usize::from(u16::from_be_bytes([header[8], header[9]]));
        offset = header_end;
        let Some(rdata_end) = offset.checked_add(rdlen) else {
            return DnsTxtOutcome::Mismatched;
        };
        let Some(rdata) = packet.get(offset..rdata_end) else {
            return DnsTxtOutcome::Mismatched;
        };
        offset = rdata_end;
        if rtype == 16 && rclass == 1 && !rdata.is_empty() {
            // Assemble up to 64 prefix bytes into a stack buffer (ASN is always
            // the first `|`-delimited field) — zero heap allocation.
            let mut prefix = [0_u8; 64];
            let mut prefix_len = 0_usize;
            let mut pos = 0_usize;
            while pos < rdata.len() {
                let seg_len = usize::from(rdata[pos]);
                pos += 1;
                let Some(seg_end) = pos.checked_add(seg_len) else {
                    return DnsTxtOutcome::Mismatched;
                };
                let Some(seg) = rdata.get(pos..seg_end) else {
                    return DnsTxtOutcome::Mismatched;
                };
                pos = seg_end;
                let copy = seg.len().min(prefix.len() - prefix_len);
                prefix[prefix_len..prefix_len + copy].copy_from_slice(&seg[..copy]);
                prefix_len += copy;
            }
            if prefix_len > 0 {
                return match parse_cymru_asn_bytes(&prefix[..prefix_len]) {
                    Some(asn) => DnsTxtOutcome::Asn(asn),
                    None => DnsTxtOutcome::NoRecord,
                };
            }
        }
    }
    DnsTxtOutcome::NoRecord
}

pub(super) fn parse_cymru_asn_bytes(bytes: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(bytes).ok()?;
    parse_cymru_asn(text)
}

pub(super) fn parse_cymru_asn(txt: &str) -> Option<u32> {
    let first_field = txt.split('|').next()?.trim();
    let token = first_field.split_whitespace().next()?;
    let digits = token
        .strip_prefix("AS")
        .or_else(|| token.strip_prefix("as"))
        .unwrap_or(token);
    let asn = digits.parse::<u32>().ok()?;
    (asn > 0).then_some(asn)
}
