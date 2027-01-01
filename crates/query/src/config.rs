//! `bigbrotr.config/1` (docs/spec/api.md#res-status): the configuration as the last `bigbrotr config env` read it, with no
//! secret, and what it became. A key that names a secret file holds its path.

use std::time::SystemTime;

use bigbrotr_core::doc::{Document, Link, Links, every_key_required, schema_of};
use bigbrotr_core::unix_ms;
use bigbrotr_store::applied;
use bigbrotr_store::coordination::Coordination;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::{Query, ReadError};

pub const DOCUMENT: Document = Document {
    name: "config",
    major: 1,
    schema: schema_of::<ConfigDoc>,
};

/// The file as the last `bigbrotr config env` read it, and what each running role says that it loaded of it.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct ConfigDoc {
    pub format: ConfigFormat,
    #[serde(flatten)]
    pub loaded: Loaded,
    pub config_loaded: RoleHashes,
    /// The time of the answer, Unix ms.
    pub as_of_ms: i64,
    pub links: Links,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum ConfigFormat {
    #[serde(rename = "bigbrotr.config/1")]
    V1,
}

/// The keys of the file and the values that follow from them.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Loaded {
    /// Every key, in the order of the documentation.
    pub values: Vec<KeyValue>,
    pub memory: MemorySplit,
    /// `null` on a serve that has no seed list: the plan is an estimate of its rates.
    pub collect: Option<CollectPlan>,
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

// docs/spec/config.md#reload.
/// The hash of what each role loaded at its start, 64 hex digits; `null` for a role that does not run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct RoleHashes {
    /// The hash that `collect` loaded.
    pub collect: Option<String>,
    /// The hash that `census` loaded.
    pub census: Option<String>,
    /// The hash that `serve` loaded.
    pub serve: Option<String>,
    /// The hash that `maintain` loaded.
    pub maintain: Option<String>,
}

// docs/spec/config.md#shares.
/// How the memory is split: to each service what it needs, and the rest to ClickHouse and collect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MemorySplit {
    /// The memory of the installation, in bytes.
    pub memory_bytes: u64,
    /// The parts of the services, together at most the memory.
    pub parts: Vec<MemoryPart>,
    /// The bound of the ranking, in the part of maintain for its computation and once more in the part of serve for the
    /// graph of the estimates: 1/16 of `memory` with `[rank] seeds`, else 0.
    pub rank_bytes: u64,
}

impl MemorySplit {
    /// The memory of `service`; 0 for one that does not run.
    pub fn bytes(&self, service: &str) -> u64 {
        let part = self.parts.iter().find(|part| part.service == service);
        part.map_or(0, |part| part.bytes)
    }
}

/// The part of one service that runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MemoryPart {
    /// Its name in `compose.yaml`: `clickhouse`, `collect`, `postgres`, `serve`, `census`, `maintain` or `tor`.
    pub service: String,
    /// Its memory limit, in bytes.
    pub bytes: u64,
    /// What the part is for, or the key that sets it.
    pub why: String,
}

// docs/spec/flow.md#permits.
/// What the collect share holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CollectPlan {
    /// The relays are those of the seed list and those that were discovered, not a list of the operator.
    pub discovered: bool,
    /// The relays that collect reads.
    pub relays: u64,
    // docs/spec/config.md#shares.
    /// The memory that gives every relay a live socket and the full history pool.
    pub need_bytes: u64,
    /// The `# date:` of the seed list whose rates the estimates read; `null`: this build has none.
    pub seeds_date: Option<String>,
    /// `live` + `history_pool`.
    pub sockets: u64,
    /// The connections for live subscriptions.
    pub live: u64,
    /// The connections for history.
    pub history_pool: u64,
    /// The sockets the share holds after the message pool, the dedupe map, working memory and the pool floor.
    pub socket_room: u64,
    /// The fewest connections for history.
    pub history_floor: u64,
    /// The memory of one connection, in bytes.
    pub socket_bytes: u64,
    /// The memory for the messages that are read, in bytes.
    pub message_pool_bytes: u64,
    /// Expected live bytes of a month (estimate): a relay that is not on the seed list counts as one of the largest.
    pub live_month_bytes: u64,
    /// The memory of the map that knows the events seen before, in bytes.
    pub dedupe_map_bytes: u64,
    /// The memory for everything else, in bytes.
    pub working_memory_bytes: u64,
    /// The least memory for the messages, in bytes.
    pub pool_floor_bytes: u64,
    /// The byte permits of live: 1/8 of the rest.
    pub live_pool_bytes: u64,
    /// The memory for the messages of history: 1/4 of the rest.
    pub history_cap_bytes: u64,
    /// The total cold buffer quota: 1/8 of the rest, half of it for each lane, live and history.
    pub cold_total_bytes: u64,
    /// The cold quota of one relay in each lane, live and history: 1/16 of the total, from 2 MiB to 32 MB.
    pub cold_per_relay_bytes: u64,
    /// The largest event that is taken, in bytes.
    pub max_event_size_bytes: u64,
    /// The WebSocket message limit: `max_event_size` + 1 KiB.
    pub message_limit_bytes: u64,
}

// docs/spec/flow.md#disk.
/// The four free-space thresholds that `disk_free_min` of the file gives before the first partition.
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

// docs/spec/config.md#resources.
/// The network limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TrafficPlan {
    /// The history and audit ceiling; `null`: no limit.
    pub bandwidth_bytes_per_s: Option<u64>,
    /// `null`: no limit.
    pub transfer_per_month_bytes: Option<u64>,
    /// About how many relays that limit leaves live, by the seed list; `null`: every one.
    pub live_relays: Option<u64>,
}

// docs/spec/config.md#filters.
/// What collect asks relays for.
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
    /// The filter of a live subscription, as a text.
    pub live: String,
    /// The filter of a history request, as a text.
    pub history: String,
}

impl Query {
    /// `bigbrotr.config/1` (docs/spec/api.md#res-status) of a serve that `loaded` the file, at `now`. It reads the rows of
    /// the roles in PostgreSQL alone, so it answers with ClickHouse down.
    pub async fn config(
        c: &mut Coordination,
        loaded: &Loaded,
        now: SystemTime,
    ) -> Result<ConfigDoc, ReadError> {
        let rows = c.snapshot(0).await?;
        let as_of_ms = unix_ms(now);
        let runs = applied::Loaded::of(rows.governor.as_ref(), &rows.roles, as_of_ms);
        Ok(ConfigDoc::of(loaded, runs, as_of_ms))
    }
}

impl ConfigDoc {
    /// The document of what serve `loaded`, and of what the rows of the roles say (`runs`).
    pub fn of(loaded: &Loaded, runs: applied::Loaded<'_>, as_of_ms: i64) -> ConfigDoc {
        let hash = |of: Option<&str>| of.filter(|h| !h.is_empty()).map(str::to_owned);
        ConfigDoc {
            format: ConfigFormat::V1,
            loaded: loaded.clone(),
            config_loaded: RoleHashes {
                collect: hash(runs.collect),
                census: hash(runs.census),
                serve: hash(runs.serve),
                maintain: hash(runs.maintain),
            },
            as_of_ms,
            links: Link::to("/v1/config").into(),
        }
    }
}
