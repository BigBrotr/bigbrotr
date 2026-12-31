//! The text of an answer to a question of `core::questions`: its number in a sentence, its rows, what stands beside them.

use std::fmt::Write;

use bigbrotr_core::doc::Answer;
use bigbrotr_core::questions::{Cell, Table, Word};

use super::super::form::{Columns, DASH, count, table};
use super::super::inert::inert_line;
use super::super::screen::{Screen, WIDTH, words};
use super::{Fact, LABEL, length};
use crate::cli::Style;

/// The rows of `answer` as `rows`; a pipe has them alone.
pub(crate) fn answer(answer: &Answer, rows: &Table, style: &Style) -> String {
    let mut s = String::new();
    let shows_all = style.tty && !style.quiet;
    // The sentence is of the newest month, which a page can lack.
    if shows_all && !rows.said.is_empty() && answer.next.is_none() {
        for line in words(&format!("{}.", sentence(&rows.said, style)), WIDTH) {
            let _ = writeln!(s, "{line}");
        }
        s.push('\n');
    }
    let heads: Vec<String> = rows.heads.iter().map(|head| head.to_uppercase()).collect();
    let heads: Vec<&str> = heads.iter().map(String::as_str).collect();
    let right: Vec<usize> = (1..heads.len()).collect();
    let columns = Columns {
        header: &heads,
        right: &right,
        ..Columns::default()
    };
    let cells = |row: &Vec<Cell>| row.iter().map(|of| cell(of, style)).collect();
    let cells: Vec<Vec<String>> = rows.rows.iter().map(cells).collect();
    if !cells.is_empty() {
        table(&mut s, style, "", &columns, &cells);
    }
    if !shows_all {
        return s;
    }
    if let Some(why) = &answer.why_none {
        let _ = writeln!(s, "{DASH}  {why}");
    }
    let mut screen = Screen::new(style, LABEL);
    screen.gap();
    for (label, facts) in facts(answer, style) {
        screen.row(&label, &[facts]);
    }
    s.push_str(&screen.end());
    if let (true, Some(cite)) = (style.cites(), &answer.cite) {
        let _ = writeln!(s, "cite\n{}", inert_line(cite));
    }
    if let Some(next) = &answer.next {
        let _ = writeln!(s, "next: --cursor {next}");
    }
    s
}

/// What the rows do not say, each under its label.
pub(crate) fn facts(answer: &Answer, style: &Style) -> Vec<Fact> {
    let mut facts = Vec::new();
    let mut say = |label: &str, of: Vec<String>| facts.push((label.to_owned(), of));
    if let (Some(why), false) = (&answer.why_none, style.tty) {
        say("no row", vec![why.to_string()]);
    }
    let mut counted = vec![format!("{} to {}", answer.since, answer.until)];
    counted.extend(answer.as_of.as_ref().map(|day| format!("as of {day}")));
    let map = answer.relay_map.as_ref();
    counted.extend(map.map(|map| format!("relay map {} of {}", map.version, map.of)));
    counted.extend(answer.rule.as_ref().map(|rule| format!("rule {rule}")));
    say("counted", counted);
    if !answer.months_not_recorded.is_empty() {
        let months = answer.months_not_recorded.join(", ");
        say("missing", vec![format!("no provenance in {months}")]);
    }
    if !answer.months_removed.is_empty() {
        let months = answer.months_removed.join(", ");
        say("removed", vec![format!("{months}: the numbers are those of before")]);
    }
    if let Some(of) = &answer.counting {
        say("counting", vec![format!("all again: {} of {} months", of.done, of.months)]);
    }
    if let (true, false, Some(cite)) = (style.cites(), style.tty, &answer.cite) {
        say("cite", vec![inert_line(cite)]);
    }
    if let (Some(next), false) = (&answer.next, style.tty) {
        say("next", vec![format!("--cursor {next}")]);
    }
    facts
}

fn sentence(said: &[Word], style: &Style) -> String {
    let word = |word: &Word| match word {
        Word::Text(text) => (*text).to_owned(),
        Word::Cell(of) => cell(of, style),
    };
    said.iter().map(word).collect()
}

/// For a person; in a pipe the plain value.
fn cell(cell: &Cell, style: &Style) -> String {
    match cell {
        Cell::Month(month) => inert_line(month),
        Cell::Kind(kind) => kind.to_string(),
        Cell::Relays(from, _) if !style.tty => from.to_string(),
        Cell::Relays(from, Some(to)) if from == to => from.to_string(),
        Cell::Relays(from, Some(to)) => format!("{from}-{to}"),
        Cell::Relays(from, None) => format!("{from}+"),
        Cell::Events(events) => count(style, *events),
        Cell::Under(ms) if style.tty => format!("< {}", length(style, (*ms).into())),
        Cell::Under(ms) => ms.to_string(),
    }
}
