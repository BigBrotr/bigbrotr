//! `bigbrotr.meta/1`: what this installation is and has (docs/spec/api.md#res-meta). Every surface reads from it why a
//! value is missing here.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AccessMode, Links, Network, Provenance, Source, Vantage, every_key_required, thousands,
};
use crate::policy::KindRuns;

format_word!(MetaFormat, "bigbrotr.meta/1");

/// It holds no relay URL, no host name and no path. `collect`, `record`, `imports` and `statistics` are null while
/// ClickHouse does not answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct MetaDoc {
    pub format: MetaFormat,
    pub software: Software,
    pub schema: EngineSchemas,
    pub access_mode: AccessMode,
    pub source: Source,
    /// The periods of the configuration of collect, the oldest first; empty before its first start.
    pub collect: Option<Vec<CollectPeriod>>,
    pub record: Option<RecordSpan>,
    /// The import runs whose rows are in the record.
    pub imports: Option<Vec<ImportRun>>,
    pub identity: IdentityWords,
    /// The place that this installation measures the relays from, as its newest census round had it; null while the
    /// census is off, before its first round, and when neither the area nor the network is known or the file withholds
    /// them.
    pub vantage: Option<Vantage>,
    pub surfaces: Surfaces,
    pub collection: CollectionScope,
    pub statistics: Option<StatisticsState>,
    pub limits: CallerLimits,
    /// The analyzer of the text index; null while `surfaces.search` is `disabled`.
    pub search_analyzer: Option<SearchAnalyzer>,
    /// The kinds that a search reads, as closed runs: `[[0,1],[30023,30023]]`; null while `surfaces.search` is `disabled`.
    pub search_kinds: Option<KindRuns>,
    /// The share of the text index that is built, 0 to 100; null unless `surfaces.search` is `building`.
    pub search_progress: Option<u8>,
    /// While the text index is built: a search can read the events with a `created_at` from this time on, Unix seconds.
    /// Null before the first month is built, and with the whole index.
    pub search_from: Option<u64>,
    /// The time of the answer, Unix ms.
    pub as_of_ms: i64,
    pub links: Links,
}

/// The software of this installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Software {
    /// The version of the binary.
    pub version: String,
    /// The first 7 digits of the commit of a build that is not a release; null for a release.
    pub commit: Option<String>,
}

/// The last migration of each engine that this binary has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct EngineSchemas {
    /// The number of the last migration of ClickHouse.
    pub clickhouse: Option<u32>,
    /// The number of the last migration of PostgreSQL.
    pub postgres: Option<u32>,
}

/// One period of the configuration of collect. The `config_hash` of a cut is that of the period that holds its `as_of`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CollectPeriod {
    /// The first start of collect with this configuration, Unix ms.
    pub from_ms: i64,
    /// The first start with another one; null for the period of now.
    pub to_ms: Option<i64>,
    pub config_hash: String,
    pub provenance: Provenance,
    /// The oldest day that history asks for, `YYYY-MM-DD`; `all`, or `none` with no history.
    pub since: String,
    /// The networks whose relays collect reads.
    pub networks: Vec<Network>,
    /// The level of each kind rule: `default`, a kind, a range, a class. With a limit on large contents also
    /// `content_max`, in bytes: an event with a longer content is stored without it when people do not read its kind.
    pub levels: BTreeMap<String, LevelRule>,
}

/// The level of a kind rule, or the bytes of `content_max`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum LevelRule {
    /// `full`, `lean`, `meta` or `skip`.
    Level(String),
    /// The limit in bytes.
    Bytes(u32),
}

impl fmt::Display for LevelRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LevelRule::Level(level) => f.write_str(level),
            LevelRule::Bytes(n) => write!(f, "{} bytes", thousands((*n).into())),
        }
    }
}

/// The span of what can be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct RecordSpan {
    /// The first insert day of the closed days, `YYYY-MM-DD`; null before the first one.
    pub first_insert_day: Option<String>,
    /// The last insert day of the statistics (`statistics.complete_to`), `YYYY-MM-DD`; null before the first one.
    pub complete_to: Option<String>,
    /// The first and the last month of `created_at` that history sessions read, whole or in part, `YYYY-MM`; null before the
    /// first.
    pub covered_months: Option<[String; 2]>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportRun {
    /// The `import_id` of its sightings.
    pub import_id: u16,
    /// What was read: `export:<name>`, `jsonl:<name>`.
    pub name: String,
    /// The day on which it ended, `YYYY-MM-DD`.
    pub day: String,
}

/// `[identity]` as the file writes it; each null when it is not set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct IdentityWords {
    /// The name that the operator gave this installation; null when it has none.
    pub name: Option<String>,
    /// The contact in the `User-Agent` that relays see.
    pub contact: Option<String>,
}

/// What this installation measures and serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Surfaces {
    /// The HTTP API is on.
    #[schemars(title = "API")]
    pub api: bool,
    /// The web pages are on.
    #[schemars(title = "Web pages")]
    pub web: bool,
    pub census: CensusSurface,
    /// The census places relays: `[census] geo_database` or `asn_database` is set.
    pub geo: bool,
    /// The archive relay is on.
    #[schemars(title = "Archive relay")]
    pub relay: bool,
    pub search: SearchSurface,
    /// The census signs its measures as NIP-66 events.
    pub nip66: bool,
    pub nip85: Nip85Surface,
    pub rank: RankSurface,
}

/// `surfaces.census`: what the census measures. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CensusSurface {
    /// It never ran, or it was stopped. One that ended in another way keeps its word, and the health of its relays is
    /// `unknown`.
    Off,
    Full,
}

// docs/spec/config.md#search.
/// `surfaces.search`: whether a search runs. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchSurface {
    /// `[search] enabled = false`, or maintain stopped the text index for memory.
    Disabled,
    /// A part of the archive has no text index yet: no search runs.
    Building,
    Ready,
}

/// Which relays this installation is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct CollectionScope {
    /// `collect` unless the configuration stores no kind, `census` unless `surfaces.census` is `off`; empty for an
    /// installation that holds imported data only.
    pub roles: Vec<CollectionRole>,
    pub scope: CollectionOf,
    /// The number of relays of the list; null with `scope` `registry`.
    pub relays: Option<u64>,
}

/// A role that asks relays. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CollectionRole {
    Collect,
    Census,
}

/// Which relays collect reads: those of the registry, or those that the operator listed. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CollectionOf {
    /// Every relay of the registry.
    Registry,
    /// The relays that the configuration names.
    List,
}

/// How far the statistics are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct StatisticsState {
    /// The smallest of the last insert days of the daily tables, `YYYY-MM-DD`; null before the first one. A table that
    /// has no day yet is not in it: `/v1/stats` says `not_yet` of its question.
    pub complete_to: Option<String>,
}

// docs/spec/api.md#budget, #pagination.
/// What one request of this caller may ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CallerLimits {
    pub page: PageLimits,
    /// The values of one list of a filter.
    pub ids: u32,
    /// The largest body of a request, in bytes.
    pub body_bytes: u64,
    pub budget: BudgetLimits,
    pub quota: QuotaLimits,
}

/// The items of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageLimits {
    /// The items of a page for a request that does not say how many.
    pub default: u16,
    /// The most items of a page.
    pub max: u16,
}

/// What one request may read and how long it may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BudgetLimits {
    /// The most rows that one request may read.
    pub max_rows_to_read: u64,
    /// The longest time that one request may take, in milliseconds.
    pub max_time_ms: u64,
}

/// What the caller may read in a minute, and how many requests it may have at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct QuotaLimits {
    pub unit: QuotaUnit,
    /// Null: no limit.
    pub per_minute: Option<u64>,
    /// Null: no limit.
    pub requests_at_once: Option<u32>,
}

/// What the quota counts. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum QuotaUnit {
    /// Rows read by the engine.
    Rows,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchAnalyzer {
    /// The name of the rules that cut a text into words.
    pub name: String,
    /// The version of these rules.
    pub version: u32,
}

/// `surfaces.rank`: whether a rank can be read, or the first reason why not. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RankSurface {
    /// `[rank] seeds` is empty.
    #[serde(rename = "no_seeds")]
    NoSeeds,
    /// Seeds are set, and what is known of the runs is gone or was never read: maintain reads them at its next look.
    #[serde(rename = "unknown")]
    Unknown,
    #[serde(rename = "no_converged_run")]
    NoConvergedRun,
    // docs/spec/statistics.md#failed.
    /// No run has its keys here, and the last try failed, or a table that it reads did: it is tried again.
    #[serde(rename = "failed")]
    Failed,
    /// The graph needs more than `memory` / 16, so the job does not run.
    #[serde(rename = "over_memory_bound")]
    OverTheMemoryBound,
    /// The keys of the last run are gone, after a restore or a broken part: a new run follows when the statistics are
    /// complete.
    #[serde(rename = "computed_anew")]
    ComputedAnew,
    #[serde(rename = "ready")]
    Ready,
}

/// `surfaces.nip85`: where the NIP-85 assertions go. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Nip85Surface {
    /// `[rank.publish] enabled = false`: none is signed.
    #[serde(rename = "off")]
    Off,
    /// By the relay interface of this installation.
    #[serde(rename = "served")]
    Served,
    /// To `[rank.publish] relays`.
    #[serde(rename = "pushed")]
    Pushed,
    #[serde(rename = "served_and_pushed")]
    ServedAndPushed,
}
