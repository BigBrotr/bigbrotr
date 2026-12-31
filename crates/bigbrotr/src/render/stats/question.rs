//! The text of an answer to a question of `core::questions`: the sentence with its number, the rows, and what a reader has to
//! know beside them.

use std::fmt::Write;

use bigbrotr_core::doc::Answer;
use bigbrotr_core::questions::{Cell, Table, Word};

use super::super::form::{Columns, count, table};
use super::super::inert::{inert, inert_line};
use super::super::screen::{WIDTH, words};
use super::length;
use crate::cli::Style;

/// On a terminal all of it; a pipe has the rows alone.
pub(crate) fn answer(answer: &Answer, rows: &Table, style: &Style) -> String {
    let mut s = String::new();
    let is_whole = style.tty && !style.quiet;
    if is_whole && !rows.said.is_empty() {
        for line in words(&sentence(answer, &rows.said, style), WIDTH) {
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
    if !rows.rows.is_empty() {
        let cells = |row: &Vec<Cell>| row.iter().map(|of| cell(of, style)).collect();
        let cells: Vec<Vec<String>> = rows.rows.iter().map(cells).collect();
        table(&mut s, style, "", &columns, &cells);
    }
    if is_whole {
        let gap = if s.is_empty() { "" } else { "\n" };
        let _ = write!(s, "{gap}{}", beside(answer, style));
    }
    s
}

/// What the rows do not say.
pub(crate) fn beside(answer: &Answer, style: &Style) -> String {
    let mut s = String::new();
    for line in answer.notes().iter().flat_map(|note| words(note, WIDTH)) {
        let _ = writeln!(s, "{line}");
    }
    if let Some(next) = &answer.next {
        let _ = writeln!(s, "next: --cursor {next}");
    }
    match &answer.cite {
        Some(cite) if style.cites() && style.tty => {
            let _ = writeln!(s, "cite\n{}", super::cite(cite).join("\n"));
        }
        Some(cite) if style.cites() => {
            let _ = writeln!(s, "cite\t{}", inert(cite));
        }
        _ => {}
    }
    s
}

fn sentence(answer: &Answer, said: &[Word], style: &Style) -> String {
    let word = |word: &Word| match word {
        Word::Text(text) => (*text).to_owned(),
        Word::Cell(Cell::Kind(kind)) => format!("kind {kind}"),
        Word::Cell(Cell::Month(month)) if answer.runs(month) => format!("{month} so far"),
        Word::Cell(of @ Cell::Relays(..)) => format!("{} relays", cell(of, style)),
        Word::Cell(of) => cell(of, style),
    };
    said.iter().map(word).collect::<String>() + "."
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
