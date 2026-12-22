//! `bigbrotr.stats.deletion_compliance/1`: what relays did with the targets of a deletion request they received,
//! per month, relay and kind of the target (`deletion_compliance`, docs/spec/statistics.md#deletion-compliance).

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyticsError, Items, MonthRow, NoParams, NotRecorded, PageItem, sum};
use crate::doc::{Citation, Complete, KeptMonth, Missing, StatsPage};

format_word!(
    DeletionComplianceFormat,
    "bigbrotr.stats.deletion_compliance/1"
);

sentence!(
    DeletionComplianceMeaning,
    "For each valid deletion request and each relay R that held a target before the request reached R: what R did after it."
);

/// A page of what each relay did with the targets of the deletion requests it received, with `told` as the
/// denominator and `unknown` beside the three classes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionComplianceDoc {
    pub format: DeletionComplianceFormat,
    pub meaning: DeletionComplianceMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub items: Items<DeletionComplianceItem>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    /// The months that a removal of their source kept as they were (docs/spec/statistics.md#month-kept); `[]` when
    /// none.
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
    /// Canonical.
    pub relay: String,
    /// The kind of the target.
    pub kind: u16,
    /// The targets that the relay held before the request reached it, with a sighting of the request on it.
    pub told: u64,
    /// A spot check of claim `deleted_target` served the target.
    pub still_served: u64,
    /// An `ok` audit of the relay held the target in its NIP-77 set (no loss, or a `back` row).
    pub still_announced: u64,
    /// Not served to the check, or a `gone` row or a horizon of the relay covers the target.
    pub removed: u64,
    /// No id check, audit or removal row of the relay speaks of the target after the request; also every target of a
    /// restricted kind.
    pub unknown: u64,
}

/// The targets of one month, relay and kind: `still_served + still_announced + removed + unknown = told`.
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
        let classes = [f.still_served, f.still_announced, f.removed, f.unknown];
        if sum(&classes) != Some(f.told) {
            return Err(AnalyticsError {
                row: format!("{} {} kind {}", f.month, f.relay, f.kind),
                rule: "still_served + still_announced + removed + unknown = told",
            });
        }
        Ok(DeletionCompliance(f))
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
        "relay",
        "kind",
        "told",
        "still_served",
        "still_announced",
        "removed",
        "unknown",
    ];
}
