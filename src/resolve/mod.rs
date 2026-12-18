//! Target DNS resolution, reverse-DNS (PTR), and origin-ASN caches.
//!
//! Forward resolution runs on a named background thread so a slow OS resolver
//! never stalls probing or the UI. The last compatible address is retained
//! through transient DNS errors and re-checked periodically; switching IP
//! protocol preference wakes the resolver immediately and drops an incompatible
//! cached family if the new lookup fails.

mod cache;
mod cymru;
#[cfg(test)]
mod tests;

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crate::config::{DNS_RETRY_INTERVAL_MS, IpVersion};
use crate::util::lock_recover;

pub use cache::{
    ASN_CACHE_CAPACITY, ASN_QUEUE_CAPACITY, AsnResolver, PTR_CACHE_CAPACITY, PTR_QUEUE_CAPACITY,
    PtrResolver,
};
pub use cymru::{is_public_ip, is_public_ipv4, is_public_ipv6};

/// Stack size for a thread that may call the operating-system resolver.
const OS_RESOLVER_STACK_BYTES: usize = 512 * 1024;

/// Check whether an IP literal matches the requested [`IpVersion`].
pub fn check_literal_family(address: IpAddr, ip_version: IpVersion) -> io::Result<IpAddr> {
    match (ip_version, address) {
        (IpVersion::V4, IpAddr::V6(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPv6 address cannot be used in IPv4-only mode",
        )),
        (IpVersion::V6, IpAddr::V4(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPv4 address cannot be used in IPv6-only mode",
        )),
        _ => Ok(address),
    }
}

/// Whether `address` is compatible with `ip_version`.
pub const fn family_matches(address: IpAddr, ip_version: IpVersion) -> bool {
    match ip_version {
        IpVersion::Auto => true,
        IpVersion::V4 => address.is_ipv4(),
        IpVersion::V6 => address.is_ipv6(),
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
        return check_literal_family(address, ip_version);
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

    /// Snapshot `(stopped, wake_seq)` atomically before starting a lookup so a
    /// `wake()` issued while DNS is in flight is never lost before `wait_since`.
    fn snapshot_seq(&self) -> (bool, u64) {
        *lock_recover(&self.state)
    }

    fn wait_since(&self, observed_seq: u64, timeout: Duration) -> bool {
        let state = lock_recover(&self.state);
        if state.0 || state.1 != observed_seq {
            return state.0;
        }
        let (state, _) = self
            .condvar
            .wait_timeout_while(state, timeout, |state| !state.0 && state.1 == observed_seq)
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
}

/// Start the target-resolution thread.
///
/// `on_address_change` (when provided) is invoked whenever the resolved IP
/// address changes or becomes available, waking the engine scheduler
/// immediately instead of polling.
pub fn start_target_resolver(
    target: String,
    ip_version: Arc<AtomicU8>,
    state: Arc<Mutex<TargetResolution>>,
    generation: Arc<AtomicU64>,
    stop: Arc<ResolverStop>,
    on_address_change: Option<Arc<dyn Fn() + Send + Sync>>,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("mtrg-target-dns".to_string())
        .stack_size(OS_RESOLVER_STACK_BYTES)
        .spawn(move || {
            target_resolver_loop(
                target,
                ip_version,
                state,
                generation,
                stop,
                on_address_change,
            )
        })?;
    Ok(())
}

fn publish_resolution(
    state: &Mutex<TargetResolution>,
    generation: &AtomicU64,
    target: &str,
    requested_version: IpVersion,
    result: io::Result<IpAddr>,
) -> (bool, bool) {
    let (changed, address_changed) = {
        let mut shared = lock_recover(state);
        let previous_address = shared.address;
        let previous_error = shared.error.clone();
        match result {
            Ok(address) => {
                shared.address = Some(address);
                shared.error = None;
            }
            Err(error) => {
                // If the retained address contradicts an explicit IPv4/IPv6
                // preference switch, clear it so we stop probing the wrong
                // protocol family.
                if shared
                    .address
                    .is_some_and(|addr| !family_matches(addr, requested_version))
                {
                    shared.address = None;
                }
                shared.error = Some(format!("cannot resolve {target}: {error}"));
            }
        }
        let addr_changed = previous_address != shared.address;
        (addr_changed || previous_error != shared.error, addr_changed)
    };
    if changed {
        generation.fetch_add(1, Ordering::SeqCst);
    }
    (changed, address_changed)
}

fn target_resolver_loop(
    target: String,
    ip_version: Arc<AtomicU8>,
    state: Arc<Mutex<TargetResolution>>,
    generation: Arc<AtomicU64>,
    stop: Arc<ResolverStop>,
    on_address_change: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let mut delay_ms = 1000_u64;
    loop {
        let (stopped, observed_seq) = stop.snapshot_seq();
        if stopped {
            break;
        }
        let version = decode_ip_version(ip_version.load(Ordering::Relaxed));
        let result = resolve_blocking(&target, version);
        if stop.is_stopped() {
            break;
        }
        let succeeded = result.is_ok();
        let (_, addr_changed) = publish_resolution(&state, &generation, &target, version, result);
        if addr_changed {
            if let Some(wake) = on_address_change.as_ref() {
                wake();
            }
        }
        let sleep_ms = if succeeded {
            delay_ms = 1000;
            DNS_RETRY_INTERVAL_MS
        } else {
            let current = delay_ms;
            delay_ms = delay_ms.saturating_mul(2).min(DNS_RETRY_INTERVAL_MS);
            current
        };
        if stop.wait_since(observed_seq, Duration::from_millis(sleep_ms)) {
            break;
        }
    }
}
