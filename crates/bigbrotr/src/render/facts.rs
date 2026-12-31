//! The lines under the rows of an answer: what is missing and why, the citation, and the first day of an installation.

use std::fmt::Write;

use bigbrotr_core::doc::{FirstCount, Missing, MissingWord, RelaysBucket, unknown_failure};

use super::form::DOT;
use super::inert::{inert, inert_line};
use super::screen::{Screen, WIDTH, width, words};
use crate::cli::Style;

/// The column of the facts under the rows, after the labels.
const LABEL: usize = 11;

/// Why the field at `path` is null.
pub(super) fn why(missing: &Missing, path: &str) -> Option<MissingWord> {
    let mut words = missing.0.iter();
    words.find(|(of, _)| of == path).map(|(_, word)| *word)
}

pub(crate) type Fact = (String, Vec<String>);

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

/// The numbers of relays of a bucket: `3`, or `5-8`.
pub(super) fn relays_of(b: &RelaysBucket) -> String {
    if b.relays_min == b.relays_max {
        return b.relays_min.to_string();
    }
    format!("{}-{}", b.relays_min, b.relays_max)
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
