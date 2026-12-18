//! Timestamps as log records write them.

use std::time::{SystemTime, UNIX_EPOCH};

/// `time` in UTC as RFC 3339 with milliseconds: `2026-12-11T09:30:00.123Z`.
/// A time before 1970 is written as 1970-01-01T00:00:00.000Z, and one past
/// the year 9999 as its last millisecond, so every time has a timestamp of
/// the same width.
pub fn rfc3339_millis(time: SystemTime) -> String {
    /// 9999-12-31T23:59:59.999Z, in milliseconds since 1970.
    const LAST: u128 = 253_402_300_799_999;
    let millis = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis())
        .min(LAST);
    let (seconds, milli) = (millis / 1_000, millis % 1_000);
    let (days, second_of_day) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{milli:03}Z",
        second_of_day / 3_600,
        second_of_day % 3_600 / 60,
        second_of_day % 60
    )
}

/// The year, month and day of the Gregorian calendar `days` after
/// 1970-01-01 (Howard Hinnant's `civil_from_days`, for days from 1970 on).
fn civil(days: u128) -> (u128, u128, u128) {
    // Days since 0000-03-01, the start of a 400-year era.
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months counted from March, so a leap day ends the year.
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u128::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(millis: u64) -> String {
        rfc3339_millis(UNIX_EPOCH + Duration::from_millis(millis))
    }

    #[test]
    fn known_times() {
        // The values humantime 2 printed for the same times.
        assert_eq!(at(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(at(1_518_568_087_133), "2018-02-14T00:28:07.133Z");
        assert_eq!(at(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(at(951_868_799_999), "2000-02-29T23:59:59.999Z");
        assert_eq!(at(951_868_800_000), "2000-03-01T00:00:00.000Z");
        assert_eq!(at(1_709_164_800_001), "2024-02-29T00:00:00.001Z");
        assert_eq!(at(1_735_689_599_999), "2024-12-31T23:59:59.999Z");
        assert_eq!(at(1_735_689_600_000), "2025-01-01T00:00:00.000Z");
        assert_eq!(at(4_107_542_400_000), "2100-03-01T00:00:00.000Z");
        assert_eq!(at(4_102_444_800_000), "2100-01-01T00:00:00.000Z");
        assert_eq!(at(1_797_067_800_123), "2026-12-12T09:30:00.123Z");
    }

    #[test]
    fn nanoseconds_are_cut_not_rounded() {
        let time = UNIX_EPOCH + Duration::new(1, 999_999_999);
        assert_eq!(rfc3339_millis(time), "1970-01-01T00:00:01.999Z");
    }

    #[test]
    fn times_out_of_range_are_clamped() {
        assert_eq!(
            rfc3339_millis(UNIX_EPOCH - Duration::from_secs(1)),
            "1970-01-01T00:00:00.000Z"
        );
        assert_eq!(at(253_402_300_799_999), "9999-12-31T23:59:59.999Z");
        assert_eq!(at(253_402_300_800_000), "9999-12-31T23:59:59.999Z");
    }

    #[test]
    fn every_day_follows_the_one_before() {
        // A hundred and fifty years of days: each is the next date of the calendar.
        let days_in = |year: u128, month: u128| match month {
            4 | 6 | 9 | 11 => 30,
            2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => 29,
            2 => 28,
            _ => 31,
        };
        let (mut year, mut month, mut day) = (1970, 1, 1);
        for days in 0..(366 * 150) {
            assert_eq!(civil(days), (year, month, day));
            day += 1;
            if day > days_in(year, month) {
                day = 1;
                month += 1;
            }
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
    }
}
