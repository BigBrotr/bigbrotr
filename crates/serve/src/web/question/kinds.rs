//! The kinds of a question that has an item for each month and kind: with none asked for the page is of the notes, and its
//! list of the last month leads to every other kind.

use bigbrotr_core::Kind;

use super::count::kind_said;
use super::own::Own;
use crate::http::params::{self, Params};
use crate::web::blocks::Choice;
use crate::web::fmt;

/// The kind of a page whose request names none.
pub(super) const NOTE: u16 = 1;
/// The kinds that have a chart each.
const MOST: usize = 6;

/// A set of kinds in a sentence: `445, 1059`.
pub(super) fn listed(kinds: &[Kind]) -> String {
    let kinds: Vec<String> = kinds.iter().map(|kind| kind.0.to_string()).collect();
    kinds.join(", ")
}

pub(super) struct Kinds(Vec<u16>);

impl Kinds {
    pub(super) fn of(p: &mut Params) -> Kinds {
        Kinds::at_most(p, MOST, "more than 6 kinds beside each other")
    }

    /// Of a page that has many charts for one kind.
    pub(super) fn one(p: &mut Params) -> Kinds {
        Kinds::at_most(
            p,
            1,
            "more than one kind: this page has a chart for each number of relays",
        )
    }

    fn at_most(p: &mut Params, most: usize, why: &str) -> Kinds {
        let mut kinds: Vec<u16> = p.list("kinds", params::number);
        kinds.sort_unstable();
        kinds.dedup();
        if kinds.len() > most {
            p.refuse("kinds", why);
        }
        Kinds(kinds)
    }

    pub(super) fn shown(&self) -> Vec<u16> {
        if self.0.is_empty() {
            vec![NOTE]
        } else {
            self.0.clone()
        }
    }

    /// The one of the large number.
    pub(super) fn first(&self) -> u16 {
        self.0.first().copied().unwrap_or(NOTE)
    }

    /// As the parameter of the document.
    pub(super) fn text(&self) -> String {
        let kinds: Vec<String> = self.shown().iter().map(u16::to_string).collect();
        kinds.join(",")
    }

    /// "note", or "event of kind 7 reaction", the words after the number `n`.
    pub(super) fn things(&self, n: u64) -> String {
        match self.first() {
            NOTE => fmt::things(n, "note"),
            kind => format!("{} of {}", fmt::things(n, "event"), kind_said(kind)),
        }
    }

    pub(super) fn choices(&self, own: &Own) -> Vec<Choice> {
        let notes = Choice {
            text: "notes".to_owned(),
            href: own.to(&["kinds", "cursor"], &[]),
            is_here: self.0.is_empty(),
        };
        // the chart is of the kinds, also where the request names a family for the table
        let these = match self.0.as_slice() {
            [] => None,
            [_] => Some("kind"),
            _ => Some("kinds"),
        };
        let these = these.map(|word| Choice {
            text: format!("{word} {}", self.text().replace(',', ", ")),
            href: own.to(&["cursor"], &[]),
            is_here: true,
        });
        [notes].into_iter().chain(these).collect()
    }
}
