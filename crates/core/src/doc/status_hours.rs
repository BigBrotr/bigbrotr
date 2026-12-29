//! `bigbrotr.status.hours/1`: the movement of an installation (docs/spec/api.md#res-status-hours), from the hourly rows of
//! maintain in PostgreSQL, so it stands while ClickHouse is down.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Links, every_key_required};

format_word!(StatusHoursFormat, "bigbrotr.status.hours/1");

/// How far back the document goes. A closed list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Last {
    /// The last 24 hours, by hour.
    #[default]
    Day,
    /// The last 30 days, by day.
    Month,
    /// The last 392 days, by two weeks, each from a Monday on.
    All,
}

/// What this installation received, how fast an event could be read, and what it used, over time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct StatusHoursDoc {
    pub format: StatusHoursFormat,
    pub as_of_ms: i64,
    pub last: Last,
    /// The start of the first period, Unix milliseconds. The periods are of UTC, one after the other.
    pub from_ms: i64,
    /// The length of a period, in milliseconds.
    pub step_ms: i64,
    /// One item for each period up to that of now, the oldest first. A period in which maintain wrote no row has null in
    /// every field: it was down, or ClickHouse was.
    pub items: Vec<StatusHour>,
    pub links: Links,
}

/// One period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct StatusHour {
    /// The new events that collect wrote between the first row of this period and that of the next one; for the period of
    /// now, up to the time of the answer. Null also where one of these rows is missing.
    pub events: Option<u64>,
    /// The hours that `events` is the count of: fewer than those of the period when a row at one of its ends is missing, as
    /// on the day on which the installation began, and for the period of now those that ended. Null with `events`.
    pub events_hours: Option<u32>,
    /// From the receipt of a live event to its row in ClickHouse, in milliseconds: the 95th percentile at one tick of
    /// each hour, and the highest of them. Live events only, never history. Null also with no live event, and, together
    /// with `memory_bytes`, where nothing was measured.
    pub delay_p95_ms: Option<u64>,
    /// The lowest free space of the volume, in bytes.
    pub disk_free_bytes: Option<u64>,
    /// The last size of the ClickHouse tables, in bytes.
    pub tables_bytes: Option<u64>,
    /// The highest memory of collect, in bytes. Null where no collect ran for ten minutes: it was not measured.
    pub memory_bytes: Option<u64>,
}
