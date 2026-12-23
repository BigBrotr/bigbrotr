//! `bigbrotr.config/1` (docs/spec/api.md#res-status): the configuration that a serve loaded, with no secret, and what
//! it became. A key that names a secret file holds its path.

use std::time::SystemTime;

use bigbrotr_core::doc::{Document, every_key_required, schema_of};
use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::Query;

pub const DOCUMENT: Document = Document {
    name: "config",
    major: 1,
    schema: schema_of::<ConfigDoc>,
};

/// What a serve loaded at its start, and what each running role says that it loaded.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct ConfigDoc {
    pub format: ConfigFormat,
    #[serde(flatten)]
    pub loaded: Loaded,
    pub config_loaded: RoleHashes,
    /// The time of the answer, Unix ms.
    pub as_of_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum ConfigFormat {
    #[serde(rename = "bigbrotr.config/1")]
    V1,
}

/// The keys of the file and the values that the start took from them. They stay as they are until the next start.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Loaded {
    /// Every key, in the order of docs/spec/config.md#reload.
    pub values: Vec<KeyValue>,
    pub memory: MemorySplit,
    pub collect: CollectPlan,
    pub disk: DiskPlan,
    pub traffic: TrafficPlan,
    pub filters: FilterPlan,
    /// The lower bound of history: a day, `all`, or `none` with no history.
    pub history_from: String,
}

/// One key of the file.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct KeyValue {
    /// `collect.since`.
    pub key: String,
    /// The value of the file or the default, as the file writes it: `"16GB"`, `["clearnet"]`; `null` for a key that has
    /// no default and is not set.
    pub value: Value,
}

/// The hash of what each role loaded at its start, 64 hex digits (docs/spec/config.md#reload); `null` for a role whose
/// status row holds none: no role writes it yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct RoleHashes {
    pub collect: Option<String>,
    pub census: Option<String>,
    pub serve: Option<String>,
    pub maintain: Option<String>,
}

/// docs/spec/config.md#shares: the helper roles first, then 62/28/7/3% of the rest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MemorySplit {
    pub memory_bytes: u64,
    /// census and maintain, 1 GiB each, the bound of the ranking and the Tor proxy.
    pub fixed_bytes: u64,
    /// The part of the Tor proxy in it: 256 MiB with `"tor"` in `networks`, else 0.
    pub tor_bytes: u64,
    /// The bound of the ranking job in the part of maintain: 1/16 of `memory` with `[rank] seeds`, else 0.
    pub rank_bytes: u64,
    pub clickhouse_bytes: u64,
    pub collect_bytes: u64,
    pub serve_bytes: u64,
    pub postgres_bytes: u64,
}

/// What the collect share holds (docs/spec/flow.md#permits).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CollectPlan {
    /// `relays = "discovered"`: the relays of the seed list (and from v0.5 of discovery).
    pub discovered: bool,
    pub relays: u64,
    /// The memory that gives every relay a live socket and the full history pool (docs/spec/config.md#shares).
    pub need_bytes: u64,
    /// The `# date:` of the seed list whose rates the estimates read.
    pub seeds_date: String,
    /// `live` + `history_pool`.
    pub sockets: u64,
    pub live: u64,
    pub history_pool: u64,
    /// The sockets the share holds after the message pool, the dedupe map, working memory and the pool floor.
    pub socket_room: u64,
    pub history_floor: u64,
    pub socket_bytes: u64,
    pub message_pool_bytes: u64,
    /// The events a day the dedupe map is sized for, from the seed list (estimate).
    pub events_per_day: u64,
    pub dedupe_map_bytes: u64,
    pub working_memory_bytes: u64,
    pub pool_floor_bytes: u64,
    /// The reserved byte permits of live: 1/64 of the rest, at least 16 MB.
    pub live_pool_bytes: u64,
    /// The cap of the history credit: 1/8 of the rest, at most 1 GB.
    pub history_cap_bytes: u64,
    /// The total cold buffer quota: 1/8 of the rest, at most 512 MB.
    pub cold_total_bytes: u64,
    /// The cold quota of one relay: 1/8 of the total, from 2 MiB to 32 MB.
    pub cold_per_relay_bytes: u64,
    pub max_event_size_bytes: u64,
    /// The WebSocket message limit: `max_event_size` + 1 KiB.
    pub message_limit_bytes: u64,
}

/// The four free-space thresholds that `disk_free_min` of the file gives before the first partition
/// (docs/spec/flow.md#disk).
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct DiskPlan {
    /// The engine refuses inserts: × 1.
    pub refuse: Threshold,
    /// Live reads stop: × 4/3.
    pub collection_stop: Threshold,
    /// History stops: × 5/3.
    pub history_stop: Threshold,
    /// The alert floor: × 2.
    pub alert: Threshold,
}

/// Free space in bytes, or a percent of the ClickHouse volume.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Threshold {
    Bytes(u64),
    Percent(f64),
}

/// The network limits and the expected live traffic (docs/spec/config.md#resources).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TrafficPlan {
    /// The history and audit ceiling; `null`: no limit.
    pub bandwidth_bytes_per_s: Option<u64>,
    /// `null`: no limit.
    pub transfer_per_month_bytes: Option<u64>,
    /// Expected live bytes of a month (estimate).
    pub live_month_bytes: u64,
}

/// The filters of docs/spec/config.md#filters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct FilterPlan {
    /// The kinds that live asks for; `null`: the known kinds with `live_known`, else all kinds, the skipped ones
    /// dropped at admission.
    pub live_kinds: Option<Vec<u16>>,
    /// Live asks for the known kinds: those that a NIP names and those of the record.
    pub live_known: bool,
    /// The kinds that history asks for; `null`: all kinds; `[]`: history sends no request.
    pub history_kinds: Option<Vec<u16>>,
    /// Ephemeral kinds stored from live only: history never asks for them.
    pub live_only: Vec<u16>,
    pub live: String,
    pub history: String,
}

impl Query {
    /// `bigbrotr.config/1` (docs/spec/api.md#res-status) of a serve that `loaded` the file, at `now`. It reads no
    /// engine, so it answers with ClickHouse down.
    pub fn config(loaded: &Loaded, now: SystemTime) -> ConfigDoc {
        ConfigDoc {
            format: ConfigFormat::V1,
            loaded: loaded.clone(),
            config_loaded: RoleHashes::default(),
            as_of_ms: unix_ms(now),
        }
    }
}
