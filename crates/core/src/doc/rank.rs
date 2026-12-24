//! `bigbrotr.rank/1` (docs/spec/api.md#res-rank) in its two forms: the keys of the newest converged run by position,
//! and the estimate from one key. A score is an opinion of its seeds, so no form holds one without its run.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Page;

format_word!(RankFormat, "bigbrotr.rank/1");

/// The keys of the newest converged run by position, or the estimated rank from the point of view of one key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankDoc {
    pub format: RankFormat,
    #[serde(flatten)]
    pub answer: RankAnswer,
}

/// The two forms: `run` is the number of the run in the first and an object in the second.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RankAnswer {
    Run(RankedRun),
    Estimate(RankEstimate),
}

// docs/spec/statistics.md#rank.
/// The newest converged run (`rank_runs`) and a page of its keys.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankedRun {
    pub run: u32,
    /// The cut of the graph: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    /// The seeds as npubs, in the byte order of their keys.
    pub seeds: Vec<String>,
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
    #[serde(flatten)]
    pub page: Page,
}

/// One key of the run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankedKey {
    /// Hex, lower case.
    pub pubkey: String,
    /// 1: the largest score; equal scores by key, ascending.
    pub position: u32,
    /// The scaled rank, 0 to 100.
    pub rank: u8,
    /// The share of the ranking mass that the key holds, 0 to 1.
    pub score: f64,
    /// The in-edges of the key in the graph of the run.
    pub followers: u32,
}

/// The personalized PageRank from the one key `from` over the graph of the newest converged run, estimated by seeded
/// walks: the same key and run give the same document, so it has no `as_of_ms`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RankEstimate {
    /// Hex, lower case.
    pub from: String,
    pub method: EstimateMethod,
    pub error: EstimateError,
    pub run: EstimateRun,
    /// The visits of every walk: the denominator of each score.
    pub visits: u64,
    /// By `position`.
    pub items: Vec<EstimatedKey>,
}

/// How the scores were estimated. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum EstimateMethod {
    #[serde(rename = "estimate by 1000000 walks")]
    Walks,
}

/// The measured error of an estimate by that method, the same in every answer. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum EstimateError {
    #[serde(
        rename = "median relative error of the score 0.5% at scores of 0.001 or more, 5.4% from 0.00001 (measured on the test corpus graph)"
    )]
    Measured,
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
    /// 1: the most visits; equal visits by key, ascending.
    pub position: u32,
    /// The scaled rank with n of the run and the largest score of this answer.
    pub rank: u8,
    /// The estimated share of the ranking mass that the key holds, 0 to 1.
    pub score: f64,
}
