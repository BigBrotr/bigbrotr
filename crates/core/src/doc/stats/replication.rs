//! `bigbrotr.stats.replication/1`: on how many relays the events of a month were seen holding (`replication`,
//! `replication_month`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MonthKindCoverage, NoParams};
use crate::doc::{Citation, Complete, CountBy, Missing, StatsPage};

format_word!(ReplicationFormat, "bigbrotr.stats.replication/1");

/// A page of the events of each month and kind by the number of relays that held them, by `count_by`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplicationDoc {
    pub format: ReplicationFormat,
    /// The sentence that says what the numbers count, on which axis and among what.
    pub meaning: String,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub count_by: CountBy,
    pub items: Vec<Replication>,
    /// One item per month and kind of the answer.
    pub coverage: Vec<MonthKindCoverage>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The events of a month and kind held by `relays_min` to `relays_max` relays, both included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Replication {
    /// `YYYY-MM`.
    pub month: String,
    pub kind: u16,
    pub relays_min: u32,
    pub relays_max: u32,
    pub events: u64,
}
