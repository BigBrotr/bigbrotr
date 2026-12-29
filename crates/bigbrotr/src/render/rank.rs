//! The texts of `rank` (docs/spec/cli.md#rank). The run stands before any key: its seeds, whose opinion a rank is, and
//! the graph that it was computed over. A pipe has the keys alone: `notes` gives the rest, for stderr.

use std::fmt::Write;

use bigbrotr_core::doc::{Missing, RankDoc, RankEstimateDoc};
use bigbrotr_query::Walked;

use super::form::{Columns, DASH, Listing, count, counted, heads, or_dash, word};
use super::inert::inert_line;
use super::screen::{Screen, WIDTH, words};
use super::stats::{missing, sentence};
use crate::cli::Style;

/// The column of the facts, after the labels.
const LABEL: usize = 11;
/// The seeds that a terminal names.
const SEEDS: usize = 3;
/// The column of the names, which gives way to the whole key.
const NAME: usize = 3;

/// What stands before the keys: a label, and its facts in groups.
type Fact = (&'static str, Vec<Vec<String>>);

/// Before the first counted day there is no ranking, and nothing is wrong: `detail` of the problem says when it comes.
pub(crate) fn first_day(detail: &str) -> String {
    let lines = words(&sentence(&inert_line(detail)), WIDTH);
    lines.iter().map(|line| format!("{line}\n")).collect()
}

pub(crate) fn rank(doc: &RankDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if listing.first() {
        head(&mut s, style, &run(doc, style));
    }
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|item| {
            vec![
                count(style, item.position.into()),
                item.rank.to_string(),
                inert_line(&item.pubkey),
                named(item.name.as_ref()),
                score(item.score, style),
                or_dash(item.followers, |n| count(style, n.into())),
            ]
        })
        .collect();
    let fields = ["position", "rank", "pubkey", "name", "score", "followers"];
    let heads = heads("bigbrotr.rank/1", fields);
    let columns = Columns {
        header: &heads.each_ref().map(String::as_str),
        right: &[0, 1, 4, 5],
        // Without them the whole key fits 80 columns.
        from: &[(NAME, 91), (4, 110), (5, 120)],
        cut: Some(NAME),
    };
    if !rows.is_empty() {
        listing.rows(&mut s, style, &columns, &rows);
    } else if style.tty && !style.quiet && listing.first() {
        let _ = writeln!(s, "{DASH}  no rows");
    }
    if !(style.quiet || listing.more) {
        listing.next(&mut s, style, doc.page.next.as_ref());
    }
    s
}

pub(crate) fn estimate(doc: &RankEstimateDoc, style: &Style) -> String {
    let mut s = String::new();
    if style.tty && !style.quiet {
        for line in words(&word(&doc.meaning), WIDTH) {
            let _ = writeln!(s, "{line}");
        }
        s.push('\n');
    }
    head(&mut s, style, &estimated(doc, style));
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|item| {
            vec![
                count(style, item.position.into()),
                item.rank.to_string(),
                inert_line(&item.pubkey),
                named(item.name.as_ref()),
                score(item.score, style),
            ]
        })
        .collect();
    let heads = heads(
        "bigbrotr.rank_estimate/1",
        ["position", "rank", "pubkey", "name", "score"],
    );
    let columns = Columns {
        header: &heads.each_ref().map(String::as_str),
        right: &[0, 1, 4],
        from: &[(NAME, 91), (4, 110)],
        cut: Some(NAME),
    };
    Listing::default().rows(&mut s, style, &columns, &rows);
    s
}

/// The line of a terminal while the graph is read, which can take some seconds.
pub(crate) fn reading(run: &Walked, style: &Style) -> String {
    let edges = counted(style, run.edges, "edge", "edges");
    format!("reading the graph of run {}: {edges}\n\n", run.run)
}

/// The lines of a pipe for stderr: the run of the keys.
pub(crate) fn notes(doc: &RankDoc, style: &Style) -> Vec<String> {
    lines(run(doc, style))
}

/// The same of an estimate, with what it is.
pub(crate) fn estimate_notes(doc: &RankEstimateDoc, style: &Style) -> Vec<String> {
    let mut notes = vec![format!("meaning\t{}", word(&doc.meaning))];
    notes.extend(lines(estimated(doc, style)));
    notes
}

fn lines(facts: Vec<Fact>) -> Vec<String> {
    let facts = facts.into_iter();
    facts
        .map(|(label, groups)| format!("{label}\t{}", groups.concat().join("\t")))
        .collect()
}

fn head(s: &mut String, style: &Style, facts: &[Fact]) {
    if !style.tty || style.quiet {
        return;
    }
    let mut screen = Screen::new(style, LABEL);
    for (label, groups) in facts {
        screen.row(label, groups);
    }
    screen.gap();
    s.push_str(&screen.end());
}

fn run(doc: &RankDoc, style: &Style) -> Vec<Fact> {
    let shown = if style.tty { SEEDS } else { usize::MAX };
    let npubs = doc.seeds.iter().take(shown);
    let mut seeds: Vec<Vec<String>> = npubs.map(|npub| vec![inert_line(npub)]).collect();
    let more = doc.seeds.len() - seeds.len();
    if more > 0 {
        seeds.push(vec![format!("… {more} more seeds")]);
    }
    let names = doc.seed_names.iter().take(shown);
    let end = if doc.converged {
        "converged after"
    } else {
        "not converged after"
    };
    let passes = counted(style, doc.passes.into(), "pass", "passes");
    let nodes = [doc.nodes, doc.listed, doc.dangling].map(u64::from);
    let mut edges = graph(style, nodes, doc.edges);
    let aged = count(style, doc.aged_lists.into());
    edges.push(format!("{aged} lists older than one year"));
    let mut facts = vec![
        (
            "run",
            vec![vec![of_run(doc.run, &doc.as_of), format!("{end} {passes}")]],
        ),
        ("seeds", seeds),
        (
            "named",
            vec![names.map(|name| named(name.as_ref())).collect()],
        ),
        (
            "opinion",
            vec![vec![
                "a rank is the point of view of these seeds".to_owned(),
            ]],
        ),
        ("graph", vec![edges]),
    ];
    if let Some(key) = &doc.service_key {
        facts.push(("published", vec![vec![format!("by {}", inert_line(key))]]));
    }
    facts.extend(unknown(&doc.missing));
    // the run that these keys are not of
    facts.extend(doc.failed.iter().flatten().map(|failed| {
        let why = vec![inert_line(&failed.says())];
        ("failed", vec![why, vec![failed.tried(), failed.next_at()]])
    }));
    facts
}

/// `412 of insert day 2026-12-09`.
fn of_run(run: u32, as_of: &str) -> String {
    format!("{run} of insert day {}", inert_line(as_of))
}

fn estimated(doc: &RankEstimateDoc, style: &Style) -> Vec<Fact> {
    let n = |n: u64| count(style, n);
    let run = &doc.run;
    let mut facts = vec![
        ("from", vec![vec![inert_line(&doc.from)]]),
        (
            "run",
            vec![vec![
                of_run(run.run, &run.as_of),
                format!("{} nodes", n(run.nodes.into())),
                format!("{} edges", n(run.edges)),
            ]],
        ),
        (
            "walks",
            vec![vec![
                n(doc.walks.into()),
                format!("{} visits", n(doc.visits)),
            ]],
        ),
    ];
    facts.extend(unknown(&doc.missing));
    facts
}

/// The name that the holder of a key gives in its profile; `—` for none.
fn named(name: Option<&String>) -> String {
    name.map_or_else(|| DASH.to_owned(), |name| inert_line(name))
}

/// Why the names or the followers are not known.
fn unknown(why: &Missing) -> impl Iterator<Item = Fact> {
    let line = |part: String| part.replace("items.", "");
    missing(why)
        .into_iter()
        .map(move |(_, parts)| ("missing", vec![parts.into_iter().map(line).collect()]))
}

/// What a run knew: its nodes, those with a stored list, those with no out-edge, and the edges.
pub(super) fn graph(style: &Style, [nodes, listed, dangling]: [u64; 3], edges: u64) -> Vec<String> {
    let n = |n: u64| count(style, n);
    vec![
        format!("{} nodes", n(nodes)),
        format!("{} with a stored list", n(listed)),
        format!("{} with no out-edge", n(dangling)),
        format!("{} edges", n(edges)),
    ]
}

/// `1.90e-2` for a person; a pipe has the number of the document.
pub(super) fn score(score: f64, style: &Style) -> String {
    if style.tty {
        format!("{score:.2e}")
    } else {
        score.to_string()
    }
}
