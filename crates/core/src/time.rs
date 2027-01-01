//! Times: the calendar days in UTC, the one parser of the time values of the reads (docs/spec/api.md#time-values), the
//! one text of a `created_at`, and the conversion of a system time to the Unix milliseconds of the records and the
//! documents.
//!
//! Days since 1970-01-01 follow the civil-calendar algorithm of H. Hinnant
//! (http://howardhinnant.github.io/date_algorithms.html), so no date crate is needed for this one use.

use std::fmt;
use std::ops::RangeInclusive;
use std::time::{SystemTime, UNIX_EPOCH};

const SECONDS_A_DAY: u64 = 86_400;
/// The first second of the year 3001. On the clock of this installation a later integer is a value in milliseconds.
const YEAR_3001: u64 = 32_535_216_000;

/// The time of the request, as a time value.
const NOW: &str = "now";

/// `t` in Unix milliseconds. A time before 1970 is negative, never 0: the store and the documents take a negative time,
/// and two times keep their order and their distance, so a row written by a clock set back reads as old.
pub fn unix_ms(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// `2026-12-09 10:42:17 UTC`: the second of an instant in Unix milliseconds.
pub fn at_second(ms: i64) -> String {
    let second = ms.div_euclid(1_000);
    let (day, of_day) = (second.div_euclid(86_400), second.rem_euclid(86_400));
    let (h, m, s) = (of_day / 3_600, of_day / 60 % 60, of_day % 60);
    format!("{} {h:02}:{m:02}:{s:02} UTC", Date::from_days(day))
}

/// An age or a wait in whole minutes from 1 min on, never rounded up: `41 s`, `31 min`, `2 h 10 min`, `31 h`,
/// `6 d 3 h`.
pub fn age(ms: u64) -> String {
    let s = ms / 1000;
    let (whole, part, big, small) = match s {
        0..60 => return format!("{s} s"),
        60..3_600 => return format!("{} min", s / 60),
        3_600..172_800 => (s / 3_600, s % 3_600 / 60, "h", "min"),
        _ => (s / 86_400, s % 86_400 / 3_600, "d", "h"),
    };
    if part == 0 {
        format!("{whole} {big}")
    } else {
        format!("{whole} {big} {part} {small}")
    }
}

/// What stands in the place of a date that no calendar writes: an author can sign any number as a `created_at`.
pub const AFTER_9999: &str = "after year 9999";

/// `2026-11-28 14:03:11`: a `created_at` in UTC, the same text on every surface; `AFTER_9999` past that year.
pub fn created(seconds: u64) -> String {
    let day = created_day(seconds);
    if day == AFTER_9999 {
        return day;
    }
    let s = seconds % SECONDS_A_DAY;
    format!("{day} {:02}:{:02}:{:02}", s / 3_600, s / 60 % 60, s % 60)
}

/// The day of `created`.
pub fn created_day(seconds: u64) -> String {
    // the first second of the year 10000
    if seconds >= 253_402_300_800 {
        return AFTER_9999.to_owned();
    }
    let days = i64::try_from(seconds / SECONDS_A_DAY).unwrap_or_default();
    Date::from_days(days).to_string()
}

/// The month of `created`, `2026-11`.
pub fn created_month(seconds: u64) -> String {
    let mut day = created_day(seconds);
    if day != AFTER_9999 {
        // a year has four digits up to there
        day.truncate(7);
    }
    day
}

/// What the numbers of a time value count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// `created_at`: whole seconds. An author can sign any number, so every integer is one.
    CreatedAt,
    /// The clock of this installation: milliseconds.
    Clock,
}

/// Which instant of a day, a month or a second a time value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Its first one: a start, or one instant.
    First,
    /// Its last one: an end, which the range includes.
    Last,
}

/// A time value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Time {
    /// An instant since 1970, in the unit of its axis.
    At(u64),
    /// A span back from the time of the request.
    Back(Span),
}

/// A span back from now as it was written: `24h`, `30d`; `now` is one of 0 hours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    Hours(u32),
    Days(u32),
}

impl Time {
    /// The instant on `axis` for a request at `now_ms`; never before 1970.
    pub fn resolve(self, axis: Axis, now_ms: i64) -> u64 {
        match self {
            Time::At(at) => at,
            Time::Back(span) => {
                let now = u64::try_from(now_ms).unwrap_or(0);
                let ms = now.saturating_sub(span.hours() * 3_600_000);
                match axis {
                    Axis::CreatedAt => ms / 1000,
                    Axis::Clock => ms,
                }
            }
        }
    }
}

impl Time {
    /// The value on the clock as a request writes it, which `parse` gives back at the same `end`: a second stands for
    /// its first or its last millisecond, and another one is written.
    pub fn written(self, end: End) -> String {
        let at = match self {
            Time::At(at) => at,
            Time::Back(span) => return span.to_string(),
        };
        let (s, ms) = (at / 1_000, at % 1_000);
        let day = Date::from_days(i64::try_from(s / SECONDS_A_DAY).unwrap_or(0));
        let of_day = s % SECONDS_A_DAY;
        let (h, m, s) = (of_day / 3_600, of_day / 60 % 60, of_day % 60);
        let is_whole = ms
            == match end {
                End::First => 0,
                End::Last => 999,
            };
        let fraction = match is_whole {
            true => String::new(),
            false => format!(".{ms:03}"),
        };
        format!("{day}T{h:02}:{m:02}:{s:02}{fraction}Z")
    }
}

impl Span {
    fn hours(self) -> u64 {
        match self {
            Span::Hours(n) => u64::from(n),
            Span::Days(n) => u64::from(n) * 24,
        }
    }

    /// A whole number and a unit; never 0, which would be no span.
    fn parse(text: &str) -> Option<Span> {
        match quantity(text)? {
            (0, _) => None,
            (n, "h" | "hour" | "hours") => Some(Span::Hours(n)),
            (n, "d" | "day" | "days") => Some(Span::Days(n)),
            _ => None,
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Span::Hours(0) => f.write_str(NOW),
            Span::Hours(n) => write!(f, "{n}h"),
            Span::Days(n) => write!(f, "{n}d"),
        }
    }
}

/// A whole number and the word of its unit: `30d` and `30 days` alike.
pub fn quantity(text: &str) -> Option<(u32, &str)> {
    let end = text.find(|c: char| !c.is_ascii_digit())?;
    let (digits, unit) = text.split_at(end);
    Some((digits.parse().ok()?, unit.trim_start_matches(' ')))
}

/// Reads one time value of a read: Unix seconds, a day, a month, an RFC 3339 instant with `Z`, `now`, or a span back
/// from it.
/// The reason of a refusal never repeats the text.
pub fn parse(text: &str, axis: Axis, end: End) -> Result<Time, String> {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        let seconds = text.parse::<u64>().ok();
        return match (axis, seconds) {
            (Axis::CreatedAt, Some(s)) => Ok(Time::At(s)),
            (Axis::CreatedAt, None) => {
                Err("not a whole number of seconds from 0 to 2^64 - 1".to_owned())
            }
            (Axis::Clock, Some(s)) if s < YEAR_3001 => Ok(Time::At(second(s, axis, end))),
            (Axis::Clock, _) => Err("after the year 3000: an integer is seconds".to_owned()),
        };
    }
    if let Ok(period) = DayOrMonth::parse(text) {
        let day = match end {
            End::First => period.first(),
            End::Last => period.last(),
        };
        let start = u64::try_from(day.days())
            .map_err(|_| before_1970())?
            .saturating_mul(SECONDS_A_DAY);
        let s = match end {
            End::First => start,
            End::Last => start + (SECONDS_A_DAY - 1),
        };
        return Ok(Time::At(second(s, axis, end)));
    }
    if text == NOW {
        return Ok(Time::Back(Span::Hours(0)));
    }
    if let Some(span) = Span::parse(text) {
        return Ok(Time::Back(span));
    }
    instant(text, axis, end)
}

/// The second `s` on `axis`: on the clock its first or its last millisecond.
fn second(s: u64, axis: Axis, end: End) -> u64 {
    match (axis, end) {
        (Axis::CreatedAt, _) => s,
        (Axis::Clock, End::First) => s * 1000,
        (Axis::Clock, End::Last) => s * 1000 + 999,
    }
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction]Z`.
fn instant(text: &str, axis: Axis, end: End) -> Result<Time, String> {
    let unknown = || {
        "not Unix seconds, a day 2026-11-28, a month 2026-11, a UTC time 2026-11-28T14:03:11Z, a span 24h or \"7 days\", or now"
            .to_owned()
    };
    let (day, clock) = text.split_once('T').ok_or_else(unknown)?;
    let clock = clock.strip_suffix('Z').ok_or_else(unknown)?;
    let (hms, fraction) = match clock.split_once('.') {
        Some((hms, fraction)) => (hms, Some(fraction)),
        None => (clock, None),
    };
    let fields: Vec<&str> = hms.split(':').collect();
    let field = |i: usize, below: u64| {
        fields
            .get(i)
            .filter(|t| t.len() == 2)
            .and_then(|t| number::<u64>(t))
            .filter(|v| *v < below)
    };
    let (Some(h), Some(m), Some(s), 3) = (field(0, 24), field(1, 60), field(2, 60), fields.len())
    else {
        return Err(unknown());
    };
    let days = Date::parse_day(day).ok_or_else(unknown)?.days();
    let days = u64::try_from(days).map_err(|_| before_1970())?;
    let s = days * SECONDS_A_DAY + h * 3600 + m * 60 + s;
    let Some(fraction) = fraction else {
        return Ok(Time::At(second(s, axis, end)));
    };
    let ms = (1..=3)
        .contains(&fraction.len())
        .then(|| number::<u64>(&format!("{fraction:0<3}")))
        .flatten();
    match (axis, ms) {
        (Axis::Clock, Some(ms)) => Ok(Time::At(s * 1000 + ms)),
        (Axis::Clock, None) => Err("a fraction of a second has 1 to 3 digits".to_owned()),
        (Axis::CreatedAt, _) => {
            Err("created_at has whole seconds: write the time without a fraction".to_owned())
        }
    }
}

fn before_1970() -> String {
    "before 1970-01-01, the first time that a record holds".to_owned()
}

/// A time value of a resource with no finer grain (docs/spec/api.md#time-values): a day or a month.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DayOrMonth {
    Day(Date),
    /// The first day of the month.
    Month(Date),
}

impl DayOrMonth {
    pub fn parse(text: &str) -> Result<DayOrMonth, String> {
        Date::parse_day(text)
            .map(DayOrMonth::Day)
            .or_else(|| Date::parse_month(text).map(DayOrMonth::Month))
            .ok_or_else(|| "not a day 2026-11-28 or a month 2026-11".to_owned())
    }

    pub fn first(self) -> Date {
        match self {
            DayOrMonth::Day(day) | DayOrMonth::Month(day) => day,
        }
    }

    pub fn last(self) -> Date {
        match self {
            DayOrMonth::Day(day) => day,
            DayOrMonth::Month(day) => Date::from_days(day.next_month().days() - 1),
        }
    }
}

/// `text` as a month `YYYY-MM`: its first and its last second of `created_at`.
pub fn month(text: &str) -> Result<(u64, u64), String> {
    let refused = || "not a month 2026-11".to_owned();
    if Date::parse_month(text).is_none() {
        return Err(refused());
    }
    match (
        parse(text, Axis::CreatedAt, End::First)?,
        parse(text, Axis::CreatedAt, End::Last)?,
    ) {
        (Time::At(first), Time::At(last)) => Ok((first, last)),
        _ => Err(refused()),
    }
}

/// A calendar day in UTC; `YYYY-MM-DD` in a document.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(into = "String", try_from = "String")]
pub struct Date {
    year: i32,
    month: u32,
    day: u32,
}

impl From<Date> for String {
    fn from(day: Date) -> String {
        day.to_string()
    }
}

impl TryFrom<String> for Date {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Date, Self::Error> {
        Date::parse_day(&text).ok_or("no day as YYYY-MM-DD")
    }
}

impl Date {
    /// A valid day of the proleptic Gregorian calendar, years 1 to 9999.
    pub fn new(year: i32, month: u32, day: u32) -> Option<Date> {
        ((1..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=days_in(year, month)).contains(&day))
        .then_some(Date { year, month, day })
    }

    /// `YYYY-MM-DD`, four digits of year.
    pub fn parse_day(text: &str) -> Option<Date> {
        let (y, m, d) = (text.get(..4)?, text.get(5..7)?, text.get(8..)?);
        if text.len() != 10 || text.as_bytes()[4] != b'-' || text.as_bytes()[7] != b'-' {
            return None;
        }
        Date::new(number(y)?, number(m)?, number(d)?)
    }

    /// `YYYY-MM`: the first day of the month.
    pub fn parse_month(text: &str) -> Option<Date> {
        let (y, m) = (text.get(..4)?, text.get(5..)?);
        if text.len() != 7 || text.as_bytes()[4] != b'-' {
            return None;
        }
        Date::new(number(y)?, number(m)?, 1)
    }

    /// Year, month from 1, day from 1.
    pub fn ymd(self) -> (i32, u32, u32) {
        (self.year, self.month, self.day)
    }

    pub fn days_ago(self, n: u32) -> Date {
        Date::from_days(self.days() - i64::from(n))
    }

    /// The same day `n` months earlier; a day that the month does not have becomes its last day.
    pub fn months_ago(self, n: u32) -> Date {
        let index = i64::from(self.year) * 12 + i64::from(self.month) - 1 - i64::from(n);
        let year = i32::try_from(index.div_euclid(12)).unwrap_or(1).max(1);
        let month = u32::try_from(index.rem_euclid(12)).unwrap_or(0) + 1;
        Date {
            year,
            month,
            day: self.day.min(days_in(year, month)),
        }
    }

    /// The first day of the month that is `n` months later; `None`: after the year 9999.
    pub fn months_ahead(self, n: u32) -> Option<Date> {
        let index = i64::from(self.year) * 12 + i64::from(self.month) - 1 + i64::from(n);
        let year = i32::try_from(index / 12).ok()?;
        Date::new(year, u32::try_from(index % 12).ok()? + 1, 1)
    }

    /// The first day of the next month.
    pub fn next_month(self) -> Date {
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

    /// The first day of its month.
    pub fn month_start(self) -> Date {
        Date { day: 1, ..self }
    }

    /// Its first instant, Unix ms.
    pub fn start_ms(self) -> i64 {
        self.days() * 86_400_000
    }

    /// Days since 1970-01-01.
    pub fn days(self) -> i64 {
        let y = i64::from(self.year) - i64::from(self.month <= 2);
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(self.day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    pub fn from_days(days: i64) -> Date {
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

/// A month of `created_at`, or all time before 2020, or all from 2040: by this the record parts its events, but for the
/// kinds of `policy::STANDING`, which are apart whatever their time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Partition(u32);

impl Partition {
    pub const BEFORE_2020: Partition = Partition(0);
    pub const FROM_2040: Partition = Partition(1);

    pub fn of(created_at: u64) -> Partition {
        match created_at {
            ..1_577_836_800 => Partition::BEFORE_2020,
            2_208_988_800.. => Partition::FROM_2040,
            _ => {
                let day = Date::from_days((created_at / SECONDS_A_DAY).cast_signed());
                Partition(day.year.unsigned_abs() * 100 + day.month)
            }
        }
    }

    /// The partition with the value `value`: 0, 1, or `YYYYMM` of a month of the calendar.
    pub fn new(value: u32) -> Option<Partition> {
        let month = |v: u32| Date::new(i32::try_from(v / 100).ok()?, v % 100, 1);
        (value <= 1 || month(value).is_some_and(|m| m.year >= 1970)).then_some(Partition(value))
    }

    /// As `mon(created_at)` gives it in the engine.
    pub const fn value(self) -> u32 {
        self.0
    }

    /// Each one that `of` gives, in the order of time.
    pub fn all() -> impl Iterator<Item = Partition> {
        let months = (2020..2040).flat_map(|year| (1..=12).map(move |month| year * 100 + month));
        let months = months.map(Partition);
        std::iter::once(Partition::BEFORE_2020)
            .chain(months)
            .chain([Partition::FROM_2040])
    }

    /// Its place among the partitions that `of` gives, in the order of time: 0 before 2020, 1 for 2020-01.
    pub(crate) fn ordinal(self) -> u32 {
        match self {
            Partition::BEFORE_2020 => 0,
            Partition::FROM_2040 => 20 * 12 + 1,
            Partition(value) => (value / 100).saturating_sub(2020) * 12 + value % 100,
        }
    }

    /// The first second of `created_at` in it.
    pub fn start(self) -> u64 {
        *self.seconds().start()
    }

    /// The first and the last second of `created_at` in it.
    pub fn seconds(self) -> RangeInclusive<u64> {
        let start = |date: Date| u64::try_from(date.start_ms() / 1000).unwrap_or(0);
        match self {
            Partition::BEFORE_2020 => 0..=1_577_836_799,
            Partition::FROM_2040 => 2_208_988_800..=u64::MAX,
            Partition(value) => {
                let first = Date {
                    year: (value / 100).cast_signed(),
                    month: value % 100,
                    day: 1,
                };
                start(first)..=start(first.next_month()) - 1
            }
        }
    }
}

/// Decimal digits alone: no sign, no space.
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
    use std::time::Duration;

    use super::*;

    // Property: a `created_at` is a date and a time in UTC up to the last second of the year 9999, and past it words, for
    // any number that an author can sign. Source of truth: `date -u -d @<seconds> '+%F %T'`.
    #[test]
    fn every_created_at_has_a_text() {
        for (seconds, text) in [
            (0, "1970-01-01 00:00:00"),
            (951_782_400, "2000-02-29 00:00:00"),
            (1_795_874_591, "2026-11-28 14:03:11"),
            (253_402_300_799, "9999-12-31 23:59:59"),
            (253_402_300_800, "after year 9999"),
            (u64::MAX / 1000, "after year 9999"),
            (u64::MAX, "after year 9999"),
        ] {
            assert_eq!(created(seconds), text, "{seconds}");
            let day = created_day(seconds);
            assert!(text.starts_with(&day), "{seconds}: {day}");
        }
    }

    // Property: a time on the clock is written so that `parse` gives the same millisecond back at both ends of a range, and
    // a span as it was written. Source of truth: the forms of docs/spec/api.md#time-values, the texts by hand.
    #[test]
    fn written_reads_back() {
        for (ms, end, text) in [
            (0, End::First, "1970-01-01T00:00:00Z"),
            (1_795_874_591_000, End::First, "2026-11-28T14:03:11Z"),
            (1_795_874_591_000, End::Last, "2026-11-28T14:03:11.000Z"),
            (1_795_874_591_999, End::Last, "2026-11-28T14:03:11Z"),
            (1_795_874_591_250, End::First, "2026-11-28T14:03:11.250Z"),
        ] {
            assert_eq!(Time::At(ms).written(end), text);
            assert_eq!(parse(text, Axis::Clock, end), Ok(Time::At(ms)), "{text}");
        }
        for text in ["24h", "30d", "now"] {
            let span = parse(text, Axis::Clock, End::First).unwrap();
            assert_eq!(span.written(End::First), text);
        }
    }

    // Property: a partition holds each of its seconds and no other, over a year end and a leap February; the two at the
    // ends meet the months beside them and hold the first and the last `created_at`; a number that is no month is none.
    // Source of truth: the Unix times of `date -u`, and docs/spec/data.md#conventions.
    #[test]
    fn partition_and_its_seconds() {
        for (value, seconds) in [
            (0, 0..=1_577_836_799),
            (202_001, 1_577_836_800..=1_580_515_199),
            (202_402, 1_706_745_600..=1_709_251_199),
            (202_612, 1_796_083_200..=1_798_761_599),
            (203_912, 2_206_310_400..=2_208_988_799),
            (1, 2_208_988_800..=u64::MAX),
        ] {
            let partition = Partition::new(value).unwrap();
            assert_eq!(partition.value(), value);
            assert_eq!(partition.seconds(), seconds);
            for second in [*seconds.start(), *seconds.end()] {
                assert_eq!(Partition::of(second), partition, "{second}");
            }
        }
        for no_month in [2, 12, 196_912, 202_600, 202_613, 9_999_912] {
            assert_eq!(Partition::new(no_month), None, "{no_month}");
        }
    }

    // Property: a time converts to Unix milliseconds on both sides of 1970-01-01, a part of a millisecond is cut toward
    // it, and two times a second apart on its two sides stay a second apart. Source of truth: the epoch arithmetic,
    // computed by hand.
    #[test]
    fn unix_ms_on_both_sides_of_1970() {
        let ms = Duration::from_millis;
        assert_eq!(unix_ms(UNIX_EPOCH), 0);
        assert_eq!(
            unix_ms(UNIX_EPOCH + ms(1_800_000_000_123)),
            1_800_000_000_123
        );
        assert_eq!(unix_ms(UNIX_EPOCH - ms(1)), -1);
        assert_eq!(unix_ms(UNIX_EPOCH - ms(1_500)), -1_500);
        let part = Duration::from_micros(999);
        assert_eq!(
            (unix_ms(UNIX_EPOCH + part), unix_ms(UNIX_EPOCH - part)),
            (0, 0)
        );
        let (before, after) = (UNIX_EPOCH - ms(400), UNIX_EPOCH + ms(600));
        assert_eq!(unix_ms(after) - unix_ms(before), 1_000);
    }

    // Property: days since the epoch and the calendar agree in both directions, and month steps clamp to the last
    // day. Source of truth: `date -u -d @<seconds>` of GNU coreutils for the fixed points, computed by hand.
    #[test]
    fn calendar_round_trips() {
        let d = |y, m, day| Date::new(y, m, day).unwrap();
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

    // Property: each form of a time value gives the instant that the table says, at both ends and on both axes. Source of
    // truth: docs/spec/api.md#time-values, and `date -u -d <time> +%s` of GNU coreutils: 2026-02-01T00:00:00Z is
    // 1769904000, 2026-02-28T23:59:59Z 1772323199 (28 days), 2026-11-28T00:00:00Z 1795824000, 2026-11-28T23:59:59Z
    // 1795910399, 2026-11-28T14:03:11Z 1795874591, 9999-12-31T23:59:59Z 253402300799.
    #[test]
    fn forms() {
        let at = |text: &str, axis, end| match parse(text, axis, end) {
            Ok(Time::At(at)) => at,
            other => panic!("{text}: {other:?}"),
        };
        for (text, first, last) in [
            ("0", 0, 0),
            ("1795874591", 1_795_874_591, 1_795_874_591),
            ("2026-11-28", 1_795_824_000, 1_795_910_399),
            ("2026-02", 1_769_904_000, 1_772_323_199),
            ("2026-11-28T14:03:11Z", 1_795_874_591, 1_795_874_591),
            ("9999-12-31", 253_402_214_400, 253_402_300_799),
        ] {
            assert_eq!(at(text, Axis::CreatedAt, End::First), first, "{text}");
            assert_eq!(at(text, Axis::CreatedAt, End::Last), last, "{text}");
            assert_eq!(at(text, Axis::Clock, End::First), first * 1000, "{text}");
            assert_eq!(
                at(text, Axis::Clock, End::Last),
                last * 1000 + 999,
                "{text}"
            );
        }
        for (text, ms) in [
            ("2026-11-28T14:03:11.250Z", 1_795_874_591_250),
            ("2026-11-28T14:03:11.2Z", 1_795_874_591_200),
            ("2026-11-28T14:03:11.000Z", 1_795_874_591_000),
        ] {
            for end in [End::First, End::Last] {
                assert_eq!(at(text, Axis::Clock, end), ms, "{text}");
            }
        }
        // an author can sign any number
        assert_eq!(
            at("18446744073709551615", Axis::CreatedAt, End::Last),
            u64::MAX
        );
        assert_eq!(
            at("1795874591000", Axis::CreatedAt, End::First),
            1_795_874_591_000
        );
        assert_eq!(
            at("32535215999", Axis::Clock, End::First),
            32_535_215_999_000
        );
        assert_eq!(month("2026-02"), Ok((1_769_904_000, 1_772_323_199)));
        for bad in ["2026-02-01", "2026", "24h", "", "2026-13"] {
            assert!(month(bad).is_err(), "{bad}");
        }
    }

    // Property: a span goes back from the request, keeps its words, and never passes 1970. Source of truth: arithmetic
    // by hand.
    #[test]
    fn spans() {
        let now_ms = 1_796_083_199_999;
        for (text, short, hours) in [
            ("1h", "1h", 1),
            ("1 hour", "1h", 1),
            ("24 hours", "24h", 24),
            ("24h", "24h", 24),
            ("30d", "30d", 720),
            ("30days", "30d", 720),
            ("30 days", "30d", 720),
            ("now", "now", 0),
        ] {
            let span = parse(text, Axis::Clock, End::Last).unwrap();
            assert_eq!(
                span.resolve(Axis::Clock, now_ms),
                1_796_083_199_999 - hours * 3_600_000
            );
            assert_eq!(
                span.resolve(Axis::CreatedAt, now_ms),
                1_796_083_199 - hours * 3_600
            );
            match span {
                Time::Back(span) => assert_eq!(span.to_string(), short),
                Time::At(at) => panic!("{text}: {at}"),
            }
        }
        let longest = parse("4294967295d", Axis::Clock, End::First).unwrap();
        assert_eq!(longest.resolve(Axis::Clock, now_ms), 0);
        assert_eq!(longest.resolve(Axis::CreatedAt, -5), 0);
    }

    // Property: every other text is refused on both axes with a reason that does not repeat it, an instant with a
    // fraction on `created_at` and an integer in milliseconds on the clock with their own hints. Source of truth: the
    // table of docs/spec/api.md#time-values.
    #[test]
    fn no_other_form() {
        for bad in [
            "",
            " ",
            "Now",
            "all",
            "none",
            "-1",
            "+1",
            "1.5",
            "0d",
            "0h",
            "d",
            "-3d",
            "3w",
            "1.5d",
            "0 days",
            "0 hours",
            "180 weeks",
            "99999999999d",
            "18446744073709551616",
            "2025-1",
            "2026-13",
            "2026-02-30",
            "2025-11-28 14:03:11Z",
            "2025-11-28T14:03:11",
            "2025-11-28T14:03:11+02:00",
            "2025-11-28T24:00:00Z",
            "2025-11-28T14:60:00Z",
            "2025-11-28T14:03Z",
            "2025-11-28T14:03:11:12Z",
            "2025-11-28T14:03:11.Z",
            "2025-11-28T14:03:11.2501Z",
            "2025-11-28T14:03:11.+1Z",
            "2025-11-28T14:03:11,250Z",
            "2025-11-28t14:03:11z",
            "1969-12-31",
            "1969-12",
            "1969-12-31T23:59:59Z",
            "٢٠٢٦-١١",
            "2025-11-28\u{0}",
        ] {
            for axis in [Axis::CreatedAt, Axis::Clock] {
                for end in [End::First, End::Last] {
                    let reason = parse(bad, axis, end).unwrap_err();
                    assert!(bad.len() < 5 || !reason.contains(bad), "{bad}: {reason}");
                }
            }
        }
        let reason = |text, axis| parse(text, axis, End::First).unwrap_err();
        assert!(reason("2026-11-28T14:03:11.250Z", Axis::CreatedAt).contains("whole seconds"));
        for ms in ["1795874591250", "32535216000"] {
            assert!(
                reason(ms, Axis::Clock).contains("an integer is seconds"),
                "{ms}"
            );
        }
    }

    // Property: a resource with no finer grain takes a day and a month, both ends included, and no other form. Source of
    // truth: docs/spec/api.md#time-values.
    #[test]
    fn periods() {
        let ends = |text: &str| {
            let period = DayOrMonth::parse(text).unwrap();
            (period.first().to_string(), period.last().to_string())
        };
        let days = |first: &str, last: &str| (first.to_owned(), last.to_owned());
        assert_eq!(ends("2026-11-28"), days("2026-11-28", "2026-11-28"));
        assert_eq!(ends("2024-02"), days("2024-02-01", "2024-02-29"));
        assert_eq!(ends("2026-12"), days("2026-12-01", "2026-12-31"));
        for bad in [
            "1795874591",
            "24h",
            "2026-11-28T14:03:11Z",
            "now",
            "2026-02-30",
            "",
        ] {
            assert!(DayOrMonth::parse(bad).is_err(), "{bad}");
        }
    }
}
