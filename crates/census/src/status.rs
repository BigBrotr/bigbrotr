//! `bigbrotr.census.status/1` (docs/spec/census.md#reading, docs/spec/cli.md#census): the census loop, the registry
//! counts by state and health, the vantage and the canary: the v0.3 lines of `census status`. A field that a later
//! issue fills (the addresses of the latest `open`, the refusals, the `limited` rounds, the canary pool) is 0 or
//! empty until that issue exists. The lines of v0.5 (networks, the last 24 h, the write probe, publishing) are not
//! here yet.

use bigbrotr_core::doc::{Health, RelayState, Vantage};
use schemars::JsonSchema;
use serde::Serialize;

/// The value of `format`: no other string reads as this document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum CensusStatusFormat {
    #[serde(rename = "bigbrotr.census.status/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CensusStatusDoc {
    // The first two keys of a command document: serde writes the fields in order.
    pub format: CensusStatusFormat,
    /// A census holds the census lock of this database.
    pub ok: bool,
    /// The time of this read.
    pub as_of_ms: i64,
    /// When the census that holds the lock started; null when none runs.
    pub running_since_ms: Option<i64>,
    /// The newest stored round; null before the first.
    pub round: Option<RoundItem>,
    /// The length of a round: one slice of the clock.
    pub round_s: u64,
    /// The interval of the `open` + `read` check of an `active` relay that answers (docs/spec/census.md#cadence).
    pub open_read_s: u64,
    /// The newest `open` + `read` check of the census; null before the first.
    pub last_check_ms: Option<i64>,
    pub registry: Registry,
    /// The relays per state and health: one item per pair that has relays, by state, then by health.
    pub relays: Vec<StateHealth>,
    pub active: Active,
    pub dormant: Dormant,
    /// From the newest `rounds` row; empty families before the first.
    pub vantage: Vantage,
    pub checks: Checks,
}

/// One `rounds` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RoundItem {
    /// Counted from 1 in the installation, never reset (docs/spec/census.md#check-result).
    pub number: u32,
    pub started_ms: i64,
    pub finished_ms: i64,
    /// `unknown`: the canary failed, or the mass-failure guard fired; nothing of the round is relay evidence.
    pub status: RoundStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoundStatus {
    Ok,
    Unknown,
}

/// The registry totals. A relay is a URL; an alias is counted apart from the relays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Registry {
    /// The relays that are not aliases: `active`, `dormant` and `blocked`.
    pub relays: u64,
    /// Rows of the candidate queue that wait for their next attempt.
    pub candidates: u64,
    /// Candidates whose attempts ended (docs/spec/census.md#validation).
    pub expired: u64,
    pub aliases: u64,
}

/// The relays of one state and health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct StateHealth {
    pub state: RelayState,
    pub health: Health,
    pub relays: u64,
}

/// What the `active` lines print beside the counts by health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Active {
    /// The distinct addresses that the latest `open` of each relay connected to, outside the CDN ranges.
    pub addresses: u64,
    pub addresses_cdn: u64,
    /// Relays whose run of refused rounds is 7 days or more (docs/spec/census.md#refusals).
    pub refusing: u64,
    /// Relays whose host is paused now after a rate-limit answer.
    pub paused: u64,
    /// `limited` rounds in the last 24 h, and the relays that had them.
    pub limited_rounds_24h: u64,
    pub limited_relays_24h: u64,
}

/// What the `dormant` lines print beside the counts by health.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Dormant {
    pub addresses: u64,
    pub addresses_cdn: u64,
    /// Relays made `dormant` by 30 days of refusals (`refused-30d`).
    pub refused: u64,
}

/// The `checks` line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Checks {
    /// Rows of `checks`, of the census and of collect.
    pub rows: u64,
    /// Stored rounds with status `unknown`.
    pub rounds_unknown: u64,
    /// The relays of the canary pool (docs/spec/census.md#canary).
    pub canary_pool: u32,
    /// The canary relays of the newest probe, as their URLs.
    pub canary_now: Vec<String>,
}
