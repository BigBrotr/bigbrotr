//! The groups of kinds that an item of `events` and of `author-volume` counts together (docs/spec/api.md#res-stats, "The
//! key of an item"). In SQL a group is a number: the kind, or the place of its NIP or family in the words of the kind
//! registry, so a cursor carries numbers and the order of the groups is that of their words.

use std::collections::BTreeSet;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{By, KindGroup};
use bigbrotr_core::kinds::{Family, LINES, rows};
use schemars::JsonSchema;
use serde::Deserialize;

use super::ask::{self, Filter};
use super::events::of_kinds;
use super::frame::bad;
use crate::ReadError;

/// The order of the items of a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    /// The oldest period first, then the group or the relays.
    #[default]
    Start,
    /// The most events first: of an overlap those that both relays hold, of the targets of deletion requests those that the
    /// relay was told of, of an absence the expected ones, of the arrivals those of a kind and a number of relays, of the
    /// delays those that came live. One period only.
    Events,
}

/// What a request asks of the groups.
#[derive(Clone, Debug, Default)]
pub struct GroupsAsk {
    pub by: By,
    /// Empty: every kind.
    pub kinds: Vec<u16>,
    /// The kinds of these families; empty: of every one.
    pub families: Vec<Family>,
}

/// The same, checked.
pub(super) struct Groups {
    pub(super) by: By,
    pub(super) kinds: Vec<u16>,
    pub(super) families: Vec<Family>,
}

impl Groups {
    pub(super) fn read(ask: &GroupsAsk) -> Result<Groups, ReadError> {
        let kinds = ask::kinds(&ask.kinds)?;
        let mut families = ask.families.clone();
        families.sort_unstable_by_key(|f| f.as_str());
        families.dedup();
        if !families.is_empty() && !matches!(ask.by, By::Kind | By::All) {
            return Err(bad(
                "family",
                "it keeps the kinds of a family, so it needs by=kind or by=all",
            ));
        }
        if !families.is_empty() && !kinds.is_empty() {
            return Err(bad(
                "family",
                "it cannot stand beside kinds: each of the two names the kinds",
            ));
        }
        Ok(Groups {
            by: ask.by,
            kinds,
            families,
        })
    }

    /// Writes the groups into the citation of the answer.
    pub(super) fn cite(&self, filter: &mut Filter, sort: Sort) {
        filter.kinds(&self.kinds);
        if !self.families.is_empty() {
            let words: Vec<&str> = self.families.iter().map(|f| f.as_str()).collect();
            filter.word(format!("family {}", words.join(", ")));
            filter.arg("family", &words.join(","));
        }
        let by = match self.by {
            By::Kind => None,
            By::Nip => Some("nip"),
            By::Family => Some("family"),
            By::All => Some("all"),
        };
        if let Some(by) = by {
            filter.word(format!("by {by}"));
            filter.arg("by", by);
        }
        filter.sort(sort);
    }

    /// The number of the group of a row, over its column `kind`.
    pub(super) fn of_kind(&self) -> String {
        match self.by {
            By::Kind => "kind".to_owned(),
            By::All => "toUInt16(0)".to_owned(),
            By::Nip => place("nip", &nips(), 0),
            By::Family => family(),
        }
    }

    /// The condition on the column `kind` of the rows that were asked for.
    pub(super) fn condition(&self) -> String {
        let of_families = if self.families.is_empty() {
            String::new()
        } else {
            let numbers: Vec<String> = self
                .families
                .iter()
                .map(|f| number(*f).to_string())
                .collect();
            format!(" AND {} IN ({})", family(), numbers.join(", "))
        };
        format!("{}{of_families}", of_kinds(&self.kinds))
    }

    /// The group with the number `g`.
    pub(super) fn group(&self, g: u16) -> KindGroup {
        let place = usize::from(g).checked_sub(1);
        match self.by {
            By::Kind => KindGroup::of_kind(Kind(g)),
            By::All => KindGroup::default(),
            By::Nip => {
                let nip = place.and_then(|i| nips().get(i).copied());
                KindGroup::of_nip(nip.map(str::to_owned))
            }
            By::Family => {
                let family = place.and_then(|i| Family::ALL.get(i).copied());
                KindGroup::of_family(family.unwrap_or(Family::Other))
            }
        }
    }

    /// The kinds that the answer can hold; empty when no list says it.
    pub(super) fn asked(&self) -> Vec<u16> {
        // a kind that no line of the registry names is of the family `other` too
        if self.families.is_empty() || self.families.contains(&Family::Other) {
            return self.kinds.clone();
        }
        let of = rows(&LINES).into_iter();
        of.filter(|(_, line)| self.families.contains(&line.family))
            .map(|(kind, _)| kind.0)
            .collect()
    }
}

/// Those of `kinds` that are in `list`.
pub(super) fn among(list: &[Kind], kinds: &[u16]) -> Vec<u16> {
    let is_in = |kind: &u16| list.contains(&Kind(*kind));
    kinds.iter().copied().filter(is_in).collect()
}

/// The NIPs of the registry, in the order of their words.
pub(super) fn nips() -> Vec<&'static str> {
    let nips: BTreeSet<&str> = LINES.iter().map(|line| line.nip).collect();
    nips.into_iter().filter(|nip| !nip.is_empty()).collect()
}

/// The families as SQL has them, in the order of their numbers.
pub(super) fn families() -> Vec<&'static str> {
    Family::ALL.iter().map(|f| f.as_str()).collect()
}

fn number(family: Family) -> usize {
    let place = Family::ALL.iter().position(|f| *f == family);
    place.map_or(0, |i| i + 1)
}

/// The number of the family of the column `kind`.
fn family() -> String {
    place("family", &families(), number(Family::Other))
}

/// The place, from 1, of the word that `column` of the kind registry has for the column `kind`: 0 for a word that is
/// none of `words`, `other` for a kind that no line names.
fn place(column: &str, words: &[&str], other: usize) -> String {
    let registry = format!(
        "(SELECT arraySort(groupArray((kind, {}))) FROM bigbrotr.kinds)",
        place_of(&format!("toString({column})"), words)
    );
    format!("transform(kind, {registry}.1, {registry}.2, toUInt16({other}))")
}

/// The place, from 1, of the SQL value `value` in `words`; 0 for another.
pub(super) fn place_of(value: &str, words: &[&str]) -> String {
    format!("toUInt16(indexOf(['{}'], {value}))", words.join("', '"))
}
