//! `bigbrotr.status/1` as `bigbrotr status --json` prints it at v0.2 (docs/spec/api.md#res-status,
//! docs/spec/cli.md#status). The keys of v0.3 (`verdict`, `setup`, `backup`, `notify`, `heartbeat`, the other
//! roles) come as added keys.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The installation's roles, lag, disk, memory and alerts, built from the status rows in PostgreSQL
/// (docs/spec/flow.md#status), so it works with ClickHouse down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatusDoc {
    // First key: serde writes the fields in this order.
    pub format: StatusFormat,
    /// The version of the binary that built the document.
    pub bigbrotr: String,
    pub as_of_ms: i64,
    pub config_hash: String,
    pub schema: SchemaVersions,
    pub roles: Roles,
    pub lag: Lag,
    pub disk: Disk,
    pub memory: Memory,
    /// The firing alerts; empty until maintain evaluates the rules (v0.3, docs/spec/flow.md#alerts).
    pub alerts: Vec<Alert>,
    /// The firing warnings, with the fields of an alert; they wake nobody.
    pub warnings: Vec<Alert>,
}

/// The value of `format`: no other string reads as this document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum StatusFormat {
    #[serde(rename = "bigbrotr.status/1")]
    V1,
}

/// The last migration applied to each engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaVersions {
    pub clickhouse: u32,
    pub postgres: u32,
}

/// Keyed by role name; a role that does not run is absent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Roles {
    // Absent, never null: the schema is the role's, and the key is not required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "CollectStatus")]
    pub collect: Option<CollectStatus>,
}

/// `stale`: the heartbeat is older than 3 ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleState {
    Running,
    Idle,
    Stopped,
    Stale,
}

/// The `governor` row of collect (docs/spec/flow.md#governor).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CollectStatus {
    pub state: RoleState,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    pub relays: CollectRelays,
    pub ingest: Ingest,
    pub governor: Governor,
}

/// Relay counts by what collect does with them (docs/spec/api.md#res-status).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CollectRelays {
    /// An open live subscription and an EOSE received.
    pub live: u32,
    /// No live socket for the memory or the per-address cap: read by the daily `req` revisit.
    pub beyond_live_budget: u32,
    pub connecting: u32,
    pub backoff: u32,
    /// The host is paused after a refusal, in a run of refused rounds shorter than 7 days.
    pub paused: u32,
    /// The run of refused rounds is 7 days or more.
    pub refusing: u32,
    pub history: u32,
    pub history_done: u32,
}

/// 1-minute averages and the dedupe shares since collect started.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ingest {
    pub events_per_s: f64,
    pub copies_per_s: f64,
    /// The share of copies of known ids resolved by the dedupe map in RAM.
    pub dedupe_hit_ratio: f64,
    /// Bodies already written that the dedupe map did not recognize.
    pub repeated_bodies_ratio: f64,
}

/// The inputs and the output of the governor tick (docs/spec/flow.md#governor).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Governor {
    pub credit_ratio: f64,
    pub parts_max: u32,
    pub merge_pool_ratio: f64,
    /// Ids announced by NIP-77 whose body is still missing.
    pub wanted: u64,
}

/// Seconds per stage, each its own p95; `live_p95_s` is measured end to end, so the stages do not add up to it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Lag {
    pub admit_s: f64,
    pub epoch_s: f64,
    pub chain_s: f64,
    pub derived_s: f64,
    pub live_p95_s: f64,
}

/// The data folder's file system and the thresholds of `disk_free_min` (docs/spec/flow.md#disk).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Disk {
    pub used_bytes: u64,
    pub free_bytes: u64,
    /// The engine refusal: `disk_free_min` × 1.
    pub refuse_bytes: u64,
    pub collection_stop_bytes: u64,
    pub history_stop_bytes: u64,
    /// At the growth of the last 7 days; null while the growth is not known.
    pub days_to_history_stop: Option<u32>,
}

/// The cgroup reading and the limit per service; the engines come with the other roles (v0.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Memory {
    pub collect: MemoryUse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryUse {
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

/// One firing alert or warning of docs/spec/flow.md#alerts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Alert {
    pub name: String,
    pub since_ms: i64,
    pub value: String,
    pub fix: Vec<String>,
    /// `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>`.
    pub doc: String,
}
