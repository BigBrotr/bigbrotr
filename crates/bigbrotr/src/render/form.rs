//! The forms of values for people (docs/spec/cli.md#output): times in UTC, durations, counts, sizes, the words of the
//! documents, and one table that aligns on a terminal and is tab-separated in a pipe. Every text of the binary takes
//! its numbers from here.

use bigbrotr_core::num;
pub(crate) use bigbrotr_core::num::{disk_size, float, whole};
use std::fmt::Write;

pub(crate) use bigbrotr_core::doc::thousands;
use bigbrotr_core::doc::{SetupGap, SetupId};
pub(crate) use bigbrotr_core::time::age;
use bigbrotr_store::ops::page::Page;
use serde::Serialize;

use super::inert::{LINE_CHARS, inert, inert_cut, inert_line};
use super::screen::{WIDTH, cut, places, width, words};
use crate::cli::Style;
use crate::config::GB;
use crate::date::Date;
use crate::doc::EstimateDoc;

/// `—`: a value that is not measured (docs/spec/cli.md#output, "Not measured").
pub(crate) const DASH: &str = "—";

/// The separator between the parts of a line.
pub(crate) const DOT: &str = " · ";

/// The most characters of one item of `first_items`.
const ITEM: usize = 60;

const DAY_MS: i64 = 86_400_000;

/// `3.0 M`.
pub(crate) fn millions(n: u64) -> String {
    let tenths = (n + 50_000) / 100_000;
    format!("{}.{} M", tenths / 10, tenths % 10)
}

/// An estimate of a count: two digits, with `k`, `M` or `billion`: `3.0 M`, `26 M`, `530 k`.
pub(crate) fn about(n: u64) -> String {
    two_digits(
        n,
        &[
            (1_000_000_000, " billion"),
            (1_000_000, " M"),
            (1_000, " k"),
        ],
        "",
    )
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

/// A list on a terminal: its count and its first three items, `200 relays: a, b, c … 197 more`; `--json` and a pipe
/// have it whole.
pub(crate) fn first_items(noun: &str, items: &[&str]) -> String {
    let shown: Vec<String> = items.iter().take(3).map(|i| inert_cut(i, ITEM)).collect();
    let plural = if items.len() == 1 { "" } else { "s" };
    let mut text = format!(
        "{} {noun}{plural}: {}",
        thousands_of(items.len()),
        shown.join(", ")
    );
    if items.len() > shown.len() {
        let _ = write!(text, " … {} more", thousands_of(items.len() - shown.len()));
    }
    text
}

fn thousands_of(n: usize) -> String {
    thousands(u64::try_from(n).unwrap_or(u64::MAX))
}

/// Bytes as GB with two decimals, the form of the shares table (docs/spec/config.md#shares).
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

/// The disk of the text index: `disk` now or for history, and the growth in a month, which nothing gives for an archive.
pub(crate) fn text_index(disk: u64, month: Option<u64>, at_most: bool) -> String {
    let about = if at_most { "at most" } else { "about" };
    match month.map(disk_size) {
        Some(month) if disk > 0 => {
            format!(
                "text index {about} {} once, then {about} {month} a month",
                disk_size(disk)
            )
        }
        Some(month) => format!("text index {about} {month} a month"),
        None => format!("text index {about} {}", disk_size(disk)),
    }
}

/// `a backup target needs about 216 GB, then about 25 GB a month`; `None` where nothing is stored or known.
pub(crate) fn backup_need(e: &EstimateDoc) -> Option<String> {
    let word = if e.at_most || e.events_at_most {
        "at most"
    } else {
        "about"
    };
    let (once, month) = (e.backup_target_bytes?, e.month_bytes?);
    e.collects.then(|| {
        format!(
            "a backup target needs {word} {}, then {word} {} a month",
            disk_size(once),
            disk_size(month)
        )
    })
}

/// `in about 5 years`: whole months below two years, whole years from there on, a century at most.
pub(crate) fn runway(months: u64) -> String {
    match months {
        0 => "in less than a month".to_owned(),
        1 => "in about 1 month".to_owned(),
        2..24 => format!("in about {months} months"),
        24..1200 => format!("in about {} years", months / 12),
        _ => "in more than 100 years".to_owned(),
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

/// `2027-05-14 08:58:22.104`: a sighting time, whole milliseconds.
pub(crate) fn milli(ms: i64) -> String {
    format!("{}.{:03}", second(ms), ms.rem_euclid(1000))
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

/// The first `most` of `names`, and how many more there are: `tags, id_index and 4 more`.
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

/// The time from `from` to `to`, both ms; 0 when `to` is earlier.
pub(crate) fn between(from: i64, to: i64) -> String {
    span(u64::try_from(to.saturating_sub(from)).unwrap_or(0))
}

/// A window word of a document (`24h`, `7d`) as people write it: `24 h`, `7 d`.
pub(crate) fn window(text: &str) -> String {
    match text.find(|c: char| !c.is_ascii_digit()) {
        Some(i) if i > 0 => format!("{} {}", &text[..i], inert_line(&text[i..])),
        _ => inert_line(text),
    }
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

/// The heads of the columns that show these fields of the items of the document: their labels, in capitals.
pub(crate) fn heads<const N: usize>(document: &str, fields: [&str; N]) -> [String; N] {
    let labels = bigbrotr_core::doc::labels(document);
    fields.map(|field| {
        let label = labels.get(&format!("items[].{field}"));
        label.map_or(field, String::as_str).to_uppercase()
    })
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
    aligned(s, style, indent, columns, rows, &mut Vec::new());
}

/// The columns that one column of a table takes.
#[derive(Clone, Copy, Debug)]
struct Width {
    /// The longest cell, uncut, in the widest form of its marks (`screen::width`): what must fit the terminal.
    whole: usize,
    /// The longest cell as it stands: what aligns the next column.
    shown: usize,
}

/// `table` for a part of one table: `widths` holds the columns of the parts before it, so only the first part has the
/// header, and a column gets wider from the part with a longer cell on; only the cut column gives way.
fn aligned(
    s: &mut String,
    style: &Style,
    indent: &str,
    columns: &Columns<'_>,
    rows: &[Vec<String>],
    widths: &mut Vec<Width>,
) {
    if !style.tty {
        for row in rows {
            let _ = writeln!(s, "{}", row.join("\t"));
        }
        return;
    }
    let first = widths.is_empty();
    if first {
        widths.extend(columns.header.iter().map(|h| Width {
            whole: width(h),
            shown: places(h),
        }));
    }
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
    if first {
        // Aligned left in every column, so its words mark where the columns start.
        let mut header = shown.iter().map(|&i| columns.header[i]);
        let _ = writeln!(s, "{}", line(&mut header, &[]));
    }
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

/// The text of a list over its pages (docs/spec/cli.md#output): one table with one header, and the footer after the
/// last page. The default is a list of one page.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// The columns of the pages before; empty before the first page.
    widths: Vec<Width>,
    /// `--all`: the walk reads every page, so none of them names the rest.
    pub(crate) all: bool,
    /// Another page of the walk follows, so the footer waits.
    pub(crate) more: bool,
    /// What the footer says of the pages so far: a label and its facts, each once.
    pub(crate) under: Vec<(String, Vec<String>)>,
    /// The number of the longest bar of a ranked answer; `None`: its rows have no bar.
    pub(crate) most: Option<u64>,
}

impl Listing {
    /// Before the first page of the walk of `page`.
    pub(crate) fn new(page: &Page) -> Listing {
        Listing {
            all: page.all,
            ..Listing::default()
        }
    }

    /// No page is printed yet, on a terminal.
    pub(crate) fn first(&self) -> bool {
        self.widths.is_empty()
    }

    /// The rows of the next page.
    pub(crate) fn rows(
        &mut self,
        s: &mut String,
        style: &Style,
        columns: &Columns<'_>,
        rows: &[Vec<String>],
    ) {
        aligned(s, style, "", columns, rows, &mut self.widths);
    }

    /// The way to the next page, on a terminal: the last line of a page that is not the last one.
    pub(crate) fn next(&self, s: &mut String, style: &Style, next: Option<&String>) {
        if let (true, false, Some(cursor)) = (style.tty, self.all, next) {
            // Whole, however long: a part of a cursor is none.
            let _ = writeln!(s, "next: --cursor {}", inert(cursor));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Style, about, about_bytes, age, age_between, between, bytes, disk_size, first_items,
        first_width, gb, gb_short, gb1, milli, millions, percent, rounded, rounded_up, second,
        size, span, thousands, window,
    };

    // Property: sizes and counts round to their last digit, half up, in the units of 10^3: GB = 10^9 B. Source of truth:
    // the rows of docs/spec/config.md#shares (827,502,686 B = 0.83 GB) and the examples of docs/spec/cli.md#output,
    // worked by hand.
    #[test]
    fn sizes_and_counts() {
        assert_eq!(gb(827_502_686_u64), "0.83");
        assert_eq!(gb1(2_350_000_000), "2.4");
        assert_eq!(gb_short(6_000_000_000), "6");
        assert_eq!(gb_short(6_500_000_000), "6.50");
        assert_eq!(size(3_190_000_000_000), "3.19 TB");
        let small = [0, 999, 1_000, 9_940, 38_400, 999_499, 999_500];
        let texts = [
            "0 B", "999 B", "1.0 kB", "9.9 kB", "38 kB", "999 kB", "1.0 MB",
        ];
        assert_eq!(small.map(bytes), texts);
        assert_eq!(bytes(4_150_000), "4.2 MB");
        assert_eq!(bytes(41_499_999), "41 MB");
        assert_eq!(bytes(2_400_000_000), "2.40 GB");
        assert_eq!(millions(2_950_000), "3.0 M");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(999), "999");
    }

    // Property: a part never reads as the whole, and all of a sum of shares that rounds down does. Source of truth: the
    // counts, by hand.
    #[test]
    fn a_share_of_a_part_is_not_all() {
        assert_eq!(percent(0.98), "98.0 %");
        assert_eq!(percent(999_999.0 / 1_000_000.0), "99.9 %");
        assert_eq!(percent(0.999_999_999_999_999_9), "100.0 %");
        assert_eq!(percent(1.0), "100.0 %");
    }

    // Property: a size on a disk has the digits that a reader needs and no more, and a count of a million or more is
    // short on a terminal alone, at each boundary and at the largest value. Source of truth: the examples of
    // docs/spec/cli.md#status, #first-screen and #output; the rest by hand.
    #[test]
    fn short_sizes_and_counts() {
        for (b, want) in [
            (0, "0 MB"),
            (49_999_999, "50 MB"),
            (50_000_000, "0.1 GB"),
            (2_400_000_000, "2.4 GB"),
            (9_999_999_999, "10.0 GB"),
            (412_004_118_000, "412 GB"),
            (3_190_000_000_000, "3.19 TB"),
            (3_600_000_000_000, "3.6 TB"),
            (4_000_000_000_000, "4 TB"),
            (u64::MAX, "18446744.07 TB"),
        ] {
            assert_eq!(disk_size(b), want, "{b}");
        }
        let style = |tty| Style {
            tty,
            color: false,
            quiet: false,
            detail: false,
            cite: false,
            width: 80,
        };
        for (n, want) in [
            (999_999, None),
            (1_000_000, Some("1.0 M")),
            (58_240_000, Some("58.2 M")),
            (99_949_999, Some("99.9 M")),
            (99_950_000, Some("100 M")),
            (857_012_345, Some("857 M")),
            (999_500_000, Some("1.00 billion")),
            (8_301_234_567, Some("8.30 billion")),
            (u64::MAX, Some("18,446,744,073.71 billion")),
        ] {
            assert_eq!(rounded(&style(true), n).as_deref(), want, "{n}");
            assert_eq!(rounded(&style(false), n), None);
        }
        // the most that a number can be: never below it, and the same where nothing is rounded
        for (n, want) in [
            (999_999, None),
            (1_000_000, Some("1.0 M")),
            (1_000_001, Some("1.1 M")),
            (15_249_999, Some("15.3 M")),
            (99_900_000, Some("99.9 M")),
            (99_900_001, Some("100 M")),
            (857_000_000, Some("857 M")),
            (857_000_001, Some("858 M")),
            (999_000_001, Some("1.00 billion")),
            (8_301_234_567, Some("8.31 billion")),
        ] {
            assert_eq!(rounded_up(&style(true), n).as_deref(), want, "{n}");
            assert_eq!(rounded_up(&style(false), n), None);
        }
    }

    // Property: an estimate has two digits, rounded half up, also where the rounding reaches the next unit, at 0 and at
    // u64::MAX. Source of truth: docs/spec/cli.md#first-screen (`about 2.2 TB`) and #output (`k`, `M`, then "billion";
    // kB = 10^3 B), by hand.
    #[test]
    fn estimates_have_two_digits() {
        for (n, want) in [
            (0, "0"),
            (42, "42"),
            (456, "460"),
            (996, "1.0 k"),
            (2_549, "2.5 k"),
            (26_400_000, "26 M"),
            (3_000_000, "3.0 M"),
            (999_999, "1.0 M"),
            (1_710_000_000, "1.7 billion"),
        ] {
            assert_eq!(about(n), want, "{n}");
        }
        assert_eq!(about_bytes(2_209_000_000_000), "2.2 TB");
        assert_eq!(about_bytes(534_999_999_999), "530 GB");
        assert_eq!(about_bytes(7), "7 B");
        assert_eq!(about_bytes(u64::MAX), "18,000,000 TB");
    }

    // Property: a list shows its count and at most three items, each cut at 60 characters. Source of truth:
    // docs/spec/cli.md#first-screen, rule 1 and its example, counted by hand.
    #[test]
    fn lists_fit() {
        assert_eq!(first_items("relay", &["a"]), "1 relay: a");
        assert_eq!(first_items("relay", &["a", "b", "c"]), "3 relays: a, b, c");
        assert_eq!(
            first_items("relay", &["a", "b", "c", "d", "e"]),
            "5 relays: a, b, c … 2 more"
        );
        let long = "x".repeat(61);
        let shown = first_items("relay", &[&long]);
        assert_eq!(shown, format!("1 relay: {}…", "x".repeat(59)));
    }

    // Property: the first column of a list of URLs is as wide as its longest text in characters, not in bytes, and at
    // most the 200 where a line cuts a text; no text and a pipe give 0. Source of truth: docs/spec/cli.md#output (a table
    // aligns on a terminal and is tab-separated in a pipe), counted by hand.
    #[test]
    fn first_width_of_urls() {
        let style = |tty| Style {
            tty,
            color: false,
            quiet: false,
            detail: false,
            cite: false,
            width: 80,
        };
        let long = "x".repeat(201);
        for (texts, width) in [
            (vec![], 0),
            (vec!["wss://a.example", "wss://è.example/b"], 17),
            (vec!["wss://a.example", &long], 200),
        ] {
            assert_eq!(first_width(texts.iter().copied(), &style(true)), width);
            assert_eq!(first_width(texts.iter().copied(), &style(false)), 0);
        }
    }

    // Property: a duration keeps two units at most and rounds to the smaller one. Source of truth: the durations of
    // docs/spec/cli.md (`1.8 s`, `41 s`, `2 h 10 min`, `31 h`, `6 d 3 h` for 6 d 2 h 53 min 1 s), worked by hand.
    #[test]
    fn durations() {
        assert_eq!(span(1_800), "1.8 s");
        assert_eq!(span(41_000), "41 s");
        assert_eq!(span(211_924), "3 min 32 s");
        assert_eq!(span(720_000), "12 min");
        assert_eq!(span(7_800_000), "2 h 10 min");
        assert_eq!(span(111_600_000), "31 h");
        assert_eq!(span(528_781_000), "6 d 3 h");
        assert_eq!(between(10, 5), "0.0 s");
    }

    // Property: an age is never above the time that passed: whole minutes from 1 min on, the hours of a day from 48 h
    // on, 0 for a clock set back. Source of truth: the ages of the examples of docs/spec/cli.md#status, by hand.
    #[test]
    fn ages() {
        for (ms, want) in [
            (0, "0 s"),
            (59_999, "59 s"),
            (60_000, "1 min"),
            (1_919_000, "31 min"),
            (7_859_000, "2 h 10 min"),
            (111_600_000, "31 h"),
            (172_799_999, "47 h 59 min"),
            (529_260_000, "6 d 3 h"),
            (5_011_200_000, "58 d"),
        ] {
            assert_eq!(age(ms), want, "{ms}");
        }
        assert_eq!(age_between(10, 5), "0 s");
        assert_eq!(age_between(i64::MIN, i64::MAX), "106751991167 d 7 h");
    }

    // Property: times are UTC from the Unix epoch. Source of truth: `date -u -d @1796790000` = 2026-12-09 04:20:00.
    #[test]
    fn times() {
        assert_eq!(second(1_796_790_000_000), "2026-12-09 04:20:00");
        assert_eq!(milli(1_810_112_043_007), "2027-05-12 08:54:03.007");
        assert_eq!(second(-1_000), "1969-12-31 23:59:59");
        assert_eq!(window("24h"), "24 h");
        assert_eq!(window("7d"), "7 d");
    }
}
