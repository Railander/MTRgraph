//! Tiny shared utilities: poison-recovering locks, RTT conversion, CRC-32.
//!
//! This is the only CRC-32 implementation in the crate; the history format
//! uses it for every block.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Current wall-clock time as Unix milliseconds, saturating on clock skew.
pub fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Lock a mutex, recovering the data if a previous holder panicked.
pub fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Take a read lock, recovering the data if a previous holder panicked.
pub fn read_recover<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

/// Take a write lock, recovering the data if a previous holder panicked.
pub fn write_recover<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// Convert a duration to tenths of a millisecond (0.1 ms), rounded to the
/// nearest tenth and saturating at `u16::MAX - 1` (`6553.4 ms`).
///
/// `u16::MAX` is reserved as the [`crate::model::NO_REPLY`] sentinel, so a
/// real RTT never uses it.
pub fn u16_tenths(duration: Duration) -> u16 {
    let max = u128::from(u16::MAX - 1);
    duration
        .as_micros()
        .saturating_add(50)
        .div_euclid(100)
        .min(max) as u16
}

/// Incremental CRC-32 (IEEE 802.3, reflected polynomial `0xEDB88320`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

/// Lookup table for the reflected CRC-32 polynomial.
///
/// The table is computed at compile time (no build script or generated code),
/// one entry per byte, and turns the eight-shift inner loop into one lookup.
/// History blocks are CRC-checked on every append and replay pass.
static CRC_TABLE: [u32; 256] = build_crc_table();

const fn build_crc_table() -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut index = 0_usize;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

impl Crc32 {
    /// Start a new CRC with the standard `0xFFFFFFFF` initial value.
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    /// Restart the computation.
    pub fn reset(&mut self) {
        self.state = 0xFFFF_FFFF;
    }

    /// Feed bytes into the running CRC.
    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.state;
        for &byte in data {
            crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
        }
        self.state = crc;
    }

    /// Finish the CRC with the standard final XOR.
    pub fn finalize(self) -> u32 {
        !self.state
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

/// One-shot CRC-32 over `data`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(data);
    crc.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn crc32_matches_the_standard_check_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
    }

    #[test]
    fn crc32_incremental_equals_one_shot() {
        let one_shot = crc32(b"The quick brown fox jumps over the lazy dog");
        let mut incremental = Crc32::new();
        incremental.update(b"The quick ");
        incremental.update(b"brown fox jumps ");
        incremental.update(b"over the lazy dog");
        assert_eq!(incremental.finalize(), one_shot);

        incremental.reset();
        incremental.update(b"The quick brown fox jumps over the lazy dog");
        assert_eq!(incremental.finalize(), one_shot);
    }

    #[test]
    fn u16_tenths_rounds_to_tenth_millisecond_and_saturates() {
        assert_eq!(u16_tenths(Duration::from_micros(0)), 0);
        assert_eq!(u16_tenths(Duration::from_micros(49)), 0);
        assert_eq!(u16_tenths(Duration::from_micros(50)), 1);
        assert_eq!(u16_tenths(Duration::from_micros(420)), 4);
        assert_eq!(u16_tenths(Duration::from_micros(999)), 10);
        assert_eq!(u16_tenths(Duration::from_millis(1)), 10);
        assert_eq!(u16_tenths(Duration::from_micros(12_340)), 123);
        assert_eq!(u16_tenths(Duration::from_micros(12_360)), 124);
        assert_eq!(u16_tenths(Duration::from_secs(1)), 10_000);
        assert_eq!(u16_tenths(Duration::from_micros(6_553_400)), u16::MAX - 1);
        assert_eq!(u16_tenths(Duration::from_secs(10)), u16::MAX - 1);
        assert_eq!(u16_tenths(Duration::from_secs(86_400)), u16::MAX - 1);
        assert_eq!(u16_tenths(Duration::from_secs(u64::MAX / 2)), u16::MAX - 1);
    }

    #[test]
    fn mutex_lock_recovers_from_poisoning() {
        let mutex = Arc::new(Mutex::new(7_u32));
        let clone = Arc::clone(&mutex);
        let joined = std::thread::spawn(move || {
            let _guard = clone.lock().expect("fresh mutex");
            panic!("poison this mutex intentionally");
        })
        .join();
        assert!(joined.is_err());
        assert_eq!(*lock_recover(&mutex), 7);
    }

    #[test]
    fn rwlock_read_and_write_recover_from_poisoning() {
        let lock = Arc::new(RwLock::new(11_u32));
        let clone = Arc::clone(&lock);
        let joined = std::thread::spawn(move || {
            let _guard = clone.write().expect("fresh rwlock");
            panic!("poison this rwlock intentionally");
        })
        .join();
        assert!(joined.is_err());
        assert_eq!(*read_recover(&lock), 11);
        *write_recover(&lock) = 12;
        assert_eq!(*read_recover(&lock), 12);
    }
}
