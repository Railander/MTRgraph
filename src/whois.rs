//! Zero-dependency, bounded WHOIS lookup client (RFC 3912, TCP port 43).
//!
//! Queries `whois.iana.org` for an IP address and follows at most one validated
//! `refer:` hostname (for example `whois.arin.net`, `whois.ripe.net`,
//! `whois.lacnic.net`, `whois.apnic.net`, `whois.afrinic.net`, or
//! `whois.registro.br`). Every read is bounded in bytes, lines, and time, and
//! every returned character is stripped of terminal/bidi control characters.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::cli::validate_target;
use crate::history::is_disallowed_target_char;

const IANA_WHOIS: &str = "whois.iana.org";
const WHOIS_PORT: u16 = 43;
const WHOIS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_WHOIS_BYTES: usize = 64 * 1024;
const MAX_WHOIS_LINES: usize = 400;
const MAX_LINE_CHARS: usize = 200;
const WHOIS_STACK_BYTES: usize = 512 * 1024;

/// Completed WHOIS response for one IP address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhoisResult {
    /// Queried IP address.
    pub ip: IpAddr,
    /// Server that produced the displayed response.
    pub server: String,
    /// Sanitized response lines, or an error message when `is_error` is true.
    pub lines: Vec<String>,
    /// Whether the lookup failed.
    pub is_error: bool,
}

/// Spawn one detached background WHOIS lookup and return a receiver for its
/// single result. The UI polls `try_recv` so the event loop never blocks.
pub fn spawn_lookup(ip: IpAddr) -> Receiver<WhoisResult> {
    let (tx, rx) = mpsc::channel();
    let worker_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("mtrg-whois".to_string())
        .stack_size(WHOIS_STACK_BYTES)
        .spawn(move || {
            let result = lookup_blocking(ip);
            let _ = worker_tx.send(result);
        });
    if let Err(err) = spawned {
        let _ = tx.send(WhoisResult {
            ip,
            server: IANA_WHOIS.to_string(),
            lines: vec![format!("WHOIS thread failed: {err}")],
            is_error: true,
        });
    }
    rx
}

/// Synchronously query IANA WHOIS and follow at most one validated referral.
pub fn lookup_blocking(ip: IpAddr) -> WhoisResult {
    let query = ip.to_string();
    let deadline = Instant::now() + WHOIS_TIMEOUT;
    let first = match query_server(IANA_WHOIS, &query, deadline) {
        Ok(raw) => raw,
        Err(err) => {
            return WhoisResult {
                ip,
                server: IANA_WHOIS.to_string(),
                lines: vec![format!("WHOIS lookup failed ({IANA_WHOIS}): {err}")],
                is_error: true,
            };
        }
    };

    if let Some(referral) = parse_referral(&first) {
        if let Ok(referred_raw) = query_server(&referral, &query, deadline) {
            let lines = sanitize_response(&referred_raw);
            if !lines.is_empty() {
                return WhoisResult {
                    ip,
                    server: referral,
                    lines,
                    is_error: false,
                };
            }
        }
    }

    let lines = sanitize_response(&first);
    WhoisResult {
        ip,
        server: IANA_WHOIS.to_string(),
        lines: if lines.is_empty() {
            vec!["(empty WHOIS response)".to_string()]
        } else {
            lines
        },
        is_error: false,
    }
}

fn query_server(server: &str, query: &str, deadline: Instant) -> io::Result<String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
    }
    let addrs: Vec<SocketAddr> = (server, WHOIS_PORT).to_socket_addrs()?.collect();
    let mut last_err = None;
    let mut stream = None;
    for addr in addrs {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
        }
        match TcpStream::connect_timeout(&addr, rem.min(Duration::from_secs(3))) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }
    let mut stream = stream.ok_or_else(|| {
        last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no server address"))
    })?;
    let rem = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(200));
    let _ = stream.set_read_timeout(Some(rem));
    let _ = stream.set_write_timeout(Some(rem));

    let request = format!("{query}\r\n");
    stream.write_all(request.as_bytes())?;
    let mut buf = Vec::with_capacity(4096);
    (&mut stream)
        .take(MAX_WHOIS_BYTES as u64)
        .read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Extract a safe referral hostname from a WHOIS response (`refer:` or
/// `Registrar WHOIS Server:` line). Rejects IPs, empty strings, and invalid
/// hostnames so a hostile response cannot steer connections to local/arbitrary IPs.
pub fn parse_referral(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("refer:")
            .or_else(|| trimmed.strip_prefix("whois:"))
            .or_else(|| trimmed.strip_prefix("ReferralServer:"));
        let Some(rest) = rest else {
            continue;
        };
        let mut candidate = rest.trim();
        if let Some(stripped) = candidate.strip_prefix("whois://") {
            candidate = stripped;
        } else if let Some(stripped) = candidate.strip_prefix("rwhois://") {
            // Skip rwhois (port 4321) — stick to standard port 43 WHOIS servers.
            let _ = stripped;
            continue;
        }
        if let Some((host, _port)) = candidate.split_once(':') {
            candidate = host;
        }
        let host = candidate.trim().trim_end_matches('/');
        if host.is_empty() || host.parse::<IpAddr>().is_ok() || !host.contains('.') {
            continue;
        }
        if host.eq_ignore_ascii_case(IANA_WHOIS) {
            continue;
        }
        if validate_target(host).is_ok() {
            return Some(host.to_string());
        }
    }
    None
}

/// Sanitize a WHOIS text payload for safe rendering: strip control/bidi
/// characters, collapse runs of blank lines, and cap line count and width.
pub fn sanitize_response(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut prev_blank = true;
    for raw_line in raw.lines() {
        if out.len() >= MAX_WHOIS_LINES {
            break;
        }
        let mut cleaned = String::with_capacity(raw_line.len().min(MAX_LINE_CHARS));
        for ch in raw_line.chars() {
            if ch == '\t' {
                cleaned.push_str("  ");
                continue;
            }
            if is_disallowed_target_char(ch) {
                continue;
            }
            if cleaned.chars().count() >= MAX_LINE_CHARS {
                break;
            }
            cleaned.push(ch);
        }
        let trimmed = cleaned.trim_end();
        if trimmed.is_empty() {
            if !prev_blank {
                out.push(String::new());
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;
        out.push(trimmed.to_string());
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_referral_extracts_valid_whois_host_and_rejects_ips() {
        let iana = "% IANA WHOIS server\nrefer:        whois.arin.net\ninetnum: 8.0.0.0/8\n";
        assert_eq!(parse_referral(iana), Some("whois.arin.net".to_string()));

        let with_scheme = "ReferralServer: whois://whois.lacnic.net:43\n";
        assert_eq!(
            parse_referral(with_scheme),
            Some("whois.lacnic.net".to_string())
        );

        assert_eq!(parse_referral("refer: 127.0.0.1\n"), None);
        assert_eq!(parse_referral("refer: ::1\n"), None);
        assert_eq!(parse_referral("refer: localhost\n"), None);
        assert_eq!(parse_referral("refer: whois.iana.org\n"), None);
        assert_eq!(parse_referral("refer: bad host;rm\n"), None);
    }

    #[test]
    fn sanitize_response_strips_controls_and_caps_lines() {
        let raw = "\n\n% header\x1b[31m\n\tNetName:\tTEST\u{202E}\n\n\nOrg: Example\n\n";
        let lines = sanitize_response(raw);
        assert_eq!(
            lines,
            vec!["% header[31m", "  NetName:  TEST", "", "Org: Example"]
        );

        let huge = "line\n".repeat(MAX_WHOIS_LINES + 50);
        assert_eq!(sanitize_response(&huge).len(), MAX_WHOIS_LINES);
    }
}
