//! `bigbrotr.status/1` as `bigbrotr status --json` prints it (docs/spec/api.md#res-status, docs/spec/cli.md#status):
//! the keys of v0.2, and the keys of v0.3 added to them (`verdict`, `setup`, the other roles, `seen`, `traffic`,
//! `backup`, `notify`, `heartbeat`, `alerts_ended`), and `maintain.keep` of v0.4. `maintain.text_index` (v0.9) and
//! `maintain.rank` (v0.10) are `null` until their source exists.
//!
//! A value that `status` did not read is `null` and its key stays, never 0, `false`, `""` or `[]`: each `Option`
//! below that has no other comment is that "not read" (docs/spec/api.md#res-status).

use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};

use super::{RankSurface, SearchSurface};
use crate::policy::KindRuns;

/// Makes every key of an object schema required. schemars leaves a field of type `Option` out of `required`, and
/// `#[schemars(required)]` drops its `null`; the key of a value not read stays, so the schema requires it as `T` or
/// `null` (the `DECISIONS.md` row of "not read").
pub fn every_key_required(schema: &mut Schema) {
    let keys: Vec<serde_json::Value> = schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map(|p| p.keys().cloned().map(serde_json::Value::String).collect())
        .unwrap_or_default();
    // The order of the fields, as serde writes them, is the order that `required` lists first.
    let mut required: Vec<serde_json::Value> = schema
        .get("required")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    for key in keys {
        if !required.contains(&key) {
            required.push(key);
        }
    }
    schema.insert("required".to_owned(), serde_json::Value::Array(required));
}

/// The installation's roles, lag, disk, memory and alerts, built from the status rows in PostgreSQL
/// (docs/spec/flow.md#status), so it works with ClickHouse down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct StatusDoc {
    // First key: serde writes the fields in this order.
    pub format: StatusFormat,
    /// The version of the binary that built the document.
    pub bigbrotr: String,
    pub as_of_ms: i64,
    pub verdict: Verdict,
    /// The parts of the installation that are not set up; they never set the verdict. `[]`: read, and none.
    pub setup: Option<Vec<SetupGap>>,
    /// The first 8 hex digits of the SHA-256 of `bigbrotr.toml`: its name, not what is compared. This key and the three
    /// after it are null outside an install folder.
    pub config_hash: Option<String>,
    /// The files are applied to every role that is compared; null with none to compare.
    pub config_applied: Option<bool>,
    /// No input of `config env` changed after its last run.
    pub generated_current: Option<bool>,
    /// The one way to apply the files; `[]`: nothing to do (docs/spec/config.md#reload).
    pub config_fix: Option<Vec<String>>,
    pub schema: SchemaVersions,
    /// The configuration stores some kind, so a collect is to run; `false`: every kind is `skip`, and `roles.collect` is
    /// null because none is to run.
    pub collects: bool,
    pub roles: Roles,
    /// What collect has written since the first start; null before the first acknowledged epoch.
    pub seen: Option<Seen>,
    /// The transfer of this calendar month; null with no `transfer_per_month`.
    pub traffic: Option<Traffic>,
    pub lag: Lag,
    pub disk: Disk,
    pub memory: Memory,
    pub backup: Option<BackupStatus>,
    pub notify: Option<Delivery>,
    pub heartbeat: Option<Delivery>,
    /// The firing alerts, evaluated by maintain (v0.3, docs/spec/flow.md#alerts). `[]`: read, and none.
    pub alerts: Option<Vec<Alert>>,
    /// The alerts that ended in the last 24 hours. `[]`: read, and none.
    pub alerts_ended: Option<Vec<EndedAlert>>,
    /// The firing warnings, with the fields of an alert; they wake nobody.
    pub warnings: Option<Vec<Alert>>,
    /// The conditions that hold and have not fired their rule yet. `[]`: read, and none.
    pub pending: Option<Vec<Pending>>,
    /// The values of the row of collect that no collect gives, each named with what is wrong: the document holds the
    /// nearest value that is possible. `[]`: none; null without a row of collect.
    pub wrong_values: Option<Vec<String>>,
}

format_word!(StatusFormat, "bigbrotr.status/1");

/// The ten-second answer, by the rule of docs/spec/flow.md#alerts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Verdict {
    pub state: VerdictState,
    /// The name of the first alert or warning (`RoleDown` for a stale role, `RoleLate` for a late one); null when the
    /// verdict is `ok` or `unknown`.
    pub reason: Option<String>,
    /// What gave the verdict: the value of the reason, or why nothing is known; null when the verdict is `ok`.
    pub value: Option<String>,
    pub fix: Vec<String>,
}

/// `fail`: a role is stale or a critical alert fires; `warn`: a role is late, or any other alert or warning fires;
/// `unknown`: no rule was evaluated in the last 30 s, so nothing says that all is well.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum VerdictState {
    Ok,
    Warn,
    Fail,
    Unknown,
}

/// A rule whose condition holds, and which fires when it has held for the hold time of the rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pending {
    pub name: String,
    pub since_ms: i64,
    /// When the rule fires, if the condition holds until then.
    pub fires_ms: i64,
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
    /// No `[rank] seeds` (v0.10).
    Ranking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SetupState {
    None,
    Off,
}

/// The last migration applied. The ledger of ClickHouse is in ClickHouse, which `status` does not ask: `doctor` reads
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct SchemaVersions {
    pub postgres: Option<u32>,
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

/// `late`: the heartbeat is older than 3 ticks and the process of the role lives, for as long as it lives. `stale`: the
/// role gives no sign of life. `paused`: collect with every live subscription closed, at the
/// collection guard (docs/spec/flow.md#disk) or while a prune runs (docs/spec/collect.md#prune-pause).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleState {
    Running,
    Idle,
    Paused,
    Stopped,
    Late,
    Stale,
}

/// The `governor` row of collect (docs/spec/flow.md#governor).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CollectStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// `chain`: an epoch waits for the engines for longer than 3 ticks; `prune`: collect stands still until a prune ends;
    /// null while nothing is known to hold collect.
    pub held_by: Option<String>,
    pub relays: CollectRelays,
    pub ingest: Ingest,
    pub governor: Governor,
    pub history: HistoryLeft,
    /// The stage that limits now: a name of the `STAGE` column of `status collect`, `bandwidth` for the history
    /// bandwidth, or `none` (docs/spec/flow.md#status).
    pub bottleneck: String,
}

/// When history ends (docs/spec/deploy.md#history-days).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct HistoryLeft {
    /// Null while collect has run for less than an hour, or no history is left.
    pub days_left: Option<u32>,
    /// The host that sets the end, or `bandwidth`; null with `days_left`.
    pub end: Option<String>,
}

/// The counts that the writer keeps at each acknowledged epoch; an import is not in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Seen {
    /// The new events: an event that the record held already is not one.
    pub events: u64,
    pub sightings: u64,
    /// The relays that gave a sighting.
    pub relays: u32,
    /// The first acknowledged epoch.
    pub since_ms: i64,
    /// The new events of the current and of the previous UTC day.
    pub events_today: u64,
    pub events_yesterday: u64,
}

/// The bytes received in this calendar month (UTC), live included, against `transfer_per_month`
/// (docs/spec/flow.md#transfer).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Traffic {
    pub month_bytes: Option<u64>,
    pub cap_bytes: u64,
    /// When the bytes reach the cap at the mean rate of this month so far; null when the month ends first.
    pub cap_reached_ms: Option<i64>,
}

/// The status row of the census: its last check and the health of the active relays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CensusStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    /// Null before the first check.
    pub last_check_ms: Option<i64>,
    /// How far the clock of the host is ahead of the hosts that answer the census, in seconds
    /// (docs/spec/census.md#clock). Null while it is not known.
    pub clock_offset_s: Option<i64>,
    pub relays: CensusRelays,
}

/// The active relays by health, the refusing ones, and the distinct addresses of all of them. Null while the census has
/// not counted them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CensusRelays {
    pub up: Option<u32>,
    pub flaky: Option<u32>,
    pub down: Option<u32>,
    pub unknown: Option<u32>,
    pub refusing: Option<u32>,
    pub addresses: Option<u32>,
    /// The addresses in the CDN ranges, counted apart.
    pub addresses_cdn: Option<u32>,
}

/// The status row of serve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct ServeStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    pub listen: String,
    pub access_mode: AccessMode,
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
#[schemars(transform = every_key_required)]
pub struct MaintainStatus {
    pub state: RoleState,
    /// The role runs the files of the install folder; null when it is stopped, late or stale: it is not compared.
    pub config_applied: Option<bool>,
    pub since_ms: i64,
    pub heartbeat_age_s: u64,
    pub next: Vec<NextJob>,
    /// The removal that `keep` has announced (docs/spec/config.md#keep); null while none is announced.
    pub keep: Option<KeepNext>,
    /// Null while search is `disabled` with no stop recorded, and before v0.9.
    pub text_index: Option<TextIndex>,
    /// Null with no `[rank] seeds`, and before maintain has read its runs.
    pub rank: Option<RankStatus>,
    /// The heavy migration whose rewrite has not ended, of several the one with the lowest number; null when there is
    /// none.
    pub migration: Option<HeavyMigration>,
}

/// The rewrite of a heavy migration (docs/spec/cli.md#migrate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HeavyMigration {
    /// `NNNN_<name>`, the name that `bigbrotr migrate --confirm` takes.
    pub name: String,
    pub state: HeavyState,
    /// The partitions of its tables that hold rows.
    pub partitions: u64,
    /// Those in the new form.
    pub partitions_done: u64,
    /// The size of all of them on disk.
    pub bytes: u64,
    /// The free space that the next partition still needs; null when there is room.
    pub missing_free_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum HeavyState {
    /// It asks for `bigbrotr migrate --confirm`.
    Waiting,
    Queued,
    Running,
    /// The engine refused a statement: the same command queues it again.
    Failed,
}

/// The month that `keep` removes next: `status` prints "keep removes 2025-06 in 23 h (keep = 18 months)".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeepNext {
    /// The `created_at` month that goes, `YYYY-MM`.
    pub month: String,
    /// The time from which maintain removes it, 24 h after the announcement.
    pub at_ms: i64,
    /// The value of the key `keep` that chose it, as the file writes it: `18 months`, `390GB`.
    pub keep: String,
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
    pub state: SearchSurface,
    /// The share built, 0 to 100.
    pub progress: u8,
    /// The kinds that the index holds, or will hold after its build, as closed runs: `[[0,1],[30023,30023]]`.
    pub kinds: KindRuns,
    pub stop: Option<TextIndexStop>,
}

/// Why maintain stopped the text index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum StopReason {
    #[serde(rename = "memory")]
    Memory,
}

/// A write of the text index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum IndexStep {
    #[serde(rename = "insert")]
    Insert,
    #[serde(rename = "merge")]
    Merge,
    /// The build over a partition that has no index yet.
    #[serde(rename = "build")]
    Build,
}

/// maintain took the index out because a write of it failed on memory; it stays out until the key goes off and on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TextIndexStop {
    pub reason: StopReason,
    /// The write that failed.
    pub step: IndexStep,
    /// The time of the failure.
    pub at_ms: i64,
}

/// Where the ranking stands (docs/spec/statistics.md#rank).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankStatus {
    /// The word of `surfaces.rank` of `bigbrotr.meta/1`.
    pub state: RankSurface,
    /// The newest converged run, whose keys every surface shows; null when there is none.
    pub in_force: Option<u32>,
    /// The newest run, converged or not; null before the first.
    pub last: Option<RankRun>,
    /// The graph that did not fit in the memory bound, when no run came after it; else null.
    pub over: Option<RankOver>,
}

/// A run of `rank_runs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankRun {
    pub run: u32,
    /// The cut of its graph: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    pub passes: u16,
    pub converged: bool,
}

/// A graph over the memory bound of the ranking: nothing was computed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RankOver {
    /// Its cut: an insert day, `YYYY-MM-DD`.
    pub as_of: String,
    pub nodes: u64,
    pub edges: u64,
    /// The memory that the graph needs, 4 bytes an edge and 24 a node.
    pub need_bytes: u64,
    /// `memory` / 16.
    pub bound_bytes: u64,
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

/// 1-minute averages, the share that the dedupe map answered since collect started, and the share of repeated bodies
/// since its chain started: a pause starts a new chain.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ingest {
    /// The new events.
    pub events_per_s: f64,
    /// The events received: one event counts once per relay that sent it.
    pub received_per_s: f64,
    /// The share of the received events of known ids that the dedupe map answered.
    pub dedupe_hit_share: f64,
    /// Bodies already written that the dedupe map did not recognize.
    pub repeated_bodies_share: f64,
}

/// The inputs and the output of the governor tick (docs/spec/flow.md#governor).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Governor {
    /// Null when the history cap is 0.
    pub credit_share: Option<f64>,
    /// Null when the last governor tick could not read the engine, as `merge_pool_share`.
    pub parts_max: Option<u32>,
    pub merge_pool_share: Option<f64>,
    /// Ids announced by NIP-77 whose body is still missing.
    pub wanted: u64,
    /// The inserts that the engine delayed in the last governor tick. Null when that tick did not measure them: the
    /// first tick of a governor, or a tick that could not read the counter (docs/spec/flow.md#status).
    pub delayed_inserts: Option<u64>,
}

/// Seconds per stage, each its own p95; `live_p95_s` is measured end to end, so the stages do not add up to it. A
/// stage with no sample is null.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Lag {
    pub admit_s: Option<f64>,
    pub epoch_s: Option<f64>,
    pub chain_s: Option<f64>,
    pub derived_s: Option<f64>,
    pub live_p95_s: Option<f64>,
}

/// The data folder's file system and the thresholds of `disk_free_min` (docs/spec/flow.md#disk).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Disk {
    /// The ClickHouse tables, record and derived.
    pub used_bytes: u64,
    pub free_bytes: u64,
    /// The size of the file system.
    pub volume_bytes: u64,
    /// The engine refusal: `disk_free_min` × 1.
    pub refuse_bytes: u64,
    /// Below it every live subscription closes: × 4/3.
    pub collection_guard_bytes: u64,
    /// Below it history stops: × 5/3.
    pub history_guard_bytes: u64,
    /// At the growth of the last 7 days; null while the growth is not known, and while the tables do not grow.
    pub days_to_history_guard: Option<u32>,
}

/// The limit of each service, and the cgroup reading of collect: no role reads the cgroup of an engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Memory {
    pub collect: MemoryUse,
    pub clickhouse: MemoryLimit,
    pub postgres: MemoryLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemoryLimit {
    /// The share of `memory` of the service (docs/spec/config.md#shares).
    pub limit_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct MemoryUse {
    /// Null while the service gave no reading.
    pub used_bytes: Option<u64>,
    /// The share of `memory` of the service (docs/spec/config.md#shares).
    pub limit_bytes: u64,
}

/// The backup target, the last good backup and the `backup verify` cycle (docs/spec/deploy.md#backup-verify).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupStatus {
    /// The target kind, `s3` or `file`; null when no target is set.
    pub target: Option<String>,
    pub last_ok_ms: Option<i64>,
    pub verify: VerifyCycle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyCycle {
    pub cycle_done: u32,
    pub cycle_total: u32,
    pub last_failure_ms: Option<i64>,
    /// The start of the last proven backup: every partition and PostgreSQL file of the newest one was proven on it or on
    /// a later one. Null while a partition has no passed proof.
    pub last_proven_ms: Option<i64>,
    /// The partitions of the newest backup with no passed proof.
    pub unproven: u32,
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
    pub severity: AlertSeverity,
    pub since_ms: i64,
    pub value: String,
    pub fix: Vec<String>,
    /// `https://bigbrotr.com/docs/<version>/alerts#<kebab-name>`.
    pub doc: String,
}

/// The severity of a rule of docs/spec/flow.md#alerts: a firing `critical` alert makes the verdict `fail`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AlertSeverity {
    Critical,
    Warn,
}

/// One alert that ended in the last 24 hours.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EndedAlert {
    pub name: String,
    pub severity: AlertSeverity,
    pub since_ms: i64,
    pub ended_ms: i64,
}
