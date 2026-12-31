//! The texts of `stats` (docs/spec/cli.md#stats). On a terminal an answer is its rows, then what changes how they are
//! read: the periods, the coverage, what is missing. `-v` adds the meaning and each month, `--cite` the citation. A pipe
//! has the rows alone: `notes` gives the rest, which the command writes to stderr.

use std::collections::BTreeSet;
use std::fmt::Write;

use bigbrotr_core::doc::{
    Against, AnswerRange, AuthorVolumeDoc, AuthorsDoc, By, Change, CitedDoc, Complete, CountBy,
    Delay, DelayBounds, DeletionsDoc, FirstCount, IndexItem, KeptMonth, KindGroup, LEFT_OUT, Late,
    Missing, MissingWord, MonthCoverage, Moved, NotStored, Now, OverlapDoc, OverlapPair, Period,
    RelaysBucket, Removals, Replication, ReplicationDoc, SeenOnNoOther, StatsDelayDoc,
    StatsEventsDoc, StatsIndexDoc, StatsRelayDoc, StatsSummaryDoc, SummaryItem, Unit,
    unknown_failure,
};
use bigbrotr_core::time::DayOrMonth;
use serde::Serialize;

use super::event::{content, npub, short};
use super::form::{
    Columns, DASH, DOT, Listing, bytes, count, or_dash, percent, percent_whole, rounded, second,
    span, thousands, whole, word,
};
use super::inert::{inert, inert_line};
use super::mark::Mark;
use super::screen::{Screen, WIDTH, width, words};
use crate::cli::Style;

/// The column of the facts under the rows, after the labels.
const LABEL: usize = 11;
/// The label of the last insert day.
const COMPLETE: &str = "complete";
/// The groups of relays that a terminal names for a month.
const GROUPS: usize = 3;

/// The relays behind the numbers of a month, or of a month and kind.
pub(crate) struct Covered {
    month: String,
    kind: Option<u16>,
    /// Those that were covered, of those that collect read.
    relays: (u64, u64),
    /// The share of the events.
    weighted: Option<f64>,
    is_low: bool,
}

/// What each answer has beside its rows.
pub(crate) struct Frame<'a> {
    /// The sentence of the document: what is counted, on which axis and among what.
    meaning: String,
    range: Option<&'a AnswerRange>,
    missing: &'a Missing,
    complete: &'a Complete,
    kept: &'a [KeptMonth],
    cite: &'a str,
}

impl Frame<'_> {
    /// The command that gives every period; at the newest insert day it needs no `--as-of`.
    fn wider(&self) -> Option<String> {
        let wider = self.range?.wider.as_deref()?;
        let newest = format!(" --as-of {}", self.complete.complete_to);
        Some(inert(wider.strip_suffix(&newest).unwrap_or(wider)))
    }
}

pub(crate) trait Answer {
    fn frame(&self) -> Frame<'_>;
    /// The facts of this answer alone, each a label and its facts.
    fn facts(&self, style: &Style) -> Vec<Fact>;
    /// The denominator of each month, the last one last.
    fn coverage(&self) -> Vec<Covered> {
        Vec::new()
    }
    /// What a reader has to know before the first number: a label and its sentences.
    fn before(&self) -> Option<Fact> {
        None
    }
    /// What stands in place of the rows when there is none: that none exists, or why that is not known.
    fn none(&self) -> String {
        no_rows(self.frame().missing)
    }
}

/// Why the field at `path` is null.
pub(super) fn why(missing: &Missing, path: &str) -> Option<MissingWord> {
    let mut words = missing.0.iter();
    words.find(|(of, _)| of == path).map(|(_, word)| *word)
}

/// That no row exists, or the words of `items` in `missing`.
fn no_rows(missing: &Missing) -> String {
    let why = why(missing, "items");
    why.map_or("no rows", MissingWord::label).to_owned()
}

/// An answer of pages.
pub(crate) trait Paged: Answer + Serialize {
    fn next(&self) -> Option<&String>;
    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing);
}

macro_rules! frame {
    ($doc:expr, $kept:expr) => {
        Frame {
            range: Some(&$doc.range),
            ..frame!($doc, $kept, None)
        }
    };
    // an answer with no range: of one day, or of a window that ends now
    ($doc:expr, $kept:expr, None) => {
        Frame {
            meaning: word(&$doc.meaning),
            range: None,
            missing: &$doc.missing,
            complete: &$doc.complete,
            kept: $kept,
            cite: &$doc.citation.cite,
        }
    };
}

// after the macro that it takes
mod analytics;
mod question;
mod zaps;

pub(crate) use question::{answer as answer_of, beside as beside_of};

pub(crate) type Fact = (String, Vec<String>);

/// The text of a page. The facts of the pages before the last one wait in `listing`.
pub(crate) fn answer<A: Paged>(doc: &A, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.tty
        && !style.quiet
        && listing.first()
        && listing.under.is_empty()
        && let Some((label, facts)) = doc.before()
    {
        let _ = writeln!(s, "{label}:");
        for fact in facts {
            for (i, line) in words(&fact, WIDTH - 2).into_iter().enumerate() {
                let _ = writeln!(s, "{}{line}", if i == 0 { "- " } else { "  " });
            }
        }
        s.push('\n');
    }
    doc.rows(&mut s, style, listing);
    if !style.tty || style.quiet {
        return s;
    }
    let is_part = !listing.under.is_empty() || doc.next().is_some();
    // the last page has the last month
    listing.under.retain(|(label, _)| label != COMPLETE);
    for fact in under(doc, style, is_part) {
        if !listing.under.contains(&fact) {
            listing.under.push(fact);
        }
    }
    if listing.more {
        return s;
    }
    if listing.first() {
        for (i, line) in words(&doc.none(), WIDTH - 3).into_iter().enumerate() {
            let _ = writeln!(s, "{}  {line}", if i == 0 { DASH } else { " " });
        }
    }
    end(&mut s, doc, style, &listing.under);
    listing.next(&mut s, style, doc.next());
    s
}

/// What stands under the rows of the last page.
fn end<A: Answer>(s: &mut String, doc: &A, style: &Style, under: &[Fact]) {
    let mut screen = Screen::new(style, LABEL);
    screen.gap();
    rest(&mut screen, under);
    let frame = doc.frame();
    if let Some(wider) = frame.wider() {
        screen.text(&format!("{:<LABEL$}", "all"), &wider);
    }
    s.push_str(&screen.end());
    if style.cites() {
        s.push_str("cite\n");
        for line in cite(frame.cite) {
            let _ = writeln!(s, "{line}");
        }
    }
}

/// The facts, those with one label under it.
fn rest(screen: &mut Screen<'_>, under: &[Fact]) {
    for of_label in under.chunk_by(|a, b| a.0 == b.0) {
        let groups: Vec<Vec<String>> = of_label.iter().map(|(_, facts)| facts.clone()).collect();
        screen.row(&of_label[0].0, &groups);
    }
}

/// What stands under the rows of a page: what it counts beside them, what is missing and why, its periods and how far
/// it is complete. With `-v` also its meaning and the coverage of each month. `is_part`: the answer has other pages, so
/// the month of the coverage has its name.
fn under<A: Answer>(doc: &A, style: &Style, is_part: bool) -> Vec<Fact> {
    let mut facts = doc.facts(style);
    let frame = doc.frame();
    if style.detail {
        facts.insert(0, ("meaning".into(), vec![inert(&frame.meaning)]));
    }
    let missing = frame.missing.0.iter().cloned();
    let (items, others): (Vec<_>, Vec<_>) = missing.partition(|(path, _)| path == "items");
    // on a terminal the line in place of the rows says it of them
    if !items.is_empty() && !style.tty {
        facts.push(("missing".into(), vec![format!("items: {}", doc.none())]));
    }
    facts.extend(self::missing(&Missing(others)));
    let kept = frame
        .kept
        .iter()
        .map(|k| format!("{}: {}", inert_line(&k.month), inert_line(&k.note)));
    facts.extend(some("kept", kept.collect()));
    facts.extend(frame.range.and_then(|range| periods(range, style)));
    let coverage = doc.coverage();
    let mut relays = Vec::new();
    match coverage.as_slice() {
        [.., last] if !style.detail => {
            relays.push(last.short(is_part || coverage.len() > 1));
            let low = coverage.iter().filter(|c| c.is_low);
            let low: Vec<String> = low.map(Covered::of).collect();
            facts.extend((!low.is_empty()).then(|| ("coverage".into(), vec![few(&low)])));
        }
        months => facts.extend(
            months
                .iter()
                .map(|month| ("coverage".into(), vec![month.whole()])),
        ),
    }
    let complete = frame.complete;
    let mut to = vec![format!("to {}", inert_line(&complete.complete_to))];
    to.append(&mut relays);
    if let Some(r) = &complete.rebuilding {
        to.push(format!(
            "rebuilding since {} UTC; numbers as of {}",
            second(r.since_ms),
            inert_line(&r.good_as_of)
        ));
    }
    if let Some(failed) = &complete.failed {
        to.push(inert_line(&failed.says()));
        to.push(failed.tried());
        to.push(failed.next_at());
    }
    facts.push((COMPLETE.into(), to));
    facts
}

/// The months whose numbers rest on few of the relays.
fn few(months: &[String]) -> String {
    let named = months.iter().take(3).cloned().collect::<Vec<_>>();
    let more = match months.len() - named.len() {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("low: few of the relays in {}{more}", named.join(", "))
}

/// The periods of an answer whose request named no start: a reader sees that they are not all. With `-v` those of each.
fn periods(range: &AnswerRange, style: &Style) -> Option<Fact> {
    let since = range.since.as_deref().unwrap_or_default();
    let ends = format!("{} to {}", inert_line(since), inert_line(&range.until));
    if range.wider.is_none() {
        let ends = if since.is_empty() {
            format!("all, to {}", inert_line(&range.until))
        } else {
            ends
        };
        return style.detail.then(|| ("period".into(), vec![ends]));
    }
    // an answer by week has days as its ends too, and 12 months
    let first = DayOrMonth::parse(since).map(|end| end.first().days());
    let end = DayOrMonth::parse(&range.until).map(|end| end.last().days());
    let is_days = matches!((first, end), (Ok(first), Ok(end)) if end - first < 31);
    let last = if is_days {
        "the last 30 days"
    } else {
        "the last 12 months"
    };
    Some(("period".into(), vec![last.to_owned(), ends]))
}

/// The lines of a pipe for stderr, each a record: those of `under`, and the citation unchanged.
pub(crate) fn notes<A: Answer>(doc: &A, style: &Style) -> Vec<String> {
    let frame = doc.frame();
    let wider = frame.wider().map(|wider| ("all".to_owned(), vec![wider]));
    let facts = doc
        .before()
        .into_iter()
        .chain(under(doc, style, true))
        .chain(wider);
    let cite = style
        .cites()
        .then(|| format!("cite\t{}", inert(frame.cite)));
    facts
        .map(|(label, facts)| format!("{label}\t{}", facts.join("\t")))
        .chain(cite)
        .collect()
}

/// What stands on stderr where an answer has no row in a pipe. Nothing where nobody knows whether there is one: `notes`
/// says why.
pub(crate) fn none<A: Answer>(doc: &A) -> String {
    let mut missing = doc.frame().missing.0.iter();
    match missing.any(|(path, _)| path == "items") {
        true => String::new(),
        false => "no row".to_owned(),
    }
}

/// Adds the lines of the next page of a walk to those of the pages before it: from the line that says how far the answer is
/// complete on, those of the last page stand for all.
pub(crate) fn notes_of_walk(said: &mut Vec<String>, notes: Vec<String>) {
    let of_all = |line: &String| line.split('\t').next() == Some(COMPLETE);
    let ends = said.iter().position(of_all).unwrap_or(said.len());
    said.truncate(ends);
    for line in notes {
        if !said.contains(&line) {
            said.push(line);
        }
    }
}

/// The words of the states (docs/spec/web.md#states), each with the parts of the document that it names.
pub(super) fn missing(missing: &Missing) -> Vec<Fact> {
    let mut facts: Vec<Fact> = Vec::new();
    for (path, word) in &missing.0 {
        let (part, label) = match path.as_str() {
            "failed" | "failed.next_ms" => (
                match path.as_str() {
                    "failed" => "a count that failed",
                    _ => "the next try",
                }
                .to_owned(),
                format!("unknown: {}", unknown_failure(*word)),
            ),
            path => (inert_line(&path.replace('_', " ")), word.label().to_owned()),
        };
        match facts.iter_mut().find(|(l, _)| *l == label) {
            Some((_, parts)) => parts.push(part),
            None => facts.push((label, vec![part])),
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

/// The citation in lines of the terminal. Joined by one space they are the citation again: a line ends between two
/// words, first where a part ends, and a longer word stays whole.
pub(super) fn cite(text: &str) -> Vec<String> {
    let text = inert(text);
    let mut lines: Vec<String> = Vec::new();
    let mut put = |piece: &str, starts: bool| match lines.last_mut() {
        Some(line) if !starts && width(line) + 1 + width(piece) <= WIDTH => {
            line.push(' ');
            line.push_str(piece);
        }
        _ => lines.push(piece.to_owned()),
    };
    for (used, part) in text.split_inclusive(DOT).map(str::trim_end).enumerate() {
        if width(part) <= WIDTH {
            put(part, false);
        } else {
            for (i, piece) in part.split(' ').enumerate() {
                put(piece, i == 0 && used > 0);
            }
        }
    }
    lines
}

fn some(label: &str, facts: Vec<String>) -> Option<Fact> {
    (!facts.is_empty()).then(|| (label.into(), facts))
}

impl Covered {
    fn of(&self) -> String {
        let month = inert_line(&self.month);
        match self.kind {
            Some(kind) => format!("{month} kind {kind}"),
            None => month,
        }
    }

    /// `relays covered 1,294 of 1,482 (91 % by events)`, with its month when the answer has others.
    fn short(&self, names_month: bool) -> String {
        let (covered, collected) = self.relays;
        let month = if names_month {
            format!(" in {}", self.of())
        } else {
            String::new()
        };
        let weighted = self.weighted.map_or(String::new(), |share| {
            format!(" ({} by events)", percent_whole(share))
        });
        format!(
            "relays covered {} of {}{month}{weighted}",
            thousands(covered),
            thousands(collected)
        )
    }

    fn whole(&self) -> String {
        let low = if self.is_low { ", low coverage" } else { "" };
        format!("{}: {}{low}", self.of(), self.short(false))
    }
}

fn months(coverage: &[MonthCoverage]) -> Vec<Covered> {
    let month = |c: &MonthCoverage| Covered {
        month: c.month.clone(),
        kind: None,
        relays: (c.relays_covered, c.relays_collected),
        weighted: c.weighted_share,
        is_low: c.low_coverage,
    };
    coverage.iter().map(month).collect()
}

/// The months of a count of sightings with provenance off: they have no number, and never 0.
fn not_recorded(months: &[String]) -> Option<Fact> {
    let months: Vec<String> = months.iter().map(|m| inert_line(m)).collect();
    let state = MissingWord::NotRecorded.label();
    (!months.is_empty()).then(|| {
        (
            "missing".into(),
            vec![format!("{}: {state}", months.join(", "))],
        )
    })
}

/// The kinds of the filter that have no row for another reason than that none exists.
fn not_counted(skipped: &[u16], left_out: &[u16]) -> Vec<Fact> {
    let of = |kinds: &[u16], state: &str| {
        let kinds: Vec<String> = kinds.iter().map(|kind| format!("kind {kind}")).collect();
        let fact = vec![format!("{}: {state}", kinds.join(", "))];
        (!kinds.is_empty()).then(|| ("missing".into(), fact))
    };
    let skipped = of(skipped, MissingWord::NotCollected.label());
    skipped.into_iter().chain(of(left_out, LEFT_OUT)).collect()
}

fn not_stored(months: &[NotStored]) -> Option<Fact> {
    let month = |m: &NotStored| {
        let month = inert_line(&m.month);
        format!(
            "{month}: not among the 1,000 largest (SQL recipe {})",
            m.recipe
        )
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

/// The numbers of relays of a bucket: `3`, or `5-8`.
pub(super) fn relays_of(b: &RelaysBucket) -> String {
    if b.relays_min == b.relays_max {
        return b.relays_min.to_string();
    }
    format!("{}-{}", b.relays_min, b.relays_max)
}

impl Answer for StatsEventsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn coverage(&self) -> Vec<Covered> {
        months(&self.coverage)
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let mut facts = not_counted(&self.skipped_kinds, &[]);
        let items = self.items.iter().flatten();
        facts.extend(not_alike(items.map(|i| (&*i.start, None, &i.against))));
        facts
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
                let mut row = vec![inert_line(&i.start)];
                row.extend(group(&i.group));
                let n = &i.numbers;
                row.extend([count(style, n.events), size(style, n.received_bytes)]);
                row.extend(
                    n.disk_bytes
                        .map(|n| n.map_or("—".to_owned(), |n| size(style, n))),
                );
                row.extend(against(style, &i.against, |then| {
                    let events = short_count(style, then.numbers.events);
                    (on(self.params.period, &then.start), events)
                }));
                row
            })
            .collect();
        let start = from(self.params.period);
        let by_month = self.params.period == Period::Month;
        let mut numbers = vec!["EVENTS", "RECEIVED"];
        numbers.extend(by_month.then_some("ON DISK"));
        numbers.extend(self.params.compare.map(|_| CHANGE));
        let columns = (self.params.by, start, &*numbers);
        let events = self.items.iter().flatten().map(|i| i.numbers.events);
        // `sort=events` has the most first on every page; any other order can have a larger number on a later one
        let asked = self.page.links.self_.as_deref().unwrap_or_default();
        let mut asked = asked.split(['?', '&']);
        let is_ranking = self.next().is_none() || asked.any(|arg| arg == "sort=events");
        let events: Vec<u64> = events.filter(|_| is_ranking).collect();
        grouped(s, style, columns, rows, &events, listing);
    }
}

impl Answer for ReplicationDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn coverage(&self) -> Vec<Covered> {
        let of = self.coverage.iter().map(|c| Covered {
            month: c.month.clone(),
            kind: Some(c.kind),
            relays: (c.relays_covered, c.relays_collected),
            weighted: c.weighted_share,
            is_low: c.low_coverage,
        });
        of.collect()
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
            let bucket = only
                .numbers
                .buckets
                .iter()
                .map(|b| format!("{}: {}", relays_of(b), count(style, b.events)));
            facts.extend(some("events on", bucket.collect()));
        }
        facts.extend(not_recorded(&self.not_recorded));
        facts.extend(not_counted(&self.skipped_kinds, &self.left_out_kinds));
        let items = self.items.iter().flatten();
        let items = items.map(|i| (&*i.month, Some(i.kind), &i.against));
        facts.extend(not_alike(items));
        facts
    }
}

impl Paged for ReplicationDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let item = |i: &Replication| {
            let n = &i.numbers;
            let one = if style.tty {
                format!(
                    "{} ({})",
                    thousands(n.one_relay),
                    percent_whole(n.one_relay_share)
                )
            } else {
                format!("{}\t{}", n.one_relay, n.one_relay_share)
            };
            let mut row = vec![
                inert_line(&i.month),
                i.kind.to_string(),
                count(style, n.events),
                if style.tty {
                    format!("{:.1}", n.relays_mean)
                } else {
                    n.relays_mean.to_string()
                },
                count(style, n.relays_p50.into()),
                count(style, n.relays_p90.into()),
                one,
            ];
            row.extend(against(style, &i.against, |then| {
                let part = share(style, then.numbers.one_relay_share);
                (inert_line(&then.month), part)
            }));
            row
        };
        let items = self.items.as_deref().unwrap_or_default();
        let rows: Vec<Vec<String>> = items.iter().map(item).collect();
        let one = match self.count_by {
            CountBy::ContentGroups => "IN ONE GROUP",
            _ => "ON ONE RELAY",
        };
        let header = [
            "MONTH", "KIND", "EVENTS", "MEAN", "MEDIAN", "90TH", one, CHANGE,
        ];
        let is_compared = self.params.compare.is_some();
        let columns = Columns {
            header: &header[..if is_compared { 8 } else { 7 }],
            right: &[1, 2, 3, 4, 5, 6, 7],
            // beside a change the number that it is of is enough for a narrow terminal
            from: if is_compared {
                &[(3, WIDE), (4, WIDE), (5, WIDE)]
            } else {
                &[]
            },
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for AuthorsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn coverage(&self) -> Vec<Covered> {
        months(&self.coverage)
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = Vec::new();
        if let Some(n) = self.one_time_keys {
            let keys = format!(
                "{} one-time keys, counted apart, of no period",
                count(style, n)
            );
            facts.push(("other keys".into(), vec![keys]));
        }
        let items = self.items.iter().flatten();
        facts.extend(not_alike(items.map(|i| (&*i.start, None, &i.against))));
        facts
    }
}

impl Paged for AuthorsDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let items = self.items.iter().flatten();
        // only a month has its number of two days
        let of_two_days = self.params.period == Period::Month;
        let rows: Vec<Vec<String>> = items
            .map(|i| {
                let mut row = vec![inert_line(&i.start), count(style, i.authors)];
                if of_two_days {
                    row.push(or_dash(i.two_days, |n| count(style, n)));
                }
                row.extend(against(style, &i.against, |then| {
                    let authors = short_count(style, then.authors);
                    (on(self.params.period, &then.start), authors)
                }));
                row
            })
            .collect();
        let mut header = vec![from(self.params.period), "AUTHORS"];
        header.extend(of_two_days.then_some("ON 2 DAYS OR MORE"));
        header.extend(self.params.compare.map(|_| CHANGE));
        let columns = Columns {
            header: &header,
            right: &[1, 2, 3],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for CitedDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[], None)
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let day = inert_line(&self.citation.cut.as_of);
        let mut facts = vec![(
            "counted".into(),
            vec![format!("what arrived here on {day} alone")],
        )];
        facts.extend(self.ranking.iter().map(|run| {
            let run = format!(
                "the authors that run {} of the ranking, of insert day {}, puts closer to its seeds than a key picked at \
                 random",
                run.run,
                inert_line(&run.as_of)
            );
            ("ranked".into(), vec![run])
        }));
        let is_elsewhere = self.items.iter().flatten().any(|i| i.stored == Some(false));
        if style.tty && is_elsewhere {
            let only = "those of this record alone: --only stored";
            facts.push(("stored".into(), vec![only.to_owned()]));
        }
        facts
    }
}

impl Paged for CitedDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let n = |n: Option<u64>| or_dash(n, |n| count(style, n));
        let items = self.items.iter().flatten();
        let rows: Vec<Vec<String>> = items
            .map(|i| {
                let event = i.event.as_ref();
                let mut row = vec![count(style, i.authors)];
                if !style.tty {
                    row.push(n(i.ranked));
                }
                row.extend([i.replies, i.quotes, i.reactions, i.reposts, i.zaps].map(n));
                row.push(or_dash(event, |e| e.kind.to_string()));
                row.push(if style.tty {
                    short(&i.id)
                } else {
                    inert_line(&i.id)
                });
                let author = event.map(|e| npub(&e.pubkey));
                let text =
                    event.map(|e| or_dash(e.content.as_deref(), |text| content(text, style)));
                // beside the event: 80 columns have no room for one more
                let ranked = i.ranked.map(|n| format!("{} ranked{DOT}", count(style, n)));
                let ranked = ranked.unwrap_or_default();
                match (author, text) {
                    (Some(author), Some(text)) if style.tty => {
                        row.push(format!("{ranked}{}: {text}", short(&author)));
                    }
                    (None, _) if style.tty => row.push(match i.stored {
                        None => format!("{ranked}not looked up for this answer"),
                        Some(_) => format!("{ranked}not in this record"),
                    }),
                    // a pipe has a field for each
                    (author, text) => row.extend([or_dash(author, |a| a), or_dash(text, |t| t)]),
                }
                row
            })
            .collect();
        let columns = Columns {
            header: &[
                "AUTHORS",
                "REPLIES",
                "QUOTES",
                "REACTIONS",
                "REPOSTS",
                "ZAPS",
                "KIND",
                "EVENT",
            ],
            right: &[0, 1, 2, 3, 4, 5, 6],
            from: &[(6, 72)],
            cut: Some(7),
        };
        let authors: Vec<u64> = self.items.iter().flatten().map(|i| i.authors).collect();
        ranked(s, style, &columns, rows, (0, &authors), listing);
    }
}

impl Answer for AuthorVolumeDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn coverage(&self) -> Vec<Covered> {
        months(&self.coverage)
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = Vec::new();
        // The whole distribution of one month and group; of more of them `--json` has it.
        if let Some([only]) = self.items.as_deref() {
            let bucket = only.numbers.buckets.iter().map(|b| {
                let events = if b.events_min == b.events_max {
                    count(style, b.events_min)
                } else {
                    format!(
                        "{}-{}",
                        count(style, b.events_min),
                        count(style, b.events_max)
                    )
                };
                format!("{events}: {}", count(style, b.authors))
            });
            facts.extend(some("by events", bucket.collect()));
        }
        facts.extend(not_counted(&self.skipped_kinds, &self.left_out_kinds));
        let items = self.items.iter().flatten();
        facts.extend(not_alike(items.map(|i| (&*i.month, None, &i.against))));
        facts
    }
}

impl Paged for AuthorVolumeDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let items = self.items.iter().flatten();
        let rows: Vec<Vec<String>> = items
            .map(|i| {
                let mut row = vec![inert_line(&i.month)];
                row.extend(group(&i.group));
                let n = &i.numbers;
                row.extend([n.authors, n.events, n.in_no_other].map(|n| count(style, n)));
                let shares = [n.top10_share, n.top100_share, n.top1000_share];
                row.extend(shares.map(|part| share(style, part)));
                row.extend(against(style, &i.against, |then| {
                    let authors = short_count(style, then.numbers.authors);
                    (inert_line(&then.month), authors)
                }));
                row
            })
            .collect();
        let items = self.items.iter().flatten();
        // no order of the request is by the authors, so a later page can have more of them
        let is_whole = self.next().is_none();
        let authors = items.map(|i| i.numbers.authors).filter(|_| is_whole);
        let authors: Vec<u64> = authors.collect();
        let mut numbers = vec![
            "AUTHORS", "EVENTS", "NO OTHER", "TOP 10", "TOP 100", "TOP 1000",
        ];
        numbers.extend(self.params.compare.map(|_| CHANGE));
        grouped(
            s,
            style,
            (self.params.by, "MONTH", &numbers),
            rows,
            &authors,
            listing,
        );
    }
}

/// The cells of the group of an item, those that `by` asks for.
fn group(of: &KindGroup) -> Vec<String> {
    let text = |t: &Option<String>| or_dash(t.as_deref(), inert_line);
    let kind = of.kind.map(|kind| kind.to_string());
    let words = if of.kind.is_some() {
        vec![of.name.as_ref().map(text)]
    } else {
        vec![
            of.nip.as_ref().map(text),
            of.family.map(|f| f.as_str().to_owned()),
        ]
    };
    kind.into_iter()
        .chain(words.into_iter().flatten())
        .collect()
}

/// A table by period and group: the first column, those of the group, and the numbers. `of_first`: the first number of
/// each row, or none where the rows of the whole answer are no ranking by it.
fn grouped(
    s: &mut String,
    style: &Style,
    (by, first, numbers): (By, &str, &[&str]),
    rows: Vec<Vec<String>>,
    of_first: &[u64],
    listing: &mut Listing,
) {
    let of: &[&str] = match by {
        By::Kind => &["KIND", "NAME"],
        By::Nip => &["NIP"],
        By::Family => &["FAMILY"],
        By::All => &[],
    };
    let header: Vec<&str> = [first].iter().chain(of).chain(numbers).copied().collect();
    let mut right: Vec<usize> = (1 + of.len()..header.len()).collect();
    if by == By::Kind {
        right.push(1);
    }
    let wait: &[(usize, usize)] = match numbers {
        // beside a change the number that it is of is enough for a narrow terminal
        [_, _, CHANGE] => &[(1, WIDE)],
        [_, _, _, CHANGE] => &[(1, WIDE), (2, WIDE)],
        [_, .., CHANGE] => &[(1, WIDE), (2, 120), (3, WIDE), (4, 120), (5, 120)],
        // the authors that signed nothing else, and the shares of more authors than 10
        [_, _, _, _, ..] => &[(2, WIDE), (4, WIDE), (5, WIDE)],
        _ => &[],
    };
    let wait = wait.iter();
    let from: Vec<(usize, usize)> = wait.map(|(n, width)| (1 + of.len() + n, *width)).collect();
    let columns = Columns {
        header: &header,
        right: &right,
        from: &from,
        cut: (by == By::Kind).then_some(2),
    };
    // the largest first, and all of one period: the rows are a ranking
    let mut starts = rows.iter().map(|row| &row[0]);
    let is_one = starts
        .next()
        .is_some_and(|first| starts.all(|start| start == first));
    let is_ranked = is_one && of_first.is_sorted_by(|a, b| a >= b);
    let values = if is_ranked { of_first } else { &[] };
    ranked(s, style, &columns, rows, (1 + of.len(), values), listing);
}

impl Answer for StatsDelayDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = Vec::new();
        let is_part = |item: &&Delay| item.events_live > 0 && item.p50_s.is_none();
        let part = self.items.iter().flatten().rev().filter(is_part);
        // a month that has not begun has no such day
        let from = part.filter_map(|item| item.live_from.as_deref()).next();
        let from = from.map(|day| {
            format!(
                "from {}: a month that it did not hear from its first day has no delay",
                inert_line(day)
            )
        });
        facts.extend(some("live", from.into_iter().collect()));
        // The whole distribution of one month and kind; of more of them `--json` has it.
        if let Some([only]) = self.items.as_deref() {
            let mut by_bucket: Vec<(DelayBounds, u64)> = Vec::new();
            for b in &only.buckets {
                match by_bucket.last_mut() {
                    Some((bounds, events)) if *bounds == b.bounds => *events += b.events,
                    _ => by_bucket.push((b.bounds, b.events)),
                }
            }
            let bucket = by_bucket
                .into_iter()
                .map(|(bounds, events)| format!("{}: {}", within(bounds), count(style, events)));
            facts.extend(some("delay", bucket.collect()));
            let classes = [
                (Late::Sync, "sent in bulk by a relay"),
                (Late::Backdated, "backdated"),
                (Late::Unclassified, "of no class"),
            ];
            let late = classes.into_iter().filter_map(|(class, word)| {
                let events = late(only, |late| late == class);
                (events > 0).then(|| format!("{} {word}", count(style, events)))
            });
            facts.extend(some("late", late.collect()));
        }
        facts.extend(not_recorded(&self.not_recorded));
        facts.extend(not_counted(&self.skipped_kinds, &[]));
        facts
    }
}

impl Paged for StatsDelayDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let bucket = |bounds: Option<DelayBounds>| {
            or_dash(bounds, |bounds| {
                if style.tty {
                    within(bounds)
                } else {
                    bounds.to_s().to_string()
                }
            })
        };
        let items = self.items.iter().flatten();
        let rows: Vec<Vec<String>> = items
            .map(|i| {
                vec![
                    inert_line(&i.month),
                    i.kind.to_string(),
                    count(style, i.events),
                    count(style, i.events_live),
                    bucket(i.p50_s),
                    bucket(i.p95_s),
                    count(style, late(i, |late| late != Late::No)),
                ]
            })
            .collect();
        let columns = Columns {
            header: &[
                "MONTH", "KIND", "EVENTS", "LIVE", "HALF IN", "95 % IN", "LATE",
            ],
            right: &[1, 2, 3, 4, 5, 6],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

/// The events of the classes `is`.
fn late(of: &Delay, is: impl Fn(Late) -> bool) -> u64 {
    let of = of.buckets.iter().filter(|b| is(b.late));
    of.map(|b| b.events).sum()
}

/// The end of a bucket: each of its delays is under it.
fn within(bounds: DelayBounds) -> String {
    match bounds.from_s() {
        None => "early".to_owned(),
        Some(_) => format!("< {}", span(bounds.to_s().saturating_mul(1_000))),
    }
}

impl Answer for DeletionsDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn coverage(&self) -> Vec<Covered> {
        months(&self.coverage)
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let n = |n: u64| count(style, n);
        let mut facts = not_counted(&self.skipped_kinds, &[]);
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
        let items = self.items.iter().flatten();
        facts.extend(not_alike(items.map(|i| (&*i.month, None, &i.against))));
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
                let mut row = vec![inert_line(&i.month), kind, count(style, i.requests)];
                row.extend(against(style, &i.against, |then| {
                    (inert_line(&then.month), short_count(style, then.requests))
                }));
                row
            })
            .collect();
        let header = ["MONTH", "KIND", "REQUESTS", CHANGE];
        let is_compared = self.params.compare.is_some();
        let columns = Columns {
            header: &header[..if is_compared { 4 } else { 3 }],
            right: &[1, 2, 3],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
    }
}

impl Answer for OverlapDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
    }

    fn none(&self) -> String {
        match self.not_stored.is_empty() {
            true => no_rows(&self.missing),
            false => "not among the 1,000 largest".to_owned(),
        }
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

/// `stats` with no question: a line for each. Those with a number first, each with the number of its last ended period;
/// then the others, whose answer is a list. A pipe has one row for each, and `-v` the meaning too.
pub(crate) fn index(doc: &StatsIndexDoc, style: &Style) -> String {
    if !style.tty {
        return piped_index(doc, style);
    }
    let mut s = String::new();
    if let Some(first) = &doc.first_count {
        s.push_str(&first_day(first, style));
    }
    let numbers: Vec<(&IndexItem, &Now)> = doc
        .items
        .iter()
        .filter_map(|i| Some((i, i.now.as_ref()?)))
        .collect();
    let start = numbers.first().map(|(_, now)| &now.start);
    let is_one = numbers.iter().all(|(_, now)| Some(&now.start) == start);
    // each part has its own column of names: a long name with no number takes no room from the questions beside one
    let name = |i: &IndexItem| vec![inert_line(&i.question), inert_line(&i.asks)];
    let more = |i: &IndexItem| style.detail.then(|| inert(&i.meaning));
    let of_number = |(i, now): &(&IndexItem, &Now)| {
        let mut row = name(i);
        row.push(amount(style, now.unit, now.value.0));
        row.push(or_dash(now.change, |part| change(style, part)));
        row.extend(more(i));
        row.extend((!is_one).then(|| format!("of the period from {}", inert_line(&now.start))));
        let older = i.complete_to.as_ref() != Some(&now.as_of);
        row.extend(older.then(|| format!("as shown on {}", inert_line(&now.as_of))));
        row.extend((now.low_coverage == Some(true)).then(|| "low coverage".to_owned()));
        row.extend((now.coverage_changed == Some(true)).then(|| OTHER_COVERAGE.to_owned()));
        row
    };
    let rows: Vec<Vec<String>> = numbers.iter().map(of_number).collect();
    let period = start.filter(|_| is_one).map(|start| month_said(start));
    let header = ["", "", period.as_deref().unwrap_or("NOW"), CHANGE];
    let columns = Columns {
        header: &header,
        right: &[2, 3],
        // beside the largest numbers a long question has no room
        cut: Some(1),
        ..PLAIN
    };
    table(&mut s, style, &columns, &rows, &mut Listing::default());
    let lists = doc.items.iter().filter(|i| i.now.is_none());
    let lists: Vec<Vec<String>> = lists
        .map(|i| name(i).into_iter().chain(more(i)).collect())
        .collect();
    let mut below = String::new();
    let columns = Columns {
        header: &["", ""],
        ..PLAIN
    };
    table(&mut below, style, &columns, &lists, &mut Listing::default());
    // the line of a header with no word parts the two
    let below = if s.is_empty() {
        below.trim_start()
    } else {
        &below
    };
    s.push_str(below);
    if style.quiet {
        return s;
    }
    let mut facts = Vec::new();
    if doc.first_count.is_none() {
        facts.extend(unanswered(doc));
        facts.extend(some("complete", complete_to(&doc.items)));
    }
    facts.push(("more".into(), vec!["bigbrotr stats <question>".into()]));
    let mut screen = Screen::new(style, LABEL);
    screen.gap();
    rest(&mut screen, &facts);
    s.push_str(&screen.end());
    s
}

/// The questions with no answer, then those with no number, each with its reason.
fn unanswered(doc: &StatsIndexDoc) -> Vec<Fact> {
    const NUMBER: &str = ".now";
    let all = doc.missing.0.iter().cloned();
    let (numbers, questions): (Vec<_>, Vec<_>) = all.partition(|(path, _)| path.ends_with(NUMBER));
    let of = |text: String| format!("the number of {}", text.replace(NUMBER, ""));
    let numbers = missing(&Missing(numbers)).into_iter();
    let numbers = numbers.map(|(label, facts)| (label, facts.into_iter().map(of).collect()));
    // one that waits for its first day has a longer wait than the word says
    let waits = |i: &IndexItem| Some((i.question.clone(), i.first_day.clone()?));
    let waits: Vec<(String, String)> = doc.items.iter().filter_map(waits).collect();
    let is_said = |(question, _): &(String, _)| waits.iter().any(|(of, _)| of == question);
    let questions = questions.into_iter().filter(|of| !is_said(of)).collect();
    let mut facts = missing(&Missing(questions));
    facts.extend(waits.iter().map(|(question, day)| {
        let why = analytics::first_rows(day);
        let why = format!("{}: {why}", inert_line(question));
        ("missing".into(), vec![why])
    }));
    facts.extend(numbers);
    facts
}

/// The last insert day of the questions: that of most of them, and each other one with its questions.
fn complete_to(items: &[IndexItem]) -> Vec<String> {
    let mut days: Vec<(&str, Vec<&str>)> = Vec::new();
    for i in items {
        let Some(day) = i.complete_to.as_deref() else {
            continue;
        };
        match days.iter_mut().find(|(of, _)| *of == day) {
            Some((_, questions)) => questions.push(&i.question),
            None => days.push((day, vec![&i.question])),
        }
    }
    days.sort_by_key(|(_, questions)| std::cmp::Reverse(questions.len()));
    let text = |(n, (day, questions)): (usize, &(&str, Vec<&str>))| match n {
        0 => format!("to {}", inert_line(day)),
        _ => format!(
            "{} to {}",
            inert_line(&questions.join(", ")),
            inert_line(day)
        ),
    };
    days.iter().enumerate().map(text).collect()
}

/// `NOVEMBER 2026`, from the first day of the month; another text stays as it is.
fn month_said(start: &str) -> String {
    const MONTHS: [&str; 12] = [
        "JANUARY",
        "FEBRUARY",
        "MARCH",
        "APRIL",
        "MAY",
        "JUNE",
        "JULY",
        "AUGUST",
        "SEPTEMBER",
        "OCTOBER",
        "NOVEMBER",
        "DECEMBER",
    ];
    let of = || {
        let (year, rest) = start.split_once('-')?;
        let month: usize = rest.split('-').next()?.parse().ok()?;
        Some(format!("{} {year}", MONTHS.get(month.checked_sub(1)?)?))
    };
    of().unwrap_or_else(|| inert_line(start))
}

fn piped_index(doc: &StatsIndexDoc, style: &Style) -> String {
    let row = |i: &IndexItem| {
        let now = i.now.as_ref();
        vec![
            inert_line(&i.question),
            or_dash(now, |now| inert_line(&now.start)),
            or_dash(now, |now| amount(style, now.unit, now.value.0)),
            or_dash(now.and_then(|now| now.change), |part| change(style, part)),
            or_dash(i.complete_to.as_deref(), inert_line),
            or_dash(now, |now| inert_line(&now.field)),
            word(&i.theme),
            inert(&i.meaning),
        ]
    };
    let rows: Vec<Vec<String>> = doc.items.iter().map(row).collect();
    let mut s = String::new();
    table(&mut s, style, &PLAIN, &rows, &mut Listing::default());
    s
}

/// The first day of an installation: when its first numbers are there, and what answers until then.
pub(crate) fn first_day(first: &FirstCount, style: &Style) -> String {
    let mut s = String::new();
    let said = match first.failed {
        // it begins with the name of a table, which keeps its letters
        Some(_) => inert_line(&format!("{}.", first.when())),
        None => sentence(&first.when()),
    };
    // a long reason goes on under its sentence, where no line of the answer begins
    for (i, line) in words(&said, WIDTH - 2).iter().enumerate() {
        let _ = writeln!(s, "{}{line}", if i == 0 { "" } else { "  " });
    }
    let mut screen = Screen::new(style, LABEL);
    screen.text(&format!("{:<LABEL$}", "now"), &inert_line(&first.meanwhile));
    s.push_str(&screen.end());
    s
}

/// The clause of a problem as a sentence.
pub(crate) fn sentence(clause: &str) -> String {
    let mut chars = clause.chars();
    let first = chars.next().map(char::to_uppercase);
    let mut said: String = first.into_iter().flatten().chain(chars).collect();
    if !said.ends_with('.') {
        said.push('.');
    }
    said
}

/// The lines of a pipe for stderr: the questions with no answer and the numbers that are not there, each with its reason.
pub(crate) fn no_answer(doc: &StatsIndexDoc) -> Vec<String> {
    let facts = unanswered(doc).into_iter();
    let line = |(label, facts): Fact| format!("{label}\t{}", facts.join("\t"));
    facts.map(line).collect()
}

/// Under a change that can be that of the collector and not of the network.
const OTHER_COVERAGE: &str =
    "the coverage of the two periods is not the same, so the change can be that of the collector";

fn amount(style: &Style, unit: Unit, value: f64) -> String {
    match unit {
        _ if !style.tty => value.to_string(),
        Unit::Share => percent(value),
        Unit::Bytes => bytes(whole(value)),
        _ => thousands(whole(value)),
    }
}

/// A relative change with its sign: `+7.7 %`; from ten times on, `+1,420 %`.
fn change(style: &Style, part: f64) -> String {
    match part {
        _ if !style.tty => part.to_string(),
        10.0.. => format!("+{} %", thousands(whole(part * 100.0))),
        _ => format!("{:+.1} %", part * 100.0),
    }
}

/// The head of the column of `against`.
const CHANGE: &str = "CHANGE";
/// The width of a terminal from which the numbers show that a narrow one leaves out.
const WIDE: usize = 100;

/// What `compare` adds to a row: `+4.0 % on 2026-10 (56.0 M)`. In a pipe the change, the other period, its value and
/// whether the coverage of the two is another. `then`: the period and the value of the other item.
fn against<C>(
    style: &Style,
    of: &Option<Against<C>>,
    then: impl Fn(&C) -> (String, String),
) -> Vec<String> {
    let Some(of) = of else {
        return Vec::new();
    };
    let part = or_dash(of.change, |part| change(style, part));
    let then = of.compared.as_ref().map(then);
    if style.tty {
        return vec![or_dash(then, |(on, value)| {
            format!("{part} on {on} ({value})")
        })];
    }
    let (on, value) = then.unzip();
    let [on, value] = [on, value].map(|cell| or_dash(cell, |cell| cell));
    vec![part, on, value, of.coverage_changed.to_string()]
}

/// The name of the period that begins on `start` beside a change: `2026-10` for a month.
fn on(period: Period, start: &str) -> String {
    let month = start.get(..7).filter(|_| period == Period::Month);
    inert_line(month.unwrap_or(start))
}

fn short_count(style: &Style, n: u64) -> String {
    rounded(style, n).unwrap_or_else(|| count(style, n))
}

/// The months in which the periods begin whose change can be that of the collector: of a month with others too, these
/// periods, or the kind that has a coverage of its own.
fn not_alike<'a, C: 'a>(
    items: impl Iterator<Item = (&'a str, Option<u16>, &'a Option<Against<C>>)>,
) -> Option<Fact> {
    let month = |start: &'a str| start.get(..7).unwrap_or(start);
    let items = items.filter_map(|(start, kind, a)| Some((start, kind, a.as_ref()?)));
    let (other, same): (Vec<_>, Vec<_>) = items.partition(|(_, _, a)| a.coverage_changed);
    let same: BTreeSet<&str> = same.into_iter().map(|(start, ..)| month(start)).collect();
    let name = |(start, kind, _): (&'a str, Option<u16>, _)| match kind {
        _ if !same.contains(month(start)) => inert_line(month(start)),
        Some(kind) => format!("{} kind {kind}", inert_line(month(start))),
        None => inert_line(start),
    };
    let mut names: Vec<String> = other.into_iter().map(name).collect();
    names.dedup();
    let text = || format!("{}: {OTHER_COVERAGE}", names.join(", "));
    (!names.is_empty()).then(|| ("change".to_owned(), vec![text()]))
}

impl Answer for StatsSummaryDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let fact = |c: &Change| {
            let start = inert_line(&c.start);
            let [before, last] = [&c.before, &c.last].map(|v| {
                let value = match c.name {
                    Some(name) => amount(style, name.unit(), v.value.0),
                    None => percent_whole(v.value.0),
                };
                (value, inert_line(&v.as_of))
            });
            let (label, text) = match (c.what, c.name) {
                (Moved::Revised, Some(name)) => {
                    let of = format!("{} from {start}", name.as_str());
                    let ((before, on), (last, now)) = (before, last);
                    let text = format!("{of}: {before} on {on}, {last} on {now}");
                    ("revised", text)
                }
                _ => {
                    let of = format!("month from {start}: {} of the relays covered", last.0);
                    ("coverage", format!("{of}, {} the month before", before.0))
                }
            };
            (label.to_owned(), vec![text])
        };
        let names: Vec<String> = self.unknown_names.iter().map(|n| inert_line(n)).collect();
        let unknown = (!names.is_empty()).then(|| {
            let text = format!("{}: not shown, another build wrote it", names.join(", "));
            ("unknown".to_owned(), vec![text])
        });
        self.changes.iter().map(fact).chain(unknown).collect()
    }
}

impl Paged for StatsSummaryDoc {
    fn next(&self) -> Option<&String> {
        self.page.next.as_ref()
    }

    fn rows(&self, s: &mut String, style: &Style, listing: &mut Listing) {
        let row = |i: &SummaryItem| {
            let mut row = vec![
                i.name.as_str().to_owned(),
                or_dash(i.start.as_deref(), inert_line),
                amount(style, i.unit, i.last.value.0),
                inert_line(&i.last.as_of),
                or_dash(i.change, |part| change(style, part)),
            ];
            if !style.tty {
                let coverage = i.coverage.as_ref();
                row.extend([
                    word(&i.unit),
                    amount(style, i.unit, i.first.value.0),
                    inert_line(&i.first.as_of),
                    or_dash(i.coverage_changed, |is| is.to_string()),
                    or_dash(coverage, |c| c.relays_covered.to_string()),
                    or_dash(coverage, |c| c.relays_collected.to_string()),
                    or_dash(coverage, |c| c.low_coverage.to_string()),
                ]);
                return row;
            }
            row.extend((i.first != i.last).then(|| {
                let first = amount(style, i.unit, i.first.value.0);
                format!("first shown as {first} on {}", inert_line(&i.first.as_of))
            }));
            row.extend((i.coverage_changed == Some(true)).then(|| OTHER_COVERAGE.to_owned()));
            row
        };
        let rows: Vec<Vec<String>> = self.items.iter().map(row).collect();
        let columns = Columns {
            header: &["HEADLINE", "PERIOD FROM", "LAST SHOWN", "ON", "CHANGE"],
            right: &[2, 4],
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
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
        screen.row("relay", &[vec![inert(&doc.relay)]]);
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
        vec![
            inert_line(&d.month),
            length(style, d.from_ms),
            length(style, d.to_ms),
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
    let reach = doc.reach.iter();
    let rows = reach.map(|r| {
        let mut row = vec![inert_line(&r.as_of), n(r.days)];
        row.extend(analytics::reached(r, style));
        row
    });
    let header = [&["TO", "DAYS"], &analytics::REACHED[..]].concat();
    let right: Vec<usize> = (1..header.len()).collect();
    part("reach", &header, &right, rows.collect());
    if !style.tty {
        return s;
    }
    end(&mut s, doc, style, &under(doc, style, false));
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
        let low = match a.low_coverage {
            Some(true) => ", low coverage",
            _ => "",
        };
        row.push(format!(
            "relays covered {} of {} collected{low}",
            or_dash(a.relays_covered, thousands),
            or_dash(a.relays_collected, thousands)
        ));
    } else {
        row.extend([
            or_dash(a.relays_covered, |n| n.to_string()),
            or_dash(a.relays_collected, |n| n.to_string()),
            or_dash(a.low_coverage, |low| low.to_string()),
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
        or_dash(r.deleted, n),
        n(r.expired),
        n(r.unexplained),
        n(r.back),
    ];
    if style.tty {
        // The share of a good relay is a zero with a decimal, so the text has its two numbers.
        row.push(match r.audited {
            0 => MissingWord::NotAudited.label().to_owned(),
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
        let is_recent = self.range.wider.is_some();
        facts.extend(is_recent.then(|| ("events".into(), vec!["by day: the last 30 days".into()])));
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

/// `table` of a ranked answer: with room, each row has a bar for the number of its column `at`, one of `values`. The first
/// page of a walk says for all of them whether there is a bar, and how long: they are one table.
fn ranked(
    s: &mut String,
    style: &Style,
    columns: &Columns<'_>,
    rows: Vec<Vec<String>>,
    (at, values): (usize, &[u64]),
    listing: &mut Listing,
) {
    if listing.first() {
        let most = values.iter().copied().max().unwrap_or(0);
        let widest = |i: usize| {
            let cells = rows.iter().filter_map(|row| row.get(i));
            cells
                .map(|cell| width(cell))
                .max()
                .max(Some(width(columns.header[i])))
        };
        let shown = (0..columns.header.len()).filter(|i| columns.shows(*i, style));
        let taken: usize = shown.filter_map(widest).map(|wide| wide + 2).sum();
        // a bar never costs a name its letters
        let has_room = style.width >= WIDE && taken + usize::from(BAR) <= style.width;
        let has_bar = style.tty && has_room && values.len() > 1 && most > 0;
        listing.most = has_bar.then_some(most);
    }
    let Some(most) = listing.most else {
        return table(s, style, columns, &rows, listing);
    };
    let mut header = columns.header.to_vec();
    header.insert(at + 1, "");
    let moved = |i: usize| if i > at { i + 1 } else { i };
    let right: Vec<usize> = columns.right.iter().map(|i| moved(*i)).collect();
    let from: Vec<(usize, usize)> = columns.from.iter().map(|(i, w)| (moved(*i), *w)).collect();
    let bar = |n: u64| {
        // rounded up: a number that is not 0 has a cell
        let longest = u128::from(BAR);
        let cells = (u128::from(n) * longest).div_ceil(u128::from(most));
        let cells = cells.min(longest);
        let symbol = Mark::Filled.symbol();
        (0..cells).map(|_| symbol).collect::<String>()
    };
    let rows = rows.into_iter().enumerate().map(|(i, mut row)| {
        row.insert(at + 1, values.get(i).map_or(String::new(), |n| bar(*n)));
        row
    });
    let columns = Columns {
        header: &header,
        right: &right,
        from: &from,
        cut: columns.cut.map(moved),
    };
    table(s, style, &columns, &rows.collect::<Vec<_>>(), listing);
}

/// The cells of the longest bar.
const BAR: u8 = 20;

fn share(style: &Style, share: f64) -> String {
    if style.tty {
        percent(share)
    } else {
        share.to_string()
    }
}

/// A length of time of less than a second too.
fn length(style: &Style, ms: u64) -> String {
    match ms {
        _ if !style.tty => ms.to_string(),
        0..1_000 => format!("{ms} ms"),
        _ => span(ms),
    }
}

fn size(style: &Style, n: u64) -> String {
    if style.tty { bytes(n) } else { n.to_string() }
}
