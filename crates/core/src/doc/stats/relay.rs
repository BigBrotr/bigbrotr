//! `bigbrotr.stats.relay/1`: the statistics of one relay, one object (`relay_day`, `relay_kind_month`,
//! `seen_only_here`, `overlap`, from v0.5 `relay_lag` and `relay_removal_month`, and from v0.10 `relay_reach`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::overlap::{Form, NotStored};
use super::relay_reach::RelayReach;
use super::{NoParams, RelayMeaning};
use crate::doc::{
    AnswerRange, Citation, Complete, DayEvents, KeptMonth, Missing, Removals, SeenOnNoOther,
};

use crate::doc::page::costed;
use crate::doc::{Cost, StatsLinks};
format_word!(StatsRelayFormat, "bigbrotr.stats.relay/1");
costed!(StatsRelayDoc: cost);

/// The statistics of one relay: events per day, kinds per month, seen on no other relay, and the relays that also hold its
/// events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsRelayDoc {
    pub format: StatsRelayFormat,
    pub meaning: RelayMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    pub relay: String,
    /// The month, `YYYY-MM`, of the oldest event that the entity table `relay_span` has of the relay; after a rebuild
    /// with removed months the table covers only the months still in the record. The other parts follow the filter. Null
    /// when this installation saw no event on the relay.
    pub since: Option<String>,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub days: Option<Vec<DayEvents>>,
    /// Null as `days`.
    pub kinds: Option<Vec<KindMonth>>,
    // docs/spec/api.md#cut.
    /// Null with `not_kept_per_insert_day` in an answer whose `as_of` is before the current cut.
    pub seen_on_no_other: Option<Vec<SeenOnNoOther>>,
    /// The arrival delay of copies on this relay, measured from this host and by its clock, also while that clock was
    /// wrong; null when it is not counted.
    pub arrival_delay: Option<Vec<ArrivalDelay>>,
    /// The events that the relay stopped serving, by cause; null when they are not counted.
    pub removals: Option<Vec<Removals>>,
    /// The pairs of this relay, `relay` the other one; null as `seen_on_no_other`: `overlap` keeps only its last state.
    pub overlap: Option<Vec<RelayOverlap>>,
    /// The months that `overlap` lacks: the relay is outside the stored set and the direct count did not fit the
    /// budget; `[]` when none.
    pub not_stored: Vec<NotStored>,
    /// The reach of this relay in the window; null when it is not measured or does not fit the budget, and in an answer
    /// whose `as_of` is before the current cut.
    pub reach: Option<RelayReach>,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months of the answer that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    /// The read path the plan chose; one object is no page, so it has no `next`.
    pub plan: String,
    pub cost: Cost,
    pub links: StatsLinks,
}

/// One log2 bucket of the delay of the first live arrival on the relay after the first live arrival anywhere,
/// `from_ms ≤ delay < to_ms`, for the copies of authors that declare the relay at `created_at`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArrivalDelay {
    /// `YYYY-MM`.
    pub month: String,
    /// The start of the bucket in milliseconds, included.
    pub from_ms: u64,
    /// The end of the bucket in milliseconds, not included.
    pub to_ms: u64,
    /// The events of the bucket.
    pub events: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindMonth {
    /// `YYYY-MM`.
    pub month: String,
    /// The kind number.
    pub kind: u16,
    pub events: u64,
}

/// One pair of this relay and `relay` in one month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayOverlap {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    /// The URL of the other relay.
    pub relay: String,
    /// The events that both hold.
    pub shared: u64,
    /// The shared events as a part of the events of the two relays together.
    pub jaccard: f64,
    /// The containment of this relay in `relay`.
    pub a_in_b: f64,
    /// The part of the events of `relay` that this relay holds.
    #[schemars(title = "Of the other relay")]
    pub b_in_a: f64,
    pub form: Form,
}
