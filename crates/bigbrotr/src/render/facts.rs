//! The lines under the rows of an answer: what is missing and why, the citation, and the first day of an installation.

use std::fmt::Write;

use bigbrotr_core::doc::{FirstCount, Missing, unknown_failure};

use super::inert::inert_line;
use super::screen::{Screen, WIDTH, words};
use crate::cli::Style;

/// The column of the facts under the rows, after the labels.
const LABEL: usize = 11;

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
