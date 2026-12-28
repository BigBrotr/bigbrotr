//! `bigbrotr.stats.deletions/1`: the deletion (NIP-09) and vanish (NIP-62) requests per month (`kind_day`), their
//! targets of the same author and the current events that they mark, as counted at the end of the day (`deletion_log`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Against, CompareParams, DeletionsMeaning, MonthCoverage};
use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage};

use crate::doc::page::costed;
format_word!(DeletionsFormat, "bigbrotr.stats.deletions/1");
costed!(DeletionsDoc: page.cost);

/// A page of the deletion and vanish requests per month, with their targets and the current events they mark.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionsDoc {
    pub format: DeletionsFormat,
    pub meaning: DeletionsMeaning,
    /// `{}` without `compare`.
    pub params: CompareParams,
    pub range: AnswerRange,
    // docs/spec/api.md#cut.
    /// Null with `not_kept_per_insert_day` for a day that has no count of its own, because the job closed it together
    /// with a later one, or one from before a raise of the requests; with `not_yet` until the first count after the raise.
    pub targets: Option<Targets>,
    /// Null when `targets` is, with the same word.
    pub marked: Option<Marked>,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<Deletions>>,
    /// Which of the kinds 5 and 62 `[collect.kinds]` stores at `skip` now, so a month with no item of
    /// it says nothing; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    /// One item per month of the answer, kind-less.
    pub coverage: Vec<MonthCoverage>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The events of kind 5 or 62 with `created_at` in the month: one request can name many targets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Deletions {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// 5: deletion; 62: vanish.
    pub kind: u16,
    /// The number of requests.
    pub requests: u64,
    #[serde(flatten)]
    pub against: Option<Against<DeletionsThen>>,
}

/// The item of the same kind in another month.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionsThen {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The number of requests.
    pub requests: u64,
}

/// The distinct targets of the requests' own authors, by type; a target of another author is left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Targets {
    /// The stored event has the request's author; it is of no restricted kind.
    pub id: u64,
    /// No stored event has the id, so its author is not known; an event of a restricted kind counts here.
    pub id_not_stored: u64,
    /// The coordinate names the request's author.
    pub coordinate: u64,
    /// The vanish requests, which name relays and no event.
    pub vanish: u64,
}

/// The current winners of `current` that a request marks, the restricted kinds left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Marked {
    /// The events that a deletion request names by their id.
    pub deletion_requested_by_id: u64,
    /// The events that a deletion request names by their coordinate.
    pub deletion_requested_by_coordinate: u64,
    /// The events of authors that asked relays to drop everything.
    pub vanish_requested: u64,
}
