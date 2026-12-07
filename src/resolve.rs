//! Target resolution and the reverse-DNS boundary.
//!
//! Forward resolution runs on a helper thread so a slow resolver never stalls
//! the engine. The last known address is retained through failures (and
//! re-checked periodically); reverse DNS runs on a second, best-effort thread
//! with a bounded request queue and cache. The target resolver has a
//! cooperative stop signal; a lookup already blocked inside the OS resolver
//! can outlive shutdown, but the loop itself does not.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::config::{DNS_RETRY_INTERVAL_MS, IpVersion, MAX_TARGET_LEN};
use crate::util::lock_recover;

/// Stack size for PTR/ASN cache workers (small request/response work).
const RESOLVER_WORKER_STACK_BYTES: usize = 256 * 1024;

/// Stack size for a thread that may call the operating-system resolver.
const OS_RESOLVER_STACK_BYTES: usize = 512 * 1024;

/// Capacity of the reverse-DNS request queue.
pub const PTR_QUEUE_CAPACITY: usize = 64;

/// Capacity of the reverse-DNS cache.
pub const PTR_CACHE_CAPACITY: usize = 1024;

/// Resolve `target` to one IP address matching `ip_version` within `timeout`.
///
/// IP literals return immediately when compatible with `ip_version`. Hostnames
/// are resolved on a named helper thread so the caller never blocks past
/// `timeout`.
pub fn resolve_ip(target: &str, ip_version: IpVersion, timeout: Duration) -> io::Result<IpAddr> {
    if target.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target must not be empty",
        ));
    }
    if let Ok(address) = target.parse::<IpAddr>() {
        return match (ip_version, address) {
            (IpVersion::V4, IpAddr::V6(_)) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPv6 address cannot be used in IPv4-only mode",
            )),
            (IpVersion::V6, IpAddr::V4(_)) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPv4 address cannot be used in IPv6-only mode",
            )),
            _ => Ok(address),
        };
    }

    let (sender, receiver) = mpsc::channel();
    let name = target.to_string();
    std::thread::Builder::new()
        .name("mtrg-resolve".to_string())
        .stack_size(OS_RESOLVER_STACK_BYTES)
        .spawn(move || {
            let result = resolve_blocking(&name, ip_version);
            let _ = sender.send(result);
        })?;

    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "DNS resolution timed out",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(
            "DNS resolution thread terminated without a result",
        )),
    }
}

/// Resolve `target` to one IPv4 address within `timeout`.
pub fn resolve_ipv4(target: &str, timeout: Duration) -> io::Result<Ipv4Addr> {
    match resolve_ip(target, IpVersion::V4, timeout)? {
        IpAddr::V4(v4) => Ok(v4),
        IpAddr::V6(_) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "target has no IPv4 address",
        )),
    }
}

/// Check whether the local OS routing table has a route to `ip` without sending
/// any packets (UDP `connect` only performs route/source selection in the kernel).
fn has_local_route(ip: IpAddr) -> bool {
    let bind_addr: SocketAddr = match ip {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let Ok(socket) = UdpSocket::bind(bind_addr) else {
        return false;
    };
    socket.connect(SocketAddr::new(ip, 80)).is_ok()
}

fn select_address(candidates: &[IpAddr], ip_version: IpVersion) -> io::Result<IpAddr> {
    match ip_version {
        IpVersion::V4 => candidates
            .iter()
            .copied()
            .find(IpAddr::is_ipv4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "target has no IPv4 address")),
        IpVersion::V6 => candidates
            .iter()
            .copied()
            .find(IpAddr::is_ipv6)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "target has no IPv6 address")),
        IpVersion::Auto => {
            if let Some(&addr) = candidates.iter().find(|&&ip| has_local_route(ip)) {
                return Ok(addr);
            }
            if let Some(&v4) = candidates.iter().find(|ip| ip.is_ipv4()) {
                return Ok(v4);
            }
            candidates
                .first()
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "target has no IP address"))
        }
    }
}

fn resolve_blocking(target: &str, ip_version: IpVersion) -> io::Result<IpAddr> {
    if let Ok(address) = target.parse::<IpAddr>() {
        return match (ip_version, address) {
            (IpVersion::V4, IpAddr::V6(_)) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPv6 address cannot be used in IPv4-only mode",
            )),
            (IpVersion::V6, IpAddr::V4(_)) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "IPv4 address cannot be used in IPv6-only mode",
            )),
            _ => Ok(address),
        };
    }
    let addresses: Vec<IpAddr> = (target, 0_u16)
        .to_socket_addrs()?
        .map(|addr| addr.ip())
        .collect();
    select_address(&addresses, ip_version)
}

/// Encode `IpVersion` into a compact `u8` for lock-free atomic sharing.
pub const fn encode_ip_version(version: IpVersion) -> u8 {
    match version {
        IpVersion::Auto => 0,
        IpVersion::V4 => 4,
        IpVersion::V6 => 6,
    }
}

/// Decode `IpVersion` from its atomic `u8` representation.
pub const fn decode_ip_version(raw: u8) -> IpVersion {
    match raw {
        4 => IpVersion::V4,
        6 => IpVersion::V6,
        _ => IpVersion::Auto,
    }
}

/// Cooperative stop + wake signal for one target-resolution thread.
#[derive(Debug, Default)]
pub struct ResolverStop {
    state: Mutex<(bool, u64)>,
    condvar: Condvar,
}

impl ResolverStop {
    /// Create a running state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Request shutdown and wake a sleeping resolver.
    pub fn stop(&self) {
        {
            let mut state = lock_recover(&self.state);
            state.0 = true;
            state.1 = state.1.wrapping_add(1);
        }
        self.condvar.notify_all();
    }

    /// Wake a sleeping resolver immediately without stopping it.
    pub fn wake(&self) {
        {
            let mut state = lock_recover(&self.state);
            state.1 = state.1.wrapping_add(1);
        }
        self.condvar.notify_all();
    }

    /// Whether shutdown has been requested.
    pub fn is_stopped(&self) -> bool {
        lock_recover(&self.state).0
    }

    fn wake_seq(&self) -> u64 {
        lock_recover(&self.state).1
    }

    fn wait(&self, timeout: Duration) -> bool {
        let start_seq = self.wake_seq();
        let state = lock_recover(&self.state);
        let (state, _) = self
            .condvar
            .wait_timeout_while(state, timeout, |state| !state.0 && state.1 == start_seq)
            .unwrap_or_else(PoisonError::into_inner);
        state.0
    }
}

/// Shared state written by the target-resolution thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetResolution {
    /// Most recent successfully resolved address.
    pub address: Option<IpAddr>,
    /// Most recent failure, kept even when a previous address is still usable.
    pub error: Option<String>,
    /// Number of resolution attempts completed.
    pub attempts: u64,
}

/// Start the target-resolution thread.
pub fn start_target_resolver(
    target: String,
    ip_version: Arc<AtomicU8>,
    state: Arc<Mutex<TargetResolution>>,
    generation: Arc<AtomicU64>,
    stop: Arc<ResolverStop>,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("mtrg-target-dns".to_string())
        .stack_size(OS_RESOLVER_STACK_BYTES)
        .spawn(move || target_resolver_loop(target, ip_version, state, generation, stop))?;
    Ok(())
}

fn publish_resolution(
    state: &Mutex<TargetResolution>,
    generation: &AtomicU64,
    target: &str,
    result: io::Result<IpAddr>,
) -> bool {
    let changed = {
        let mut shared = lock_recover(state);
        shared.attempts = shared.attempts.saturating_add(1);
        let previous_address = shared.address;
        let previous_error = shared.error.clone();
        match result {
            Ok(address) => {
                shared.address = Some(address);
                shared.error = None;
            }
            Err(error) => {
                shared.error = Some(format!("cannot resolve {target}: {error}"));
            }
        }
        previous_address != shared.address || previous_error != shared.error
    };
    if changed {
        generation.fetch_add(1, Ordering::SeqCst);
    }
    changed
}

fn target_resolver_loop(
    target: String,
    ip_version: Arc<AtomicU8>,
    state: Arc<Mutex<TargetResolution>>,
    generation: Arc<AtomicU64>,
    stop: Arc<ResolverStop>,
) {
    let mut delay_ms = 1000_u64;
    while !stop.is_stopped() {
        let version = decode_ip_version(ip_version.load(Ordering::Relaxed));
        let result = resolve_blocking(&target, version);
        if stop.is_stopped() {
            break;
        }
        publish_resolution(&state, &generation, &target, result);
        let succeeded = {
            let shared = lock_recover(&state);
            shared.error.is_none()
        };
        let sleep_ms = if succeeded {
            delay_ms = 1000;
            DNS_RETRY_INTERVAL_MS
        } else {
            let current = delay_ms;
            delay_ms = delay_ms.saturating_mul(2).min(DNS_RETRY_INTERVAL_MS);
            current
        };
        if stop.wait(Duration::from_millis(sleep_ms)) {
            break;
        }
    }
}

/// One reverse-DNS cache entry.
enum PtrEntry {
    /// A lookup is queued or running.
    Pending,
    /// A name was resolved.
    Ready(String),
    /// The lookup failed or returned nothing; retry after the DNS interval.
    Failed(Instant),
}

/// Reverse-DNS cache and worker.
///
/// Construction with `enabled = true` starts one detached worker. Requests are
/// queued with `try_send`, so a slow resolver can never block a caller or grow
/// memory; the cache is capped at [`PTR_CACHE_CAPACITY`]. Failed lookups are
/// retried after [`DNS_RETRY_INTERVAL_MS`] instead of hiding a hop name for
/// the whole session.
pub struct PtrResolver {
    enabled: bool,
    cache: Arc<Mutex<HashMap<IpAddr, PtrEntry>>>,
    sender: Mutex<Option<SyncSender<IpAddr>>>,
    stop: Arc<AtomicBool>,
}

impl PtrResolver {
    /// Create a resolver; `enabled` is false when `--no-rdns` was given.
    pub fn new(enabled: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        if !enabled {
            return Self {
                enabled: false,
                cache: Arc::new(Mutex::new(HashMap::new())),
                sender: Mutex::new(None),
                stop,
            };
        }
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let (sender, receiver) = mpsc::sync_channel::<IpAddr>(PTR_QUEUE_CAPACITY);
        let worker_cache = Arc::clone(&cache);
        let worker_stop = Arc::clone(&stop);
        let spawned = std::thread::Builder::new()
            .name("mtrg-rdns".to_string())
            .stack_size(RESOLVER_WORKER_STACK_BYTES)
            .spawn(move || ptr_worker(receiver, worker_cache, worker_stop));
        match spawned {
            Ok(_handle) => Self {
                enabled: true,
                cache,
                sender: Mutex::new(Some(sender)),
                stop,
            },
            Err(_) => Self {
                enabled: false,
                cache,
                sender: Mutex::new(None),
                stop,
            },
        }
    }

    /// Stop accepting new lookups and signal the background worker to exit
    /// without draining remaining queued addresses.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        lock_recover(&self.sender).take();
    }

    /// Whether lookups are enabled.
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Queue a lookup unless the address is already cached or queued.
    ///
    /// A full queue drops the request; it will be retried on a later route
    /// change or tick, and monitoring is never blocked.
    pub fn request(&self, address: IpAddr) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        let sender = {
            let guard = lock_recover(&self.sender);
            let Some(sender) = guard.as_ref() else {
                return;
            };
            sender.clone()
        };
        {
            let mut cache = lock_recover(&self.cache);
            let retry_after = Duration::from_millis(DNS_RETRY_INTERVAL_MS);
            match cache.get(&address) {
                Some(PtrEntry::Ready(_) | PtrEntry::Pending) => return,
                Some(PtrEntry::Failed(at)) if at.elapsed() < retry_after => return,
                _ => {}
            }
            if !cache.contains_key(&address) && cache.len() >= PTR_CACHE_CAPACITY {
                if let Some(key) = cache.keys().next().copied() {
                    cache.remove(&key);
                }
            }
            // Mark pending so repeated ticks do not flood the queue.
            cache.insert(address, PtrEntry::Pending);
        }
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = sender.try_send(address)
        {
            let mut cache = lock_recover(&self.cache);
            cache.remove(&address);
        }
    }

    /// Best-effort PTR result; `None` while pending, failed, or disabled.
    pub fn lookup(&self, address: IpAddr) -> Option<String> {
        let cache = lock_recover(&self.cache);
        match cache.get(&address) {
            Some(PtrEntry::Ready(name)) => Some(name.clone()),
            _ => None,
        }
    }
}

impl Drop for PtrResolver {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Default for PtrResolver {
    fn default() -> Self {
        Self::new(true)
    }
}

impl std::fmt::Debug for PtrResolver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PtrResolver")
            .field("enabled", &self.enabled)
            .field("cached", &lock_recover(&self.cache).len())
            .finish()
    }
}

fn ptr_worker(
    receiver: mpsc::Receiver<IpAddr>,
    cache: Arc<Mutex<HashMap<IpAddr, PtrEntry>>>,
    stop: Arc<AtomicBool>,
) {
    while let Ok(address) = receiver.recv() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let name = crate::platform::reverse_dns(address).and_then(|name| sanitize_name(&name));
        let entry = match name {
            Some(name) => PtrEntry::Ready(name),
            None => PtrEntry::Failed(Instant::now()),
        };
        let mut cache = lock_recover(&cache);
        if !cache.contains_key(&address) && cache.len() >= PTR_CACHE_CAPACITY {
            if let Some(key) = cache.keys().next().copied() {
                cache.remove(&key);
            }
        }
        cache.insert(address, entry);
    }
}

fn sanitize_name(name: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(name.len().min(128));
    for ch in name.chars() {
        if crate::history::is_disallowed_target_char(ch) {
            continue;
        }
        if cleaned.len() + ch.len_utf8() > 128 {
            break;
        }
        cleaned.push(ch);
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TARGET_LEN || trimmed.parse::<IpAddr>().is_ok() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Capacity of the ASN lookup request queue.
pub const ASN_QUEUE_CAPACITY: usize = 64;

/// Capacity of the ASN cache.
pub const ASN_CACHE_CAPACITY: usize = 1024;

#[derive(Clone, Debug)]
enum AsnEntry {
    Pending,
    Ready(u32),
    Failed(Instant),
}

/// Best-effort background ASN cache and worker using Team Cymru DNS TXT
/// (`<rev-ip>.origin.asn.cymru.com`) over standard UDP DNS.
///
/// Only globally routable IPv4 addresses are queried; private, loopback,
/// link-local, CGNAT, and RFC 5737 documentation addresses are skipped.
pub struct AsnResolver {
    enabled: bool,
    cache: Arc<Mutex<HashMap<IpAddr, AsnEntry>>>,
    sender: Mutex<Option<SyncSender<IpAddr>>>,
    stop: Arc<AtomicBool>,
}

impl AsnResolver {
    /// Create a resolver; `enabled = false` skips spawning a background thread.
    pub fn new(enabled: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        if !enabled {
            return Self {
                enabled: false,
                cache: Arc::new(Mutex::new(HashMap::new())),
                sender: Mutex::new(None),
                stop,
            };
        }
        let cache = Arc::new(Mutex::new(HashMap::new()));
        let (sender, receiver) = mpsc::sync_channel::<IpAddr>(ASN_QUEUE_CAPACITY);
        let worker_cache = Arc::clone(&cache);
        let worker_stop = Arc::clone(&stop);
        let spawned = std::thread::Builder::new()
            .name("mtrg-asn".to_string())
            .stack_size(RESOLVER_WORKER_STACK_BYTES)
            .spawn(move || asn_worker(receiver, worker_cache, worker_stop));
        match spawned {
            Ok(_handle) => Self {
                enabled: true,
                cache,
                sender: Mutex::new(Some(sender)),
                stop,
            },
            Err(_) => Self {
                enabled: false,
                cache,
                sender: Mutex::new(None),
                stop,
            },
        }
    }

    /// Stop accepting new lookups and signal the background worker to exit
    /// without draining remaining queued addresses.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        lock_recover(&self.sender).take();
    }

    /// Queue an ASN lookup unless the address is non-public, cached, or queued.
    pub fn request(&self, address: IpAddr) {
        if !is_public_ip(address) || self.stop.load(Ordering::Relaxed) {
            return;
        }
        let sender = {
            let guard = lock_recover(&self.sender);
            let Some(sender) = guard.as_ref() else {
                return;
            };
            sender.clone()
        };
        {
            let mut cache = lock_recover(&self.cache);
            let retry_after = Duration::from_millis(DNS_RETRY_INTERVAL_MS);
            match cache.get(&address) {
                Some(AsnEntry::Ready(_) | AsnEntry::Pending) => return,
                Some(AsnEntry::Failed(at)) if at.elapsed() < retry_after => return,
                _ => {}
            }
            if !cache.contains_key(&address) && cache.len() >= ASN_CACHE_CAPACITY {
                if let Some(key) = cache.keys().next().copied() {
                    cache.remove(&key);
                }
            }
            cache.insert(address, AsnEntry::Pending);
        }
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = sender.try_send(address)
        {
            let mut cache = lock_recover(&self.cache);
            cache.remove(&address);
        }
    }

    /// Best-effort cached ASN; `None` while pending, failed, non-public, or disabled.
    pub fn lookup(&self, address: IpAddr) -> Option<u32> {
        let cache = lock_recover(&self.cache);
        match cache.get(&address) {
            Some(AsnEntry::Ready(asn)) => Some(*asn),
            _ => None,
        }
    }

    /// Pre-populate a static ASN entry (used by deterministic demo mode).
    pub fn insert_static(&self, address: IpAddr, asn: u32) {
        let mut cache = lock_recover(&self.cache);
        if cache.len() < ASN_CACHE_CAPACITY {
            cache.insert(address, AsnEntry::Ready(asn));
        }
    }
}

impl Drop for AsnResolver {
    fn drop(&mut self) {
        self.stop();
    }
}

impl std::fmt::Debug for AsnResolver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AsnResolver")
            .field("enabled", &self.enabled)
            .field("cached", &lock_recover(&self.cache).len())
            .finish()
    }
}

/// Whether `ip` is a globally routable IPv4 address worth querying for an ASN.
///
/// Team Cymru only publishes origin data for routed address space, so private,
/// carrier-grade-NAT, loopback, link-local, documentation, benchmark, multicast,
/// reserved, and deprecated relay ranges are skipped entirely. This filter is
/// only used for the optional ASN lookup; monitoring still probes every hop,
/// including private ones.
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
        // RFC 1918, IETF protocol assignments (192.0.0.0/24), and TEST-NET-1
        // (192.0.2.0/24). The two global anycast exceptions in 192.0.0.0/24
        // are not worth a special case for a best-effort display column.
        return false;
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
    let segs = ip.segments();
    if (segs[0] & 0xffc0) == 0xfe80 || (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    (segs[0] & 0xe000) == 0x2000
}

/// Whether `ip` is a globally routable IPv4 or IPv6 address.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn asn_worker(
    receiver: mpsc::Receiver<IpAddr>,
    cache: Arc<Mutex<HashMap<IpAddr, AsnEntry>>>,
    stop: Arc<AtomicBool>,
) {
    let mut servers = dns_servers();
    let mut refreshed_at = Instant::now();
    while let Ok(address) = receiver.recv() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if refreshed_at.elapsed() >= Duration::from_secs(60) {
            servers = dns_servers();
            refreshed_at = Instant::now();
        }
        let entry = match query_cymru_asn(address, &servers, &stop) {
            Some(asn) => AsnEntry::Ready(asn),
            None => AsnEntry::Failed(Instant::now()),
        };
        let mut cache = lock_recover(&cache);
        if !cache.contains_key(&address) && cache.len() >= ASN_CACHE_CAPACITY {
            if let Some(key) = cache.keys().next().copied() {
                cache.remove(&key);
            }
        }
        cache.insert(address, entry);
    }
}

fn dns_servers() -> Vec<SocketAddr> {
    let mut servers = Vec::with_capacity(4);
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in content.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("nameserver") {
                if let Some(token) = rest.split_whitespace().next() {
                    if let Ok(ip) = token.parse::<Ipv4Addr>() {
                        servers.push(SocketAddr::new(IpAddr::V4(ip), 53));
                        if servers.len() >= 2 {
                            break;
                        }
                    }
                }
            }
        }
    }
    for fallback in [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)] {
        let addr = SocketAddr::new(IpAddr::V4(fallback), 53);
        if !servers.contains(&addr) {
            servers.push(addr);
        }
    }
    servers
}

enum DnsTxtOutcome {
    Txt(String),
    /// Authoritative negative answer (NXDOMAIN or NOERROR with no TXT record).
    NoRecord,
    /// Unmatched transaction ID, malformed packet, or server error (SERVFAIL).
    Invalid,
}

fn cymru_qname(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            format!("{d}.{c}.{b}.{a}.origin.asn.cymru.com")
        }
        IpAddr::V6(v6) => {
            let mut out = String::with_capacity(88);
            for &byte in v6.octets().iter().rev() {
                let lo = byte & 0x0f;
                let hi = byte >> 4;
                let hex = |n: u8| -> char {
                    if n < 10 {
                        (b'0' + n) as char
                    } else {
                        (b'a' + (n - 10)) as char
                    }
                };
                out.push(hex(lo));
                out.push('.');
                out.push(hex(hi));
                out.push('.');
            }
            out.push_str("origin6.asn.cymru.com");
            out
        }
    }
}

fn query_cymru_asn(ip: IpAddr, servers: &[SocketAddr], stop: &AtomicBool) -> Option<u32> {
    let qname = cymru_qname(ip);
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    let _ = socket.set_write_timeout(Some(Duration::from_millis(1000)));
    let mut buf = [0_u8; 512];
    for &server in servers {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        let tx_id = (crate::platform::random_u64() as u16).max(1);
        let query = build_dns_txt_query(&qname, tx_id)?;
        if socket.send_to(&query, server).is_err() {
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
                DnsTxtOutcome::Txt(txt) => {
                    if let Some(asn) = parse_cymru_asn(&txt) {
                        return Some(asn);
                    }
                    return None;
                }
                DnsTxtOutcome::NoRecord => return None,
                DnsTxtOutcome::Invalid => continue,
            }
        }
    }
    None
}

fn build_dns_txt_query(qname: &str, tx_id: u16) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(qname.len() + 18);
    out.extend_from_slice(&tx_id.to_be_bytes());
    out.extend_from_slice(&0x0100_u16.to_be_bytes()); // standard query, RD=1
    out.extend_from_slice(&1_u16.to_be_bytes()); // QDCOUNT=1
    out.extend_from_slice(&0_u16.to_be_bytes()); // ANCOUNT
    out.extend_from_slice(&0_u16.to_be_bytes()); // NSCOUNT
    out.extend_from_slice(&0_u16.to_be_bytes()); // ARCOUNT
    for label in qname.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0); // root label
    out.extend_from_slice(&16_u16.to_be_bytes()); // QTYPE = TXT
    out.extend_from_slice(&1_u16.to_be_bytes()); // QCLASS = IN
    Some(out)
}

fn skip_dns_name(packet: &[u8], mut offset: usize) -> Option<usize> {
    let mut jumps = 0_u8;
    loop {
        let len = *packet.get(offset)?;
        if len == 0 {
            return Some(offset + 1);
        }
        if (len & 0xC0) == 0xC0 {
            // Compression pointer: 2 bytes terminate this name at `offset + 2`.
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

fn parse_dns_txt_outcome(packet: &[u8], expected_tx_id: u16) -> DnsTxtOutcome {
    if packet.len() < 12 {
        return DnsTxtOutcome::Invalid;
    }
    let tx_id = u16::from_be_bytes([packet[0], packet[1]]);
    if tx_id != expected_tx_id {
        return DnsTxtOutcome::Invalid;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) == 0 {
        return DnsTxtOutcome::Invalid; // not a response
    }
    let rcode = flags & 0x000F;
    if rcode == 3 {
        return DnsTxtOutcome::NoRecord; // NXDOMAIN
    }
    if rcode != 0 {
        return DnsTxtOutcome::Invalid; // SERVFAIL / REFUSED / etc.
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    let ancount = u16::from_be_bytes([packet[6], packet[7]]);
    let mut offset = 12_usize;
    for _ in 0..qdcount {
        let Some(next) = skip_dns_name(packet, offset) else {
            return DnsTxtOutcome::Invalid;
        };
        let Some(next) = next.checked_add(4) else {
            return DnsTxtOutcome::Invalid;
        };
        if next > packet.len() {
            return DnsTxtOutcome::Invalid;
        }
        offset = next;
    }
    for _ in 0..ancount {
        let Some(next) = skip_dns_name(packet, offset) else {
            return DnsTxtOutcome::Invalid;
        };
        offset = next;
        let Some(header_end) = offset.checked_add(10) else {
            return DnsTxtOutcome::Invalid;
        };
        let Some(header) = packet.get(offset..header_end) else {
            return DnsTxtOutcome::Invalid;
        };
        let rtype = u16::from_be_bytes([header[0], header[1]]);
        let rdlen = usize::from(u16::from_be_bytes([header[8], header[9]]));
        offset = header_end;
        let Some(rdata_end) = offset.checked_add(rdlen) else {
            return DnsTxtOutcome::Invalid;
        };
        let Some(rdata) = packet.get(offset..rdata_end) else {
            return DnsTxtOutcome::Invalid;
        };
        offset = rdata_end;
        if rtype == 16 && !rdata.is_empty() {
            let mut pos = 0_usize;
            let mut text = String::new();
            while pos < rdata.len() {
                let seg_len = usize::from(rdata[pos]);
                pos += 1;
                let Some(seg_end) = pos.checked_add(seg_len) else {
                    return DnsTxtOutcome::Invalid;
                };
                let Some(seg) = rdata.get(pos..seg_end) else {
                    return DnsTxtOutcome::Invalid;
                };
                pos = seg_end;
                text.push_str(&String::from_utf8_lossy(seg));
            }
            if !text.is_empty() {
                return DnsTxtOutcome::Txt(text);
            }
        }
    }
    DnsTxtOutcome::NoRecord
}

#[cfg(test)]
fn parse_dns_txt_response(packet: &[u8], expected_tx_id: u16) -> Option<String> {
    match parse_dns_txt_outcome(packet, expected_tx_id) {
        DnsTxtOutcome::Txt(txt) => Some(txt),
        DnsTxtOutcome::NoRecord | DnsTxtOutcome::Invalid => None,
    }
}

fn parse_cymru_asn(txt: &str) -> Option<u32> {
    let first_field = txt.split('|').next()?.trim();
    let token = first_field.split_whitespace().next()?;
    let digits = token
        .strip_prefix("AS")
        .or_else(|| token.strip_prefix("as"))
        .unwrap_or(token);
    let asn = digits.parse::<u32>().ok()?;
    (asn > 0).then_some(asn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_and_ipv6_literals_resolve_without_a_thread() {
        let v4 = resolve_ipv4("192.0.2.7", Duration::from_secs(1)).expect("literal");
        assert_eq!(v4, Ipv4Addr::new(192, 0, 2, 7));

        let v6 = resolve_ip("2001:db8::7", IpVersion::Auto, Duration::from_secs(1)).expect("v6");
        assert_eq!(v6, IpAddr::V6("2001:db8::7".parse().expect("v6")));
        assert!(resolve_ip("2001:db8::7", IpVersion::V4, Duration::from_secs(1)).is_err());
        assert!(resolve_ip("192.0.2.7", IpVersion::V6, Duration::from_secs(1)).is_err());
    }

    #[test]
    fn cymru_ipv6_qname_reverses_all_32_nibbles() {
        let ip: IpAddr = "2001:4860:4860::8888".parse().expect("v6");
        assert_eq!(
            cymru_qname(ip),
            "8.8.8.8.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.6.8.4.0.6.8.4.1.0.0.2.origin6.asn.cymru.com"
        );
        assert!(is_public_ipv6("2001:4860:4860::8888".parse().expect("v6")));
        assert!(!is_public_ipv6("2001:db8::1".parse().expect("v6")));
        assert!(!is_public_ipv6("fe80::1".parse().expect("v6")));
        assert!(!is_public_ipv6("fd00::1".parse().expect("v6")));
        assert!(!is_public_ipv6("::1".parse().expect("v6")));
    }

    #[test]
    fn empty_target_is_rejected() {
        let error = resolve_ipv4("", Duration::from_secs(1)).expect_err("empty");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn disabled_ptr_resolver_never_looks_up() {
        let resolver = PtrResolver::new(false);
        assert!(!resolver.enabled());
        resolver.request(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
        assert_eq!(
            resolver.lookup(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))),
            None
        );
    }

    #[test]
    fn ptr_cache_is_bounded_and_requests_are_idempotent() {
        let resolver = PtrResolver::new(true);
        assert!(resolver.enabled());
        for value in 0..(PTR_CACHE_CAPACITY * 2) {
            let address = Ipv4Addr::new(
                10,
                (value / 65_536) as u8,
                (value / 256 % 256) as u8,
                (value % 256) as u8,
            );
            resolver.request(IpAddr::V4(address));
        }
        let cache_len = lock_recover(&resolver.cache).len();
        assert!(cache_len <= PTR_CACHE_CAPACITY);
        // The lookup path is safe whether the worker is still running or the
        // platform returned a name or not.
        let _ = resolver.lookup(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn sanitize_name_strips_controls_and_bounds_length() {
        assert_eq!(
            sanitize_name("host.example\n").as_deref(),
            Some("host.example")
        );
        assert_eq!(sanitize_name("\u{7}\u{1b}"), None);
        assert_eq!(
            sanitize_name(&"a".repeat(300)).map(|name| name.len()),
            Some(128)
        );
        assert_eq!(sanitize_name("   "), None);
    }

    #[test]
    fn resolution_updates_bump_generation_only_on_visible_changes() {
        let state = Mutex::new(TargetResolution::default());
        let generation = AtomicU64::new(7);
        let address = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));
        let failed = || io::Error::new(io::ErrorKind::NotFound, "no such host");

        assert!(publish_resolution(
            &state,
            &generation,
            "example.com",
            Ok(address)
        ));
        assert_eq!(generation.load(Ordering::SeqCst), 8);
        {
            let shared = lock_recover(&state);
            assert_eq!(shared.address, Some(address));
            assert_eq!(shared.error, None);
            assert_eq!(shared.attempts, 1);
        }

        // The periodic refresh of an unchanged address must not wake the UI.
        assert!(!publish_resolution(
            &state,
            &generation,
            "example.com",
            Ok(address)
        ));
        assert_eq!(generation.load(Ordering::SeqCst), 8);
        assert_eq!(lock_recover(&state).attempts, 2);

        // A first (or changed) failure is visible even with a retained address.
        assert!(publish_resolution(
            &state,
            &generation,
            "example.com",
            Err(failed())
        ));
        assert_eq!(generation.load(Ordering::SeqCst), 9);
        {
            let shared = lock_recover(&state);
            assert_eq!(shared.address, Some(address));
            assert_eq!(
                shared.error.as_deref(),
                Some("cannot resolve example.com: no such host")
            );
            assert_eq!(shared.attempts, 3);
        }

        // Repeating the same error does not redraw the UI.
        assert!(!publish_resolution(
            &state,
            &generation,
            "example.com",
            Err(failed())
        ));
        assert_eq!(generation.load(Ordering::SeqCst), 9);
        assert_eq!(lock_recover(&state).attempts, 4);

        // A different error text is a new visible state.
        assert!(publish_resolution(
            &state,
            &generation,
            "example.com",
            Err(io::Error::new(io::ErrorKind::TimedOut, "lookup timed out"))
        ));
        assert_eq!(generation.load(Ordering::SeqCst), 10);

        // Recovery clears the error and wakes the UI once.
        assert!(publish_resolution(
            &state,
            &generation,
            "example.com",
            Ok(address)
        ));
        assert_eq!(generation.load(Ordering::SeqCst), 11);
        let shared = lock_recover(&state);
        assert_eq!(shared.address, Some(address));
        assert_eq!(shared.error, None);
        assert_eq!(shared.attempts, 6);
    }

    #[test]
    fn target_resolver_publishes_an_ipv4_literal() {
        let state = Arc::new(Mutex::new(TargetResolution::default()));
        let generation = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(ResolverStop::new());
        let ip_version = Arc::new(AtomicU8::new(encode_ip_version(IpVersion::Auto)));
        start_target_resolver(
            "192.0.2.9".to_string(),
            ip_version,
            Arc::clone(&state),
            Arc::clone(&generation),
            Arc::clone(&stop),
        )
        .expect("spawn");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let is_resolved = lock_recover(&state).address.is_some();
            if is_resolved && generation.load(Ordering::SeqCst) > 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the resolver thread never published the literal"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.stop();
        let shared = lock_recover(&state);
        assert_eq!(
            shared.address,
            Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)))
        );
        assert_eq!(shared.error, None);
        drop(shared);
        assert_eq!(generation.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn resolver_stop_wakes_a_sleeping_loop() {
        let stop = Arc::new(ResolverStop::new());
        let (sender, receiver) = mpsc::channel();
        let worker_stop = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            let _ = sender.send(worker_stop.wait(Duration::from_secs(60)));
        });
        std::thread::sleep(Duration::from_millis(10));
        assert!(!stop.is_stopped());
        stop.stop();
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(2)),
            Ok(true),
            "the condvar did not wake the resolver sleeper"
        );
        worker.join().expect("resolver stop worker");
        assert!(stop.is_stopped());
    }

    #[test]
    fn public_ipv4_filter_skips_private_and_doc_ranges() {
        for private in [
            Ipv4Addr::new(0, 0, 0, 0),
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 127, 255, 255),
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 1, 1),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(172, 31, 255, 255),
            Ipv4Addr::new(192, 0, 0, 1),
            Ipv4Addr::new(192, 0, 2, 1),
            Ipv4Addr::new(192, 88, 99, 1),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::new(198, 19, 255, 255),
            Ipv4Addr::new(198, 51, 100, 9),
            Ipv4Addr::new(203, 0, 113, 12),
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::new(239, 255, 255, 255),
            Ipv4Addr::new(255, 255, 255, 255),
        ] {
            assert!(!is_public_ipv4(private), "{private} must skip ASN");
        }
        for public in [
            Ipv4Addr::new(1, 1, 1, 1),
            Ipv4Addr::new(8, 8, 8, 8),
            Ipv4Addr::new(172, 32, 0, 1),
            Ipv4Addr::new(192, 0, 1, 1),
            Ipv4Addr::new(198, 20, 0, 1),
        ] {
            assert!(is_public_ipv4(public), "{public} must keep ASN lookups");
        }
    }

    #[test]
    fn private_responders_are_never_queued_for_asn() {
        let resolver = AsnResolver::new(true);
        for private in [
            Ipv4Addr::new(10, 1, 2, 3),
            Ipv4Addr::new(172, 20, 0, 1),
            Ipv4Addr::new(192, 168, 1, 1),
        ] {
            resolver.request(IpAddr::V4(private));
        }
        assert!(
            lock_recover(&resolver.cache).is_empty(),
            "private addresses must not reach the ASN cache or worker"
        );
    }

    #[test]
    fn dns_txt_query_and_response_parser_handle_valid_and_malformed_packets() {
        let query = build_dns_txt_query("8.8.8.8.origin.asn.cymru.com", 0x1234).expect("query");
        assert_eq!(&query[..2], &[0x12, 0x34]);

        // Synthetic valid DNS response with one compressed TXT answer.
        let txt = b"15169 | 8.8.8.0/24 | US | arin | 2023-12-28";
        let mut resp = query.clone();
        resp[2] = 0x81; // QR=1, RD=1
        resp[3] = 0x80; // RA=1, NOERROR
        resp[7] = 1; // ANCOUNT=1
        resp.extend_from_slice(&[0xC0, 0x0C]); // pointer to QNAME
        resp.extend_from_slice(&16_u16.to_be_bytes()); // TXT
        resp.extend_from_slice(&1_u16.to_be_bytes()); // IN
        resp.extend_from_slice(&300_u32.to_be_bytes()); // TTL
        resp.extend_from_slice(&((txt.len() + 1) as u16).to_be_bytes());
        resp.push(txt.len() as u8);
        resp.extend_from_slice(txt);

        let parsed = parse_dns_txt_response(&resp, 0x1234).expect("txt");
        assert_eq!(parse_cymru_asn(&parsed), Some(15169));
        assert_eq!(parse_dns_txt_response(&resp, 0x9999), None);
        assert_eq!(parse_dns_txt_response(&[], 0x1234), None);
        assert_eq!(parse_dns_txt_response(&resp[..14], 0x1234), None);
        assert_eq!(
            parse_cymru_asn("15169 36040 | 8.8.8.0/24 | US"),
            Some(15169)
        );
        assert_eq!(parse_cymru_asn("AS13335 | 1.1.1.0/24"), Some(13335));
        assert_eq!(parse_cymru_asn("NA | 0.0.0.0/0"), None);
    }
}
