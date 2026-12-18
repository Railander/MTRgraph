//! Pure civil-date math and UTC/local formatting.
//!
//! Dates use Howard Hinnant's `civil_from_days` algorithm with 1970-01-01 as
//! day zero. There is no FFI and no timezone database here; local time is
//! obtained by applying an offset supplied by the platform.

/// Milliseconds in one UTC day.
pub const MS_PER_DAY: u64 = 86_400_000;

/// Milliseconds in one hour.
pub const MS_PER_HOUR: u64 = 3_600_000;

/// Milliseconds in one minute.
pub const MS_PER_MINUTE: u64 = 60_000;

/// A calendar time with second resolution.
///
/// `weekday` is 0 = Sunday through 6 = Saturday. There is no timezone marker:
/// callers decide whether the value is UTC or local.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilTime {
    /// Proleptic Gregorian year.
    pub year: i32,
    /// Month, 1..=12.
    pub month: u32,
    /// Day of month, 1..=31.
    pub day: u32,
    /// Hour, 0..=23.
    pub hour: u32,
    /// Minute, 0..=59.
    pub minute: u32,
    /// Second, 0..=59.
    pub second: u32,
    /// 0 = Sunday through 6 = Saturday.
    pub weekday: u8,
}

/// Civil date for a count of days since 1970-01-01.
///
/// Years outside `i32` are clamped rather than overflowed.
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    // Fast i64 path covers all realistic timestamps (millions of years around
    // 1970) without 128-bit software division.
    if let Some(z) = days.checked_add(719_468) {
        if let Some(era_num) = if z >= 0 {
            Some(z)
        } else {
            z.checked_sub(146_096)
        } {
            let era = era_num / 146_097;
            let doe = (z - era * 146_097) as u64;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
            let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
            let year = i128::from(era) * 400 + i128::from(yoe) + i128::from(month <= 2);
            return (
                year.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32,
                month,
                day,
            );
        }
    }
    let z = i128::from(days) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year + i128::from(month <= 2);
    (
        year.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32,
        month as u32,
        day as u32,
    )
}

/// Weekday for a count of days since 1970-01-01 (0 = Sunday).
#[inline]
pub fn weekday_from_days(days: i64) -> u8 {
    // 1970-01-01 was a Thursday (4).
    if let Some(shifted) = days.checked_add(4) {
        shifted.rem_euclid(7) as u8
    } else {
        (i128::from(days) + 4).rem_euclid(7) as u8
    }
}

#[inline]
fn build_civil(days: i64, day_ms: u64) -> CivilTime {
    let (year, month, day) = civil_from_days(days);
    let seconds = (day_ms / 1000) as u32;
    CivilTime {
        year,
        month,
        day,
        hour: seconds / 3600,
        minute: (seconds % 3600) / 60,
        second: seconds % 60,
        weekday: weekday_from_days(days),
    }
}

/// Civil UTC time for a Unix timestamp in milliseconds.
#[inline]
pub fn civil_from_unix_ms(unix_ms: u64) -> CivilTime {
    // `u64::MAX / MS_PER_DAY < i64::MAX`, so the cast cannot overflow.
    let days = (unix_ms / MS_PER_DAY) as i64;
    let day_ms = unix_ms % MS_PER_DAY;
    build_civil(days, day_ms)
}

/// Civil local time for a Unix timestamp plus a fixed offset in seconds.
///
/// Offsets east of Greenwich are positive. This is the pure part of local-time
/// handling; [`crate::platform::local_civil`] supplies the platform offset.
pub fn apply_offset(unix_ms: u64, offset_secs: i32) -> CivilTime {
    let offset_ms = i64::from(offset_secs) * 1000;
    if offset_ms >= 0 {
        if let Some(shifted) = unix_ms.checked_add(offset_ms as u64) {
            return civil_from_unix_ms(shifted);
        }
    } else if let Some(shifted) = unix_ms.checked_sub(offset_ms.unsigned_abs()) {
        return civil_from_unix_ms(shifted);
    }
    let shifted = i128::from(unix_ms) + i128::from(offset_ms);
    let days = shifted
        .div_euclid(i128::from(MS_PER_DAY))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    let day_ms = shifted.rem_euclid(i128::from(MS_PER_DAY)) as u64;
    build_civil(days, day_ms)
}

/// Format a duration as `HH:MM:SS`; hours are unbounded.
pub fn format_duration(duration_ms: u64) -> String {
    let total_seconds = duration_ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Format the time of day as `HH:MM:SS`.
pub fn format_clock(civil: CivilTime) -> String {
    format!("{:02}:{:02}:{:02}", civil.hour, civil.minute, civil.second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
        let y = i64::from(year) - i64::from(month <= 2);
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = if month > 2 {
            i64::from(month) - 3
        } else {
            i64::from(month) + 9
        };
        let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    #[test]
    fn epoch_is_day_zero_and_thursday() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday_from_days(0), 4);
        assert_eq!(
            civil_from_unix_ms(0),
            CivilTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
                weekday: 4,
            }
        );
    }

    #[test]
    fn known_dates_round_trip() {
        let dates = [
            (1970, 1, 1, 0),
            (2000, 2, 29, 11_016),
            (2024, 2, 29, 19_782),
            (2026, 11, 30, 20_787),
            (1969, 12, 31, -1),
        ];
        for (year, month, day, expected_days) in dates {
            let days = days_from_civil(year, month, day);
            assert_eq!(days, expected_days);
            assert_eq!(civil_from_days(days), (year, month, day));
        }
    }

    #[test]
    fn extreme_day_counts_clamp_without_overflow() {
        assert_eq!(civil_from_days(i64::MAX).0, i32::MAX);
        assert_eq!(civil_from_days(i64::MIN).0, i32::MIN);
        assert!(weekday_from_days(i64::MAX) < 7);
        assert!(weekday_from_days(i64::MIN) < 7);
    }

    #[test]
    fn duration_format_is_unbounded_hours() {
        assert_eq!(format_duration(0), "00:00:00");
        assert_eq!(format_duration(999), "00:00:00");
        assert_eq!(format_duration(1000), "00:00:01");
        assert_eq!(format_duration(3_661_000), "01:01:01");
        assert_eq!(format_duration(360_000_000), "100:00:00");
        assert_eq!(format_duration(u64::MAX), "5124095576030:25:51");
    }

    #[test]
    fn local_offsets_apply_in_both_directions() {
        let plus_one = apply_offset(0, 3600);
        assert_eq!((plus_one.year, plus_one.month, plus_one.day), (1970, 1, 1));
        assert_eq!(format_clock(plus_one), "01:00:00");

        let minus_one = apply_offset(0, -1);
        assert_eq!(
            (minus_one.year, minus_one.month, minus_one.day),
            (1969, 12, 31)
        );
        assert_eq!(format_clock(minus_one), "23:59:59");
        assert_eq!(minus_one.weekday, 3);

        let india = apply_offset(1_796_040_000_000, 19_800);
        assert_eq!((india.year, india.month, india.day), (2026, 11, 30));
        assert_eq!(format_clock(india), "17:30:00");

        let near_max = apply_offset(u64::MAX, 3600);
        assert!(near_max.hour < 24 && near_max.minute < 60 && near_max.second < 60);
    }
}
