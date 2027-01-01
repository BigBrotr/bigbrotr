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

/// A count that can be too high: `about 24,000,000`, with the digits that say something.
pub fn about(n: u64) -> String {
    format!("about {}", count(rounded(n)))
}

/// Its first three digits, and then zeros.
pub(crate) fn rounded(n: u64) -> u64 {
    let step = 10_u64.pow(n.checked_ilog10().unwrap_or(0).saturating_sub(2));
    (n + step / 2) / step * step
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

/// How a count moved: `+6.3 %`, and `−4` where a percent of few would say too much. A share moves in points (`+2.4`).
pub fn moved(now: f64, before: f64, unit: Unit) -> String {
    /// From so many on, a change is a percent.
    const MANY: f64 = 1_000.0;
    let by = match unit {
        Unit::Count | Unit::Bytes if before < MANY => {
            return change(num::whole(now), num::whole(before));
        }
        Unit::Count | Unit::Bytes => 100.0 * (now / before - 1.0),
        Unit::Share => 100.0 * (now - before),
        Unit::Seconds | Unit::Average => now - before,
    };
    let sign = match format!("{:.1}", by.abs()) {
        nothing if nothing == "0.0" => return nothing,
        _ if by < 0.0 => "−",
        _ => "+",
    };
    let percent = if matches!(unit, Unit::Count | Unit::Bytes) {
        " %"
    } else {
        ""
    };
    format!("{sign}{:.1}{percent}", by.abs())
}

/// A step of a number: `1`, `2 to 4`, `100 or more`, `1 to 24 h`, `1 KB or more`.
pub fn range(from: Option<u64>, to: Option<u64>, unit: Unit) -> String {
    let one = |n: u64| match unit {
        Unit::Seconds => span(n * 1000).replace(".0 ", " "),
        unit => amount(num::float(n), unit),
    };
    match (from, to) {
        (Some(from), Some(to)) if from == to => one(from),
        (Some(from), Some(to)) => {
            let (from, to) = (one(from), one(to));
            // `1 to 5 s`, not `1 s to 5 s`
            let short = match (from.split_once(' '), to.split_once(' ')) {
                (Some((n, a)), Some((_, b))) if a == b => n.to_owned(),
                _ => from,
            };
            format!("{short} to {to}")
        }
        (Some(from), None) if unit == Unit::Seconds => format!("more than {}", one(from)),
        (Some(from), None) => format!("{} or more", one(from)),
        (None, Some(to)) => format!("up to {}", one(to)),
        (None, None) => "any".to_owned(),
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
        1_048_576..1_073_741_824 => format!("{:.1} MB", num::float(bytes) / 1_048_576.0),
        1_073_741_824..1_099_511_627_776 => {
            format!("{:.1} GB", num::float(bytes) / 1_073_741_824.0)
        }
        _ => format!("{:.2} TB", num::float(bytes) / 1_099_511_627_776.0),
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

/// How fast something answers: `112 ms`, `4.1 s`.
pub fn quick(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        span(ms)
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

/// `3 Dec`, with the year when it is not the one of `now`.
pub fn short_day(at: u64, now: u64) -> String {
    let this_year = format!(" {}", now_year(now));
    match date(at) {
        Some(date) => day(date).trim_end_matches(&this_year).to_owned(),
        None => AFTER_9999.to_owned(),
    }
}

/// `14 Nov, 09:12:41`, with the year when it is not the one of `now`.
pub fn second(at: u64, now: u64) -> String {
    match date(at) {
        Some(_) => format!("{}, {}", short_day(at, now), clock(at)),
        None => AFTER_9999.to_owned(),
    }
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

/// `10:15 UTC`
pub(crate) fn hour(at: u64) -> String {
    let of_day = at % DAY;
    format!("{:02}:{:02} UTC", of_day / HOUR, of_day / MINUTE % 60)
}

pub(crate) fn clock(at: u64) -> String {
    let s = at % DAY;
    format!("{:02}:{:02}:{:02}", s / HOUR, s / MINUTE % 60, s % MINUTE)
}

/// What the values of a chart are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Count,
    /// A ratio, 1 is the whole.
    Share,
    /// So many for each one: `3.6` relays of an event.
    Average,
    Seconds,
    Bytes,
}

/// A value of a chart: `1,204`, `22.1 M`, `43.0 %`, `1.2 s`.
pub fn amount(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Count if value >= 1e6 => format!("{:.1} M", value / 1e6),
        Unit::Count => count(num::whole(value)),
        Unit::Average => format!("{value:.1}"),
        Unit::Share => share(value),
        Unit::Seconds => span(num::whole(value * 1000.0)),
        Unit::Bytes => size(num::whole(value)),
    }
}

/// The same with a count to its last digit, as it stands in a table: `22,060,000`.
pub fn exact(value: f64, unit: Unit) -> String {
    match unit {
        Unit::Count => count(num::whole(value)),
        unit => amount(value, unit),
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
