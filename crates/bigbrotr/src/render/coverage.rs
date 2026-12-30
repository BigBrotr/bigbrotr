//! The text of `coverage` (docs/spec/cli.md#author-coverage-query): how much of the past the collected relays gave, a
//! row for each month or for each relay.

use std::fmt::Write;

use bigbrotr_core::doc::{
    CoverageDoc, CoverageItems, MethodCoverage, MonthRelays, RelayCoverage, Window,
};

use super::form::{
    Columns, DASH, DOT, Listing, count, day, or_dash, percent, percent_whole, ratio, rounded,
    secs_ms, word,
};
use super::inert::{inert, inert_line};
use super::screen::{WIDTH, words};
use super::stats::{first_day, missing};
use crate::cli::Style;

/// The windows that a terminal names for a relay.
const WINDOWS: usize = 3;

/// The words of the columns, the reasons of presence (docs/spec/api.md#res-coverage).
const MEANING: [&str; 5] = [
    "covered: sessions cover at least 90 % of the month for every kind not skipped, and the relay could have held the \
     month's events",
    "partial: sessions cover a part of it",
    "refused: no covering session; a session over the month ended refused_auth, refused_size or refused_age",
    "paused: no covering session; a session over the month stopped at a host pause",
    "not asked: no session over the month yet; a count that needs these relays is unknown, not zero",
];

pub(crate) fn coverage(doc: &CoverageDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    match &doc.items {
        CoverageItems::Months(items) => {
            let rows: Vec<Vec<String>> = items.iter().map(|m| month(m, style)).collect();
            let columns = Columns {
                header: &[
                    "MONTH",
                    "RELAYS",
                    "COVERED",
                    "PARTIAL",
                    "REFUSED",
                    "PAUSED",
                    "NOT ASKED",
                    "EVENTS",
                ],
                right: &[1, 2, 3, 4, 5, 6, 7],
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
    // with `-q` too: an empty screen says nothing
    if let Some(first) = doc.first_count.as_ref().filter(|_| listing.first()) {
        return first_day(first, style);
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
            "a relay that was not asked is unknown: it says nothing of its events"
        );
    }
    match &doc.first_count {
        Some(first) => s.push_str(&first_day(first, style)),
        None => {
            let to = or_dash(doc.complete_to.as_deref(), inert_line);
            let _ = writeln!(s, "complete to {to}");
            if let Some(failed) = &doc.failed {
                let tried = [failed.tried(), failed.next_at()].join(DOT);
                let _ = writeln!(s, "{}\n{tried}", inert_line(&failed.says()));
            }
            for (label, words) in missing(&doc.missing) {
                let _ = writeln!(s, "{label} {}", words.join(", "));
            }
        }
    }
    listing.next(&mut s, style, doc.page.next.as_ref());
    s
}

fn month(m: &MonthRelays, style: &Style) -> Vec<String> {
    let share = (m.relays_collected > 0).then(|| ratio(m.relays_covered, m.relays_collected));
    let n = |n: u64| count(style, n);
    if !style.tty {
        return vec![
            inert_line(&m.month),
            n(m.relays_collected),
            n(m.relays_covered),
            n(m.partial),
            n(m.refused),
            n(m.paused),
            n(m.not_asked),
            n(m.events),
            or_dash(m.weighted_share, |share| share.to_string()),
            if m.low_coverage { "low coverage" } else { "" }.to_owned(),
        ];
    }
    let mut row = vec![
        inert_line(&m.month),
        n(m.relays_collected),
        format!("{} {}", n(m.relays_covered), or_dash(share, percent_whole)),
        n(m.partial),
        n(m.refused),
        n(m.paused),
        n(m.not_asked),
        rounded(style, m.events).unwrap_or_else(|| n(m.events)),
    ];
    if m.low_coverage {
        let weighted = or_dash(m.weighted_share, percent);
        row.push(format!("low coverage: {weighted} weighted by events"));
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
        format!("{from} to {to} {}", word(&w.status).replace('_', " "))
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
