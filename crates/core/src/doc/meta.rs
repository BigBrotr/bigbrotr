//! `bigbrotr.meta/1`: what this installation is and has (docs/spec/api.md#res-meta). Every surface reads from it why a
//! value is missing here.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AccessMode, Network, Provenance, SchemaVersions, Source, every_key_required};

format_word!(MetaFormat, "bigbrotr.meta/1");

/// It holds no relay URL, no host name and no path. `collect`, `record`, `imports` and `statistics` are null while
/// ClickHouse does not answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct MetaDoc {
    pub format: MetaFormat,
    pub software: Software,
    pub schema: SchemaVersions,
    pub access_mode: AccessMode,
    pub source: Source,
    /// The periods of the configuration of collect, the oldest first; empty before its first start.
    pub collect: Option<Vec<CollectPeriod>>,
    pub record: Option<RecordSpan>,
    /// The import runs whose rows are in the record.
    pub imports: Option<Vec<ImportRun>>,
    pub identity: IdentityWords,
    pub surfaces: Surfaces,
    pub collection: CollectionScope,
    pub statistics: Option<StatisticsState>,
    pub limits: CallerLimits,
    /// The analyzer of the text index; null while `surfaces.search` is `disabled`.
    pub search_analyzer: Option<SearchAnalyzer>,
    /// The share of the text index that is built, 0 to 100; null unless `surfaces.search` is `building`.
    pub search_progress: Option<u8>,
    /// The time of the answer, Unix ms.
    pub as_of_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct Software {
    pub version: String,
    /// The first 7 digits of the commit of a build that is not a release; null for a release.
    pub commit: Option<String>,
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
    pub networks: Vec<Network>,
    /// The level of each kind rule: `default`, a kind, a range, a class.
    pub levels: BTreeMap<String, String>,
}

/// The span of what can be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct RecordSpan {
    /// The first insert day of the closed days, `YYYY-MM-DD`; null before the first one.
    pub first_insert_day: Option<String>,
    /// The last insert day whose statistics are complete, `YYYY-MM-DD`; null before the first one.
    pub complete_to: Option<String>,
    /// The first and the last month of `created_at` that a session read to its end, `YYYY-MM`; null before the first.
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
    pub name: Option<String>,
    /// The contact in the `User-Agent` that relays see.
    pub contact: Option<String>,
}

/// What this installation measures and serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Surfaces {
    pub api: bool,
    pub web: bool,
    pub census: CensusSurface,
    /// The census places relays: `[census] geo_database` or `asn_database` is set.
    pub geo: bool,
    pub relay: bool,
    pub search: SearchSurface,
    /// The census signs its measures as NIP-66 events.
    pub nip66: bool,
    pub nip85: Nip85Surface,
    pub rank: RankSurface,
}

/// `surfaces.census`: what the census measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CensusSurface {
    /// It never ran, or it was stopped. One that ended in another way keeps its word, and the health of its relays is
    /// `unknown`.
    Off,
    Full,
}

/// `surfaces.search`: the text index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchSurface {
    Disabled,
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

/// A role that asks relays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CollectionRole {
    Collect,
    Census,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CollectionOf {
    /// Every relay of the registry.
    Registry,
    /// The relays that the configuration names.
    List,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct StatisticsState {
    /// The last insert day that every daily table has, `YYYY-MM-DD`; null before the first one.
    pub complete_to: Option<String>,
}

/// What one request of this caller may ask (docs/spec/api.md#budget, #pagination).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CallerLimits {
    pub page: PageLimits,
    /// The values of one list of a filter.
    pub ids: u32,
    pub body_bytes: u64,
    pub budget: BudgetLimits,
    pub quota: QuotaLimits,
}

/// The items of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageLimits {
    pub default: u16,
    pub max: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BudgetLimits {
    pub max_rows_to_read: u64,
    pub max_time_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct QuotaLimits {
    pub unit: QuotaUnit,
    /// Null: no limit.
    pub per_minute: Option<u64>,
    /// Null: no limit.
    pub requests_at_once: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum QuotaUnit {
    /// Rows read by the engine.
    Rows,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchAnalyzer {
    pub name: String,
    pub version: u32,
}

/// `surfaces.rank`: whether a rank can be read, or the first reason why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RankSurface {
    /// `[rank] seeds` is empty.
    #[serde(rename = "no_seeds")]
    NoSeeds,
    #[serde(rename = "no_converged_run")]
    NoConvergedRun,
    /// The graph needs more than `memory` / 16, so the job does not run.
    #[serde(rename = "over_memory_bound")]
    OverTheMemoryBound,
    #[serde(rename = "ready")]
    Ready,
}

/// `surfaces.nip85`: where the NIP-85 assertions go.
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
