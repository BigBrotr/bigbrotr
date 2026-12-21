//! `bigbrotr.stats.replication/1`: on how many relays the events of a month were seen holding (`replication`,
//! `replication_month`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::MonthKindCoverage;
use crate::doc::{Answer, CountBy, Page};

format_word!(ReplicationFormat, "bigbrotr.stats.replication/1");

/// A page of the events of each month and kind by the number of relays that held them, by `count_by`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplicationDoc {
    pub format: ReplicationFormat,
    pub items: Vec<Replication>,
    pub count_by: CountBy,
    /// One item per month and kind of the answer.
    pub coverage: Vec<MonthKindCoverage>,
    #[serde(flatten)]
    pub answer: Answer,
    #[serde(flatten)]
    pub page: Page,
}

/// The events of a month and kind held by `relays_from` to `relays_to` relays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Replication {
    /// `YYYY-MM`.
    pub month: String,
    pub kind: u16,
    pub relays_from: u32,
    pub relays_to: u32,
    pub events: u64,
}
