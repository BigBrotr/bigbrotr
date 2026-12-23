//! The forms of values for people (docs/spec/cli.md#output): times in UTC, durations, counts, sizes, the words of the
//! documents, and one table that aligns on a terminal and is tab-separated in a pipe. Every text of the binary takes
//! its numbers from here.

use std::fmt::Write;

use bigbrotr_core::doc::SetupGap;
pub(crate) use bigbrotr_core::doc::thousands;
use bigbrotr_store::ops::page::Page;
use serde::Serialize;

use super::inert::{LINE_CHARS, inert_cut, inert_line};
use crate::cli::Style;
use crate::config::GB;
use crate::date::Date;

/// `—`: a value that is not measured (docs/spec/cli.md#output, "Not measured").
pub(crate) const DASH: &str = "—";

/// The separator between the parts of a line.
pub(crate) const DOT: &str = " · ";

/// The columns of a terminal that every text fits (docs/spec/cli.md#first-screen).
pub(crate) const WIDTH: usize = 80;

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
        (1_000, " KB"),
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

/// `text` in lines of at most `width` characters, broken at its spaces; a word that is wider, such as a path, goes on
/// in the next line, so no character is lost.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut column = 0;
    for word in text.split(' ') {
        let chars = word.chars().count();
        if column > 0 && column + 1 + chars > width {
            lines.push(String::new());
            column = 0;
        }
        if let Some(line) = lines.last_mut().filter(|_| column > 0) {
            line.push(' ');
            column += 1;
        }
        for c in word.chars() {
            if column == width {
                lines.push(String::new());
                column = 0;
            }
            if let Some(line) = lines.last_mut() {
                line.push(c);
            }
            column += 1;
        }
    }
    lines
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

/// Bytes for people: MB below 1 GB, with one decimal below 10 MB; else as `size`.
pub(crate) fn bytes(b: u64) -> String {
    if b < 10_000_000 {
        format!("{:.1} MB", float(b) / 1e6)
    } else if b < 1_000_000_000 {
        format!("{} MB", mb(b))
    } else {
        size(b)
    }
}

/// A count or a size as a float, for a ratio or a text: above 2^53 it loses digits that no reader sees.
#[allow(clippy::as_conversions)]
pub(crate) fn float(x: u64) -> f64 {
    x as f64
}

/// A non-negative float rounded to a whole number; `as` saturates, and NaN gives 0.
#[allow(clippy::as_conversions)]
pub(crate) fn whole(x: f64) -> u64 {
    x.max(0.0).round() as u64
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

/// `on 1,186 addresses and 64 CDN addresses` beside a count of relays (docs/spec/census.md#reading), each noun in the
/// singular for 1.
pub(crate) fn on_addresses(style: &Style, addresses: u64, cdn: u64) -> String {
    let noun = |n: u64| if n == 1 { "address" } else { "addresses" };
    format!(
        "on {} {} and {} CDN {}",
        count(style, addresses),
        noun(addresses),
        count(style, cdn),
        noun(cdn)
    )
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
    format!("{} {}", word(&g.id), word(&g.state))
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

/// A ratio 0 to 1 as a percent with one decimal: `98.0 %`.
pub(crate) fn percent(ratio: f64) -> String {
    format!("{:.1} %", ratio * 100.0)
}

/// `v` by `f`, or `—`.
pub(crate) fn or_dash<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map_or_else(|| DASH.to_owned(), f)
}

/// A line with its label: the label in a column of `width` on a terminal, a tab in a pipe.
pub(crate) fn labelled(s: &mut String, style: &Style, width: usize, label: &str, text: &str) {
    let _ = if style.tty {
        writeln!(s, "{label:<width$}{text}")
    } else {
        writeln!(s, "{label}\t{text}")
    };
}

/// Rows of cells: on a terminal a header and columns two spaces apart (the cells of `right` columns aligned right),
/// with no space at the end of a line; in a pipe one tab-separated row per item and no header (docs/spec/cli.md#output).
pub(crate) fn table(
    s: &mut String,
    style: &Style,
    indent: &str,
    header: &[&str],
    right: &[usize],
    rows: &[Vec<String>],
) {
    aligned(s, style, indent, header, right, rows, &mut Vec::new());
}

/// `table` for a part of one table: `widths` holds the columns of the parts before it, so only the first part has the
/// header, and a column gets wider from the part with a longer cell on, never narrower.
fn aligned(
    s: &mut String,
    style: &Style,
    indent: &str,
    header: &[&str],
    right: &[usize],
    rows: &[Vec<String>],
    widths: &mut Vec<usize>,
) {
    if !style.tty {
        for row in rows {
            let _ = writeln!(s, "{}", row.join("\t"));
        }
        return;
    }
    let first = widths.is_empty();
    if first {
        widths.extend(header.iter().map(|h| h.chars().count()));
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.chars().count());
            }
        }
    }
    // A header is aligned left in every column, so its words mark where the columns start.
    let line = |cells: &mut dyn Iterator<Item = &str>, right: &[usize]| {
        let mut out = String::from(indent);
        for (i, cell) in cells.enumerate() {
            let w = widths.get(i).copied().unwrap_or(0);
            if i > 0 {
                out.push_str("  ");
            }
            let pad = w.saturating_sub(cell.chars().count());
            if right.contains(&i) {
                out.extend(std::iter::repeat_n(' ', pad));
                out.push_str(cell);
            } else {
                out.push_str(cell);
                out.extend(std::iter::repeat_n(' ', pad));
            }
        }
        out.trim_end().to_owned()
    };
    if first {
        let _ = writeln!(s, "{}", line(&mut header.iter().copied(), &[]));
    }
    for row in rows {
        let _ = writeln!(s, "{}", line(&mut row.iter().map(String::as_str), right));
    }
}

/// The text of a list over its pages (docs/spec/cli.md#output): one table with one header, and the footer after the
/// last page. The default is a list of one page.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// The columns of the pages before; empty before the first page.
    widths: Vec<usize>,
    /// `--all`: the walk reads every page, so none of them names the rest.
    pub(crate) all: bool,
    /// Another page of the walk follows, so the footer waits.
    pub(crate) more: bool,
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
        header: &[&str],
        right: &[usize],
        rows: &[Vec<String>],
    ) {
        aligned(s, style, "", header, right, rows, &mut self.widths);
    }

    /// The way to the next page, on a terminal: the last line of a page that is not the last one.
    pub(crate) fn next(&self, s: &mut String, style: &Style, next: Option<&String>) {
        if let (true, false, Some(cursor)) = (style.tty, self.all, next) {
            let _ = writeln!(s, "next: --cursor {}", inert_cut(cursor, LINE_CHARS));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Style, about, about_bytes, between, bytes, first_items, first_width, gb, gb_short, gb1,
        milli, millions, second, size, span, thousands, window, wrap,
    };

    // Property: sizes and counts round to their last digit, half up, in the units of 10^3: GB = 10^9 B. Source of truth:
    // the rows of docs/spec/config.md#shares (2,388,517,662 B = 2.39 GB) and the examples of docs/spec/cli.md#output,
    // worked by hand.
    #[test]
    fn sizes_and_counts() {
        assert_eq!(gb(2_388_517_662_u64), "2.39");
        assert_eq!(gb1(2_350_000_000), "2.4");
        assert_eq!(gb_short(6_000_000_000), "6");
        assert_eq!(gb_short(6_500_000_000), "6.50");
        assert_eq!(size(3_190_000_000_000), "3.19 TB");
        assert_eq!(bytes(4_150_000), "4.2 MB");
        assert_eq!(bytes(41_499_999), "41 MB");
        assert_eq!(bytes(2_400_000_000), "2.40 GB");
        assert_eq!(millions(2_950_000), "3.0 M");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(999), "999");
    }

    // Property: an estimate has two digits, rounded half up, also where the rounding reaches the next unit, at 0 and at
    // u64::MAX. Source of truth: docs/spec/cli.md#first-screen (`about 2.2 TB`) and #output (`k`, `M`, then "billion";
    // KB = 10^3 B), by hand.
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

    // Property: a line holds at most `width` characters and the lines joined with spaces are the text; a word wider than
    // a line starts on a line of its own and goes on in the next ones, with every character. A list shows its count and
    // at most three items, each cut at 60 characters. Source of truth: docs/spec/cli.md#first-screen, rule 1 and its
    // example, counted by hand.
    #[test]
    fn lines_and_lists_fit() {
        assert_eq!(wrap("a → bc de", 6), ["a → bc", "de"]);
        assert_eq!(wrap("a /long/paths b", 5), ["a", "/long", "/path", "s b"]);
        assert_eq!(wrap("abcde f", 5), ["abcde", "f"]);
        assert_eq!(wrap("àèìòù→", 5), ["àèìòù", "→"]);
        assert_eq!(wrap("", 5), [""]);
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
