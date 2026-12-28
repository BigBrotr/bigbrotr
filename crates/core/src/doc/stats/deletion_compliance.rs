//! `bigbrotr.stats.deletion_compliance/1`: what relays did with the targets of a deletion request they received,
//! per month, relay and kind of the target (`deletion_compliance`, docs/spec/statistics.md#deletion-compliance).

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AnalyticsError, DeletionComplianceMeaning, Items, MonthRow, NoParams, NotRecorded, PageItem,
    sum,
};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, MissingWord, StatsPage};

format_word!(
    DeletionComplianceFormat,
    "bigbrotr.stats.deletion_compliance/1"
);
costed!(DeletionComplianceDoc: page.cost);

/// A page of what each relay did with the targets of the deletion requests it received, with `told` as the
/// denominator and `unknown` beside the three classes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionComplianceDoc {
    pub format: DeletionComplianceFormat,
    pub meaning: DeletionComplianceMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    /// The oldest month first, then by relay and kind. Null with its word in `missing` when none is known.
    pub items: Option<Items<DeletionComplianceItem>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// One item: the targets of a month, relay and kind, or a month that is not recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum DeletionComplianceItem {
    Counted(DeletionCompliance),
    NotRecorded(NotRecorded<DeletionCompliance>),
}

/// The targets of one month, relay and kind, as given; `DeletionCompliance::try_from` checks that they add up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionComplianceFields {
    /// `YYYY-MM` of `created_at` of the target.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    /// Canonical.
    pub relay: String,
    /// The kind of the target.
    pub kind: u16,
    /// The targets that the relay held when the request reached it, with a sighting of the request on it.
    pub told: u64,
    /// The relay gave the target again after the request: to a spot check that asked for it, or to a walk of its pages.
    /// Null with `not_measured` in `missing` when neither gave one and no spot check had asked the relay for a deleted
    /// target by `as_of`.
    pub still_served: Option<u64>,
    /// An `ok` audit of the relay held the target in its NIP-77 set (no loss, or a `back` row), and neither a spot check
    /// nor the `back` row of a walk had given the target before it.
    pub still_announced: u64,
    /// Not served to the check, or a `gone` row or a horizon of the relay covers the target.
    pub removed: u64,
    /// No id check, audit or removal row of the relay speaks of the target after the request.
    pub unknown: u64,
    /// `{"still_served": "not_measured"}` when it is null; else empty.
    pub missing: Missing,
}

/// The targets of one month, relay and kind: `still_served + still_announced + removed + unknown = told`, a null
/// `still_served` as none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    try_from = "DeletionComplianceFields",
    into = "DeletionComplianceFields"
)]
pub struct DeletionCompliance(DeletionComplianceFields);

impl Deref for DeletionCompliance {
    type Target = DeletionComplianceFields;

    fn deref(&self) -> &DeletionComplianceFields {
        &self.0
    }
}

impl From<DeletionCompliance> for DeletionComplianceFields {
    fn from(d: DeletionCompliance) -> DeletionComplianceFields {
        d.0
    }
}

impl TryFrom<DeletionComplianceFields> for DeletionCompliance {
    type Error = AnalyticsError;

    fn try_from(f: DeletionComplianceFields) -> Result<DeletionCompliance, AnalyticsError> {
        let served = f.still_served.unwrap_or_default();
        let classes = [served, f.still_announced, f.removed, f.unknown];
        let word = f.still_served.is_none().then_some(MissingWord::NotMeasured);
        let missing: Vec<(String, MissingWord)> = word
            .map(|word| ("still_served".to_owned(), word))
            .into_iter()
            .collect();
        let rule = if sum(&classes) != Some(f.told) {
            Some("still_served + still_announced + removed + unknown = told")
        } else {
            (f.missing.0 != missing)
                .then_some("missing names a null still_served not measured, and nothing else")
        };
        match rule {
            Some(rule) => Err(AnalyticsError {
                row: format!("{} {} kind {}", f.month, f.relay, f.kind),
                rule,
            }),
            None => Ok(DeletionCompliance(f)),
        }
    }
}

impl DeletionComplianceDoc {
    /// The relay of each item that was counted.
    pub(in crate::doc) fn relays_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let items = self.items.iter_mut().flat_map(Items::iter_mut);
        items.filter_map(|item| match item {
            DeletionComplianceItem::Counted(row) => Some(&mut row.0.relay),
            DeletionComplianceItem::NotRecorded(_) => None,
        })
    }
}

impl PageItem for DeletionComplianceItem {
    type Key = (String, u16);

    fn key(&self) -> (&str, Option<(String, u16)>) {
        match self {
            DeletionComplianceItem::Counted(r) => (&r.month, Some((r.relay.clone(), r.kind))),
            DeletionComplianceItem::NotRecorded(m) => (&m.month, None),
        }
    }
}

impl MonthRow for DeletionCompliance {
    const NAME: &'static str = "DeletionCompliance";
    const COLUMNS: &'static [&'static str] = &[
        "as_of",
        "relay",
        "kind",
        "told",
        "still_served",
        "still_announced",
        "removed",
        "unknown",
    ];
}
