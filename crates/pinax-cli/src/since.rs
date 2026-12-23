//! The time of `--updated-since` and `updated_since`: `<n>m`, `<n>h` or `<n>d`
//! before now, a date `YYYY-MM-DD` at midnight UTC, or an RFC 3339 time.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EXPECTED: &str = "expected <n>m, <n>h, <n>d, YYYY-MM-DD or an RFC 3339 time";

/// The time `text` means now.
pub(crate) fn parse(text: &str) -> Result<SystemTime, String> {
    at(text, SystemTime::now()).ok_or_else(|| EXPECTED.to_owned())
}

/// The time `text` means at `now`.
fn at(text: &str, now: SystemTime) -> Option<SystemTime> {
    before(text, now).or_else(|| absolute(text))
}

/// `<n>m`, `<n>h` or `<n>d` before `now`.
fn before(text: &str, now: SystemTime) -> Option<SystemTime> {
    let (count, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let seconds = match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return None,
    };
    if !count.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let ago = count.parse::<u64>().ok()?.saturating_mul(seconds);
    // No issue is older than 1970.
    Some(
        now.checked_sub(Duration::from_secs(ago))
            .map_or(UNIX_EPOCH, |time| time.max(UNIX_EPOCH)),
    )
}

/// The number of exactly `length` digits at the start of `text`, and the rest.
fn digits(text: &str, length: usize) -> Option<(i64, &str)> {
    let (number, rest) = text.split_at_checked(length)?;
    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((number.parse().ok()?, rest))
}

/// A date, alone or with a time of day and its offset.
fn absolute(text: &str) -> Option<SystemTime> {
    let (year, rest) = digits(text, 4)?;
    let (month, rest) = digits(rest.strip_prefix('-')?, 2)?;
    let (day, rest) = digits(rest.strip_prefix('-')?, 2)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=last).contains(&day) {
        return None;
    }
    // The day number of a civil date, counted in years that start on March 1
    // (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
    let shifted = if month <= 2 { year - 1 } else { year };
    let (era, year_of_era) = (shifted.div_euclid(400), shifted.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let midnight = (era * 146_097 + day_of_era - 719_468) * 86_400;
    let (second, fraction) = if rest.is_empty() {
        (0, false)
    } else {
        time_of_day(rest.strip_prefix(['T', 't', ' '])?)?
    };
    // A fraction of a second only has to stay one: stored times have none.
    let fraction = Duration::from_millis(if fraction { 500 } else { 0 });
    // Before 1970 every issue is newer.
    let seconds = u64::try_from(midnight + second).unwrap_or(0);
    Some(UNIX_EPOCH + Duration::from_secs(seconds) + fraction)
}

/// `HH:MM:SS[.f](Z|±HH:MM)` as seconds after midnight UTC, and whether there
/// is a fraction.
fn time_of_day(text: &str) -> Option<(i64, bool)> {
    let (hour, rest) = digits(text, 2)?;
    let (minute, rest) = digits(rest.strip_prefix(':')?, 2)?;
    let (second, mut rest) = digits(rest.strip_prefix(':')?, 2)?;
    // 60 is a leap second.
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut fraction = false;
    if let Some(after) = rest.strip_prefix('.') {
        rest = after.trim_start_matches(|c: char| c.is_ascii_digit());
        let digits = &after[..after.len() - rest.len()];
        if digits.is_empty() {
            return None;
        }
        fraction = digits.bytes().any(|byte| byte != b'0');
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let (hours, rest) = digits(&rest[1..], 2)?;
            let (minutes, rest) = digits(rest.strip_prefix(':')?, 2)?;
            if !rest.is_empty() || hours > 23 || minutes > 59 {
                return None;
            }
            sign * (hours * 3600 + minutes * 60)
        }
    };
    Some((hour * 3600 + minute * 60 + second - offset, fraction))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    /// 2026-12-02T10:00:00Z
    const NOW: u64 = 1_796_205_600;

    #[test]
    fn a_count_with_a_unit_is_that_long_before_now() {
        for (text, ago) in [
            ("0m", 0),
            ("90m", 5400),
            ("2h", 7200),
            ("3d", 259_200),
            ("99999999999d", NOW),
        ] {
            assert_eq!(at(text, seconds(NOW)), Some(seconds(NOW - ago)), "{text}");
        }
    }

    #[test]
    fn a_date_or_an_rfc_3339_time_is_that_time_in_utc() {
        for (text, expected) in [
            ("2026-12-02", NOW - 36_000),
            ("2000-02-29", 951_782_400),
            ("2026-12-02T10:00:00Z", NOW),
            ("2026-12-02t10:00:00z", NOW),
            ("2026-12-02 10:00:00+00:00", NOW),
            ("2026-12-02T12:30:00+02:30", NOW),
            ("2026-12-01T23:00:00-11:00", NOW),
            ("2026-12-02T10:00:00.000Z", NOW),
            ("1969-12-31", 0),
        ] {
            assert_eq!(at(text, seconds(0)), Some(seconds(expected)), "{text}");
        }
        assert_eq!(
            at("2026-12-02T10:00:00.25Z", seconds(0)),
            Some(seconds(NOW) + Duration::from_millis(500))
        );
    }

    #[test]
    fn anything_else_is_no_time() {
        for text in [
            "",
            "yesterday",
            "h",
            "1",
            "1w",
            "-1h",
            "+1h",
            "1.5h",
            "1é",
            "2026-13-01",
            "2026-02-29",
            "2026-04-31",
            "2026-1-01",
            "2026-12-02T10:00:00",
            "2026-12-02T10:00Z",
            "2026-12-02T24:00:00Z",
            "2026-12-02T10:00:00.Z",
            "2026-12-02T10:00:00+0200",
            "2026-12-02T10:00:00Zx",
            "2026-12-02x",
        ] {
            assert_eq!(at(text, seconds(NOW)), None, "{text}");
        }
    }
}
