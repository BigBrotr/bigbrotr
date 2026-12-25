//! The UTC days of a folder, and the times that `--since` and `--until` take (docs/spec/api.md#time-values): the calendar
//! and the parser of `core::time`, in whole seconds since 1970.

use bigbrotr_core::time::{self, Axis, Date, End};

pub(super) const DAY_S: u64 = 86_400;
/// The first second of the year 10000, whose days have no `YYYY-MM-DD`.
const YEAR_10000: u64 = 253_402_300_800;
/// What to write in place of a text that `seconds` does not read.
pub(super) const FORMS: &str = "write Unix seconds, a day 2026-11-28, a month 2026-11, an instant \
                                2026-11-28T14:03:11Z, a span back from now as 24h or 30d, or now";

/// `YYYY-MM-DD` of a day number, days since 1970-01-01.
pub(super) fn date(days: u64) -> String {
    Date::from_days(i64::try_from(days).unwrap_or(i64::MAX)).to_string()
}

/// Seconds of `created_at` in the form that `seconds` reads: an instant, or the number itself above the year 9999.
pub(super) fn instant(at: u64) -> String {
    if at >= YEAR_10000 {
        return at.to_string();
    }
    let clock = at % DAY_S;
    let (h, m, s) = (clock / 3600, clock / 60 % 60, clock % 60);
    format!("{}T{h:02}:{m:02}:{s:02}Z", date(at / DAY_S))
}

/// `YYYY-MM` of a second of `created_at`; every second above the year 9999 is in its last month.
pub(super) fn month_at(at: u64) -> String {
    let mut month = date(at.min(YEAR_10000 - 1) / DAY_S);
    month.truncate("YYYY-MM".len());
    month
}

/// The day number of `YYYY-MM-DD`.
pub(super) fn day(text: &str) -> Option<u64> {
    u64::try_from(Date::parse_day(text)?.days()).ok()
}

/// Both ends of a time on `created_at`, in seconds: the first and the last second that it names. `now` is the time of
/// the request.
pub(super) fn seconds(text: &str, now: u64) -> Option<(u64, u64)> {
    let now_ms = i64::try_from(now.saturating_mul(1000)).unwrap_or(i64::MAX);
    let at = |end| {
        let time = time::parse(text, Axis::CreatedAt, end).ok()?;
        Some(time.resolve(Axis::CreatedAt, now_ms))
    };
    Some((at(End::First)?, at(End::Last)?))
}

/// The first and the last second of `YYYY-MM`.
pub(super) fn month_ends(text: &str) -> Option<(u64, u64)> {
    time::month(text).ok()
}

/// Whether `from` is the first second of a day and `to` the last one of a day that `date` can write.
pub(super) fn whole_days(from: u64, to: u64) -> bool {
    from.is_multiple_of(DAY_S) && to % DAY_S == DAY_S - 1 && to < YEAR_10000
}

/// `YYYY-MM` when `from` and `to` are its first and its last second.
pub(super) fn month_of(from: u64, to: u64) -> Option<String> {
    if !whole_days(from, to) {
        return None;
    }
    let month = date(from / DAY_S).get(..7)?.to_owned();
    (month_ends(&month) == Some((from, to))).then_some(month)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{date, day, instant, month_ends, month_of, seconds};

    // Property: a time gives the first and the last second that it names, `now` that of the request, a span back one
    // instant that is never before 1970, and a text in no form of docs/spec/api.md#time-values nothing. Source of truth:
    // `date -u -d` of coreutils for the seconds; the forms have their own test in `core::time`.
    #[test]
    fn both_ends_of_a_time() {
        let now = 1_796_860_800; // 2026-12-10
        for (text, from, to) in [
            ("18446744073709551615", u64::MAX, u64::MAX),
            ("2024-02-29", 1_709_164_800, 1_709_251_199),
            ("2026-11", 1_793_491_200, 1_796_083_199),
            ("2026-11-28T14:03:11Z", 1_795_874_591, 1_795_874_591),
            ("24h", 1_796_774_400, 1_796_774_400),
            ("30 days", 1_794_268_800, 1_794_268_800),
            ("999999d", 0, 0),
            ("now", now, now),
        ] {
            assert_eq!(seconds(text, now), Some((from, to)), "{text}");
        }
        for text in [
            "",
            "18446744073709551616",
            "2023-02-29",
            "2026-00",
            "2026-13",
            "2026-11-00",
            "2026-11-31",
            "2026-1-1",
            "1969-12-31",
            "2026-11-28T14:03:11.5Z",
            "0d",
            "5m",
            "Now",
            "é",
        ] {
            assert_eq!(seconds(text, now), None, "{text:?}");
        }
    }

    // Property: a month has its first and its last second, February of a leap year too, and only these two ends give
    // the month back; a text that is another form of a time is no month. Source of truth: `date -u -d` of coreutils.
    #[test]
    fn a_month_is_both_ends() {
        for (text, from, to) in [
            ("1970-01", 0, 2_678_399),
            ("2027-02", 1_801_440_000, 1_803_859_199),
            ("2028-02", 1_832_976_000, 1_835_481_599),
            ("2027-05", 1_809_129_600, 1_811_807_999),
        ] {
            assert_eq!(month_ends(text), Some((from, to)), "{text}");
            assert_eq!(month_of(from, to).as_deref(), Some(text));
            for (from, to) in [(from + 1, to), (from, to - 1), (from, to + 86_400)] {
                assert_eq!(month_of(from, to), None, "{text}");
            }
        }
        for text in ["2027-5", "2027-13", "2027-05-01", "30d", "0", ""] {
            assert_eq!(month_ends(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_date_is_its_day() {
        for n in [0, 58, 59, 19_781, 19_782, 20_796, 65_535] {
            assert_eq!(day(&date(n)), Some(n));
        }
        assert_eq!(date(20_796), "2026-12-09");
        assert_eq!(date(65_535), "2149-06-06");
        assert_eq!(instant(1_795_874_591), "2026-11-28T14:03:11Z");
        for at in [0, 253_402_300_799, 253_402_300_800, u64::MAX] {
            assert_eq!(seconds(&instant(at), 0), Some((at, at)));
        }
    }
}
