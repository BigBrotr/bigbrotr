//! `bigbrotr.config/1`: the settings that the services run with, those of the last `bigbrotr apply`, with no secret, and
//! what they became on this machine. A setting that names a secret file holds its path.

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

/// The settings of the last `bigbrotr apply`, and what each running role says that it loaded of them.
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

/// The settings and what follows from them.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Loaded {
    /// Every setting, in the order of the documentation.
    pub values: Vec<KeyValue>,
    pub memory: MemorySplit,
    /// `null` on a serve that has no seed list: the plan is an estimate of its rates.
    pub collect: Option<CollectPlan>,
    pub disk: DiskPlan,
    /// The lower bound of history: a day, `all`, or `none` with no history.
    pub history_from: String,
}

/// One setting.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct KeyValue {
    /// `collect.relays`.
    pub key: String,
    /// As `bigbrotr.toml` has it: `"16GB"`, `["clearnet"]`.
    pub value: Value,
    /// Its value when the file does not set it.
    pub default: Value,
    /// What it is for, in one or two sentences.
    pub help: String,
}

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

/// How the memory is split: to each service what it needs, and the rest to ClickHouse and collect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MemorySplit {
    /// The memory of the installation, in bytes.
    pub memory_bytes: u64,
    /// The parts of the services, together at most the memory.
    pub parts: Vec<MemoryPart>,
    /// The bound of the ranking, in the part of maintain for its computation and once more in the part of serve for the
    /// graph of the estimates: 1/16 of `memory` with `seeds` in `[rank]`, else 0.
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
    /// What the part is for, or the setting that gives it.
    pub why: String,
}

/// The relays that collect reads, and the connections that its memory holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CollectPlan {
    /// The relays are those of the seed list and those that were found, not a list of a person.
    pub discovered: bool,
    /// The relays that collect reads.
    pub relays: u64,
    /// The memory of the installation that gives every relay a live connection and the past its full speed.
    pub need_bytes: u64,
    /// The `# date:` of the seed list whose rates the estimates read; `null`: this build has none.
    pub seeds_date: Option<String>,
    /// The connections for new events.
    pub live: u64,
    /// The connections for the past.
    pub history_pool: u64,
    /// Expected live bytes of a month (estimate): a relay that is not on the seed list counts as one of the largest.
    pub live_month_bytes: u64,
    /// About how many relays `transfer_per_month` leaves live, by the seed list; `null`: every one.
    pub live_relays: Option<u64>,
}

/// The four free-space thresholds that `disk_free` gives before the first partition.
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

impl Query {
    /// `bigbrotr.config/1` of a serve that `loaded` the file, at `now`. It reads the rows of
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
