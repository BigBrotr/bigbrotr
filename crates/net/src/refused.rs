//! Which answers of a relay are refusals, and the relay's own wait in them (docs/spec/collect.md#backoff,
//! docs/spec/census.md#refused). Pure: the caller passes the answer and, for a `Retry-After` date, the time. The class
//! itself is `core::refusal`, one for collect and the census. Every text here is relay input: it is read for its
//! class and its number, never kept or logged.

use bigbrotr_core::refusal::Refusal;

/// One answer of a relay that can be a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer<'a> {
    /// The WebSocket upgrade answered `status` instead of `101`, with the value of its `Retry-After` header.
    Upgrade {
        status: u16,
        retry_after: Option<&'a str>,
    },
    /// `CLOSED`, with its message and its NIP-01 params element.
    Closed {
        message: &'a str,
        params: Option<&'a str>,
    },
    /// `NOTICE`. `answered`: the request that it can answer got another answer (a frame of its subscription).
    Notice { text: &'a str, answered: bool },
}

/// The refused class of `answer`, or `None` for an answer outside it (a failure or no answer to judge).
pub fn classify(answer: &Answer<'_>) -> Option<Refusal> {
    match *answer {
        Answer::Upgrade {
            status,
            retry_after,
        } => Refusal::from_upgrade(status, retry_after.is_some()),
        Answer::Closed { message, .. } => Refusal::from_closed(message),
        Answer::Notice { text, answered } => Refusal::from_notice(text, answered),
    }
}

/// The relay's own wait in `answer`, in seconds, rounded up: `Retry-After` (seconds, or an HTTP date against
/// `unix_ms`; a date already past is 0), or the milliseconds of a `rate-limited:` `CLOSED` (NIP-01: a decimal
/// string of a positive integer with no leading zero). `None`: no value, or a value in no such form. Values past
/// `u32` are `u32::MAX`; `core::refusal::Pause` obeys at most 24 h.
pub fn own_wait_s(answer: &Answer<'_>, unix_ms: i64) -> Option<u32> {
    match *answer {
        Answer::Upgrade {
            retry_after: Some(value),
            ..
        } => {
            let value = value.trim();
            match digits(value) {
                Some(s) => Some(u32::try_from(s).unwrap_or(u32::MAX)),
                None => {
                    let left_ms = http_date_ms(value)?.saturating_sub(unix_ms).max(0);
                    Some(seconds_up(u64::try_from(left_ms).unwrap_or(0)))
                }
            }
        }
        Answer::Closed {
            message,
            params: Some(ms),
        } if Refusal::from_closed(message).is_some() && !ms.starts_with('0') => {
            digits(ms).map(seconds_up)
        }
        _ => None,
    }
}

/// The value of a string of ASCII digits only, at most `u64::MAX`.
fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Only digits: a parse error is a value past u64.
    Some(s.parse().unwrap_or(u64::MAX))
}

fn seconds_up(ms: u64) -> u32 {
    u32::try_from(ms.div_ceil(1000)).unwrap_or(u32::MAX)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The Unix milliseconds of an HTTP date in the form that RFC 9110 has senders write (IMF-fixdate,
/// `Sun, 06 Nov 1994 08:49:37 GMT`); the obsolete forms give `None`.
pub(crate) fn http_date_ms(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.split(' ').collect();
    let [weekday, day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    if weekday.len() != 4 || !weekday.ends_with(',') || day.len() != 2 || year.len() != 4 {
        return None;
    }
    let day = digits(day).filter(|d| (1..=31).contains(d))?;
    let month = MONTHS.iter().position(|m| m == month)?;
    let year = i64::try_from(digits(year)?).ok()?;
    let hms: Vec<u64> = time
        .split(':')
        .map(|p| digits(p).filter(|_| p.len() == 2))
        .collect::<Option<_>>()?;
    let [h, m, sec] = hms.as_slice() else {
        return None;
    };
    if *h > 23 || *m > 59 || *sec > 60 {
        return None;
    }
    let month = u32::try_from(month).ok()? + 1;
    let days = days_from_civil(year, month, u32::try_from(day).ok()?);
    let s = days * 86_400 + i64::try_from(*h * 3_600 + *m * 60 + *sec).ok()?;
    Some(s * 1000)
}

/// Days since 1970-01-01 of a date of the proleptic Gregorian calendar (H. Hinnant, `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    // March is month 0, so the leap day is the last day of the year.
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}
