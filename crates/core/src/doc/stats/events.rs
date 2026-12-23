//! `bigbrotr.stats.events/1`: events per day or month and kind (`kind_day`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{EventsMeaning, MonthCoverage, PeriodParams};
use crate::doc::{Citation, Complete, Missing, StatsPage};

format_word!(StatsEventsFormat, "bigbrotr.stats.events/1");

/// A page of the events per day or month and kind, with the coverage of each month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsEventsDoc {
    pub format: StatsEventsFormat,
    pub meaning: EventsMeaning,
    /// `day` or `month`.
    pub params: PeriodParams,
    /// Null with `not_collected` when `[collect.kinds]` stores every kind of the filter at `skip`, with no event of them stored: an empty
    /// list would read as "none exist".
    pub items: Option<Vec<EventsPerPeriod>>,
    /// One item per month of the answer, kind-less: a month in which many relays refused history has fewer events.
    pub coverage: Vec<MonthCoverage>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsPerPeriod {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    pub kind: u16,
    pub events: u64,
    /// The bytes of `content` of these events as signed, at every storage level.
    pub content_bytes: u64,
}
