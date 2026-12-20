//! Calendar days in UTC: the dates of `since` (docs/spec/config.md#time-window) and of `--window`
//! (docs/spec/cli.md#grammar). Days since 1970-01-01 by the civil-calendar algorithm of H. Hinnant
//! (http://howardhinnant.github.io/date_algorithms.html), so no date crate is needed for this one use. Also the one
//! conversion of a system time to Unix milliseconds and seconds.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// `t` in Unix milliseconds; a time before 1970 is negative, so a row written by a clock set back reads as old, never
/// as now.
pub(crate) fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// `t` in Unix seconds; a time before 1970 is 0.
pub(crate) fn unix_s(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The system clock in Unix milliseconds: the clock of collect, of which W is a time.
pub(crate) fn now_ms() -> i64 {
    unix_ms(SystemTime::now())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Date {
    year: i32,
    month: u32,
    day: u32,
}

const SECONDS_A_DAY: u64 = 86_400;

impl Date {
    /// A valid day of the proleptic Gregorian calendar, years 1 to 9999.
    pub(crate) fn new(year: i32, month: u32, day: u32) -> Option<Date> {
        ((1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=days_in(year, month)).contains(&day))
        .then_some(Date { year, month, day })
    }

    /// Today in UTC, from the system clock.
    pub(crate) fn today() -> Date {
        let secs = unix_s(SystemTime::now());
        Date::from_days(i64::try_from(secs / SECONDS_A_DAY).unwrap_or(i64::MAX))
    }

    /// `YYYY-MM-DD`, four digits of year.
    pub(crate) fn parse_day(text: &str) -> Option<Date> {
        let (y, m, d) = (text.get(..4)?, text.get(5..7)?, text.get(8..)?);
        if text.len() != 10 || text.as_bytes()[4] != b'-' || text.as_bytes()[7] != b'-' {
            return None;
        }
        Date::new(number(y)?, number(m)?, number(d)?)
    }

    /// `YYYY-MM`: the first day of the month.
    pub(crate) fn parse_month(text: &str) -> Option<Date> {
        let (y, m) = (text.get(..4)?, text.get(5..)?);
        if text.len() != 7 || text.as_bytes()[4] != b'-' {
            return None;
        }
        Date::new(number(y)?, number(m)?, 1)
    }

    pub(crate) fn days_ago(self, n: u32) -> Date {
        Date::from_days(self.days() - i64::from(n))
    }

    /// The same day `n` months earlier; a day that the month does not have becomes its last day.
    pub(crate) fn months_ago(self, n: u32) -> Date {
        let index = i64::from(self.year) * 12 + i64::from(self.month) - 1 - i64::from(n);
        let year = i32::try_from(index.div_euclid(12)).unwrap_or(1).max(1);
        let month = u32::try_from(index.rem_euclid(12)).unwrap_or(0) + 1;
        Date {
            year,
            month,
            day: self.day.min(days_in(year, month)),
        }
    }

    /// The first day of the next month.
    pub(crate) fn next_month(self) -> Date {
        let (year, month) = if self.month == 12 {
            (self.year + 1, 1)
        } else {
            (self.year, self.month + 1)
        };
        Date {
            year,
            month,
            day: 1,
        }
    }

    pub(crate) fn next_day(self) -> Date {
        Date::from_days(self.days() + 1)
    }

    /// Days since 1970-01-01.
    pub(crate) fn days(self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    pub(crate) fn from_days(days: i64) -> Date {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        Date {
            year: i32::try_from(year).unwrap_or(9999).clamp(1, 9999),
            month: u32::try_from(month).unwrap_or(1),
            day: u32::try_from(day).unwrap_or(1),
        }
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn number<T: std::str::FromStr>(digits: &str) -> Option<T> {
    digits
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| digits.parse().ok())
        .flatten()
}

fn days_in(year: i32, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: days since the epoch and the calendar agree in both directions, and month steps clamp to the last
    // day. Source of truth: `date -u -d @<seconds>` of GNU coreutils for the fixed points, computed by hand.
    #[test]
    fn calendar_round_trips() {
        let d = |y, m, day| {
            Date::new(y, m, day).unwrap_or(Date {
                year: 0,
                month: 0,
                day: 0,
            })
        };
        assert_eq!(d(1970, 1, 1).days(), 0);
        assert_eq!(d(2000, 3, 1).days(), 11_017);
        assert_eq!(d(2026, 12, 13).days(), 20_800);
        for days in [-1, 0, 59, 11_016, 11_017, 20_800, 2_932_896] {
            assert_eq!(Date::from_days(days).days(), days);
        }
        assert_eq!(d(2024, 3, 31).months_ago(1), d(2024, 2, 29));
        assert_eq!(d(2025, 3, 31).months_ago(13), d(2024, 2, 29));
        assert_eq!(d(2026, 1, 15).months_ago(1), d(2025, 12, 15));
        assert_eq!(d(2026, 12, 13).days_ago(180), d(2026, 6, 16));
        assert_eq!(d(2026, 12, 31).next_month(), d(2027, 1, 1));
        assert_eq!(Date::parse_day("2025-02-29"), None);
        assert_eq!(Date::parse_day("2024-02-29"), Some(d(2024, 2, 29)));
        assert_eq!(Date::parse_day("2024-2-29"), None);
        assert_eq!(Date::parse_day("+024-02-09"), None);
        assert_eq!(Date::parse_month("2025-01"), Some(d(2025, 1, 1)));
        assert_eq!(Date::parse_month("2025-13"), None);
    }

    // Property: a time converts to Unix milliseconds and seconds both ways of the epoch: a time before 1970 is negative
    // in milliseconds and 0 in seconds. Source of truth: the epoch arithmetic, computed by hand.
    #[test]
    fn unix_times() {
        use std::time::Duration;
        let after = UNIX_EPOCH + Duration::from_millis(1_800_000_000_123);
        assert_eq!(unix_ms(after), 1_800_000_000_123);
        assert_eq!(unix_s(after), 1_800_000_000);
        let before = UNIX_EPOCH - Duration::from_millis(1_500);
        assert_eq!(unix_ms(before), -1_500);
        assert_eq!(unix_s(before), 0);
    }
}
