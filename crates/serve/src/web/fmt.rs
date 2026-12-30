//! One form for each value of a page (docs/spec/web.md#conventions). A function that gives `Html` writes the markup of
//! the design system: digits in the mono face, their unit in the text face, an exact value in the title.

use bigbrotr_core::doc::RelaySighting;
use bigbrotr_core::num;
pub(super) use bigbrotr_core::num::float;
pub(super) use bigbrotr_core::visible_json;
use std::cmp::Ordering;
use std::fmt::Write;

use askama::Template;
use bigbrotr_core::time::{self, DayOrMonth};
use bigbrotr_core::{Access, is_hidden};

use super::html::{self, Html};

/// How a sighting came: its method, with `auth` when the relay gave the event only after a login, as `bigbrotr event`
/// says it.
pub(super) fn way(seen: &RelaySighting) -> String {
    let method = seen.method.as_str();
    match seen.access {
        Access::Anon => method.to_owned(),
        Access::Auth => format!("{method} {}", Access::Auth.as_str()),
    }
}

/// Text of a stranger (a name, a URL, a content) with each character that a reader does not see, or that turns the
/// line around it, as a visible escape `\u{202e}`. A template still escapes the result.
pub fn visible(text: &str) -> String {
    escaped(text, |out, c| write!(out, "\\u{{{:04x}}}", u32::from(c)))
}

/// `text` as a sentence: a capital first, and a full stop.
pub(super) fn sentence(text: &str) -> String {
    let mut rest = text.chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    let said: String = first.chain(rest).collect();
    if said.ends_with(['.', '?']) {
        said
    } else {
        format!("{said}.")
    }
}

/// The characters of a stranger's text where it stands beside other things: a name of 64, as a document cuts it, and its "…".
pub(super) const STATED: usize = 65;

/// `visible`, and of a long text its start and its end with "…" between them: two texts with the same start do not read the
/// same. For a cell, a line or the key of a chart. The text is whole on the page of the relay or the author that states it,
/// and in the documents.
pub(super) fn stated(text: &str) -> String {
    if text.chars().nth(STATED).is_none() {
        let shown = visible(text);
        if shown.chars().nth(STATED).is_none() {
            return shown;
        }
    }
    let end = STATED / 3;
    let shown = |c: char| visible(c.encode_utf8(&mut [0; 4]));
    // the characters of `text` that have room, each whole: a cut inside an escape would show another character
    let within = |chars: &mut dyn Iterator<Item = char>, most: usize| {
        let mut used = 0;
        let parts = chars.map(shown).take_while(|part| {
            used += part.chars().count();
            used <= most
        });
        parts.collect::<Vec<_>>()
    };
    let head = within(&mut text.chars(), STATED - end - 1);
    let mut tail = within(&mut text.chars().rev(), end);
    tail.reverse();
    format!("{}…{}", head.concat(), tail.concat())
}

/// `visible`, as much of it as the page writes in `most` bytes, with "…" after a text that is longer. It ends between two
/// characters of `text`, so never inside an escape.
pub(super) fn first_bytes(text: &str, most: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let said = visible(c.encode_utf8(&mut [0; 4]));
        used += html::bytes(&said);
        if used > most {
            out.push('…');
            break;
        }
        out.push_str(&said);
    }
    out
}

/// The same as a string literal of ClickHouse, quotes included.
pub(super) fn sql_text(text: &str) -> String {
    let text = text.replace('\\', "\\\\").replace('\'', "\\'");
    let text = escaped(&text, |out, c| {
        let mut bytes = [0; 4];
        let bytes = c.encode_utf8(&mut bytes).bytes();
        bytes
            .into_iter()
            .try_for_each(|b| write!(out, "\\x{b:02X}"))
    });
    format!("'{text}'")
}

/// The same as the value of a field of a form: with the references of HTML the form sends the text as it was.
pub(super) fn field(text: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = "{% for (text, code) in parts %}{{ text }}{% if let Some(code) = code %}&#x{{ code }};{% endif %}{% endfor %}",
        ext = "html"
    )]
    struct Field<'a> {
        parts: Vec<(&'a str, Option<String>)>,
    }
    let parts = text.split_inclusive(is_hidden).map(|part| {
        let hidden = part.chars().next_back().filter(|c| is_hidden(*c));
        let code = hidden.map(|c| format!("{:x}", u32::from(c)));
        (part.trim_end_matches(is_hidden), code)
    });
    Html::of(&Field {
        parts: parts.collect(),
    })
}

/// `text` with `escape` in the place of each hidden character.
fn escaped(text: &str, escape: impl Fn(&mut String, char) -> std::fmt::Result) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden(c) {
            // A String takes every write.
            let _ = escape(&mut out, c);
        } else {
            out.push(c);
        }
    }
    out
}

/// `1,993,155`: the default form of a count.
pub use bigbrotr_core::doc::thousands as count;

/// A value and its unit, which never part at the end of a line.
#[derive(Template)]
#[template(
    source = r#"<span class="q"{% if let Some(title) = title %} title="{{ title }}"{% endif %}>{{ value }}<span class="unit">&nbsp;{{ unit }}</span></span>"#,
    ext = "html"
)]
struct Quantity<'a> {
    value: &'a str,
    unit: &'a str,
    title: Option<&'a str>,
}

/// A stored or measured value in the mono face.
#[derive(Template)]
#[template(source = r#"<span class="d">{{ value }}</span>"#, ext = "html")]
struct Value<'a> {
    value: &'a str,
}

/// A count of any width, by value or behind the references of a template.
pub trait Whole {
    fn whole(&self) -> u64;
}

impl<T: Whole> Whole for &T {
    fn whole(&self) -> u64 {
        (*self).whole()
    }
}

macro_rules! whole {
    ($($int:ty),+) => {$(
        impl Whole for $int {
            fn whole(&self) -> u64 {
                u64::from(*self)
            }
        }
    )+};
}
whole!(u8, u16, u32, u64);

impl Whole for usize {
    fn whole(&self) -> u64 {
        u64::try_from(*self).unwrap_or(u64::MAX)
    }
}

/// `1,993,155` as a value.
pub fn number(n: impl Whole) -> Html {
    let value = count(n.whole());
    Html::of(&Value { value: &value })
}

/// A count and what it counts: `1 relay`, `1,993 relays`. `one`: the word for one of them.
pub(super) fn counted(n: impl Whole, one: &str) -> String {
    let n = n.whole();
    format!("{} {}", count(n), things(n, one))
}

/// The word for `n` of what `one` names.
pub(super) fn things(n: impl Whole, one: &str) -> String {
    let s = if n.whole() == 1 { "" } else { "s" };
    format!("{one}{s}")
}

/// `counted` with the count as a value.
pub fn number_of(n: impl Whole, one: &str) -> Html {
    #[derive(Template)]
    #[template(source = "{{ number }}&nbsp;{{ things }}", ext = "html")]
    struct Of {
        number: Html,
        things: String,
    }
    let n = n.whole();
    Html::of(&Of {
        number: number(n),
        things: things(n, one),
    })
}

/// `1 relay`, `1,993 relays`.
pub fn relays(n: impl Whole) -> Html {
    number_of(n, "relay")
}

/// `88 ms`.
pub fn quantity(value: &str, unit: &str) -> Html {
    Html::of(&Quantity {
        value,
        unit,
        title: None,
    })
}

/// `12.4 k`, `24.2 M`, `1.28 billion`, with the exact count in the title: only where the place is short. A count under
/// 10,000 is as short in full.
pub fn rounded(n: impl Whole) -> Html {
    let n = n.whole();
    let exact = count(n);
    // (one unit, its decimals, its word), each up to the count that would read as 1,000 of it
    for (unit, scale, word, below) in [
        (1_000, 10, "k", 999_950),
        (1_000_000, 10, "M", 999_950_000),
        (1_000_000_000, 100, "billion", u64::MAX),
    ] {
        if n < 10_000 {
            break;
        }
        if n >= below && word != "billion" {
            continue;
        }
        let step = unit / scale;
        let parts = n / step + u64::from(n % step >= step / 2);
        let places = if scale == 10 { 1 } else { 2 };
        return Html::of(&Quantity {
            value: &format!("{}.{:0places$}", count(parts / scale), parts % scale),
            unit: word,
            title: Some(&exact),
        });
    }
    Html::of(&Value { value: &exact })
}

/// A share, from a ratio: one decimal (`97.1 %`); above 0 and under 0.1 % two significant digits (`0.00026 %`), so it
/// never reads as zero, and of a part at most 99.9 % (`num::percent`); 0 is `0 %`. A ratio that is no number is `—`: not
/// known.
pub fn share(ratio: f64) -> Html {
    match percent(ratio) {
        Some(value) => quantity(&value, "%"),
        None => Html::of(&Value { value: "—" }),
    }
}

/// The digits of a share.
pub(super) fn percent(ratio: f64) -> Option<String> {
    let v = num::percent(ratio);
    if !v.is_finite() {
        return None;
    }
    if v == 0.0 {
        return Some("0".to_owned());
    }
    if v.abs() >= 0.1 {
        return Some(format!("{v:.1}"));
    }
    // `3.0e-2` after the rounding to two digits: the exponent says how many decimals show them.
    let digits = format!("{v:.1e}");
    let exponent: usize = digits.split_once("e-")?.1.parse().ok()?;
    Some(format!("{v:.*}", exponent + 1))
}

#[derive(Template)]
#[template(
    source = r##"<span class="chg">{% if let Some(way) = way %}<svg class="sign ink" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false"><use href="#s-arrow-{{ way }}"/></svg><span class="sr">{{ way }} </span>{% endif %}{{ size }} on {{ period }} <span class="nowrap">({{ before }})</span></span>"##,
    ext = "html"
)]
struct Change<'a> {
    way: Option<&'static str>,
    size: Html,
    period: &'a str,
    before: Html,
}

/// The change of a count between two closed periods: the way, the percent, the period before and its value, so a reader
/// can check the percent. A difference under 1,000, or after a zero, stands in place of a percent; two equal counts
/// have no way.
pub fn change(now: u64, before: u64, period: &str) -> Html {
    let difference = now.abs_diff(before);
    let size = if difference == 0 {
        Html::text("no change")
    } else if difference < 1_000 || before == 0 {
        Html::of(&Value {
            value: &count(difference),
        })
    } else {
        share(ratio(difference, before))
    };
    Html::of(&Change {
        way: match now.cmp(&before) {
            Ordering::Greater => Some("up"),
            Ordering::Equal => None,
            Ordering::Less => Some("down"),
        },
        size,
        period,
        before: rounded(before),
    })
}

/// How two months that stand side by side were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reading {
    /// The change is that of what was counted.
    Alike,
    /// The month before has low coverage.
    LowBefore,
    /// The later one has it, and its own label says so.
    LowNow,
    /// Other parts of the relays gave the two.
    Apart,
    /// Which relays gave one of the two is not known: a time before the history that was asked for, or an import.
    Unknown,
}

impl Reading {
    /// `low`: the month before, and the later one. `has_changed`: the flag of the document, which also marks two shares of
    /// the relays that are far from each other.
    pub(super) fn of(low: (bool, bool), has_changed: bool) -> Reading {
        match low {
            (true, _) => Reading::LowBefore,
            (false, true) => Reading::LowNow,
            (false, false) if has_changed => Reading::Apart,
            (false, false) => Reading::Alike,
        }
    }
}

/// In the place of a change between two periods that were read from different relays.
pub(super) const APART: &str = "not comparable";
/// The same in "How it is counted" of each page with a change.
pub(super) const CHANGE: &str = "A change is between two periods that have ended. It is not comparable where the two were read from different relays.";

/// What low coverage is, in "How it is counted" of each page with a month.
pub(super) const LOW: &str = "Low coverage: under 80 % of the collected relays gave the month, by their number or \
                              weighted by their events of the three months before. The number can be low because this \
                              installation read less.";

/// `change`, or the value before alone, with the reason, where a percent would be that of the relays that were read.
pub(super) fn against(now: u64, before: u64, period: &str, reading: Reading) -> Html {
    let why = match reading {
        Reading::Alike => return change(now, before, period),
        Reading::LowBefore => ", low coverage",
        Reading::LowNow => "",
        Reading::Apart => return said(&format!("{period}: {}, {APART}", count(before))),
        Reading::Unknown => ", coverage not known",
    };
    said(&format!("{period}: {}{why}", count(before)))
}

/// `part` of `whole`; 0 of nothing.
pub(super) fn ratio(part: u64, whole: u64) -> f64 {
    float(part) / float(whole.max(1))
}

/// The whole part of a float; a number out of the range of a count is the end of the range that it passed.
#[allow(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(super) fn whole(v: f64) -> u64 {
    v as u64
}

/// A number that somebody chose, so it is round and exact: `20 M`, `2 billion`. Another one is in full.
pub(super) fn chosen(n: impl Whole) -> Html {
    let n = n.whole();
    let units = [(1_000_000_000, "billion"), (1_000_000, "M")];
    let unit = units
        .iter()
        .find(|(unit, _)| n > 0 && n.is_multiple_of(*unit));
    unit.map_or_else(
        || number(n),
        |(unit, word)| quantity(&count(n / unit), word),
    )
}

/// The time that a request may take: `5 s`, `1,500 ms`.
pub(super) fn limit(ms: u64) -> Html {
    if ms.is_multiple_of(1000) {
        quantity(&count(ms / 1000), "s")
    } else {
        quantity(&count(ms), "ms")
    }
}

/// How exact the source of an instant is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    /// "as of", a tick: `14:03`.
    Minute,
    /// `created_at`: `14:03:11`.
    Second,
    /// A measured time: `14:03:11.412`.
    Milli,
}

#[derive(Template)]
#[template(
    source = r#"<span class="d"><span class="nowrap">{{ date }}</span> {{ time }}</span><span class="unit utc">&nbsp;UTC</span>"#,
    ext = "html"
)]
struct Instant<'a> {
    date: &'a str,
    time: &'a str,
}

/// `2026-11-28 14:03 UTC`: every instant of a page says UTC and gives the date.
pub fn instant(ms: i64, to: To) -> Html {
    Html::of(&Instant {
        date: &day(ms.div_euclid(DAY_MS)),
        time: &clock(ms, to),
    })
}

/// `created_at` of an event, in seconds: `2026-11-28 14:03:11 UTC`. An author can write any number, and no date is told
/// for one that no calendar writes (`core::time::created`).
pub fn created_at(seconds: u64) -> Html {
    let text = time::created(seconds);
    match text.split_once(' ') {
        Some((date, time)) if text != time::AFTER_9999 => Html::of(&Instant { date, time }),
        _ => Html::text(&text),
    }
}

pub(super) const DAY_MS: i64 = 86_400_000;

/// `2026-11-28 14:03`, where the words around it say UTC.
pub(super) fn moment(ms: i64, to: To) -> String {
    format!("{} {}", day(ms.div_euclid(DAY_MS)), clock(ms, to))
}

/// The time of the day of an instant.
pub(super) fn clock(ms: i64, to: To) -> String {
    let ms = ms.rem_euclid(DAY_MS);
    let minute = format!("{:02}:{:02}", ms / 3_600_000, ms / 60_000 % 60);
    match to {
        To::Minute => minute,
        To::Second => format!("{minute}:{:02}", ms / 1000 % 60),
        To::Milli => format!("{minute}:{:02}.{:03}", ms / 1000 % 60, ms % 1000),
    }
}

/// `2026-12-08`, from days since 1970-01-01.
pub fn day(days: i64) -> String {
    time::Date::from_days(days).to_string()
}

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

/// `November 2026`, from a year and a month from 1 on: month 13 is the first one of the year after.
pub(super) fn month_said(year: i64, month: i64) -> String {
    let months = year.saturating_mul(12).saturating_add(month - 1);
    format!("{} {}", month_name(month), months.div_euclid(12))
}

/// `November`, a month from 1 on.
pub(super) fn month_name(month: i64) -> &'static str {
    let name = usize::try_from((month - 1).rem_euclid(12))
        .ok()
        .and_then(|m| MONTHS.get(m));
    name.copied().unwrap_or_default()
}

/// `Nov`, the month of a tick, where its year stands under it.
pub(super) fn month_short(month: i64) -> &'static str {
    month_name(month).get(..3).unwrap_or_default()
}

/// `8 Dec`, the day of a tick.
pub(super) fn day_short(days: i64) -> String {
    let (_, month, day) = civil(days);
    format!("{day} {}", month_short(month))
}

/// `8 December 2026`, from days since 1970-01-01.
pub(super) fn day_said(days: i64) -> String {
    let (year, month, day) = civil(days);
    format!("{day} {}", month_said(year, month))
}

/// Year, month and day of days since 1970-01-01 (H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
pub(super) fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The day of an instant.
pub fn day_of(ms: i64) -> String {
    day(ms.div_euclid(DAY_MS))
}

/// `2026-12-02T10:42:17.412Z`, as a parameter of a URL takes an instant.
pub(super) fn rfc3339(ms: i64) -> String {
    format!("{}T{}Z", day_of(ms), clock(ms, To::Milli))
}

/// The days since 1970-01-01 of the first day of a month, the inverse of `civil`.
pub(super) fn first_day(year: i64, month: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let (era, yoe) = (year.div_euclid(400), year.rem_euclid(400));
    let doy = (153 * ((month + 9) % 12) + 2) / 5;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The first day of a day or a month, `2026-11-28` or `2026-11`, in days since 1970-01-01.
pub(super) fn first_of(text: &str) -> Option<i64> {
    match DayOrMonth::parse(text).ok()? {
        DayOrMonth::Day(day) | DayOrMonth::Month(day) => Some(day.days()),
    }
}

/// The last day of the same.
pub(super) fn last_day(text: &str) -> Option<i64> {
    match DayOrMonth::parse(text).ok()? {
        DayOrMonth::Day(day) => Some(day.days()),
        DayOrMonth::Month(first) => {
            let (year, month, _) = civil(first.days());
            Some(month_after(year, month) - 1)
        }
    }
}

/// The first day of the month after a month.
fn month_after(year: i64, month: i64) -> i64 {
    first_day(year + month / 12, month % 12 + 1)
}

/// A delay after `created_at` as numbers and their units: `< 2 s` under 2 s, because `created_at` has whole seconds and
/// client clocks differ by seconds (docs/spec/api.md#conventions); then `3.1 s`, `41 s`, `2 min 10 s`, `9 h 12 min`,
/// `6 d 3 h`. An event dated later than its arrival has a minus.
pub(super) fn delay(ms: i64) -> Vec<(String, &'static str)> {
    let sign = if ms < 0 { "−" } else { "" };
    let ms = ms.unsigned_abs();
    if ms < 2_000 {
        return vec![("< 2".to_owned(), "s")];
    }
    if ms < 9_950 {
        let tenths = (ms + 50) / 100;
        return vec![(format!("{sign}{}.{}", tenths / 10, tenths % 10), "s")];
    }
    let s = (ms + 500) / 1_000;
    let (big, small, unit, part) = match s {
        0..60 => return vec![(format!("{sign}{s}"), "s")],
        60..3_600 => (s / 60, s % 60, "min", "s"),
        3_600..172_800 => ((s + 30) / 3_600, (s + 30) / 60 % 60, "h", "min"),
        _ => ((s + 1_800) / 86_400, (s + 1_800) / 3_600 % 24, "d", "h"),
    };
    let mut parts = vec![(format!("{sign}{}", count(big)), unit)];
    if small > 0 {
        parts.push((small.to_string(), part));
    }
    parts
}

/// An address as the text of its own link: whole while a reader can take it in, else its start.
pub(super) fn address(address: &str) -> String {
    const WHOLE: usize = 600;
    const START: usize = 120;
    if address.len() <= WHOLE {
        return address.to_owned();
    }
    let start: String = address.chars().take(START).collect();
    format!("{start}…")
}

/// How long a time is, in the largest unit that it has two of: `11 seconds`, `90 minutes`, `40 days`.
pub(super) fn lasted(seconds: u64) -> String {
    let (unit, one) = match seconds {
        0..120 => (1, "second"),
        120..7_200 => (60, "minute"),
        7_200..172_800 => (3_600, "hour"),
        _ => (86_400, "day"),
    };
    counted(seconds.saturating_add(unit / 2) / unit, one)
}

/// Text of the command line with its numbers in the mono face: `41 of 50 relays live`. A digit inside a word
/// (`s3`, `NIP-77`) is no number.
pub fn said(text: &str) -> Html {
    let mut parts: Vec<(bool, &str)> = Vec::new();
    let mut rest = text;
    let mut free = true;
    while !rest.is_empty() {
        let number = free && rest.starts_with(|c: char| c.is_ascii_digit());
        let end = if number {
            let long = rest.find(|c: char| !c.is_ascii_digit() && !",.:-".contains(c));
            let long = rest.get(..long.unwrap_or(rest.len())).unwrap_or(rest);
            long.trim_end_matches([',', '.', ':', '-']).len()
        } else {
            // up to the next digit that begins a word
            let mut before = None;
            rest.char_indices()
                .find(|(_, c)| {
                    let begins = c.is_ascii_digit()
                        && before
                            .map_or(free, |b: char| !b.is_alphanumeric() && !"-./:".contains(b));
                    before = Some(*c);
                    begins
                })
                .map_or(rest.len(), |(at, _)| at)
        };
        let (part, after) = rest.split_at(end);
        parts.push((number, part));
        free = !number;
        rest = after;
    }
    #[derive(Template)]
    #[template(
        source = r#"{% for (number, text) in parts %}{% if *number %}<span class="d">{{ text }}</span>{% else %}{{ text }}{% endif %}{% endfor %}"#,
        ext = "html"
    )]
    struct Said<'a> {
        parts: &'a [(bool, &'a str)],
    }
    Html::of(&Said { parts: &parts })
}

/// A size on a disk or in memory: `3.19 TB`, `412 GB`, `2.4 GB`, `41 MB`, with the exact bytes in the title.
pub fn bytes(n: impl Whole) -> Html {
    let n = n.whole();
    const GB: u64 = 1_000_000_000;
    let two = |n: u64, unit: u64| {
        let hundredths = n / (unit / 100) + u64::from(n % (unit / 100) >= unit / 200);
        let text = format!("{}.{:02}", hundredths / 100, hundredths % 100);
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let (value, unit) = match n {
        999_500_000_000.. => (two(n, 1_000 * GB), "TB"),
        9_995_000_000.. => (count((n + GB / 2) / GB), "GB"),
        999_500_000.. => (two(n, GB), "GB"),
        999_500.. => (count((n + 500_000) / 1_000_000), "MB"),
        _ => (count(n), "B"),
    };
    Html::of(&Quantity {
        value: &value,
        unit,
        title: Some(&count(n)),
    })
}

/// Numbers with their units, `2 min 10 s`, as one quantity.
pub(super) fn quantities(parts: &[(String, &'static str)]) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<span class="q">{% for (value, unit) in parts %}{% if !loop.first %} {% endif %}{{ value }}<span class="unit">&nbsp;{{ unit }}</span>{% endfor %}</span>"#,
        ext = "html"
    )]
    struct Quantities<'a> {
        parts: &'a [(String, &'static str)],
    }
    Html::of(&Quantities { parts })
}

#[derive(Template)]
#[template(
    source = r#"<span class="d" title="{{ id }}">{{ head }}…{{ tail }}</span>"#,
    ext = "html"
)]
struct ShortId<'a> {
    id: &'a str,
    head: &'a str,
    tail: &'a str,
}

/// An id that is the subject, in its two halves.
pub fn whole_id(hex: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<span class="id64"><span>{{ head }}</span><span>{{ tail }}</span></span>"#,
        ext = "html"
    )]
    struct Id<'a> {
        head: &'a str,
        tail: &'a str,
    }
    let (head, tail) = hex.split_at_checked(32).unwrap_or((hex, ""));
    Html::of(&Id { head, tail })
}

/// `9d2d…f06b`, for a title: a text of a tab has no markup.
pub fn cut_id(hex: &str) -> String {
    match (hex.get(..4), hex.get(hex.len().saturating_sub(4)..)) {
        (Some(head), Some(tail)) if hex.len() > 12 => format!("{head}…{tail}"),
        _ => hex.to_owned(),
    }
}

/// `note1n5ku2g4lx…p4sp9yzg7`, the whole in the title.
pub fn short_note(note: &str) -> Html {
    let ends = (note.get(..14), note.get(note.len().saturating_sub(9)..));
    match ends {
        (Some(head), Some(tail)) => Html::of(&ShortId {
            id: note,
            head,
            tail,
        }),
        _ => Html::text(note),
    }
}

/// An id where it is not the subject: `9d2d…f06b`, the full id in the title. A text of up to 12 characters stays whole.
pub fn short_id(hex: &str) -> Html {
    let cut = (hex.len() > 12)
        .then(|| Some((hex.get(..4)?, hex.get(hex.len() - 4..)?)))
        .flatten();
    match cut {
        Some((head, tail)) => Html::of(&ShortId {
            id: hex,
            head,
            tail,
        }),
        None => Html::of(&Value { value: hex }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a text of a stranger takes at most `STATED` characters of a page, whatever it is; a short one is whole; a
    // long one keeps its start and its end; and no escape is cut. Source of truth: docs/spec/web.md#stated.
    #[test]
    fn a_long_text_of_a_stranger_is_cut_in_the_middle() {
        for whole in ["", "strfry", &"x".repeat(STATED)] {
            assert_eq!(stated(whole), whole);
        }
        let of = |end: &str| format!("{}{end}", "git+https://host.example/".repeat(400));
        let (one, two) = (stated(&of("one")), stated(&of("two")));
        assert_ne!(one, two);
        assert!(
            one.starts_with("git+https://") && one.ends_with("/one"),
            "{one}"
        );
        assert_eq!(one.chars().count(), STATED);
        for hidden in [
            "\u{202e}".repeat(12),
            "\u{202e}".repeat(9_000),
            "a\u{200b}".repeat(40),
        ] {
            let shown = stated(&hidden);
            assert!(shown.chars().count() <= STATED, "{shown}");
            assert!(shown.contains('…'), "{shown}");
            let (opened, closed) = (shown.matches("\\u{").count(), shown.matches('}').count());
            assert_eq!(opened, closed, "{shown}");
        }
    }

    // Property: a time has the largest unit that it has two of, rounded, and one of a unit has no "s". Source of truth: the
    // seconds of a minute, an hour and a day.
    #[test]
    fn a_time_in_words() {
        for (seconds, words) in [
            (1, "1 second"),
            (119, "119 seconds"),
            (120, "2 minutes"),
            (7_199, "120 minutes"),
            (7_200, "2 hours"),
            (172_799, "48 hours"),
            (172_800, "2 days"),
            (173_231_999, "2,005 days"),
        ] {
            assert_eq!(lasted(seconds), words);
        }
    }

    // Property: a share says neither none nor all of what is a part, and all of a sum of shares that rounds down. Source of
    // truth: the counts, by hand.
    #[test]
    fn a_share_of_a_part_is_not_all() {
        for (ratio, text) in [
            (0.0, "0"),
            (0.000_002_6, "0.00026"),
            (0.971, "97.1"),
            (999_999.0 / 1_000_000.0, "99.9"),
            (0.999_999_999_999_999_9, "100.0"),
            (1.0, "100.0"),
        ] {
            assert_eq!(percent(ratio).as_deref(), Some(text), "{ratio}");
        }
        assert_eq!(percent(f64::NAN), None);
    }

    // Property: the value of a field has no hidden character as it is, and a browser reads the same text back. Source of
    // truth: the numeric character references of HTML and docs/spec/security.md#output.
    #[test]
    fn a_field_keeps_its_text() {
        let html = field("a\u{202e}\u{200b}\"<b>");
        assert_eq!(html.as_str(), "a&#x202e;&#x200b;&#34;&#60;b&#62;");
        assert_eq!(field("nostr").as_str(), "nostr");
        assert_eq!(field("").as_str(), "");
    }

    /// The text that a reader sees: the markup without its tags.
    fn text(html: &Html) -> String {
        let mut out = String::new();
        let mut tag = false;
        for c in html.as_str().chars() {
            match c {
                '<' => tag = true,
                '>' => tag = false,
                c if !tag => out.push(c),
                _ => {}
            }
        }
        out.replace("&nbsp;", " ").replace("&#60;", "<")
    }

    // Property: a percent stands beside a number only where the relays of the two months are the same ones; else the number
    // before is there alone, with the reason unless the later month has it already. Source of truth:
    // docs/spec/web.md#home, the rule of the change.
    #[test]
    fn a_change_of_the_relays_has_no_percent() {
        let of = |low, has_changed| {
            text(&against(
                110_000,
                100_000,
                "October",
                Reading::of(low, has_changed),
            ))
        };
        assert!(of((false, false), false).contains('%'));
        assert_eq!(of((false, false), true), "October: 100,000, not comparable");
        assert_eq!(of((false, true), true), "October: 100,000");
        for now in [false, true] {
            assert_eq!(of((true, now), true), "October: 100,000, low coverage");
        }
    }

    // Property: a size has the largest unit that keeps a number above 1, and each rounding goes to the unit above at its
    // edge. Source of truth: 1 GB = 10^9 bytes (docs/spec/web.md#conventions) and the numbers counted by hand.
    #[test]
    fn sizes_have_one_unit() {
        for (n, wanted) in [
            (0, "0 B"),
            (999_499, "999,499 B"),
            (999_500, "1 MB"),
            (41_400_000, "41 MB"),
            (999_499_999, "999 MB"),
            (999_500_000, "1 GB"),
            (2_404_000_000, "2.4 GB"),
            (9_994_999_999, "9.99 GB"),
            (9_995_000_000, "10 GB"),
            (412_300_000_000, "412 GB"),
            (999_499_999_999, "999 GB"),
            (999_500_000_000, "1 TB"),
            (3_190_000_000_000, "3.19 TB"),
            (u64::MAX, "18446744.07 TB"),
        ] {
            assert_eq!(text(&bytes(n)), wanted, "{n}");
        }
    }

    // Property: a line of the command line keeps its text, and its numbers alone are in the mono face. Source of truth:
    // lines of docs/spec/cli.md#status, marked by hand.
    #[test]
    fn numbers_of_a_line_are_values() {
        let numbers = |line: &str| -> Vec<String> {
            let html = said(line);
            assert_eq!(text(&html), line);
            let spans = html.as_str().split("<span class=\"d\">").skip(1);
            spans
                .map(|s| s.split("</span>").next().unwrap().to_owned())
                .collect()
        };
        for (line, wanted) in [
            ("1,341 of 1,482 relays live", &["1,341", "1,482"][..]),
            ("34.7 events/s new", &["34.7"]),
            ("2026-12-09 10:42 UTC", &["2026-12-09", "10:42"]),
            ("s3", &[]),
            ("announced by NIP-77, 12.", &["12"]),
            ("how: https://bigbrotr.com/docs/0.6/setup", &[]),
            ("", &[]),
            ("7", &["7"]),
            ("è 3 …4", &["3", "4"]),
        ] {
            assert_eq!(numbers(line), wanted, "{line}");
        }
    }

    // Property: each value has the form that the specification gives it, at its limits too. Source of truth: the table
    // of docs/spec/web.md#conventions, whose examples are the first cases of each list.
    #[test]
    fn forms_of_values() {
        for (n, exact, short) in [
            (1_993_155, "1,993,155", "2.0 M"),
            (12_400, "12,400", "12.4 k"),
            (24_200_000, "24,200,000", "24.2 M"),
            (1_280_000_000, "1,280,000,000", "1.28 billion"),
            (0, "0", "0"),
            (999, "999", "999"),
            (1_000, "1,000", "1,000"),
            (9_999, "9,999", "9,999"),
            (10_000, "10,000", "10.0 k"),
            (999_949, "999,949", "999.9 k"),
            (999_950, "999,950", "1.0 M"),
            (999_949_999, "999,949,999", "999.9 M"),
            (999_950_000, "999,950,000", "1.00 billion"),
            (
                u64::MAX,
                "18,446,744,073,709,551,615",
                "18,446,744,073.71 billion",
            ),
        ] {
            assert_eq!(count(n), exact);
            assert_eq!(text(&rounded(n)), short, "{n}");
            if short != exact {
                assert!(rounded(n).as_str().contains(&format!("title=\"{exact}\"")));
            }
        }
        for (ratio, shown) in [
            (0.971, "97.1 %"),
            (0.000_002_6, "0.00026 %"),
            (0.000_3, "0.030 %"),
            (0.0, "0 %"),
            (1.0, "100.0 %"),
            (0.001, "0.1 %"),
            (0.000_996, "0.10 %"),
            (0.000_999_9, "0.10 %"),
            (3.5, "350.0 %"),
            (f64::NAN, "—"),
            (f64::INFINITY, "—"),
        ] {
            assert_eq!(text(&share(ratio)), shown, "{ratio}");
        }
        for (now, before, shown) in [
            (58_240_000, 56_000_000, "up 4.0 % on 2026-10 (56.0 M)"),
            (28_000_000, 56_000_000, "down 50.0 % on 2026-10 (56.0 M)"),
            (1_362, 1_304, "up 58 on 2026-10 (1,304)"),
            (0, 7, "down 7 on 2026-10 (7)"),
            (5_000, 0, "up 5,000 on 2026-10 (0)"),
            (5_000, 5_000, "no change on 2026-10 (5,000)"),
            (0, 0, "no change on 2026-10 (0)"),
        ] {
            assert_eq!(text(&change(now, before, "2026-10")), shown);
        }
    }

    // Property: an instant is its UTC date and time, to the digit that its source has. Source of truth: `date -u -d
    // @<seconds>` of GNU date for each number.
    #[test]
    fn instants_are_utc() {
        for (ms, to, shown) in [
            (1_795_874_591_412, To::Minute, "2026-11-28 14:03 UTC"),
            (1_795_874_591_412, To::Second, "2026-11-28 14:03:11 UTC"),
            (1_795_874_591_412, To::Milli, "2026-11-28 14:03:11.412 UTC"),
            (0, To::Second, "1970-01-01 00:00:00 UTC"),
            (-1, To::Milli, "1969-12-31 23:59:59.999 UTC"),
            (951_782_400_000, To::Minute, "2000-02-29 00:00 UTC"),
        ] {
            assert_eq!(text(&instant(ms, to)), shown);
        }
        assert_eq!(text(&created_at(1_795_874_591)), "2026-11-28 14:03:11 UTC");
        for seconds in [u64::MAX, 253_402_300_800] {
            assert_eq!(text(&created_at(seconds)), "after year 9999", "{seconds}");
        }
    }

    // Property: a delay is a number with its unit, rounded to its smallest one. Source of truth: the examples of
    // docs/spec/cli.md#output, "Durations", and "< 2 s" of docs/spec/api.md#conventions, with the limits of each form
    // worked by hand.
    #[test]
    fn delays_have_two_units() {
        for (ms, shown) in [
            (0, "< 2 s"),
            (-1_999, "< 2 s"),
            (1_999, "< 2 s"),
            (2_000, "2.0 s"),
            (9_949, "9.9 s"),
            (9_950, "10 s"),
            (41_450, "41 s"),
            (59_499, "59 s"),
            (59_500, "1 min"),
            (211_924, "3 min 32 s"),
            (3_599_500, "1 h"),
            (7_800_000, "2 h 10 min"),
            (111_600_000, "31 h"),
            (172_799_000, "48 h"),
            (172_800_000, "2 d"),
            (528_781_000, "6 d 3 h"),
            (-3_600_000, "−1 h"),
            (i64::MIN, "−106,751,991,167 d 7 h"),
        ] {
            assert_eq!(text(&quantities(&delay(ms))), shown, "{ms}");
        }
    }

    // Property: the first day of a month is the day that has this date. Source of truth: `date -u -d <day> +%s` of GNU
    // date divided by 86,400, for each number.
    #[test]
    fn months_start_on_their_first_day() {
        for ((year, month), days) in [
            ((1970, 1), 0),
            ((1969, 12), -31),
            ((2000, 2), 10_988),
            ((2000, 3), 11_017),
            ((2025, 1), 20_089),
            ((2100, 3), 47_541),
        ] {
            assert_eq!(first_day(year, month), days, "{year}-{month}");
            assert_eq!(civil(days), (year, month, 1));
        }
    }

    // Property: an id is cut in the middle to 4 and 4 characters with the whole id in the title, and what is no id
    // stays whole or, with a character of more bytes at the cut, is never cut inside it. Source of truth: "short hex
    // `9d2d…f06b`" (docs/spec/web.md#conventions).
    #[test]
    fn ids_are_short() {
        let id = "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b";
        assert_eq!(text(&short_id(id)), "9d2d…f06b");
        assert!(short_id(id).as_str().contains(&format!("title=\"{id}\"")));
        assert_eq!(text(&short_id("npub1abc")), "npub1abc");
        assert_eq!(text(&short_id("ééééééééé")), "éé…éé");
        assert_eq!(text(&short_id("abcééééééé")), "abcééééééé");
    }
}
