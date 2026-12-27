//! `bigbrotr.stats.overlap/1`: which relays hold the same events (`overlap`), and the content groups that the read
//! parameters make of them (docs/spec/statistics.md#overlap).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::OverlapMeaning;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, StatsPage};

use crate::doc::page::costed;
format_word!(OverlapFormat, "bigbrotr.stats.overlap/1");
costed!(OverlapDoc: page.cost);

/// A page of the pairs of relays that hold the same events, with the content groups of each month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OverlapDoc {
    pub format: OverlapFormat,
    pub meaning: OverlapMeaning,
    pub params: OverlapParams,
    pub range: AnswerRange,
    pub groups: ContentGroups,
    /// The months of the filter with no item because a relay that was asked for is outside the stored set: of the pair
    /// `a`, `b`, and of one relay when the direct count did not fit the budget. `[]` when none.
    pub not_stored: Vec<NotStored>,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<OverlapPair>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months of the answer that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

// docs/spec/api.md#res-stats.
/// The read parameters of `overlap`, the thresholds of the content groups.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OverlapParams {
    /// Both containments of a pair that joins one group are at least this; start value 0.99.
    pub group_containment: f64,
    /// A pair that joins one group shares at least this many events; start value 10,000.
    pub group_min_shared: u64,
}

/// One pair of relays of one month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OverlapPair {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, its content groups included, `YYYY-MM-DD`: that of the run
    /// that counted it.
    pub as_of: String,
    /// The URL of the first relay.
    #[schemars(title = "Relay A")]
    pub relay_a: String,
    /// The URL of the second relay.
    #[schemars(title = "Relay B")]
    pub relay_b: String,
    /// The events that both hold.
    pub shared: u64,
    /// The events seen on `relay_a`.
    #[schemars(title = "Events of A")]
    pub events_a: u64,
    /// The events seen on `relay_b`.
    #[schemars(title = "Events of B")]
    pub events_b: u64,
    /// `shared / (events_a + events_b − shared)`.
    pub jaccard: f64,
    /// The containment of `relay_a` in `relay_b`: `shared / events_a`.
    pub a_in_b: f64,
    /// The part of the events of `relay_b` that `relay_a` holds: `shared / events_b`.
    #[schemars(title = "B in A")]
    pub b_in_a: f64,
    pub form: Form,
}

/// Where a pair count comes from. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Form {
    /// The stored pairs.
    Table,
    /// The relay is outside the stored set: the pair count ran for that one relay.
    Direct,
}

/// The content groups and the read parameters that made them: a pair joins one group when both containments are at
/// least `group_containment` and it shares at least `group_min_shared` events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContentGroups {
    /// The least part of the events of each relay that the other one holds, for one group.
    pub group_containment: f64,
    /// The least number of shared events for one group.
    pub group_min_shared: u64,
    /// One item per month of the answer.
    pub months: Vec<MonthGroups>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MonthGroups {
    /// `YYYY-MM`.
    pub month: String,
    /// The connected components of the joining pairs; a relay in no such pair is a group of one.
    pub distinct_content_groups: u64,
    /// The groups of two or more relays, each its relays by URL; every other relay is a group of one.
    pub joined: Vec<Vec<String>>,
}

/// A month with a relay outside the stored set and no count, and the SQL recipe that counts a pair of it from the
/// record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotStored {
    /// `YYYY-MM`.
    pub month: String,
    // docs/spec/api.md#sql-recipes.
    /// The number of the SQL recipe.
    pub recipe: u32,
}
