//! `bigbrotr.stats.deletions/1`: the deletion (NIP-09) and vanish (NIP-62) requests per month (`kind_day`), their
//! targets of the same author (`deletion`) and the current events they mark (`current` with `deletion`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DeletionsMeaning, NoParams};
use crate::doc::{Citation, Complete, Missing, StatsPage};

format_word!(DeletionsFormat, "bigbrotr.stats.deletions/1");

/// A page of the deletion and vanish requests per month, with their targets and the current events they mark.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DeletionsDoc {
    pub format: DeletionsFormat,
    pub meaning: DeletionsMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    /// Null with `not_kept_per_insert_day` in an answer whose `as_of` is before the current cut: `deletion` keeps
    /// only its last state (docs/spec/api.md#cut).
    pub targets: Option<Targets>,
    /// Null when `targets` is, with the same word: `current` keeps only its last state.
    pub marked: Option<Marked>,
    /// Null with `not_collected` when `[collect.kinds]` stores both kinds at `skip`, with no request stored: an empty
    /// list would read as "none exist".
    pub items: Option<Vec<Deletions>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The events of kind 5 or 62 with `created_at` in the month: one request can name many targets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Deletions {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// 5: deletion; 62: vanish.
    pub kind: u16,
    pub requests: u64,
}

/// The distinct targets of the requests' own authors, by type; a target of another author is left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Targets {
    /// The stored event has the request's author.
    pub id: u64,
    /// No stored event has the id, so its author is not known.
    pub id_not_stored: u64,
    /// The coordinate names the request's author.
    pub coordinate: u64,
    pub vanish: u64,
}

/// The current winners of `current` that a request marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Marked {
    pub deletion_requested_by_id: u64,
    pub deletion_requested_by_coordinate: u64,
    pub vanish_requested: u64,
}
