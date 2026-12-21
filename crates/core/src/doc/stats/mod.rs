//! The statistics documents of v0.4 and v0.5 (docs/spec/api.md#res-stats), one per question:
//! `bigbrotr.stats.<question>/1`. Each carries the keys of [`Answer`] (how complete its tables are, the cut and the
//! `cite` line); a document whose numbers depend on what was asked carries its coverage, one item per month
//! (docs/spec/api.md#denominators).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod active_authors;
mod delay;
mod deletions;
mod events;
mod overlap;
mod relay;
mod replication;

pub use active_authors::{ActiveAuthors, ActiveAuthorsDoc, ActiveAuthorsFormat};
pub use delay::{DelayBucket, DelayFields, Late, StatsDelayDoc, StatsDelayFormat};
pub use deletions::{Deletions, DeletionsDoc, DeletionsFormat, Marked, Targets};
pub use events::{EventsPerPeriod, StatsEventsDoc, StatsEventsFormat};
pub use overlap::{
    ContentGroups, Form, MonthGroups, NotStored, OverlapDoc, OverlapFormat, OverlapPair,
};
pub use relay::{ArrivalDelay, KindMonth, RelayOverlap, StatsRelayDoc, StatsRelayFormat};
pub use replication::{Replication, ReplicationDoc, ReplicationFormat};

/// The coverage of one month in the kind-less form: the denominator of the counts of that month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MonthCoverage {
    /// `YYYY-MM`.
    pub month: String,
    pub relays_covered: u64,
    pub relays_collected: u64,
    /// Null when the collected relays have no events in the 3 months before (docs/spec/statistics.md#coverage).
    pub weighted_ratio: Option<f64>,
    pub low_coverage: bool,
}

/// The coverage of one month for one kind: the denominator of `replication`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MonthKindCoverage {
    /// `YYYY-MM`.
    pub month: String,
    pub kind: u16,
    pub relays_covered: u64,
    pub relays_collected: u64,
    /// Null when the collected relays have no events in the 3 months before (docs/spec/statistics.md#coverage).
    pub weighted_ratio: Option<f64>,
    pub low_coverage: bool,
}

/// A period of `events` and `active-authors`, by `created_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Day,
    Week,
    Month,
}
