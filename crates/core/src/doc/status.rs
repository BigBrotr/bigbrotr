//! `bigbrotr.status/1` as `bigbrotr status --json` prints it (docs/spec/api.md#res-status, docs/spec/cli.md#status):
//! the keys of v0.2, and the keys of v0.3 added to them (`verdict`, `setup`, the other roles, `backup`, `notify`,
//! `heartbeat`). `maintain.text_index` (v0.9) and `maintain.rank` (v0.10) are `null` until their source exists.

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
    pub verdict: Verdict,
    /// The parts of the installation that are not set up; they never set the verdict.
    pub setup: Vec<SetupGap>,
    pub config_hash: String,
    /// The running roles use the configuration of `config_hash`.
    pub config_applied: bool,
    /// No input of `config env` changed after its last run.
    pub generated_current: bool,
    pub schema: SchemaVersions,
    pub roles: Roles,
    pub lag: Lag,
    pub disk: Disk,
    pub memory: Memory,
    pub backup: BackupStatus,
    pub notify: Delivery,
    pub heartbeat: Delivery,
    /// The firing alerts; empty until maintain evaluates the rules (v0.3, docs/spec/flow.md#alerts).
    pub alerts: Vec<Alert>,
    /// The firing warnings, with the fields of an alert; they wake nobody.
    pub warnings: Vec<Alert>,
}

format_word!(StatusFormat, "bigbrotr.status/1");

/// The ten-second answer, by the rule of docs/spec/flow.md#alerts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Verdict {
    pub state: VerdictState,
    /// The name of the first alert or warning (`RoleDown` for a stale role); null when the verdict is `ok`.
    pub reason: Option<String>,
    pub fix: Vec<String>,
}

/// `fail`: a role is stale or a critical alert fires; `warn`: any other alert or warning fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum VerdictState {
    Ok,
    Warn,
    Fail,
}

/// One part of the installation that is not set up, with the steps that close it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupGap {
    pub id: SetupId,
    pub state: SetupState,
    pub fix: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SetupId {
    /// No backup target.
    Backup,
    /// No `notify_url`.
    Notify,
    /// No `heartbeat_url`.
    Heartbeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SetupState {
    None,
    Off,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "CensusStatus")]
    pub census: Option<CensusStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ServeStatus")]
    pub serve: Option<ServeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "MaintainStatus")]
    pub maintain: Option<MaintainStatus>,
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
    /// The stage that limits now: a name of the `STAGE` column of `status --stages`, `bandwidth` for the history
    /// bandwidth, or `none` (docs/spec/flow.md#status).
    pub bottleneck: String,
}

/// The status row of the census: its last check and the health of the active relays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CensusStatus {
    pub state: RoleState,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// Null before the first check.
    pub last_check_ms: Option<i64>,
    pub relays: CensusRelays,
}

/// The active relays by health, the refusing ones, and the distinct addresses of all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CensusRelays {
    pub up: u32,
    pub flaky: u32,
    pub down: u32,
    pub unknown: u32,
    pub refusing: u32,
    pub addresses: u32,
    /// The addresses in the CDN ranges, counted apart.
    pub addresses_cdn: u32,
}

/// The status row of serve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ServeStatus {
    pub state: RoleState,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    pub listen: String,
    pub access: AccessMode,
    pub requests: u64,
}

/// docs/spec/api.md#access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    Private,
    Public,
}

/// The status row of maintain: its next jobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MaintainStatus {
    pub state: RoleState,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    pub next: Vec<NextJob>,
    /// Null while search is `disabled` with no stop recorded, and before v0.9.
    pub text_index: Option<TextIndex>,
    /// Null with no seeds, and before v0.10.
    pub rank: Option<RankRun>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NextJob {
    pub job: String,
    pub at_ms: i64,
}

/// The build of the text index (docs/spec/config.md#search-guard).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextIndex {
    /// The word of `surfaces.search` of `bigbrotr.meta/1`.
    pub state: String,
    /// The share built, 0 to 100.
    pub progress: u8,
    pub stop: Option<TextIndexStop>,
}

/// The build stopped for memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextIndexStop {
    pub reason: String,
    pub at_ms: i64,
    pub clickhouse_share_bytes: u64,
    pub largest_part: LargestPart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LargestPart {
    pub partition: String,
    pub rows: u64,
    pub text_bytes: u64,
}

/// The last run of `rank_runs` (docs/spec/statistics.md#rank).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankRun {
    pub run: u64,
    /// A day, `YYYY-MM-DD`.
    pub as_of: String,
    pub passes: u32,
    pub converged: bool,
    /// The newest converged run; null when there is none.
    pub in_force: Option<u64>,
    /// The word of `surfaces.rank` of `bigbrotr.meta/1`.
    pub state: String,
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

/// The cgroup reading and the limit per service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Memory {
    pub collect: MemoryUse,
    // Absent, never null, when the service has no reading, as a role that does not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "MemoryUse")]
    pub clickhouse: Option<MemoryUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "MemoryUse")]
    pub postgres: Option<MemoryUse>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryUse {
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

/// The backup target, the last good backup and the `backup verify` cycle (docs/spec/deploy.md#backup-verify).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupStatus {
    /// The target kind (`s3`, a folder); null when no target is set.
    pub target: Option<String>,
    pub last_ok_ms: Option<i64>,
    pub verify: VerifyCycle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyCycle {
    pub cycle_done: u32,
    pub cycle_total: u32,
    pub last_failure_ms: Option<i64>,
}

/// One alert target, `notify_url` or `heartbeat_url`: whether its secret file exists and the last delivery; the URL
/// is never printed (docs/spec/deploy.md#monitoring).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Delivery {
    pub on: bool,
    pub last_sent_ms: Option<i64>,
    pub last_error: Option<String>,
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
