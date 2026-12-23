//! The texts of `stats` (docs/spec/cli.md#stats). On a terminal an answer is its meaning, its rows, what they rest on,
//! and the line to cite. A pipe has the rows alone: `under` gives the rest, which the command writes to stderr.

use std::fmt::Write;

use bigbrotr_core::doc::{
    AuthorsDoc, Complete, CountBy, DeletionsDoc, KeptMonth, Missing, MissingWord, MonthCoverage,
    NotStored, OverlapDoc, OverlapPair, Period, Removals, Replication, ReplicationDoc,
    SeenOnNoOther, StatsEventsDoc, StatsRelayDoc,
};
use serde::Serialize;

use super::form::{
    Columns, DASH, DOT, Listing, bytes, count, instant_s, or_dash, percent, percent_whole, span,
    thousands, word,
};
use super::inert::{inert, inert_line};
use super::screen::{Screen, WIDTH, width, words};
use crate::cli::Style;

/// The column of the facts under the rows, after the labels.
const LABEL: usize = 11;
/// The groups of relays that a terminal names for a month.
const GROUPS: usize = 3;

/// What each answer has beside its rows.
pub(crate) struct Frame<'a> {
    /// The sentence of the document: what is counted, on which axis and among what.
    meaning: String,
    missing: &'a Missing,
    complete: &'a Complete,
    kept: &'a [KeptMonth],
    cite: &'a str,
}

pub(crate) trait Answer {
    fn frame(&self) -> Frame<'_>;
    /// The facts of this answer alone, each a label and its facts.
    fn facts(&self, style: &Style) -> Vec<Fact>;
}

/// An answer of pages.
pub(crate) trait Paged: Answer + Serialize {
    fn next(&self) -> Option<&String>;
    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing);
}

macro_rules! frame {
    ($doc:expr, $kept:expr) => {
        Frame {
            meaning: word(&$doc.meaning),
            missing: &$doc.missing,
            complete: &$doc.complete,
            kept: $kept,
            cite: &$doc.citation.cite,
        }
    };
}

pub(crate) type Fact = (String, Vec<String>);

/// The text of a page. The facts of the pages before the last one wait in `listing`.
pub(crate) fn answer<A: Paged>(doc: &A, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.tty && !style.quiet && listing.first() && listing.under.is_empty() {
        for line in words(&doc.frame().meaning, WIDTH) {
            let _ = writeln!(s, "{line}");
        }
        s.push('\n');
    }
    doc.rows(&mut s, style, listing);
    if !style.tty || style.quiet {
        return s;
    }
    for fact in under(doc, style) {
        if !listing.under.contains(&fact) {
            listing.under.push(fact);
        }
    }
    if listing.more {
        return s;
    }
    if listing.first() {
        let _ = writeln!(s, "{DASH}  no rows");
    }
    let mut screen = Screen::new(style, LABEL);
    screen.gap();
    rest(&mut screen, &listing.under);
    s.push_str(&screen.end());
    s.push_str("cite\n");
    for line in cite(doc.frame().cite) {
        let _ = writeln!(s, "{line}");
    }
    listing.next(&mut s, style, doc.next());
    s
}

/// The facts, those with one label under it.
fn rest(screen: &mut Screen<'_>, under: &[Fact]) {
    for of_label in under.chunk_by(|a, b| a.0 == b.0) {
        let groups: Vec<Vec<String>> = of_label.iter().map(|(_, facts)| facts.clone()).collect();
        screen.row(&of_label[0].0, &groups);
    }
}

/// What stands under the rows of a page: what it counts beside them, what is missing and why, and how far it is
/// complete.
fn under<A: Answer>(doc: &A, style: &Style) -> Vec<Fact> {
    let mut facts = doc.facts(style);
    let frame = doc.frame();
    facts.extend(missing(frame.missing));
    let kept = frame
        .kept
        .iter()
        .map(|k| format!("{}: {}", inert_line(&k.month), inert_line(&k.note)));
    facts.extend(some("kept", kept.collect()));
    let complete = frame.complete;
    let mut to = vec![format!(
        "to insert day {}",
        inert_line(&complete.complete_to)
    )];
    if let Some(r) = &complete.rebuilding {
        to.push(format!(
            "rebuilding since {}; numbers as of {}",
            instant_s(r.since_ms),
            inert_line(&r.good_as_of)
        ));
    }
    facts.push(("complete".into(), to));
    facts
}

/// The lines of a pipe for stderr, each a record: those of `under`, and the citation unchanged.
pub(crate) fn notes<A: Answer>(doc: &A, style: &Style) -> Vec<String> {
    let facts = under(doc, style).into_iter();
    facts
        .map(|(label, facts)| format!("{label}\t{}", facts.join("\t")))
        .chain([format!("cite\t{}", inert(doc.frame().cite))])
        .collect()
}

/// The words of the states (docs/spec/web.md#states), each with the parts of the document that it names.
pub(super) fn missing(missing: &Missing) -> Vec<Fact> {
    let mut facts: Vec<Fact> = Vec::new();
    for (path, word) in &missing.0 {
        let label = state(*word);
        let part = inert_line(&path.replace('_', " "));
        match facts.iter_mut().find(|(l, _)| l == label) {
            Some((_, parts)) => parts.push(part),
            None => facts.push((label.into(), vec![part])),
        }
    }
    // The longest words are longer than the column of the labels.
    facts
        .into_iter()
        .map(|(label, parts)| {
            (
                "missing".into(),
                vec![format!("{}: {label}", parts.join(", "))],
            )
        })
        .collect()
}

pub(super) fn state(word: MissingWord) -> &'static str {
    match word {
        MissingWord::NotRecorded => "not recorded",
        MissingWord::NotCollected => "not collected",
        MissingWord::NotAudited => "not audited",
        MissingWord::NotMeasured => "not measured by this installation",
        MissingWord::NotKeptPerInsertDay => "not kept per insert day",
        MissingWord::OverBudget => "over the budget of the request",
    }
}

/// The citation in lines of the terminal. Joined by one space they are the citation again: a line ends between two
/// words, first where a part ends, and a longer word stays whole.
fn cite(text: &str) -> Vec<String> {
    let text = inert(text);
    let mut lines: Vec<String> = Vec::new();
    let mut put = |piece: &str, starts: bool| match lines.last_mut() {
        Some(line) if !starts && width(line) + 1 + width(piece) <= WIDTH => {
            line.push(' ');
            line.push_str(piece);
        }
        _ => lines.push(piece.to_owned()),
    };
    let mut used = 0;
    for part in text.split_inclusive(DOT).map(str::trim_end) {
        if width(part) <= WIDTH {
            put(part, false);
        } else {
            for (i, piece) in part.split(' ').enumerate() {
                put(piece, i == 0 && used > 0);
            }
        }
        used += 1;
    }
    lines
}

fn some(label: &str, facts: Vec<String>) -> Option<Fact> {
    (!facts.is_empty()).then(|| (label.into(), facts))
}

/// `coverage`: the denominator of each month, and of each month and kind of `replication`.
fn covered(
    of: &str,
    (covered, collected): (u64, u64),
    weighted: Option<f64>,
    is_low: bool,
) -> String {
    let weighted = weighted.map_or(String::new(), |share| {
        format!(" ({} by events)", percent_whole(share))
    });
    let low = if is_low { ", low coverage" } else { "" };
    format!(
        "{}: relays covered {} of {} collected{weighted}{low}",
        inert_line(of),
        thousands(covered),
        thousands(collected)
    )
}

fn months(coverage: &[MonthCoverage]) -> Vec<Fact> {
    let month = |c: &MonthCoverage| {
        let relays = (c.relays_covered, c.relays_collected);
        covered(&c.month, relays, c.weighted_share, c.low_coverage)
    };
    let facts = coverage.iter().map(|c| ("coverage".into(), vec![month(c)]));
    facts.collect()
}

/// The months of a count of sightings with provenance off: they have no number, and never 0.
fn not_recorded(months: &[String]) -> Option<Fact> {
    let months: Vec<String> = months.iter().map(|m| inert_line(m)).collect();
    let state = state(MissingWord::NotRecorded);
    (!months.is_empty()).then(|| {
        (
            "missing".into(),
            vec![format!("{}: {state}", months.join(", "))],
        )
    })
}

fn not_stored(months: &[NotStored]) -> Option<Fact> {
    let month = |m: &NotStored| {
        let month = inert_line(&m.month);
        format!("{month}: not in the stored set (SQL recipe {})", m.recipe)
    };
    some("missing", months.iter().map(month).collect())
}

/// The header of the first days of the periods.
fn from(period: Period) -> &'static str {
    match period {
        Period::Day => "DAY",
        Period::Week => "WEEK FROM",
        Period::Month => "MONTH FROM",
    }
}

const PLAIN: Columns<'static> = Columns {
    header: &[],
    right: &[],
    from: &[],
    cut: None,
};

impl Answer for StatsEventsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        months(&self.coverage)
    }
}

impl Paged for StatsEventsDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let rows: Vec<Vec<String>> = self
            .items
            .iter()
            .flatten()
            .map(|i| {
                vec![
                    inert_line(&i.start),
                    i.kind.to_string(),
                    count(style, i.events),
                    size(style, i.content_bytes),
                ]
            })
            .collect();
        let columns = Columns {
            header: &[from(self.params.period), "KIND", "EVENTS", "CONTENT"],
            right: &[1, 2, 3],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for ReplicationDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let of = match self.count_by {
            CountBy::SeenAtAnyTime => "relays seen holding an event at any time",
            CountBy::HeldAtLastAudit => "relays that held an event at their last audit",
            CountBy::ContentGroups => "distinct content groups of the relays of an event",
        };
        let mut facts = vec![("counted".into(), vec![of.into()])];
        // The whole distribution of one month and kind; of more of them `--json` has it.
        if let Some([only]) = self.items.as_deref() {
            let bucket = only.buckets.iter().map(|b| {
                let relays = if b.relays_min == b.relays_max {
                    b.relays_min.to_string()
                } else {
                    format!("{}-{}", b.relays_min, b.relays_max)
                };
                format!("{relays}: {}", count(style, b.events))
            });
            facts.extend(some("events on", bucket.collect()));
        }
        facts.extend(self.coverage.iter().map(|c| {
            let of = format!("{} kind {}", c.month, c.kind);
            let relays = (c.relays_covered, c.relays_collected);
            let month = covered(&of, relays, c.weighted_share, c.low_coverage);
            ("coverage".into(), vec![month])
        }));
        facts.extend(not_recorded(&self.not_recorded));
        facts
    }
}

impl Paged for ReplicationDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let item = |i: &Replication| {
            let one = if style.tty {
                format!(
                    "{} ({})",
                    thousands(i.one_relay),
                    percent_whole(i.one_relay_share)
                )
            } else {
                format!("{}\t{}", i.one_relay, i.one_relay_share)
            };
            vec![
                inert_line(&i.month),
                i.kind.to_string(),
                count(style, i.events),
                if style.tty {
                    format!("{:.1}", i.relays_mean)
                } else {
                    i.relays_mean.to_string()
                },
                count(style, i.relays_p50.into()),
                count(style, i.relays_p90.into()),
                one,
            ]
        };
        let items = self.items.as_deref().unwrap_or_default();
        let rows: Vec<Vec<String>> = items.iter().map(item).collect();
        let one = match self.count_by {
            CountBy::ContentGroups => "IN ONE GROUP",
            _ => "ON ONE RELAY",
        };
        let columns = Columns {
            header: &["MONTH", "KIND", "EVENTS", "MEAN", "MEDIAN", "90TH", one],
            right: &[1, 2, 3, 4, 5, 6],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for AuthorsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = months(&self.coverage);
        if let Some(n) = self.gift_wrap_keys {
            let keys = format!("{} with only gift wraps, of no period", count(style, n));
            facts.push(("other keys".into(), vec![keys]));
        }
        facts
    }
}

impl Paged for AuthorsDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let items = self.items.iter().flatten();
        let rows: Vec<Vec<String>> = items
            .map(|i| vec![inert_line(&i.start), count(style, i.authors)])
            .collect();
        let columns = Columns {
            header: &[from(self.params.period), "AUTHORS"],
            right: &[1],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for DeletionsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let n = |n: u64| count(style, n);
        let mut facts = Vec::new();
        if let Some(t) = &self.targets {
            facts.push((
                "targets".into(),
                vec![
                    format!("{} ids of stored events", n(t.id)),
                    format!("{} ids not stored", n(t.id_not_stored)),
                    format!("{} coordinates", n(t.coordinate)),
                    format!("{} vanish requests", n(t.vanish)),
                ],
            ));
        }
        if let Some(m) = &self.marked {
            facts.push((
                "marked".into(),
                vec![
                    format!("{} current events by id", n(m.deletion_requested_by_id)),
                    format!("{} by coordinate", n(m.deletion_requested_by_coordinate)),
                    format!("{} by a vanish request", n(m.vanish_requested)),
                ],
            ));
        }
        facts
    }
}

impl Paged for DeletionsDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let items = self.items.iter().flatten();
        let rows: Vec<Vec<String>> = items
            .map(|i| {
                let kind = i.kind.to_string();
                vec![inert_line(&i.month), kind, count(style, i.requests)]
            })
            .collect();
        let columns = Columns {
            header: &["MONTH", "KIND", "REQUESTS"],
            right: &[1, 2],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for OverlapDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = Vec::new();
        for m in &self.groups.months {
            let mut month = vec![format!(
                "{}: {} distinct content groups",
                inert_line(&m.month),
                count(style, m.distinct_content_groups)
            )];
            let shown = if style.tty { GROUPS } else { m.joined.len() };
            for relays in m.joined.iter().take(shown) {
                let relays: Vec<String> = relays.iter().map(|r| inert(r)).collect();
                month.push(format!("one group: {}", relays.join(", ")));
            }
            if m.joined.len() > shown {
                month.push(format!("… {} more groups", m.joined.len() - shown));
            }
            facts.push(("groups".into(), month));
        }
        facts.extend(not_stored(&self.not_stored));
        facts.extend(not_recorded(&self.not_recorded));
        facts
    }
}

impl Paged for OverlapDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let row = |i: &OverlapPair| {
            let mut row = vec![
                inert_line(&i.month),
                count(style, i.shared),
                share(style, i.jaccard),
                share(style, i.a_in_b),
                share(style, i.b_in_a),
                inert(&i.relay_a),
                inert(&i.relay_b),
            ];
            if style.tty {
                // The relays stand under the numbers: two URLs and the numbers are no line of 80 columns.
                (row[5], row[6]) = (format!("A {}", row[5]), format!("B {}", row[6]));
                row.extend(contained(i, &self.params));
            } else {
                row.extend([i.events_a.to_string(), i.events_b.to_string()]);
            }
            row
        };
        let rows: Vec<Vec<String>> = self.items.iter().flatten().map(row).collect();
        let columns = Columns {
            header: &["MONTH", "SHARED", "JACCARD", "A IN B", "B IN A"],
            right: &[1, 2, 3, 4],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

/// A pair contained only one way: a small relay whose events are on a large one is no copy of it.
fn contained(i: &OverlapPair, params: &bigbrotr_core::doc::OverlapParams) -> Option<String> {
    let is_in =
        |share: f64| i.shared >= params.group_min_shared && share >= params.group_containment;
    match (is_in(i.a_in_b), is_in(i.b_in_a)) {
        (true, false) => Some("the events of A are also on B".into()),
        (false, true) => Some("the events of B are also on A".into()),
        _ => None,
    }
}

/// One relay: a table for each part, and in a pipe the name of the part before each row.
pub(crate) fn relay(doc: &StatsRelayDoc, style: &Style) -> String {
    let mut s = String::new();
    if style.quiet {
        return format!("{}\n", inert(&doc.relay));
    }
    if style.tty {
        let mut screen = Screen::new(style, LABEL);
        screen.line(&inert(&doc.relay));
        screen.text("", &doc.frame().meaning);
        if let Some(since) = &doc.since {
            screen.row("since", &[vec![inert_line(since)]]);
        }
        s = screen.end();
    }
    let n = |n: u64| count(style, n);
    let mut part = |name: &str, header: &[&str], right: &[usize], rows: Vec<Vec<String>>| {
        if style.tty && !rows.is_empty() {
            let _ = writeln!(s, "\n{name}");
        }
        let rows: Vec<Vec<String>> = if style.tty {
            rows
        } else {
            rows.into_iter()
                .map(|row| std::iter::once(name.to_owned()).chain(row).collect())
                .collect()
        };
        let columns = Columns {
            header,
            right,
            ..PLAIN
        };
        table(&mut s, style, &columns, &rows, &mut Listing::default());
    };
    let days = doc.days.iter().flatten();
    let rows = days.map(|d| vec![inert_line(&d.day), n(d.events)]);
    part("events", &["DAY", "EVENTS"], &[1], rows.collect());
    let kinds = doc.kinds.iter().flatten();
    let rows = kinds.map(|k| vec![inert_line(&k.month), k.kind.to_string(), n(k.events)]);
    part(
        "kinds",
        &["MONTH", "KIND", "EVENTS"],
        &[1, 2],
        rows.collect(),
    );
    let alone = doc.seen_on_no_other.iter().flatten();
    part(
        "seen on no other",
        &[
            "MONTH",
            "EVENTS",
            "SHARE",
            "DECLARED",
            "NOT DECLARED",
            "NOT KNOWN",
        ],
        &[1, 2, 3, 4, 5],
        alone.map(|a| no_other(a, style)).collect(),
    );
    let delay = doc.arrival_delay.iter().flatten();
    let rows = delay.map(|d| {
        let delay = |ms: u64| match ms {
            _ if !style.tty => ms.to_string(),
            0..1_000 => format!("{ms} ms"),
            _ => span(ms),
        };
        vec![
            inert_line(&d.month),
            delay(d.from_ms),
            delay(d.to_ms),
            n(d.events),
        ]
    });
    let header = ["MONTH", "FROM", "TO", "EVENTS"];
    part("arrival delay", &header, &[1, 2, 3], rows.collect());
    let removals = doc.removals.iter().flatten();
    part(
        "removals",
        &[
            "MONTH",
            "RETENTION",
            "SUPERSEDED",
            "DELETED",
            "EXPIRED",
            "UNEXPLAINED",
            "BACK",
        ],
        &[1, 2, 3, 4, 5, 6],
        removals.map(|r| removed(r, style)).collect(),
    );
    let overlap = doc.overlap.iter().flatten();
    let rows = overlap.map(|o| {
        vec![
            inert_line(&o.month),
            n(o.shared),
            share(style, o.jaccard),
            share(style, o.a_in_b),
            share(style, o.b_in_a),
            inert(&o.relay),
        ]
    });
    let header = ["MONTH", "SHARED", "JACCARD", "IT IN OTHER", "OTHER IN IT"];
    part("overlap", &header, &[1, 2, 3, 4], rows.collect());
    if !style.tty {
        return s;
    }
    let mut screen = Screen::new(style, LABEL);
    screen.gap();
    rest(&mut screen, &under(doc, style));
    s.push_str(&screen.end());
    s.push_str("cite\n");
    for line in cite(doc.frame().cite) {
        let _ = writeln!(s, "{line}");
    }
    s
}

/// The events of a month on this relay and on no other collected one, by whether their author declares the relay.
fn no_other(a: &SeenOnNoOther, style: &Style) -> Vec<String> {
    let mut row = vec![
        inert_line(&a.month),
        count(style, a.events),
        share(style, a.share),
        count(style, a.declared.yes),
        count(style, a.declared.no),
        count(style, a.declared.unknown),
    ];
    if style.tty {
        let relays = a.relays_covered.zip(a.relays_collected);
        row.extend(relays.map(|(covering, collected)| {
            let low = if a.low_coverage == Some(true) {
                ", low coverage"
            } else {
                ""
            };
            format!(
                "relays covered {} of {} collected{low}",
                thousands(covering),
                thousands(collected)
            )
        }));
    } else {
        row.extend([
            or_dash(a.relays_covered, |n| n.to_string()),
            or_dash(a.relays_collected, |n| n.to_string()),
        ]);
    }
    row
}

fn removed(r: &Removals, style: &Style) -> Vec<String> {
    let n = |n: u64| count(style, n);
    let mut row = vec![
        inert_line(&r.month),
        n(r.retention),
        n(r.superseded),
        n(r.deleted),
        n(r.expired),
        n(r.unexplained),
        n(r.back),
    ];
    if style.tty {
        // The share of a good relay is a zero with a decimal, so the text has its two numbers.
        row.push(match r.audited {
            0 => state(MissingWord::NotAudited).to_owned(),
            audited => format!(
                "unexplained: {} of {} audited",
                n(r.unexplained),
                n(audited)
            ),
        });
    } else {
        let share = or_dash(r.unexplained_share, |share| share.to_string());
        row.extend([r.audited.to_string(), share]);
    }
    row
}

impl Answer for StatsRelayDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let mut facts = Vec::new();
        facts.extend(not_stored(&self.not_stored));
        facts.extend(not_recorded(&self.not_recorded));
        facts
    }
}

/// The rows of a page; a page with none prints no header.
fn table(
    s: &mut String,
    style: &Style,
    columns: &Columns<'_>,
    rows: &[Vec<String>],
    listing: &mut Listing,
) {
    if !rows.is_empty() {
        listing.rows(s, style, columns, rows);
    }
}

fn share(style: &Style, share: f64) -> String {
    if style.tty {
        percent(share)
    } else {
        share.to_string()
    }
}

fn size(style: &Style, n: u64) -> String {
    if style.tty { bytes(n) } else { n.to_string() }
}
