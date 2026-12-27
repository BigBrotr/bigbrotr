//! The texts of `stats` (docs/spec/cli.md#stats). On a terminal an answer is its meaning, its rows, what they rest on,
//! and the line to cite. A pipe has the rows alone: `under` gives the rest, which the command writes to stderr.

use std::collections::BTreeSet;
use std::fmt::Write;

use bigbrotr_core::doc::{
    Against, AuthorVolumeDoc, AuthorsDoc, By, Change, CitedDoc, Complete, CountBy, Delay,
    DelayBounds, DeletionsDoc, IndexItem, KeptMonth, KindGroup, Late, Missing, MissingWord,
    MonthCoverage, Moved, NotStored, OverlapDoc, OverlapPair, Period, Removals, Replication,
    ReplicationDoc, SeenOnNoOther, StatsDelayDoc, StatsEventsDoc, StatsIndexDoc, StatsRelayDoc,
    StatsSummaryDoc, SummaryItem, Unit,
};
use serde::Serialize;

use super::event::{content, npub, short};
use super::form::{
    Columns, DASH, DOT, Listing, bytes, count, or_dash, percent, percent_whole, rounded, second,
    span, thousands, whole, word,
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
    /// What a reader has to know before the first number: a label and its sentences.
    fn before(&self) -> Option<Fact> {
        None
    }
    /// What stands in place of the rows when there is none: that none exists, or why that is not known.
    fn none(&self) -> String {
        let why = self.frame().missing.of("items");
        why.map_or("no rows", MissingWord::label).to_owned()
    }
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

// after the macro that it takes
mod analytics;

pub(crate) type Fact = (String, Vec<String>);

/// The text of a page. The facts of the pages before the last one wait in `listing`.
pub(crate) fn answer<A: Paged>(doc: &A, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.tty && !style.quiet && listing.first() && listing.under.is_empty() {
        for line in words(&doc.frame().meaning, WIDTH) {
            let _ = writeln!(s, "{line}");
        }
        if let Some((label, facts)) = doc.before() {
            let _ = writeln!(s, "\n{label}:");
            for fact in facts {
                for (i, line) in words(&fact, WIDTH - 2).into_iter().enumerate() {
                    let _ = writeln!(s, "{}{line}", if i == 0 { "- " } else { "  " });
                }
            }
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
        let _ = writeln!(s, "{DASH}  {}", doc.none());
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
    // the line in place of the rows says it of them
    let others = frame.missing.0.iter().filter(|(path, _)| path != "items");
    facts.extend(missing(&Missing(others.cloned().collect())));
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
            "rebuilding since {} UTC; numbers as of {}",
            second(r.since_ms),
            inert_line(&r.good_as_of)
        ));
    }
    facts.push(("complete".into(), to));
    facts
}

/// The lines of a pipe for stderr, each a record: those of `under`, and the citation unchanged.
pub(crate) fn notes<A: Answer>(doc: &A, style: &Style) -> Vec<String> {
    let facts = doc.before().into_iter().chain(under(doc, style));
    facts
        .map(|(label, facts)| format!("{label}\t{}", facts.join("\t")))
        .chain([format!("cite\t{}", inert(doc.frame().cite))])
        .collect()
}

/// The words of the states (docs/spec/web.md#states), each with the parts of the document that it names.
pub(super) fn missing(missing: &Missing) -> Vec<Fact> {
    let mut facts: Vec<Fact> = Vec::new();
    for (path, word) in &missing.0 {
        let label = word.label();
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
    let state = MissingWord::NotRecorded.label();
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
        let mut facts = months(&self.coverage);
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
        grouped(s, style, columns, &rows, listing);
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
            let bucket = only.numbers.buckets.iter().map(|b| {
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

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = months(&self.coverage);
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
        frame!(self, &[])
    }

    fn facts(&self, _style: &Style) -> Vec<Fact> {
        let run = self.ranking.iter().map(|run| {
            format!(
                "the authors that run {} of the ranking, of insert day {}, puts closer to its seeds than a key picked at \
                 random",
                run.run,
                inert_line(&run.as_of)
            )
        });
        some("ranked", run.collect()).into_iter().collect()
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
                    (None, _) if style.tty => row.push(format!("{ranked}not in this record")),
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
            cut: Some(7),
            ..PLAIN
        };
        table(s, style, &columns, &rows, listing);
        if style.tty && self.items.iter().flatten().any(|i| i.event.is_none()) {
            let _ = writeln!(s, "\nonly the events of this record: --only stored");
        }
    }
}

impl Answer for AuthorVolumeDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &self.kept)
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
        facts.extend(months(&self.coverage));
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
        let mut numbers = vec![
            "AUTHORS", "EVENTS", "NO OTHER", "TOP 10", "TOP 100", "TOP 1000",
        ];
        numbers.extend(self.params.compare.map(|_| CHANGE));
        grouped(
            s,
            style,
            (self.params.by, "MONTH", &numbers),
            &rows,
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

/// A table by period and group: the first column, those of the group, and the numbers.
fn grouped(
    s: &mut String,
    style: &Style,
    (by, first, numbers): (By, &str, &[&str]),
    rows: &[Vec<String>],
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
    table(s, style, &columns, rows, listing);
}

impl Answer for StatsDelayDoc {
    fn frame(&self) -> Frame<'_> {
        frame!(self, &[])
    }

    fn facts(&self, style: &Style) -> Vec<Fact> {
        let mut facts = Vec::new();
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
        facts.extend(months(self.coverage.as_deref().unwrap_or_default()));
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

/// `stats` with no question: a row for each, with the number that stands for it now, and under it what it counts.
pub(crate) fn index(doc: &StatsIndexDoc, style: &Style) -> String {
    let row = |i: &IndexItem| {
        let now = i.now.as_ref();
        let mut row = vec![
            inert_line(&i.question),
            or_dash(now, |now| inert_line(&now.start)),
            or_dash(now, |now| of_unit(style, now.unit, now.value.0, &now.field)),
            or_dash(now.and_then(|now| now.change), |part| change(style, part)),
            or_dash(i.complete_to.as_deref(), inert_line),
        ];
        if !style.tty {
            let field = or_dash(now, |now| inert_line(&now.field));
            row.extend([field, word(&i.theme), inert(&i.meaning)]);
        } else if !style.quiet {
            row.push(inert(&i.meaning));
            let older = now.filter(|now| i.complete_to.as_ref() != Some(&now.as_of));
            row.extend(older.map(|now| format!("as shown on {}", inert_line(&now.as_of))));
            let is_low = now.is_some_and(|now| now.low_coverage == Some(true));
            row.extend(is_low.then(|| "low coverage".to_owned()));
            let is_other = now.is_some_and(|now| now.coverage_changed == Some(true));
            row.extend(is_other.then(|| OTHER_COVERAGE.to_owned()));
        }
        row
    };
    let rows: Vec<Vec<String>> = doc.items.iter().map(row).collect();
    let columns = Columns {
        header: &["QUESTION", "PERIOD FROM", "NOW", "CHANGE", "COMPLETE TO"],
        right: &[2, 3],
        ..PLAIN
    };
    let mut s = String::new();
    table(&mut s, style, &columns, &rows, &mut Listing::default());
    let facts = missing(&doc.missing);
    if style.tty && !style.quiet && !facts.is_empty() {
        let mut screen = Screen::new(style, LABEL);
        screen.gap();
        rest(&mut screen, &facts);
        s.push_str(&screen.end());
    }
    s
}

/// The lines of a pipe for stderr: the questions with no answer and the numbers that are not there, each with its reason.
pub(crate) fn no_answer(doc: &StatsIndexDoc) -> Vec<String> {
    let facts = missing(&doc.missing).into_iter();
    let line = |(label, facts): Fact| format!("{label}\t{}", facts.join("\t"));
    facts.map(line).collect()
}

/// Under a change that can be that of the collector and not of the network.
const OTHER_COVERAGE: &str =
    "the coverage of the two periods is not the same, so the change can be that of the collector";

/// A value with its unit; the unit of a share is its `field`.
fn of_unit(style: &Style, unit: Unit, value: f64, field: &str) -> String {
    let number = amount(style, unit, value);
    match unit {
        _ if !style.tty => number,
        Unit::Share => format!("{number} {}", inert_line(&field.replace('_', " "))),
        Unit::Bytes => number,
        _ => format!("{number} {}", word(&unit).replace('_', " ")),
    }
}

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
        n(r.deleted),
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
