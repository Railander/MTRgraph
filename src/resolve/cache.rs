//! Generic bounded background IP lookup cache shared by PTR and ASN resolvers.
//!
//! Reads use a shared `RwLock` so snapshot generation never contends on
//! concurrent readers and cache hits never lock or clone the request channel.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::config::DNS_RETRY_INTERVAL_MS;
use crate::util::{lock_recover, read_recover, write_recover};

/// Stack size for PTR/ASN cache workers.
const RESOLVER_WORKER_STACK_BYTES: usize = 256 * 1024;

/// Capacity of the reverse-DNS request queue.
pub const PTR_QUEUE_CAPACITY: usize = 64;

/// Capacity of the reverse-DNS cache.
pub const PTR_CACHE_CAPACITY: usize = 1024;

/// Capacity of the ASN lookup request queue.
pub const ASN_QUEUE_CAPACITY: usize = 64;

/// Capacity of the ASN cache.
pub const ASN_CACHE_CAPACITY: usize = 1024;

enum CacheEntry<V> {
    Pending,
    Ready(V),
    Failed(Instant),
}

struct CacheTable<V> {
    entries: HashMap<IpAddr, CacheEntry<V>>,
    order: VecDeque<IpAddr>,
    capacity: usize,
}

impl<V> CacheTable<V> {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    fn needs_request(&self, address: IpAddr, retry_after: Duration) -> bool {
        match self.entries.get(&address) {
            Some(CacheEntry::Ready(_) | CacheEntry::Pending) => false,
            Some(CacheEntry::Failed(at)) => at.elapsed() >= retry_after,
            None => true,
        }
    }

    fn evict_one(&mut self) {
        // Prefer evicting an already-failed entry before evicting a live ready
        // name/ASN in FIFO insertion order.
        if let Some(pos) = self
            .order
            .iter()
            .position(|ip| matches!(self.entries.get(ip), Some(CacheEntry::Failed(_))))
        {
            if let Some(key) = self.order.remove(pos) {
                self.entries.remove(&key);
                return;
            }
        }
        while let Some(key) = self.order.pop_front() {
            if self.entries.remove(&key).is_some() {
                return;
            }
        }
    }

    fn insert(&mut self, address: IpAddr, entry: CacheEntry<V>) {
        if !self.entries.contains_key(&address) {
            while self.entries.len() >= self.capacity {
                self.evict_one();
            }
            self.order.push_back(address);
        }
        self.entries.insert(address, entry);
    }

    fn remove(&mut self, address: IpAddr) {
        self.entries.remove(&address);
    }

    fn get_ready(&self, address: IpAddr) -> Option<&V> {
        match self.entries.get(&address) {
            Some(CacheEntry::Ready(value)) => Some(value),
            _ => None,
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct AsyncIpCache<V: Clone + Send + Sync + 'static> {
    enabled: bool,
    cache: Arc<RwLock<CacheTable<V>>>,
    sender: Mutex<Option<SyncSender<IpAddr>>>,
    stop: Arc<AtomicBool>,
    filter: fn(IpAddr) -> bool,
}

impl<V: Clone + Send + Sync + 'static> AsyncIpCache<V> {
    fn new<F, W>(
        name: &'static str,
        enabled: bool,
        queue_cap: usize,
        cache_cap: usize,
        filter: fn(IpAddr) -> bool,
        generation: Option<Arc<AtomicU64>>,
        make_worker: F,
    ) -> Self
    where
        F: FnOnce() -> W + Send + 'static,
        W: FnMut(IpAddr, &AtomicBool) -> Option<V>,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let cache = Arc::new(RwLock::new(CacheTable::new(cache_cap)));
        if !enabled {
            return Self {
                enabled: false,
                cache,
                sender: Mutex::new(None),
                stop,
                filter,
            };
        }
        let (sender, receiver) = mpsc::sync_channel::<IpAddr>(queue_cap);
        let worker_cache = Arc::clone(&cache);
        let worker_stop = Arc::clone(&stop);
        let spawned = std::thread::Builder::new()
            .name(name.to_string())
            .stack_size(RESOLVER_WORKER_STACK_BYTES)
            .spawn(move || {
                let mut resolve_fn = make_worker();
                while let Ok(address) = receiver.recv() {
                    if worker_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let resolved = resolve_fn(address, &worker_stop);
                    let succeeded = resolved.is_some();
                    let entry = match resolved {
                        Some(val) => CacheEntry::Ready(val),
                        None => CacheEntry::Failed(Instant::now()),
                    };
                    write_recover(&worker_cache).insert(address, entry);
                    if succeeded {
                        if let Some(counter) = generation.as_ref() {
                            counter.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            });
        match spawned {
            Ok(_handle) => Self {
                enabled: true,
                cache,
                sender: Mutex::new(Some(sender)),
                stop,
                filter,
            },
            Err(_) => Self {
                enabled: false,
                cache,
                sender: Mutex::new(None),
                stop,
                filter,
            },
        }
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        lock_recover(&self.sender).take();
    }

    /// Queue any uncached addresses in one read-lock fast pass; only acquires
    /// the write lock and sender when at least one address actually misses.
    fn request_many(&self, addresses: impl IntoIterator<Item = IpAddr>) {
        if !self.enabled || self.stop.load(Ordering::Relaxed) {
            return;
        }
        let retry_after = Duration::from_millis(DNS_RETRY_INTERVAL_MS);
        let mut misses: Vec<IpAddr> = Vec::new();
        {
            let table = read_recover(&self.cache);
            for address in addresses {
                if (self.filter)(address)
                    && table.needs_request(address, retry_after)
                    && !misses.contains(&address)
                {
                    misses.push(address);
                }
            }
        }
        if misses.is_empty() {
            return;
        }
        let sender = {
            let guard = lock_recover(&self.sender);
            let Some(sender) = guard.as_ref() else {
                return;
            };
            sender.clone()
        };
        let mut to_send: Vec<IpAddr> = Vec::with_capacity(misses.len());
        {
            let mut table = write_recover(&self.cache);
            for address in misses {
                if table.needs_request(address, retry_after) {
                    table.insert(address, CacheEntry::Pending);
                    to_send.push(address);
                }
            }
        }
        let mut failed_sends: Vec<IpAddr> = Vec::new();
        for address in to_send {
            if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) =
                sender.try_send(address)
            {
                failed_sends.push(address);
            }
        }
        if !failed_sends.is_empty() {
            let mut table = write_recover(&self.cache);
            for address in failed_sends {
                table.remove(address);
            }
        }
    }

    fn request(&self, address: IpAddr) {
        self.request_many(std::iter::once(address));
    }

    fn lookup(&self, address: IpAddr) -> Option<V> {
        read_recover(&self.cache).get_ready(address).cloned()
    }

    fn with_read_lock<R>(&self, f: impl FnOnce(&CacheTable<V>) -> R) -> R {
        let table = read_recover(&self.cache);
        f(&table)
    }

    fn insert_static(&self, address: IpAddr, value: V) {
        let mut table = write_recover(&self.cache);
        if table.entries.len() < table.capacity {
            table.insert(address, CacheEntry::Ready(value));
        }
    }
}

impl<V: Clone + Send + Sync + 'static> Drop for AsyncIpCache<V> {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Reverse-DNS cache and worker.
pub struct PtrResolver(AsyncIpCache<String>);

impl PtrResolver {
    /// Create a PTR resolver; `enabled = false` skips spawning a worker.
    pub fn new(enabled: bool, generation: Option<Arc<AtomicU64>>) -> Self {
        Self(AsyncIpCache::new(
            "mtrg-rdns",
            enabled,
            PTR_QUEUE_CAPACITY,
            PTR_CACHE_CAPACITY,
            |_| true,
            generation,
            || {
                |address, _stop| {
                    crate::platform::reverse_dns(address).and_then(|name| sanitize_name(&name))
                }
            },
        ))
    }

    /// Stop accepting lookups and signal the worker to exit.
    pub fn stop(&self) {
        self.0.stop();
    }

    /// Queue a lookup unless already cached or pending.
    pub fn request(&self, address: IpAddr) {
        self.0.request(address);
    }

    /// Batch-queue lookups for multiple addresses in one lock pass.
    pub fn request_many(&self, addresses: impl IntoIterator<Item = IpAddr>) {
        self.0.request_many(addresses);
    }

    /// Best-effort cached PTR name.
    pub fn lookup(&self, address: IpAddr) -> Option<String> {
        self.0.lookup(address)
    }

    /// Fill PTR names for a slice of hops under a single shared read lock.
    pub fn fill_hops(&self, hops: &mut [crate::model::HopSnapshot]) {
        self.0.with_read_lock(|table| {
            for hop in hops {
                if let Some(addr) = hop.addr {
                    hop.name = table.get_ready(addr).cloned();
                }
            }
        });
    }

    #[cfg(test)]
    pub(super) fn cache_len(&self) -> usize {
        self.0.with_read_lock(CacheTable::len)
    }
}

impl std::fmt::Debug for PtrResolver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PtrResolver")
            .field("enabled", &self.0.enabled)
            .field("cached", &self.0.with_read_lock(|t| t.entries.len()))
            .finish()
    }
}

/// Best-effort background ASN cache and worker using Team Cymru DNS TXT
/// (`origin.asn.cymru.com` / `origin6.asn.cymru.com`).
pub struct AsnResolver(AsyncIpCache<u32>);

impl AsnResolver {
    /// Create an ASN resolver; `enabled = false` skips spawning a worker.
    pub fn new(enabled: bool, generation: Option<Arc<AtomicU64>>) -> Self {
        Self(AsyncIpCache::new(
            "mtrg-asn",
            enabled,
            ASN_QUEUE_CAPACITY,
            ASN_CACHE_CAPACITY,
            super::cymru::is_public_ip,
            generation,
            super::cymru::make_worker,
        ))
    }

    /// Stop accepting lookups and signal the worker to exit.
    pub fn stop(&self) {
        self.0.stop();
    }

    /// Queue an ASN lookup unless non-public, cached, or pending.
    pub fn request(&self, address: IpAddr) {
        self.0.request(address);
    }

    /// Batch-queue ASN lookups for multiple addresses in one lock pass.
    pub fn request_many(&self, addresses: impl IntoIterator<Item = IpAddr>) {
        self.0.request_many(addresses);
    }

    /// Best-effort cached ASN.
    pub fn lookup(&self, address: IpAddr) -> Option<u32> {
        self.0.lookup(address)
    }

    /// Fill ASNs for a slice of hops under a single shared read lock.
    pub fn fill_hops(&self, hops: &mut [crate::model::HopSnapshot]) {
        self.0.with_read_lock(|table| {
            for hop in hops {
                if let Some(addr) = hop.addr {
                    hop.asn = table.get_ready(addr).copied();
                }
            }
        });
    }

    /// Pre-populate a static ASN entry (used by deterministic demo mode).
    pub fn insert_static(&self, address: IpAddr, asn: u32) {
        self.0.insert_static(address, asn);
    }

    #[cfg(test)]
    pub(super) fn cache_len(&self) -> usize {
        self.0.with_read_lock(CacheTable::len)
    }
}

impl std::fmt::Debug for AsnResolver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AsnResolver")
            .field("enabled", &self.0.enabled)
            .field("cached", &self.0.with_read_lock(|t| t.entries.len()))
            .finish()
    }
}

pub(super) fn sanitize_name(name: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(name.len().min(128));
    for ch in name.chars() {
        if crate::util::is_disallowed_target_char(ch) {
            continue;
        }
        if cleaned.len() + ch.len_utf8() > 128 {
            break;
        }
        cleaned.push(ch);
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.parse::<IpAddr>().is_ok() {
        None
    } else {
        Some(trimmed.to_string())
    }
}
