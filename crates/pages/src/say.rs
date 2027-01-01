//! How a number, a share, a size and a time are written: once, for the page and for the terminal.

use std::cmp::Ordering;

use bigbrotr_core::num;
use bigbrotr_core::time::{AFTER_9999, Date};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// The first second of the year 10000.
const YEAR_10000: u64 = 253_402_300_800;

/// `585,204,118`
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `1 relay`, `214 relays`
pub fn many(n: u64, one: &str, more: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { more })
}

/// `+58`, `−4`; nothing when it is the same.
pub fn change(now: u64, before: u64) -> String {
    match now.cmp(&before) {
        Ordering::Greater => format!("+{}", count(now - before)),
        Ordering::Less => format!("−{}", count(before - now)),
        Ordering::Equal => String::new(),
    }
}

/// `82.7 %`, `0.04 %`. A part never reads as nothing or as the whole.
pub fn share(ratio: f64) -> String {
    let percent = num::percent(ratio);
    match percent {
        p if p > 0.0 && p < 0.01 => "< 0.01 %".to_owned(),
        p if p > 0.0 && p < 0.1 => format!("{p:.2} %"),
        p => format!("{p:.1} %"),
    }
}

/// The size of an event or of a message: `184 bytes`, `64 KB`, `1.2 MB`. 1 KB is 1,024 bytes, as relays state their limits.
pub fn size(bytes: u64) -> String {
    const KB: u64 = 1024;
    match bytes {
        0..KB => many(bytes, "byte", "bytes"),
        KB..1_048_576 => format!("{} KB", count((bytes + KB / 2) / KB)),
        _ => format!("{:.1} MB", num::float(bytes) / 1_048_576.0),
    }
}

/// `0.8 s`, `41 s`, `17 min`, `2 h`, `3 days`, `2 months`, `2 years`
pub fn span(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..10 => format!("{}.{} s", s, ms % 1000 / 100),
        10..MINUTE => format!("{s} s"),
        MINUTE..HOUR => format!("{} min", s / MINUTE),
        HOUR..DAY => format!("{} h", s / HOUR),
        _ => days(s / DAY),
    }
}

fn days(n: u64) -> String {
    match n {
        0..100 => many(n, "day", "days"),
        100..730 => many(n / 30, "month", "months"),
        _ => many(n / 365, "year", "years"),
    }
}

/// `41 s ago`, `1 h ago`, `yesterday`, `47 days ago`; `in 3 days` for a time that an author wrote ahead. Unix seconds.
pub fn ago(at: u64, now: u64) -> String {
    if at > now {
        return format!("in {}", span((at - now).saturating_mul(1000)));
    }
    match (now - at, now / DAY - at / DAY) {
        (s @ 0..MINUTE, _) => format!("{s} s ago"),
        (s @ MINUTE..DAY, _) => format!("{} ago", span(s * 1000)),
        (_, 1) => "yesterday".to_owned(),
        (_, n) => format!("{} ago", days(n)),
    }
}

/// As `ago` while it is of today or yesterday, then the time itself: `2 Dec, 18:02`.
pub fn near(at: u64, now: u64) -> String {
    if at <= now && now / DAY - at / DAY > 1 {
        minute(at, now)
    } else {
        ago(at, now)
    }
}

/// `14 Nov 2026, 09:12:40 UTC`
pub fn moment(at: u64) -> String {
    match date(at) {
        Some(date) => format!("{}, {} UTC", day(date), clock(at)),
        None => AFTER_9999.to_owned(),
    }
}

/// `14 Nov, 09:12:41`, with the year when it is not the one of `now`.
pub fn second(at: u64, now: u64) -> String {
    let Some(date) = date(at) else {
        return AFTER_9999.to_owned();
    };
    let day = day(date);
    let this_year = format!(" {}", now_year(now));
    format!("{}, {}", day.trim_end_matches(&this_year), clock(at))
}

/// `second` without its seconds.
pub fn minute(at: u64, now: u64) -> String {
    let text = second(at, now);
    match text.rsplit_once(':') {
        Some((minute, _)) => minute.to_owned(),
        None => text,
    }
}

/// `14 Nov 2026`
pub fn day(date: Date) -> String {
    let (_, _, day) = date.ymd();
    format!("{day} {}", month(date))
}

/// `Nov 2026`
pub fn month(date: Date) -> String {
    let (year, month, _) = date.ymd();
    let name = usize::try_from(month).ok().and_then(|m| MONTHS.get(m - 1));
    format!("{} {year}", name.unwrap_or(&""))
}

/// The day of a time, `None` after the year 9999: an author can sign any number.
pub fn date(at: u64) -> Option<Date> {
    let days = i64::try_from(at / DAY).ok()?;
    (at < YEAR_10000).then(|| Date::from_days(days))
}

fn now_year(now: u64) -> i32 {
    date(now).map_or(0, |date| date.ymd().0)
}

fn clock(at: u64) -> String {
    let s = at % DAY;
    format!("{:02}:{:02}:{:02}", s / HOUR, s / MINUTE % 60, s % MINUTE)
}

/// What the values of a chart are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Count,
    /// A ratio, 1 is the whole.
    Share,
    Seconds,
    Bytes,
}

/// A value of a chart: `1,204`, `22.1 M`, `43.0 %`, `1.2 s`.
pub fn amount(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Count if value >= 1e6 => format!("{:.1} M", value / 1e6),
        Unit::Count if value.fract() != 0.0 => format!("{value:.1}"),
        Unit::Count => count(num::whole(value)),
        Unit::Share => share(value),
        Unit::Seconds => span(num::whole(value * 1000.0)),
        Unit::Bytes => size(num::whole(value)),
    }
}

/// `short text note` as the start of a title or a cell.
pub fn capital(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
