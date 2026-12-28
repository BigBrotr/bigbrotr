//! `bigbrotr.stats.events/1`: events per day or month, by kind, NIP or family, or all together (`kind_day`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Against, By, Compare, EventsMeaning, KindGroup, MonthCoverage, Period};
use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage, present};

use crate::doc::page::costed;
format_word!(StatsEventsFormat, "bigbrotr.stats.events/1");
costed!(StatsEventsDoc: page.cost);

/// A page of the events per day or month and group of kinds, with the coverage of each month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsEventsDoc {
    pub format: StatsEventsFormat,
    pub meaning: EventsMeaning,
    pub params: EventsParams,
    pub range: AnswerRange,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<EventsPerPeriod>>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip` now, so a month with no item of one of them says
    /// nothing; `[]` when none.
    pub skipped_kinds: Vec<u16>,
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

/// What one item counts together, and over which period.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsParams {
    pub by: By,
    /// `day` or `month`.
    pub period: Period,
    /// Absent when no comparison was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Compare")]
    pub compare: Option<Compare>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventsPerPeriod {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    #[serde(flatten)]
    pub group: KindGroup,
    #[serde(flatten)]
    pub numbers: EventsNumbers,
    #[serde(flatten)]
    pub against: Option<Against<EventsThen>>,
}

/// The item of the same group in another period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsThen {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    #[serde(flatten)]
    pub numbers: EventsNumbers,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventsNumbers {
    /// The events of the period, or of the group in it.
    #[schemars(title = "Events")]
    pub events: u64,
    /// The bytes of `content` of these events as they came. A kind that is stored without its content has them here too.
    pub received_bytes: u64,
    /// Only with the period `month`: the bytes on disk that these events and those of the open days take now in the table
    /// of the events, compressed, without the indexes. Null when the read of it left the budget (`over_budget`), and
    /// where the events start no block of the table or their month shares its partition (`not_measured`).
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<u64>")]
    pub disk_bytes: Option<Option<u64>>,
}
