//! The two documents of the ranking (docs/spec/api.md#res-rank): `bigbrotr.rank/1`, the keys of the newest converged run
//! by position, and `bigbrotr.rank_estimate/1`, the estimate from one key. A score is an opinion of its seeds, so no
//! document holds one without its run.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::page::costed;
use super::{FailedTable, Links, Missing, Page};

format_word!(RankFormat, "bigbrotr.rank/1");
costed!(RankDoc: page.cost);
format_word!(RankEstimateFormat, "bigbrotr.rank_estimate/1");

// docs/spec/statistics.md#rank.
/// The newest converged run (`rank_runs`) and a page of its keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankDoc {
    pub format: RankFormat,
    pub run: u32,
    /// The cut of the graph: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    /// The seeds as npubs, in the byte order of their keys.
    pub seeds: Vec<String>,
    /// The `name` of each of `seeds`, in the same order, as in an item.
    pub seed_names: Vec<Option<String>>,
    /// SHA-256 of the concatenated seed keys in that order, hex.
    pub seeds_hash: String,
    // docs/spec/statistics.md#rank.
    /// The number of the algorithm.
    pub algorithm: u16,
    /// n: the keys of an edge and the seeds.
    pub nodes: u32,
    /// The nodes whose follow list at the cut has known tags.
    pub listed: u32,
    /// The nodes with no out-edge: their mass goes back to the seeds.
    pub dangling: u32,
    /// The follows between the keys of the graph.
    pub edges: u64,
    /// The listed follow lists that were older than 365 days at the cut.
    pub aged_lists: u32,
    /// The passes that the run made over the graph.
    pub passes: u16,
    /// The L1 change of the last pass.
    pub l1: f64,
    /// The run ended because the scores no longer moved, not at the limit of passes.
    pub converged: bool,
    /// The keys with a score above 1/n.
    pub floor: u32,
    /// The largest score of the run: that of the key at position 1.
    pub max_score: f64,
    /// The NIP-85 service key of the view as an npub; absent while NIP-85 publication is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub service_key: Option<String>,
    /// By `position`.
    pub items: Vec<RankedKey>,
    /// Why a field is null: `items.followers`, `items.name` and `seed_names`.
    pub missing: Missing,
    // docs/spec/statistics.md#failed.
    /// The newer run that failed, or that waits for a table that did: the keys are right, of the insert day `as_of`.
    /// Null with a word in `missing` while nobody can say it.
    pub failed: Option<Box<FailedTable>>,
    #[serde(flatten)]
    pub page: Page,
}

/// One key of the run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankedKey {
    /// Hex, lower case.
    pub pubkey: String,
    /// The `name` of the current profile of the key, which nobody checked: one line of at most 64 characters. Null when no
    /// profile is stored, or when it has none.
    pub name: Option<String>,
    /// 1: the largest score; equal scores by key, ascending.
    pub position: u32,
    /// The scaled rank, 0 to 100.
    pub rank: u8,
    /// The share of the ranking mass that the key holds, 0 to 1.
    pub score: f64,
    /// The in-edges of the key in the graph of the run; null in every item when a follow list can be stored without its
    /// tags, with the word of `items.followers` in `missing`.
    pub followers: Option<u32>,
}

/// The personalized PageRank from the one key `from` over the graph of the newest converged run, estimated by seeded
/// walks: the same key and run give the same keys and scores, so it has no `as_of_ms`; a name is the one of now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankEstimateDoc {
    pub format: RankEstimateFormat,
    pub meaning: EstimateMeaning,
    /// The key that every walk starts from: hex, lower case.
    pub from: String,
    pub run: EstimateRun,
    /// The walks that were made, a fixed number.
    pub walks: u32,
    /// The visits of every walk: the denominator of each score.
    pub visits: u64,
    /// By `position`.
    pub items: Vec<EstimatedKey>,
    /// Why a name is null: `items.name`.
    pub missing: Missing,
    pub links: Links,
}

/// What the scores are and how far they are from the exact ones, the same in every answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum EstimateMeaning {
    #[serde(
        rename = "The personalized PageRank from this one key, estimated by walks over the graph of the run: the median relative error of a score is 0.5% at 0.001 or more and 5.4% from 0.00001 (measured on the test corpus graph)."
    )]
    Sentence,
}

/// The run whose graph the walks read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EstimateRun {
    pub run: u32,
    /// `YYYY-MM-DD`.
    pub as_of: String,
    /// The keys of the graph.
    pub nodes: u32,
    /// The follows between the keys of the graph.
    pub edges: u64,
}

/// One key of the estimate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EstimatedKey {
    /// Hex, lower case.
    pub pubkey: String,
    /// The `name` of the current profile of the key, as in the items of the ranking.
    pub name: Option<String>,
    /// 1: the most visits; equal visits by key, ascending.
    pub position: u32,
    /// The scaled rank with n of the run and the largest score of this answer.
    pub rank: u8,
    /// The estimated share of the ranking mass that the key holds, 0 to 1.
    pub score: f64,
}

// docs/spec/statistics.md#rank.
/// The run: its cut, its seeds and the coverage of its graph (`rank_runs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorRankRun {
    pub run: u32,
    /// The cut of the graph: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    /// The seeds as npubs, in the byte order of their keys.
    pub seeds: Vec<String>,
    /// SHA-256 of the concatenated seed keys in that order, hex.
    pub seeds_hash: String,
    /// The keys of the graph.
    pub nodes: u32,
    /// The nodes whose follow list at the cut has known tags.
    pub listed: u32,
    /// The nodes with no out-edge.
    pub dangling: u32,
    /// The follows between the keys of the graph.
    pub edges: u64,
    /// The passes that the run made over the graph.
    pub passes: u16,
    /// The run ended because the scores no longer moved, not at the limit of passes.
    pub converged: bool,
}
