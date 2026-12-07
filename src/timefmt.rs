//! Pure civil-date math and UTC/local formatting.
//!
//! Dates use Howard Hinnant's `days_from_civil` / `civil_from_days` algorithms
//! with 1970-01-01 as day zero. There is no FFI and no timezone database here;
//! local time is obtained by applying an offset supplied by the platform.

use std::fmt;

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

/// Whether `year` is a Gregorian leap year.
pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
///
/// `month` must be 1..=12 and `day` must be valid for that month; nonsense
/// input still returns a number but has no calendar meaning.
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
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

/// Civil date for a count of days since 1970-01-01.
///
/// Years outside `i32` are clamped rather than overflowed.
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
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
pub fn weekday_from_days(days: i64) -> u8 {
    // 1970-01-01 was a Thursday (4).
    (i128::from(days) + 4).rem_euclid(7) as u8
}

fn civil_from_unix_ms_i128(unix_ms: i128) -> CivilTime {
    let days = unix_ms.div_euclid(i128::from(MS_PER_DAY));
    let day_ms = unix_ms.rem_euclid(i128::from(MS_PER_DAY)) as u64;
    let (year, month, day) =
        civil_from_days(days.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
    let seconds = day_ms / 1000;
    let weekday = weekday_from_days(days.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
    CivilTime {
        year,
        month,
        day,
        hour: (seconds / 3600) as u32,
        minute: ((seconds % 3600) / 60) as u32,
        second: (seconds % 60) as u32,
        weekday,
    }
}

/// Civil UTC time for a Unix timestamp in milliseconds.
pub fn civil_from_unix_ms(unix_ms: u64) -> CivilTime {
    civil_from_unix_ms_i128(i128::from(unix_ms))
}

/// Civil local time for a Unix timestamp plus a fixed offset in seconds.
///
/// Offsets east of Greenwich are positive. This is the pure part of local-time
/// handling; [`crate::platform::local_civil`] supplies the platform offset.
pub fn apply_offset(unix_ms: u64, offset_secs: i32) -> CivilTime {
    let shifted = i128::from(unix_ms) + i128::from(offset_secs) * 1000;
    civil_from_unix_ms_i128(shifted)
}

/// A streamable UTC ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
///
/// Formatting through [`fmt::Display`] avoids allocating a temporary `String`
/// for every displayed row or header comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UtcTimestamp(pub(crate) u64);

impl fmt::Display for UtcTimestamp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let civil = civil_from_unix_ms(self.0);
        let millis = (self.0 % 1000) as u32;
        write!(
            formatter,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            civil.year, civil.month, civil.day, civil.hour, civil.minute, civil.second, millis
        )
    }
}

/// Format a Unix timestamp as `YYYY-MM-DDTHH:MM:SS.mmmZ` (UTC).
pub fn format_utc_iso8601(unix_ms: u64) -> String {
    UtcTimestamp(unix_ms).to_string()
}

/// Format a Unix timestamp as `YYYYMMDD-HHMMSS` (UTC, filename-safe).
pub fn format_filename_timestamp(unix_ms: u64) -> String {
    let civil = civil_from_unix_ms(unix_ms);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        civil.year, civil.month, civil.day, civil.hour, civil.minute, civil.second
    )
}

/// Format a duration as `HH:MM:SS`; hours are unbounded.
pub fn format_duration(duration_ms: u64) -> String {
    let total_seconds = duration_ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Format a civil time as `YYYY-MM-DD HH:MM:SS`.
pub fn format_local(civil: CivilTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        civil.year, civil.month, civil.day, civil.hour, civil.minute, civil.second
    )
}

/// Format a civil time as `YYYY-MM-DDTHH:MM:SS.mmm` (no zone suffix).
pub fn format_local_iso8601(civil: CivilTime, millis: u32) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
        civil.year, civil.month, civil.day, civil.hour, civil.minute, civil.second, millis
    )
}

/// Format the time of day as `HH:MM:SS`.
pub fn format_clock(civil: CivilTime) -> String {
    format!("{:02}:{:02}:{:02}", civil.hour, civil.minute, civil.second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leap_years_follow_gregorian_rules() {
        assert!(is_leap_year(2000));
        assert!(is_leap_year(2024));
        assert!(is_leap_year(2004));
        assert!(!is_leap_year(1900));
        assert!(!is_leap_year(2023));
        assert!(!is_leap_year(2100));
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
    fn utc_iso_format_has_three_fractional_digits() {
        assert_eq!(format_utc_iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_utc_iso8601(1), "1970-01-01T00:00:00.001Z");
        assert_eq!(
            format_utc_iso8601(951_827_696_000),
            "2000-02-29T12:34:56.000Z"
        );
        assert_eq!(
            format_utc_iso8601(1_709_164_800_000),
            "2024-02-29T00:00:00.000Z"
        );
        assert_eq!(
            format_utc_iso8601(1_796_040_000_000),
            "2026-11-30T12:00:00.000Z"
        );
    }

    #[test]
    fn streamable_utc_timestamp_matches_the_string_helper() {
        for unix_ms in [0, 1, 999, 951_827_696_000, 1_709_164_800_000, u64::MAX] {
            assert_eq!(
                UtcTimestamp(unix_ms).to_string(),
                format_utc_iso8601(unix_ms),
                "timestamp {unix_ms}"
            );
        }
    }

    #[test]
    fn filename_timestamps_are_compact_and_utc() {
        assert_eq!(format_filename_timestamp(0), "19700101-000000");
        assert_eq!(
            format_filename_timestamp(1_796_040_000_000),
            "20261130-120000"
        );
        assert_eq!(
            format_filename_timestamp(951_827_696_000),
            "20000229-123456"
        );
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
        assert_eq!(format_local(plus_one), "1970-01-01 01:00:00");
        assert_eq!(format_clock(plus_one), "01:00:00");
        let minus_one = apply_offset(0, -1);
        assert_eq!(minus_one.year, 1969);
        assert_eq!(format_local(minus_one), "1969-12-31 23:59:59");
        assert_eq!(minus_one.weekday, 3);
        let india = apply_offset(1_796_040_000_000, 19_800);
        assert_eq!(format_local(india), "2026-11-30 17:30:00");
    }

    #[test]
    fn local_iso_and_clock_formatting() {
        let civil = apply_offset(1_796_040_000_005, 3600);
        assert_eq!(format_local_iso8601(civil, 5), "2026-11-30T13:00:00.005");
        assert_eq!(format_clock(civil), "13:00:00");
    }
}
