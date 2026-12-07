//! Integration tests for the safe platform surface.
//!
//! Everything here is hermetic: no public DNS, no display, no fixed timezone.
//! Run the non-UTC case explicitly with `TZ=XXX-9` (POSIX means UTC+09:00).

use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;

use mtrg::platform::{
    config_dir, install_stop_flag, local_civil, random_u64, reverse_dns, state_dir,
};

#[test]
fn random_values_come_from_a_live_source() {
    let mut values = Vec::new();
    for _ in 0..32 {
        values.push(random_u64());
    }
    assert!(values.iter().any(|value| *value != 0));
    let distinct: std::collections::HashSet<u64> = values.iter().copied().collect();
    assert!(distinct.len() > 1);
}

#[test]
fn stop_flag_is_process_wide_and_settable() {
    let flag = install_stop_flag();
    let again = install_stop_flag();
    again.store(true, Ordering::SeqCst);
    assert!(flag.load(Ordering::SeqCst));
    flag.store(false, Ordering::SeqCst);
    assert!(!again.load(Ordering::SeqCst));
    assert!(std::ptr::eq(flag, install_stop_flag()));
}

#[test]
fn local_time_is_plausible_for_known_instants() {
    let epoch = local_civil(0);
    assert!(epoch.year == 1969 || epoch.year == 1970);
    assert!((1..=12).contains(&epoch.month));

    let civil = local_civil(1_796_040_000_000);
    assert_eq!(civil.year, 2026);
    assert!((1..=12).contains(&civil.month));
    assert!(civil.hour < 24 && civil.minute < 60 && civil.second < 60);
    assert!(civil.weekday < 7);

    // Absurd upper bounds must fall back rather than panic.
    let huge = local_civil(u64::MAX);
    assert!(huge.year >= 1970);
    assert!((1..=12).contains(&huge.month));

    // With TZ=XXX-9 the same instant is 21:00 local.
    if std::env::var("TZ").is_ok_and(|value| value == "XXX-9") {
        assert_eq!((civil.hour, civil.minute), (21, 0));
    }
    // With TZ=UTC it is 12:00 local.
    if std::env::var("TZ").is_ok_and(|value| value == "UTC") {
        assert_eq!((civil.hour, civil.minute), (12, 0));
        assert_eq!(civil.weekday, 1);
    }
}

#[test]
fn local_time_tracks_minute_rollovers() {
    let first = local_civil(1_796_040_000_000);
    let second = local_civil(1_796_040_060_000);
    let first_seconds =
        u64::from(first.hour) * 3600 + u64::from(first.minute) * 60 + u64::from(first.second);
    let second_seconds =
        u64::from(second.hour) * 3600 + u64::from(second.minute) * 60 + u64::from(second.second);
    assert_eq!((first_seconds + 60) % 86_400, second_seconds);
}

#[test]
fn reverse_dns_is_display_safe() {
    // The lookup is synchronous (bounded by the dedicated PTR worker in the
    // core), so there is no per-call deadline to assert here.
    let result = reverse_dns(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    if let Some(name) = result {
        assert!(!name.is_empty());
        assert!(name.chars().count() <= 255);
        assert!(!name.chars().any(char::is_control));
    }
}

#[test]
fn state_directory_has_the_expected_leaf() {
    if let Ok(path) = state_dir() {
        assert!(path.is_absolute());
        let expected = if cfg!(target_os = "windows") {
            "MTRgraph"
        } else {
            "mtrg"
        };
        assert_eq!(
            path.file_name().and_then(std::ffi::OsStr::to_str),
            Some(expected)
        );
    }
}

#[test]
fn config_directory_has_the_expected_leaf() {
    if let Ok(path) = config_dir() {
        assert!(path.is_absolute());
        let expected = if cfg!(target_os = "windows") {
            "MTRgraph"
        } else {
            "mtrg"
        };
        assert_eq!(
            path.file_name().and_then(std::ffi::OsStr::to_str),
            Some(expected)
        );
    }
}
