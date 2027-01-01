//! The forms of values for people (docs/spec/cli.md#output): times in UTC, durations, counts, sizes, the words of the
//! documents, and one table that aligns on a terminal and is tab-separated in a pipe. Every text of the binary takes
//! its numbers from here.

use bigbrotr_core::num;
pub(crate) use bigbrotr_core::num::{disk_size, float, whole};
use std::fmt::Write;

pub(crate) use bigbrotr_core::doc::thousands;
use bigbrotr_core::doc::{SetupGap, SetupId};
pub(crate) use bigbrotr_core::time::age;
use serde::Serialize;

use super::inert::LINE_CHARS;
use super::screen::{WIDTH, cut, places, width, words};
use crate::cli::Style;
use crate::date::Date;
use crate::settings::size::GB;

/// `—`: a value that is not measured (docs/spec/cli.md#output, "Not measured").
pub(crate) const DASH: &str = "—";

/// The separator between the parts of a line.
pub(crate) const DOT: &str = " · ";

const DAY_MS: i64 = 86_400_000;

/// `3.0 M`.
pub(crate) fn millions(n: u64) -> String {
    let tenths = (n + 50_000) / 100_000;
    format!("{}.{} M", tenths / 10, tenths % 10)
}

/// An estimate of a size: two digits: `2.2 TB`, `530 GB`.
pub(crate) fn about_bytes(n: u64) -> String {
    let units = [
        (1_000_000_000_000, " TB"),
        (1_000_000_000, " GB"),
        (1_000_000, " MB"),
        (1_000, " kB"),
    ];
    two_digits(n, &units, " B")
}

/// `n` rounded half up to two digits, in the largest of `units` that it reaches; below them all in `least`.
fn two_digits(n: u64, units: &[(u64, &str)], least: &str) -> String {
    let mut step = 1_u64;
    while n / step >= 100 {
        step *= 10;
    }
    let n = (n / step + u64::from(n % step >= step.div_ceil(2))).saturating_mul(step);
    match units.iter().find(|(unit, _)| n >= *unit) {
        Some((unit, name)) if n < 10 * unit => {
            format!("{}.{}{name}", n / unit, n % unit / (unit / 10))
        }
        Some((unit, name)) => format!("{}{name}", thousands(n / unit)),
        None => format!("{n}{least}"),
    }
}

/// Bytes as GB with two decimals, the form of the shares table.
pub(crate) fn gb(bytes: impl Into<u128>) -> String {
    let hundredths = (bytes.into() * 100 + u128::from(GB / 2)) / u128::from(GB);
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

/// GB with one decimal: the computed need.
pub(crate) fn gb1(bytes: u64) -> String {
    let tenths = (bytes + GB / 20) / (GB / 10);
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// GB with no decimals when whole: `"6GB"`, `10 GB`.
pub(crate) fn gb_short(bytes: u64) -> String {
    if bytes.is_multiple_of(GB) {
        (bytes / GB).to_string()
    } else {
        gb(bytes)
    }
}

/// Bytes as whole MB (10^6 B), rounded.
pub(crate) fn mb(bytes: u64) -> String {
    thousands((bytes + 500_000) / 1_000_000)
}

/// A size for people: TB from 10^12 B, else GB, two decimals.
pub(crate) fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000_000 {
        format!("{} TB", gb(bytes / 1000))
    } else {
        format!("{} GB", gb(bytes))
    }
}

/// Two sizes, each a number and its unit: `37 to 74 TB`, `980 GB to 1.1 TB`, or one of them when they are the same.
pub(crate) fn range(low: String, high: String) -> String {
    match low.split_once(' ').zip(high.split_once(' ')) {
        _ if low == high => high,
        Some(((number, unit), (_, same))) if unit == same => format!("{number} to {high}"),
        _ => format!("{low} to {high}"),
    }
}

/// Bytes for people in the unit that fits: B, kB and MB, with one decimal below 10 of them; from 1 GB on as `size`.
pub(crate) fn bytes(b: u64) -> String {
    match b {
        0..1_000 => format!("{b} B"),
        1_000..10_000 => format!("{:.1} kB", float(b) / 1e3),
        10_000..999_500 => format!("{} kB", (b + 500) / 1_000),
        999_500..10_000_000 => format!("{:.1} MB", float(b) / 1e6),
        10_000_000..1_000_000_000 => format!("{} MB", mb(b)),
        _ => size(b),
    }
}

/// `a / b`; 0 when `b` is 0.
pub(crate) fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { float(a) / float(b) }
}

/// The width of the first column of a list of URLs on a terminal: the longest text, at most the `LINE_CHARS` where
/// `inert_line` cuts it. 0 in a pipe, which pads nothing.
pub(crate) fn first_width<'a>(texts: impl Iterator<Item = &'a str>, style: &Style) -> usize {
    if !style.tty {
        return 0;
    }
    let longest = texts.map(|t| t.chars().count()).max().unwrap_or(0);
    longest.min(LINE_CHARS)
}

/// A count: separators on a terminal, bare digits in a pipe.
pub(crate) fn count(style: &Style, n: u64) -> String {
    if style.tty {
        thousands(n)
    } else {
        n.to_string()
    }
}

/// `1,812 relays`, `1 relay`: a count with its noun.
pub(crate) fn counted(style: &Style, n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(style, n), if n == 1 { one } else { many })
}

/// `on 1,186 addresses and 64 CDN addresses` beside a count of relays (docs/spec/census.md#reading), each noun in the
/// singular for 1.
pub(crate) fn on_addresses(style: &Style, addresses: u64, cdn: u64) -> String {
    format!(
        "on {} and {}",
        counted(style, addresses, "address", "addresses"),
        counted(style, cdn, "CDN address", "CDN addresses")
    )
}

/// A count of a million or more in short (docs/spec/cli.md#output): `1.2 M`, `857 M`, `8.30 billion`; `None` below a
/// million, where a count is exact, and in a pipe.
pub(crate) fn rounded(style: &Style, n: u64) -> Option<String> {
    match n {
        _ if !style.tty => None,
        0..1_000_000 => None,
        1_000_000..99_950_000 => Some(millions(n)),
        99_950_000..999_500_000 => Some(format!("{} M", (n + 500_000) / 1_000_000)),
        _ => Some(format!("{} billion", billions(n))),
    }
}

/// The least form of `rounded` that is not below `n`: for the most that a number can be.
pub(crate) fn rounded_up(style: &Style, n: u64) -> Option<String> {
    let step = match n {
        0..1_000_000 => return None,
        1_000_000..99_950_000 => 100_000,
        99_950_000..999_500_000 => 1_000_000,
        _ => 10_000_000,
    };
    rounded(style, n.saturating_add(step / 2 - 1))
}

/// 10^9 with two decimals, half up.
fn billions(n: u64) -> String {
    let hundredths = n / 10_000_000 + n % 10_000_000 / 5_000_000;
    format!("{}.{:02}", thousands(hundredths / 100), hundredths % 100)
}

/// The word of a value of a document: its JSON string, so the text and `--json` say the same word.
pub(crate) fn word<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(other) => other.to_string(),
        Err(_) => DASH.to_owned(),
    }
}

/// A setup gap in the words of the `setup` line: `backup none`, `notify off`.
pub(crate) fn gap(g: &SetupGap) -> String {
    let gap = format!("{} {}", word(&g.id), word(&g.state));
    // The only gap that no part of the name explains.
    match g.id {
        SetupId::Ranking => format!("{gap}: set [rank] seeds, for example your own key"),
        SetupId::Backup | SetupId::Notify | SetupId::Heartbeat => gap,
    }
}

/// The day of a time in ms: `2026-12-09`.
pub(crate) fn day(ms: i64) -> String {
    Date::from_days(ms.div_euclid(DAY_MS)).to_string()
}

/// The time of day of a time in ms: hours, minutes and seconds.
fn hms(ms: i64) -> (i64, i64, i64) {
    let s = ms.rem_euclid(DAY_MS) / 1000;
    (s / 3600, s % 3600 / 60, s % 60)
}

/// `14:32:10`.
pub(crate) fn clock(ms: i64) -> String {
    let (h, m, s) = hms(ms);
    format!("{h:02}:{m:02}:{s:02}")
}

/// `14:05`.
pub(crate) fn hour_minute(ms: i64) -> String {
    let (h, m, _) = hms(ms);
    format!("{h:02}:{m:02}")
}

/// `2026-12-09 14:05`.
pub(crate) fn minute(ms: i64) -> String {
    format!("{} {}", day(ms), hour_minute(ms))
}

/// `2026-12-09 04:20:00`.
pub(crate) fn second(ms: i64) -> String {
    format!("{} {}", day(ms), clock(ms))
}

/// A Nostr time in seconds as ms; a time past the range of ms is the largest one.
pub(crate) fn secs_ms(secs: u64) -> i64 {
    i64::try_from(secs)
        .ok()
        .and_then(|s| s.checked_mul(1000))
        .unwrap_or(i64::MAX)
}

/// A duration for people, rounded to its smallest unit: `1.8 s`, `41 s`, `3 min 32 s`, `2 h 10 min`, `31 h`,
/// `6 d 3 h` (docs/spec/cli.md#output, "Durations").
pub(crate) fn span(ms: u64) -> String {
    if ms < 10_000 {
        let tenths = (ms + 50) / 100;
        return format!("{}.{} s", tenths / 10, tenths % 10);
    }
    let s = (ms + 500) / 1000;
    let (whole, part, big, small) = if s < 60 {
        return format!("{s} s");
    } else if s < 3600 {
        (s / 60, s % 60, "min", "s")
    } else if s < 48 * 3600 {
        let m = (s + 30) / 60;
        (m / 60, m % 60, "h", "min")
    } else {
        let h = (s + 1800) / 3600;
        (h / 24, h % 24, "d", "h")
    };
    if part == 0 {
        format!("{whole} {big}")
    } else {
        format!("{whole} {big} {part} {small}")
    }
}

/// The first `most` of `names`, and how many more there are: `tags, ids and 4 more`.
pub(crate) fn few<S: Into<String>>(names: impl ExactSizeIterator<Item = S>, most: usize) -> String {
    let more = names.len().saturating_sub(most);
    let named = names.take(most).map(Into::into);
    let named = named.collect::<Vec<String>>().join(", ");
    match more {
        0 => named,
        n => format!("{named} and {n} more"),
    }
}

/// `age` from `from` to `to`, both ms; `0 s` when `to` is earlier.
pub(crate) fn age_between(from: i64, to: i64) -> String {
    age(u64::try_from(to.saturating_sub(from)).unwrap_or(0))
}

/// A ratio 0 to 1 as a percent with one decimal: `98.0 %`; of a part at most `99.9 %` (`num::percent`).
pub(crate) fn percent(ratio: f64) -> String {
    format!("{:.1} %", num::percent(ratio))
}

/// A share of a counted whole where a tenth says nothing: `16 %`.
pub(crate) fn percent_whole(share: f64) -> String {
    format!("{:.0} %", share * 100.0)
}

/// `v` by `f`, or `—`.
pub(crate) fn or_dash<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map_or_else(|| DASH.to_owned(), f)
}

/// The columns of a table.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Columns<'a> {
    pub(crate) header: &'a [&'a str],
    /// The columns whose cells are aligned right.
    pub(crate) right: &'a [usize],
    /// The columns that a narrow terminal leaves out, each with the width it comes from.
    pub(crate) from: &'a [(usize, usize)],
    /// The column whose long cells are cut, so that the line fits the terminal.
    pub(crate) cut: Option<usize>,
}

impl Columns<'_> {
    /// Whether a terminal of `style` shows column `i`.
    pub(crate) fn shows(&self, i: usize, style: &Style) -> bool {
        self.from.iter().all(|&(c, w)| c != i || style.width >= w)
    }
}

/// The columns that one column of a table takes.
#[derive(Clone, Copy, Debug)]
struct Width {
    /// The longest cell, uncut, in the widest form of its marks (`screen::width`): what must fit the terminal.
    whole: usize,
    /// The longest cell as it stands: what aligns the next column.
    shown: usize,
}

/// Rows of cells: on a terminal a header and columns two spaces apart, with no space at the end of a line; in a pipe
/// one tab-separated row per item, with every column, uncut, and no header (docs/spec/cli.md#output). A cell past the
/// last column is a sentence: on a terminal it stands under its row, broken between its words.
pub(crate) fn table(
    s: &mut String,
    style: &Style,
    indent: &str,
    columns: &Columns<'_>,
    rows: &[Vec<String>],
) {
    if !style.tty {
        for row in rows {
            let _ = writeln!(s, "{}", row.join("\t"));
        }
        return;
    }
    let heads = columns.header.iter().map(|h| Width {
        whole: width(h),
        shown: places(h),
    });
    let mut widths: Vec<Width> = heads.collect();
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            w.whole = w.whole.max(width(cell));
        }
    }
    let shown: Vec<usize> = (0..columns.header.len())
        .filter(|&i| columns.shows(i, style))
        .collect();
    let mut fits: Vec<usize> = widths.iter().map(|w| w.whole).collect();
    if let Some(c) = columns.cut {
        let others: usize = shown.iter().filter(|&&i| i != c).map(|&i| fits[i]).sum();
        let gaps = 2 * shown.len().saturating_sub(1);
        let room = style.width.saturating_sub(indent.len() + others + gaps);
        fits[c] = fits[c].min(room.max(width(columns.header[c])));
        widths[c].shown = widths[c].shown.min(fits[c]);
    }
    let mut lines: Vec<Vec<String>> = Vec::new();
    for row in rows {
        let cell = |&i: &usize| cut(row.get(i).map_or("", String::as_str), fits[i]);
        let cells: Vec<String> = shown.iter().map(cell).collect();
        for (cell, &i) in cells.iter().zip(&shown) {
            widths[i].shown = widths[i].shown.max(places(cell));
        }
        lines.push(cells);
    }
    let line = |cells: &mut dyn Iterator<Item = &str>, right: &[usize]| {
        let padded: Vec<String> = cells
            .zip(&shown)
            .map(|(cell, i)| {
                let pad = " ".repeat(widths[*i].shown.saturating_sub(places(cell)));
                if right.contains(i) {
                    pad + cell
                } else {
                    format!("{cell}{pad}")
                }
            })
            .collect();
        format!("{indent}{}", padded.join("  "))
            .trim_end()
            .to_owned()
    };
    // Aligned left in every column, so its words mark where the columns start.
    let mut header = shown.iter().map(|&i| columns.header[i]);
    let _ = writeln!(s, "{}", line(&mut header, &[]));
    for (row, cells) in rows.iter().zip(&lines) {
        let mut cells = cells.iter().map(String::as_str);
        let _ = writeln!(s, "{}", line(&mut cells, columns.right));
        for sentence in row.iter().skip(columns.header.len()) {
            for part in words(sentence, WIDTH - indent.len() - 2) {
                let _ = writeln!(s, "{indent}  {part}");
            }
        }
    }
}
