//! The text of `coverage`: how much of the past the collected relays gave, a row for each month or for each relay.

use std::fmt::Write;

use bigbrotr_core::doc::{
    CoverageDoc, CoverageItems, MethodCoverage, MonthRelays, RelayCoverage, Window,
};

use super::form::{
    Columns, DASH, Listing, count, day, or_dash, percent, percent_whole, ratio, secs_ms, word,
};
use super::inert::{inert, inert_line};
use super::screen::{WIDTH, words};
use crate::cli::Style;

/// The windows that a terminal names for a relay.
const WINDOWS: usize = 3;

/// The words of the columns.
const MEANING: [&str; 2] = [
    "covered: the readings got through at least 90 % of the month, for each kind that collect wants",
    "not covered: they got through less, or none asked; a count that needs these relays is unknown, not zero",
];

pub(crate) fn coverage(doc: &CoverageDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    match &doc.items {
        CoverageItems::Months(items) => {
            let rows: Vec<Vec<String>> = items.iter().map(|m| month(m, style)).collect();
            let columns = Columns {
                header: &["MONTH", "RELAYS", "COVERED", "NOT COVERED"],
                right: &[1, 2, 3],
                from: &[],
                cut: None,
            };
            if !rows.is_empty() {
                listing.rows(&mut s, style, &columns, &rows);
            }
        }
        CoverageItems::Relays(items) => {
            let mut rows: Vec<Vec<String>> = items.iter().map(|r| relay(r, style)).collect();
            if let ([one], true) = (items.as_slice(), style.tty) {
                rows.extend(one.methods.iter().map(|of| method(of, style)));
            }
            // the words of the history are a sentence, which leaves no room for the relay in 80 columns
            let (header, right): (&[_], &[_]) = if style.tty {
                (&["RELAY", "COVERED OF ASKED", "REFUSED"], &[1, 2])
            } else {
                (
                    &["RELAY", "HISTORY", "COVERED OF ASKED", "REFUSED"],
                    &[2, 3],
                )
            };
            let columns = Columns {
                header,
                right,
                from: &[],
                cut: Some(0),
            };
            if !rows.is_empty() {
                listing.rows(&mut s, style, &columns, &rows);
            }
        }
    }
    if !style.tty || listing.more {
        return s;
    }
    if style.quiet {
        return s;
    }
    if listing.first() {
        let _ = writeln!(s, "{DASH}  no rows");
    } else if matches!(doc.items, CoverageItems::Months(_)) && style.detail {
        s.push('\n');
        for line in MEANING.iter().flat_map(|text| words(text, WIDTH)) {
            let _ = writeln!(s, "{line}");
        }
    }
    s.push('\n');
    if matches!(doc.items, CoverageItems::Months(_)) && !listing.first() {
        let _ = writeln!(
            s,
            "of a relay that did not cover a month nobody knows here what it has of it"
        );
    }
    listing.next(&mut s, style, doc.page.next.as_ref());
    s
}

fn month(m: &MonthRelays, style: &Style) -> Vec<String> {
    let share = (m.relays_collected > 0).then(|| ratio(m.relays_covered, m.relays_collected));
    let n = |n: u64| count(style, n);
    let others = m.relays_collected.saturating_sub(m.relays_covered);
    let covered = match style.tty {
        true => format!("{} {}", n(m.relays_covered), or_dash(share, percent_whole)),
        false => n(m.relays_covered),
    };
    let mut row = vec![
        inert_line(&m.month),
        n(m.relays_collected),
        covered,
        n(others),
    ];
    if m.low_coverage {
        row.push("low coverage".to_owned());
    } else if !style.tty {
        row.push(String::new());
    }
    row
}

fn relay(r: &RelayCoverage, style: &Style) -> Vec<String> {
    line(
        inert(&r.relay),
        Some(r.history.to_string()),
        (r.covered_of_asked, r.refused),
        &r.windows,
        style,
    )
}

/// What one method gave, under the row of its relay.
fn method(of: &MethodCoverage, style: &Style) -> Vec<String> {
    let name = format!("  by {}", word(&of.method));
    let of_method = (of.covered_of_asked, of.refused);
    line(name, None, of_method, &of.windows, style)
}

/// The cells of a row; on a terminal the words of the history go before the windows, on the line under it.
fn line(
    name: String,
    mut history: Option<String>,
    (covered, refused): (Option<f64>, u64),
    windows: &[Window],
    style: &Style,
) -> Vec<String> {
    let mut row = vec![name];
    if !style.tty {
        row.extend(history.take());
    }
    row.extend([
        or_dash(covered, |share| {
            if style.tty {
                percent(share)
            } else {
                share.to_string()
            }
        }),
        count(style, refused),
    ]);
    let window = |w: &Window| {
        let (from, to) = (day(secs_ms(w.t_from)), day(secs_ms(w.t_to)));
        format!("{from} to {to} {}", word(&w.outcome))
    };
    let shown = if style.tty { WINDOWS } else { windows.len() };
    let more = windows.len().saturating_sub(shown);
    let mut windows: Vec<String> = windows.iter().take(shown).map(window).collect();
    if more > 0 {
        let things = if more == 1 { "window" } else { "windows" };
        windows.push(format!("{more} more {things}"));
    }
    let windows = (!windows.is_empty()).then(|| windows.join(", "));
    if style.tty {
        let under: Vec<String> = history.into_iter().chain(windows).collect();
        if !under.is_empty() {
            row.push(under.join(" · "));
        }
    } else {
        row.push(windows.unwrap_or_default());
    }
    row
}
