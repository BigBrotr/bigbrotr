//! `bigbrotr.stats.deletion_compliance/1`: what relays did with the targets of a deletion request they received,
//! per month, relay and kind of the target (`deletion_compliance`, docs/spec/statistics.md#deletion-compliance).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DeletionComplianceMeaning, NoParams};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, StatsPage};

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
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    /// The oldest month first, then by relay and kind. Null with its word in `missing` when none is known.
    pub items: Option<Vec<DeletionCompliance>>,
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

/// The targets of one month, relay and kind: `still_served + still_announced + removed + unknown = told`, a null
/// `still_served` as none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionCompliance {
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

impl DeletionComplianceDoc {
    /// The relay of each item.
    pub(in crate::doc) fn relays_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let items = self.items.iter_mut().flatten();
        items.map(|item| &mut item.relay)
    }
}
