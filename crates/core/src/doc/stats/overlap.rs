//! `bigbrotr.stats.overlap/1`: which relays hold the same events (`overlap`), and the content groups that the read
//! parameters make of them (docs/spec/statistics.md#overlap).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::OverlapMeaning;
use crate::doc::{Citation, Complete, KeptMonth, Missing, StatsPage};

format_word!(OverlapFormat, "bigbrotr.stats.overlap/1");

/// A page of the pairs of relays that hold the same events, with the content groups of each month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OverlapDoc {
    pub format: OverlapFormat,
    pub meaning: OverlapMeaning,
    pub params: OverlapParams,
    pub groups: ContentGroups,
    /// The months of the filter in which the pair `a`, `b` is outside the stored set; `[]` without `a` and `b`.
    pub not_stored: Vec<NotStored>,
    /// Null, with its word, when an empty list would read as "none exist" and it is not known
    /// (docs/spec/api.md#res-stats, "An empty answer").
    pub items: Option<Vec<OverlapPair>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    /// The months of the answer that a removal of their source kept as they were (docs/spec/statistics.md#month-kept);
    /// `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The read parameters of `overlap`, the thresholds of the content groups (docs/spec/api.md#res-stats).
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
    pub relay_a: String,
    pub relay_b: String,
    /// The events that both hold.
    pub shared: u64,
    pub events_a: u64,
    pub events_b: u64,
    /// `shared / (events_a + events_b − shared)`.
    pub jaccard: f64,
    /// The containment of `relay_a` in `relay_b`: `shared / events_a`.
    pub a_in_b: f64,
    pub b_in_a: f64,
    pub form: Form,
}

/// Where a pair count comes from.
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
    pub group_containment: f64,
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

/// A month whose pair is outside the stored set, and the SQL recipe that counts it from the record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotStored {
    /// `YYYY-MM`.
    pub month: String,
    /// The number of the recipe in docs/spec/api.md#sql-recipes.
    pub recipe: u32,
}
