//! The UTC calendar of the store: days since 1970-01-01 to dates and back (H. Hinnant, "chrono-Compatible Low-Level
//! Date Algorithms", proleptic Gregorian), the insert day of a time, the partition of a `created_at`, and the month
//! `YYYY-MM` of `prune` and of the monthly transfer.

use bigbrotr_core::time::Partition;

const DAY_S: u64 = 86_400;

/// Year, month and day of `days` since 1970-01-01 (`civil_from_days`).
pub(crate) fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d)
}

/// Days from 1970-01-01 to the first day of the month (`days_from_civil`).
fn days_from_civil(year: u32, month: u32) -> u64 {
    let y = u64::from(if month <= 2 { year - 1 } else { year });
    let (era, yoe) = (y / 400, y % 400);
    let mp = u64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(crate) fn days_in_month(y: u64, m: u64) -> u64 {
    match m {
        2 if (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `YYYY-MM-DD` of days since 1970-01-01.
pub fn date(days: u64) -> String {
    let (y, m, d) = civil(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `date` of each insert day.
pub fn dates(days: &[i32]) -> Vec<String> {
    let date = |day: &i32| date(u64::try_from(*day).unwrap_or(0));
    days.iter().map(date).collect()
}

/// `2026-12-09 10:42 UTC`: a time in milliseconds in a text for people.
pub(crate) fn utc(ms: i64) -> String {
    let minutes = u64::try_from(ms).unwrap_or(0) / 60_000;
    format!(
        "{} {:02}:{:02} UTC",
        date(minutes / 1_440),
        minutes / 60 % 24,
        minutes % 60
    )
}

/// The days since 1970-01-01 of a `YYYY-MM-DD` that names a day of 1970 to 9999; `None` for any other text.
pub(crate) fn days(date: &str) -> Option<u64> {
    let (month, day) = date.rsplit_once('-')?;
    let month = Month::parse(month).ok()?;
    let day: u64 = (day.len() == 2 && day.bytes().all(|b| b.is_ascii_digit()))
        .then(|| day.parse().ok())
        .flatten()?;
    (1..=days_in_month(u64::from(month.year), u64::from(month.month)))
        .contains(&day)
        .then(|| days_from_civil(month.year, month.month) + day - 1)
}

/// An insert day of a document (`serde(with)`): the day number of the store as `YYYY-MM-DD`; `null` for none, and the
/// key is always there.
pub(crate) mod insert_day {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error, ser};

    pub(crate) fn serialize<S: Serializer>(ins: &Option<i32>, s: S) -> Result<S::Ok, S::Error> {
        ins.map(|ins| {
            u64::try_from(ins)
                .map(super::date)
                .map_err(|_| ser::Error::custom(format!("{ins} is no insert day")))
        })
        .transpose()?
        .serialize(s)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
        let Some(text) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        super::days(&text)
            .and_then(|days| i32::try_from(days).ok())
            .map(Some)
            .ok_or_else(|| D::Error::custom(format!("{text:?} is no day, YYYY-MM-DD")))
    }
}

/// `ins`: the days since 1970-01-01, UTC, of a time in milliseconds.
pub(crate) fn day(ms: i64) -> u16 {
    const DAY_MS: i64 = 86_400_000;
    u16::try_from(ms.div_euclid(DAY_MS).clamp(0, i64::from(u16::MAX))).unwrap_or(u16::MAX)
}

/// The one partition of every `created_at` before 2020.
pub(crate) const BEFORE_2020: u32 = Partition::BEFORE_2020.value();
/// The one partition of every `created_at` from 2040.
pub(crate) const FROM_2040: u32 = Partition::FROM_2040.value();

/// The partition of `events` and `sightings`: `mon(created_at)` of docs/spec/data.md#conventions.
pub(crate) fn partition(created_at: u64) -> u32 {
    Partition::of(created_at).value()
}

/// The name of a partition value: `before 2020`, `from 2040` or `YYYY-MM`.
pub(crate) fn partition_name(v: u32) -> String {
    match v {
        BEFORE_2020 => "before 2020".to_owned(),
        FROM_2040 => "from 2040".to_owned(),
        _ => Month::of_value(v).to_string(),
    }
}

/// The name of a partition value in a sentence: `before 2020`, `from 2040` or `March 2026`.
pub(crate) fn partition_words(v: u32) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let month = usize::try_from(v % 100).unwrap_or(0).wrapping_sub(1);
    match MONTHS.get(month) {
        Some(month) if v != FROM_2040 => format!("{month} {}", v / 100),
        _ => partition_name(v),
    }
}

/// The seconds `[from, to)` of `created_at` that a partition value holds.
pub(crate) fn partition_bounds(v: u32) -> (u64, u64) {
    let (first, last) = (Month::new(2020, 1).start_s(), Month::new(2040, 1).start_s());
    match v {
        BEFORE_2020 => (0, first),
        FROM_2040 => (last, u64::MAX),
        _ => {
            let month = Month::of_value(v);
            (month.start_s(), month.next().start_s())
        }
    }
}

/// A month, `YYYY-MM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Month {
    year: u32,
    month: u32,
}

impl Month {
    pub(crate) const fn new(year: u32, month: u32) -> Month {
        Month { year, month }
    }

    /// `YYYY-MM`, year 1970 to 9999: the clap parser of `--before`.
    pub fn parse(text: &str) -> Result<Month, String> {
        let wrong = || format!("{text}: not a month; write YYYY-MM, for example 2025-01");
        let (y, m) = text.split_once('-').ok_or_else(wrong)?;
        if y.len() != 4 || m.len() != 2 || !(y.bytes().chain(m.bytes())).all(|b| b.is_ascii_digit())
        {
            return Err(wrong());
        }
        let (year, month) = (
            y.parse().map_err(|_| wrong())?,
            m.parse().map_err(|_| wrong())?,
        );
        if year < 1970 || !(1..=12).contains(&month) {
            return Err(wrong());
        }
        Ok(Month { year, month })
    }

    /// The month of `days` since 1970-01-01.
    pub(crate) fn of_day(days: u64) -> Month {
        let (y, m, _) = civil(days);
        Month {
            year: u32::try_from(y).unwrap_or(u32::MAX),
            month: u32::try_from(m).unwrap_or(12),
        }
    }

    /// The partition value of the month, `YYYYMM`, as `toYYYYMM` gives it.
    pub fn value(self) -> u32 {
        self.year * 100 + self.month
    }

    pub(crate) fn of_value(v: u32) -> Month {
        Month {
            year: v / 100,
            month: v % 100,
        }
    }

    /// The month after it.
    pub fn next(self) -> Month {
        if self.month == 12 {
            Month::new(self.year + 1, 1)
        } else {
            Month::new(self.year, self.month + 1)
        }
    }

    pub(crate) fn previous(self) -> Month {
        if self.month == 1 {
            Month::new(self.year - 1, 12)
        } else {
            Month::new(self.year, self.month - 1)
        }
    }

    /// The first second of the month, Unix seconds UTC.
    pub fn start_s(self) -> u64 {
        days_from_civil(self.year, self.month) * DAY_S
    }
}

impl std::fmt::Display for Month {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use proptest::prelude::*;

    use super::{
        Month, civil, date, day, days, days_from_civil, days_in_month, partition, partition_bounds,
        partition_words, utc,
    };
    use crate::testkit::TempDb;

    // Property: each partition value has its words and its seconds, the two that are no month too, and the seconds of the
    // next one begin where it ends. Source of truth: docs/spec/data.md#partitions, and `date -u +%s` of the first days.
    #[test]
    fn a_partition_in_words_and_seconds() {
        assert_eq!(partition_words(202603), "March 2026");
        assert_eq!(partition_words(202012), "December 2020");
        assert_eq!(partition_words(0), "before 2020");
        assert_eq!(partition_words(1), "from 2040");
        assert_eq!(partition_bounds(0), (0, 1_577_836_800));
        assert_eq!(partition_bounds(1), (2_208_988_800, u64::MAX));
        assert_eq!(partition_bounds(202612), (1_796_083_200, 1_798_761_600));
        for v in [0, 1, 202001, 202612, 203912] {
            let (from, to) = partition_bounds(v);
            assert_eq!((partition(from), partition(to - 1)), (v, v));
        }
    }

    // Property: the day number gives the UTC calendar date, and each month its length, leap years included.
    // Source of truth: the dates of `date -u -d @<seconds>` for the day numbers below (seconds / 86,400), and the
    // Gregorian leap rule (2000 leap, 2100 not).
    #[test]
    fn calendar() {
        let cases = [
            (0, (1970, 1, 1)),
            (59, (1970, 3, 1)),
            (10_957, (2000, 1, 1)),
            (11_016, (2000, 2, 29)),
            (20_513, (2026, 3, 1)),
            (20_800, (2026, 12, 13)),
            (47_541, (2100, 3, 1)),
        ];
        for (day, want) in cases {
            assert_eq!(civil(day), want, "day {day}");
        }
        let lengths = [
            ((2026, 2), 28),
            ((2028, 2), 29),
            ((2000, 2), 29),
            ((2100, 2), 28),
            ((2026, 4), 30),
            ((2026, 12), 31),
        ];
        for ((y, m), want) in lengths {
            assert_eq!(days_in_month(y, m), want, "{y}-{m}");
        }
    }

    // Property: the first second of a month and the month after it, at the boundaries of a year and of a leap year.
    // Source of truth: `date -u -d 2024-03-01 +%s` and the same for the other days, run by hand.
    #[test]
    fn month_start_and_next() {
        let cases = [
            ("1970-01", 0),
            ("2020-01", 1_577_836_800),
            ("2024-02", 1_706_745_600),
            ("2024-03", 1_709_251_200),
            ("2024-12", 1_733_011_200),
            ("2025-01", 1_735_689_600),
            ("2040-01", 2_208_988_800),
        ];
        for (text, start) in cases {
            assert_eq!(Month::parse(text).unwrap().start_s(), start, "{text}");
        }
        assert_eq!(days_from_civil(2000, 3), 11_017);
        let dec = Month::parse("2024-12").unwrap();
        assert_eq!(dec.next(), Month::parse("2025-01").unwrap());
        assert_eq!(dec.next().previous(), dec);
        assert_eq!(dec.value(), 202_412);
        assert_eq!(Month::of_day(20_087), dec);
    }

    // Property: `days` reads the day that `date` writes, at the edges of the months and of a leap year, and refuses every
    // other text; `utc` writes the minute of a time. Source of truth: `date -u` of GNU coreutils.
    #[test]
    fn dates_of_days() {
        for (day, text) in [
            (0, "1970-01-01"),
            (11_016, "2000-02-29"),
            (11_017, "2000-03-01"),
            (20_796, "2026-12-09"),
            (20_818, "2026-12-31"),
            (20_819, "2027-01-01"),
        ] {
            assert_eq!(date(day), text);
            assert_eq!(days(text), Some(day), "{text}");
        }
        for bad in [
            "",
            "2026-12",
            "2026-12-9",
            "2026-12-00",
            "2026-12-32",
            "2026-02-29",
            "2026-13-01",
            "1969-12-31",
            "20796",
            "2026-12-09T00:00:00Z",
            "2026-12-+9",
        ] {
            assert_eq!(days(bad), None, "{bad}");
        }
        assert_eq!(utc(1_796_812_979_999), "2026-12-09 10:42 UTC");
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
    }

    // Property: only YYYY-MM with a month 1 to 12 and a year from 1970 is a month. Source of truth: the grammar of
    // docs/spec/cli.md#prune.
    #[test]
    fn month_parse_refuses() {
        for bad in [
            "2025-1",
            "2025-13",
            "2025-00",
            "25-01",
            "2025/01",
            "1969-12",
            "2025-01-01",
            "",
            "２０２５-01",
        ] {
            assert!(Month::parse(bad).is_err(), "{bad}");
        }
    }

    // Property: `partition` gives the partition of the events DDL for every created_at, the two overflow values and
    // the month edges included. Source of truth: the PARTITION BY expression of migrations/clickhouse/0001_record.sql,
    // run by ClickHouse.
    #[tokio::test]
    async fn partition_equals_the_ddl() {
        let db = TempDb::new().await;
        let mut values: Vec<u64> = vec![
            0,
            1_577_836_799,
            1_577_836_800,
            1_582_934_400, // 2020-02-29
            1_583_020_799,
            1_583_020_800,
            1_700_000_000,
            2_208_988_799,
            2_208_988_800,
            u64::MAX,
        ];
        let mut runner = proptest::test_runner::TestRunner::deterministic();
        let any = (1_500_000_000u64..2_300_000_000).boxed();
        values.extend((0..2_000).map(|_| any.new_tree(&mut runner).unwrap().current()));
        let ddl: Vec<u32> = db
            .clickhouse()
            .query(
                "SELECT arrayMap(c -> toUInt32(multiIf(c < 1577836800, 0, c >= 2208988800, 1, \
                 toYYYYMM(toDateTime(least(c, 4294967295))))), ?)",
            )
            .bind(&values)
            .fetch_one()
            .await
            .unwrap();
        let ours: Vec<u32> = values.iter().map(|&c| partition(c)).collect();
        assert_eq!(ours, ddl);
    }

    // Property: `day` is the UTC day number of a time in milliseconds, also at the last millisecond of a day.
    // Source of truth: ClickHouse toDate in UTC.
    #[tokio::test]
    async fn day_is_the_utc_day() {
        let db = TempDb::new().await;
        let times: Vec<i64> = vec![
            0,
            86_399_999,
            86_400_000,
            1_796_860_799_900,
            1_796_860_800_000,
        ];
        let ch: Vec<u16> = db
            .clickhouse()
            .query("SELECT arrayMap(t -> toUInt16(toDate(fromUnixTimestamp64Milli(t, 'UTC'))), ?)")
            .bind(&times)
            .fetch_one()
            .await
            .unwrap();
        let ours: Vec<u16> = times.iter().map(|&t| day(t)).collect();
        assert_eq!(ours, ch);
    }
}
