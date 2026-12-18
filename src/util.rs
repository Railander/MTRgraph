//! Tiny shared utilities: poison-recovering locks, RTT conversion, target sanitization.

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
#[inline]
pub fn u16_tenths(duration: Duration) -> u16 {
    const MAX_TENTHS: u32 = (u16::MAX - 1) as u32;
    let secs = duration.as_secs();
    if secs >= 7 {
        return MAX_TENTHS as u16;
    }
    let micros = (secs as u32) * 1_000_000 + duration.subsec_micros();
    ((micros + 50) / 100).min(MAX_TENTHS) as u16
}

/// Whether a character is disallowed in target/host display strings.
///
/// Rejects terminal controls, Unicode bidi embedding/override/isolate controls,
/// and line/paragraph separators so untrusted names cannot reorder or forge
/// output.
#[inline]
pub fn is_disallowed_target_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

/// Sanitize untrusted text onto a single bounded UTF-8 line, replacing control
/// and bidi characters with `?`.
pub fn sanitize_one_line(text: &str, max_bytes: usize) -> String {
    let mut clean = String::with_capacity(text.len().min(max_bytes));
    for character in text.chars() {
        let mapped = if is_disallowed_target_char(character) {
            '?'
        } else {
            character
        };
        if clean.len() + mapped.len_utf8() > max_bytes {
            break;
        }
        clean.push(mapped);
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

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
