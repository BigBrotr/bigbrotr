//! The words of `surfaces` in `bigbrotr.meta/1` that come with the ranking and with the search
//! (docs/spec/api.md#res-meta).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `surfaces.search`: whether a search runs (docs/spec/config.md#search).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum SearchSurface {
    /// `[search] enabled = false`, or maintain stopped the text index for memory.
    #[serde(rename = "disabled")]
    Disabled,
    /// A part of the archive has no text index yet: no search runs.
    #[serde(rename = "building")]
    Building,
    #[serde(rename = "ready")]
    Ready,
}

/// `surfaces.rank`: whether a rank can be read, or the first reason why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RankSurface {
    /// `[rank] seeds` is empty.
    #[serde(rename = "no_seeds")]
    NoSeeds,
    #[serde(rename = "no_converged_run")]
    NoConvergedRun,
    /// The graph needs more than `memory` / 16, so the job does not run.
    #[serde(rename = "over_memory_bound")]
    OverTheMemoryBound,
    #[serde(rename = "ready")]
    Ready,
}

/// `surfaces.nip85`: where the NIP-85 assertions go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Nip85Surface {
    /// `[rank.publish] enabled = false`: none is signed.
    #[serde(rename = "off")]
    Off,
    /// By the relay interface of this installation.
    #[serde(rename = "served")]
    Served,
    /// To `[rank.publish] relays`.
    #[serde(rename = "pushed")]
    Pushed,
    #[serde(rename = "served_and_pushed")]
    ServedAndPushed,
}
