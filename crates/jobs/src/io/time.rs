//! The UTC days of a folder, and the times that `--since` and `--until` take (docs/spec/api.md#time-values).

pub(super) const DAY_S: u64 = 86_400;
/// The first second of the year 10000, whose days have no `YYYY-MM-DD`.
const YEAR_10000: u64 = 253_402_300_800;

/// `YYYY-MM-DD` of a day number, days since 1970-01-01 (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
pub(super) fn date(days: u64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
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
    let (year_month, d) = text.rsplit_once('-')?;
    let first = month(year_month)?;
    let d = digits(d, 2)?;
    (1..=days_in(first)).contains(&d).then(|| first + d - 1)
}

/// Both ends of a time on `created_at`, in seconds: the first and the last second that it names. `now` is the end of
/// a span back.
pub(super) fn seconds(text: &str, now: u64) -> Option<(u64, u64)> {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().ok().map(|s| (s, s));
    }
    if let Some(day) = day(text) {
        return Some((day * DAY_S, day * DAY_S + DAY_S - 1));
    }
    if let Some(first) = month(text) {
        return Some((first * DAY_S, (first + days_in(first)) * DAY_S - 1));
    }
    if let Some((date, clock)) = text.split_once('T') {
        let mut fields = clock.strip_suffix('Z')?.split(':');
        let (h, m, s) = (fields.next()?, fields.next()?, fields.next()?);
        let (h, m, s) = (digits(h, 2)?, digits(m, 2)?, digits(s, 2)?);
        if fields.next().is_some() || h > 23 || m > 59 || s > 59 {
            return None;
        }
        let at = day(date)? * DAY_S + h * 3600 + m * 60 + s;
        return Some((at, at));
    }
    let (number, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let unit = match unit {
        "h" => 3600,
        "d" => DAY_S,
        _ => return None,
    };
    let back = digits(number, number.len())?.checked_mul(unit)?;
    let at = now.checked_sub(back)?;
    (back > 0).then_some((at, at))
}

/// The first and the last second of `YYYY-MM`.
pub(super) fn month_ends(text: &str) -> Option<(u64, u64)> {
    month(text)?;
    seconds(text, 0)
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

/// The day number of the first day of `YYYY-MM`.
fn month(text: &str) -> Option<u64> {
    let (y, m) = text.split_once('-')?;
    let (y, m) = (digits(y, 4)?, digits(m, 2)?);
    if y < 1970 || !(1..=12).contains(&m) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5;
    Some(era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468)
}

/// The days of the month that begins at the day number `first`.
fn days_in(first: u64) -> u64 {
    (28..=31).find(|n| civil(first + n).2 == 1).unwrap_or(31)
}

fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        yoe + era * 400 + u64::from(m <= 2),
        m,
        doy - (153 * mp + 2) / 5 + 1,
    )
}

/// A number of exactly `n` decimal digits.
fn digits(text: &str, n: usize) -> Option<u64> {
    (text.len() == n && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{date, day, instant, month_ends, month_of, seconds};

    // Property: each form of docs/spec/api.md#time-values gives the first and the last second that it names, a leap
    // day and a month of 28 to 31 days among them, and any other text is refused. Source of truth: `date -u -d` of
    // coreutils for the seconds.
    #[test]
    fn forms_of_a_time() {
        let now = 1_796_860_800; // 2026-12-10
        for (text, from, to) in [
            ("0", 0, 0),
            ("18446744073709551615", u64::MAX, u64::MAX),
            ("1970-01-01", 0, 86_399),
            ("2024-02-29", 1_709_164_800, 1_709_251_199),
            ("2026-11", 1_793_491_200, 1_796_083_199),
            ("2024-02", 1_706_745_600, 1_709_251_199),
            ("2026-12", 1_796_083_200, 1_798_761_599),
            ("2026-11-28T14:03:11Z", 1_795_874_591, 1_795_874_591),
            ("24h", 1_796_774_400, 1_796_774_400),
            ("30d", 1_794_268_800, 1_794_268_800),
        ] {
            assert_eq!(seconds(text, now), Some((from, to)), "{text}");
        }
        for text in [
            "",
            "-1",
            "18446744073709551616",
            "2023-02-29",
            "2026-13",
            "2026-00",
            "2026-11-31",
            "2026-11-00",
            "1969-12-31",
            "2026-1-1",
            "2026-11-28T14:03:11",
            "2026-11-28T14:03:11.5Z",
            "2026-11-28T24:00:00Z",
            "0d",
            "d",
            "5m",
            "now",
            "é",
            "99999999999999999999d",
            "999999d",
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
