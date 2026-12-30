//! `bigbrotr.stats.no_holder_left/1`: the events that no audited holder still has, per month and kind
//! (`no_holder_left`, docs/spec/statistics.md#no-holder-left). It does not say that an event is gone from Nostr:
//! relays outside this installation may hold it.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{NoHolderLeftMeaning, NoParams};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, StatsPage};

format_word!(NoHolderLeftFormat, "bigbrotr.stats.no_holder_left/1");
costed!(NoHolderLeftDoc: page.cost);

/// A page of the events per month and kind whose copy no audited holder still has, beside those with a holder never
/// audited and those gone for a stated cause.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoHolderLeftDoc {
    pub format: NoHolderLeftFormat,
    pub meaning: NoHolderLeftMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    /// The oldest month first, then by kind. Null with its word in `missing` when none is known.
    pub items: Option<Vec<NoHolderLeft>>,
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

/// The events of one month and kind: `none_left`, `caused` and `not_audited` are apart, so their sum is at most `events`; the
/// rest is still held by an audited holder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoHolderLeft {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    pub kind: u16,
    /// The events with at least one holder.
    pub events: u64,
    /// On every holder, audited, the copy is gone with the cause `unexplained`.
    pub none_left: u64,
    /// A holder's copy is gone for a stated cause: out of the set.
    pub caused: u64,
    /// A holder had no `ok` audit after its first sighting there: unknown.
    pub not_audited: u64,
}
