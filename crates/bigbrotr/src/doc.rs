//! The documents that the binary itself defines (docs/spec/cli.md#json-contract), and the list of every document
//! type that `bigbrotr schema json` prints: core's, each `*Cmd`'s, and these.

use bigbrotr_core::doc::{self as core_doc, Document, schema_of};
use bigbrotr_query::config::{CollectPlan, DiskPlan, FilterPlan, MemorySplit, TrafficPlan};
use bigbrotr_store::StoreCmd;
use bigbrotr_store::applied::Applied;
use bigbrotr_store::ops::apply_steps;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::around::Around;
use crate::config::edit::{Change, Probe, probes};
use crate::config::exposed::ExposedDoc;
use crate::config::{
    self, Changes, Checked, Config, Derived, DiskFreeMin, Finding, HistoryDownload, IndexRow,
    Layout, Setting, Text, index_bytes, kinds,
};
use crate::deploy::FilesPlan;
use crate::render::form::{disk_size, range};

/// Every document type of the binary, by the name that `schema json` takes.
pub(crate) fn documents() -> Vec<Document> {
    let own = [
        Document {
            name: "migrate",
            major: 1,
            schema: schema_of::<MigrateDoc>,
        },
        Document {
            name: "config.check",
            major: 1,
            schema: schema_of::<ConfigCheckDoc>,
        },
        Document {
            name: "config_keys",
            major: 1,
            schema: schema_of::<config::ConfigKeysDoc>,
        },
        Document {
            name: "alert_rules",
            major: 1,
            schema: schema_of::<crate::alerts::AlertRulesDoc>,
        },
        Document {
            name: "config.env",
            major: 1,
            schema: schema_of::<crate::deploy::ConfigEnvDoc>,
        },
        Document {
            name: "upgrade",
            major: 1,
            schema: schema_of::<crate::upgrade::UpgradeDoc>,
        },
        Document {
            name: "init",
            major: 1,
            schema: schema_of::<crate::init::InitDoc>,
        },
        Document {
            name: "init.secrets",
            major: 1,
            schema: schema_of::<crate::init::SecretsDoc>,
        },
        Document {
            name: "report",
            major: 1,
            schema: schema_of::<crate::report::ReportDoc>,
        },
        Document {
            name: "relay.probe",
            major: 1,
            schema: schema_of::<crate::probe::ProbeDoc>,
        },
        Document {
            name: "relay.add",
            major: 1,
            schema: schema_of::<crate::relay::AddDoc>,
        },
        Document {
            name: "relay.block",
            major: 1,
            schema: schema_of::<crate::relay::BlockDoc>,
        },
        Document {
            name: "relay.unblock",
            major: 1,
            schema: schema_of::<crate::relay::UnblockDoc>,
        },
        Document {
            name: "relay.alias",
            major: 1,
            schema: schema_of::<crate::relay::AliasDoc>,
        },
        Document {
            name: "relay.sync",
            major: 1,
            schema: schema_of::<crate::relay::SyncDoc>,
        },
        Document {
            name: "relay.normalize",
            major: 1,
            schema: schema_of::<crate::relay::NormalizeDoc>,
        },
        Document {
            name: "relay.discover",
            major: 1,
            schema: schema_of::<crate::relay::DiscoverDoc>,
        },
        Document {
            name: "keys",
            major: 1,
            schema: schema_of::<crate::key::ShowDoc>,
        },
        Document {
            name: "key.new",
            major: 1,
            schema: schema_of::<crate::key::WrittenDoc<crate::key::NewFormat>>,
        },
        Document {
            name: "key.import",
            major: 1,
            schema: schema_of::<crate::key::WrittenDoc<crate::key::ImportFormat>>,
        },
        Document {
            name: "open",
            major: 1,
            schema: schema_of::<crate::open::OpenDoc>,
        },
        Document {
            name: "token.new",
            major: 1,
            schema: schema_of::<crate::token::NewDoc>,
        },
        Document {
            name: "tokens",
            major: 1,
            schema: schema_of::<crate::token::ListDoc>,
        },
        Document {
            name: "maintain.rebuild",
            major: 1,
            schema: schema_of::<crate::rebuild::RebuildDoc>,
        },
        Document {
            name: "notify",
            major: 1,
            schema: schema_of::<crate::alerts::notify::NotifyDoc>,
        },
        Document {
            name: "notify.test",
            major: 1,
            schema: schema_of::<crate::alerts::notify::by_hand::NotifyTestDoc>,
        },
        Document {
            name: "status.collect",
            major: 1,
            schema: schema_of::<crate::status::parts::CollectDoc>,
        },
        Document {
            name: "status.history",
            major: 1,
            schema: schema_of::<crate::status::parts::HistoryDoc>,
        },
        Document {
            name: "status.disk",
            major: 1,
            schema: schema_of::<crate::status::parts::DiskDoc>,
        },
        Document {
            name: "status.relays",
            major: 1,
            schema: schema_of::<crate::status::relays::RelaysDoc>,
        },
        bigbrotr_query::config::DOCUMENT,
        Document {
            name: "status.backup",
            major: 1,
            schema: schema_of::<crate::status::backup::BackupDoc>,
        },
    ];
    core_doc::DOCUMENTS
        .iter()
        .copied()
        .chain(StoreCmd::documents())
        .chain(bigbrotr_census::CensusCmd::documents())
        .chain(bigbrotr_jobs::JobsCmd::documents())
        .chain(own)
        .collect()
}

// docs/spec/cli.md#migrate.
/// `bigbrotr.migrate/1`: the document of the store, which knows no key of the file, then what the release of this
/// binary changes in `bigbrotr.toml`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub(crate) struct MigrateDoc {
    #[serde(flatten)]
    pub(crate) store: bigbrotr_store::MigrateDoc,
    /// With `--dry-run`: the keys that this release adds and the file of `-c` does not write, and the keys of the file
    /// that this binary does not read; else `null`.
    pub(crate) config: Option<Changes>,
}

// docs/spec/config.md#config-check.
/// `bigbrotr.config.check/1`: every value used with its origin, what memory becomes, the errors and the warnings.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ConfigCheckDoc {
    // The first two keys of a command document: serde writes the fields in order.
    pub(crate) format: ConfigCheckFormat,
    /// No error, and no warning under `--strict`.
    pub(crate) ok: bool,
    /// The file as named on the command line or by `-c`.
    pub(crate) file: String,
    /// The first 8 hex digits of the SHA-256 of the file, the name that `status` and `init` give it; `null` when it
    /// was not read.
    pub(crate) hash: Option<String>,
    /// Empty when the file has an error.
    pub(crate) values: Vec<Setting>,
    /// The relays that collect reads by the registry now; `null`: it was not read, and the counts are those of the seed
    /// list.
    pub(crate) registry_relays: Option<u64>,
    /// `null` when the file has an error.
    pub(crate) memory: Option<MemorySplit>,
    /// `null` when the file has an error.
    pub(crate) collect: Option<CollectPlan>,
    /// `null` when the file has an error.
    pub(crate) disk: Option<DiskPlan>,
    /// `null` when the file has an error.
    pub(crate) traffic: Option<TrafficPlan>,
    /// `null` when the file has an error.
    pub(crate) estimate: Option<EstimateDoc>,
    /// `null` with `keep = "off"`, or when the file has an error.
    pub(crate) keep: Option<KeepPlan>,
    /// `null` with `enabled = false` in `[census.publish]`, or when the file has an error.
    pub(crate) publish: Option<PublishPlan>,
    /// `null` with no `[rank] seeds`, or when the file has an error.
    pub(crate) rank: Option<RankPlan>,
    /// What the REQ and NEG-OPEN filters ask for; `null` when the file has an error.
    pub(crate) filters: Option<FilterPlan>,
    /// The level of each kind of `--kinds`, and the rule that decides it; empty without `--kinds`.
    pub(crate) kinds: Vec<KindLine>,
    /// The `User-Agent` that relays see, and whether it names an operator contact.
    pub(crate) relays_see: String,
    /// What the installation serves and sends with these values; `null` when the file has an error.
    pub(crate) exposed: Option<ExposedDoc>,
    /// Every role that runs has loaded what the install folder gives it now; `null` with no role to compare.
    pub(crate) config_applied: Option<bool>,
    /// The roles that run something else, which the command of `apply` starts again.
    pub(crate) not_applied: Vec<String>,
    /// The start of the collect that runs something else; `null` when it does not, or no collect is compared.
    pub(crate) collect_since_ms: Option<i64>,
    /// Each key whose value is another than in the file that the last `config env` read. Empty outside an install
    /// folder.
    pub(crate) changes: Vec<Change>,
    /// The one way to apply the file; empty when every role runs it and the generated files are current.
    pub(crate) apply: Vec<String>,
    /// The checks from another network once `apply` has run, when the file makes the installation public and it has a
    /// public name; else empty.
    pub(crate) then: Vec<Probe>,
    /// The open setup gaps (`backup none`, `notify off`, `heartbeat off`, `ranking off: …`); empty when none is open.
    /// Never a warning.
    pub(crate) setup: Vec<String>,
    /// The install folder around the file; `null` when the working folder is not the one of this file, or when the file
    /// or the folder has an error.
    pub(crate) files: Option<FilesPlan>,
    /// What is wrong in the file; empty when nothing is.
    pub(crate) errors: Vec<Finding>,
    /// What is allowed and probably not wanted; empty when there is nothing.
    pub(crate) warnings: Vec<Finding>,
    /// Facts that never change the exit code.
    pub(crate) notes: Vec<String>,
}

/// The install folder around the file, for `config check`.
pub(crate) struct Install {
    pub(crate) files: FilesPlan,
    pub(crate) applied: Applied,
    pub(crate) changes: Vec<Change>,
    /// `deploy::env::public_name`.
    pub(crate) public_name: Option<String>,
}

// docs/spec/config.md#keep.
/// What `keep` takes from the record.
#[derive(Debug, Default, Serialize, JsonSchema)]
pub(crate) struct KeepPlan {
    /// The value as the file writes it: `18 months`, `390GB`.
    pub(crate) written: String,
    /// The record was read. `false`: what depends on it is `null`.
    pub(crate) read: bool,
    /// The first `created_at` month that stays, `YYYY-MM`; `null` with a size while the record holds no month.
    pub(crate) first_kept: Option<String>,
    /// The next month that goes, and the time from which maintain removes it; `null` when no month goes.
    pub(crate) next: Option<bigbrotr_core::doc::KeepNext>,
    /// With a size: the bytes by which the data stays above it once every month that goes is gone (estimate).
    pub(crate) above_bytes: Option<u64>,
    /// With a size: the bytes of the locators of removed months, which their rebuild frees.
    pub(crate) waiting_bytes: Option<u64>,
    /// The bytes of the 3 newest months, when they alone are above the size: no month goes.
    pub(crate) newest_bytes: Option<u64>,
    /// With a size: the free space when the ClickHouse data reaches it.
    pub(crate) free_at_size_bytes: Option<u64>,
    /// The free space at which history stops when the largest partition is a month of these events.
    pub(crate) history_guard_bytes: Option<u64>,
}

// docs/spec/nip66.md#enable.
/// The NIP-66 publication of the census.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct PublishPlan {
    /// `[census.publish] key_file`; `null`: `identity_key` signs.
    pub(crate) key_file: Option<String>,
    /// The permission bits of the file of the key, as `0600`.
    pub(crate) key_mode: Option<String>,
    /// The npub that signs the events.
    pub(crate) key: String,
    /// The access mode of the relay interface that serves them; `null`: `[serve] surfaces` has no `"relay"`.
    pub(crate) served: Option<String>,
    /// The relays that the census pushes to; `[]`: the relay interface alone serves them.
    pub(crate) relays: Vec<PublishRelay>,
    /// The tags of the smallest 30166 of a relay that answered every check.
    pub(crate) smallest_tags: usize,
    /// The bytes of the `EVENT` message of it.
    pub(crate) smallest_bytes: usize,
    /// The seconds between two 30166 of one relay.
    pub(crate) report_every_s: i64,
    /// The active relays of the registry with health `up`, each with a 30166; `null`: the registry was not read.
    pub(crate) relays_up: Option<u64>,
    /// The 30166 of a day for them; `null` as `relays_up`.
    pub(crate) reports_per_day: Option<u64>,
    /// The checks that the 10166 lists.
    pub(crate) checks: Vec<String>,
    /// The events have the extended facts too, as extra tags.
    pub(crate) extended: bool,
    /// `[identity] name`, the name of the kind 0; `null`: it has none.
    pub(crate) name: Option<String>,
    /// The events have the place of a relay as `g` tags: there is a `[census] geo_database`.
    pub(crate) places: bool,
    /// `vantage = "auto"`: the census finds the place of the egress address in `geo_database`.
    pub(crate) vantage_auto: bool,
    /// The geohash that the 10166 says; `null`: none, or with `vantage_auto` not known here.
    pub(crate) vantage: Option<String>,
}

// docs/spec/nip66.md#size.
/// One relay of `[census.publish] relays`, with the limits of its stored NIP-11 document.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct PublishRelay {
    #[serde(rename = "relay")]
    pub(crate) url: String,
    /// `null`: it states none, or none was read.
    pub(crate) max_event_tags: Option<u64>,
    /// `null`: it states none, or none was read.
    pub(crate) max_message_length: Option<u64>,
    /// `false`: a limit of it is below the smallest event, so it gets the other events alone.
    pub(crate) gets_30166: bool,
}

// docs/spec/config.md#rank.
/// The ranking from the seeds of the file, and its NIP-85 publication.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RankPlan {
    /// The seed keys, each counted once.
    pub(crate) seeds: u64,
    /// `rank_runs.seeds_hash`, 64 hex digits: the SHA-256 of the seed keys in byte order.
    pub(crate) seeds_sha256: String,
    /// The number of the algorithm.
    pub(crate) algorithm: u16,
    /// The most memory of the ranking job, a part of what maintain has.
    pub(crate) bound_bytes: u64,
    /// The newest run that converged, by any seeds; `null`: there is none, or the runs were not read.
    pub(crate) last_run: Option<u32>,
    /// The keys above the uniform score in it.
    pub(crate) floor: Option<u64>,
    /// `null` with `enabled = false` in `[rank.publish]`.
    pub(crate) publish: Option<RankPublishPlan>,
}

// docs/spec/nip85.md#enable.
/// Who signs the NIP-85 assertions and where they go.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct RankPublishPlan {
    /// The permission bits of the file `nip85_key`, as `0600`.
    pub(crate) secret_mode: Option<String>,
    /// The npub that signs the assertions of the view of these seeds.
    pub(crate) service_key: String,
    /// Why it is not the service key of the newest run that has one; `null`: it is the same, or the runs were not read.
    pub(crate) service_key_new: Option<String>,
    /// The access mode of the relay interface that serves the assertions; `null`: `[serve] surfaces` has no `"relay"`.
    pub(crate) served: Option<String>,
    /// The relays that the census pushes to; `[]`: the relay interface alone serves them.
    pub(crate) relays: Vec<String>,
    /// The events of the first push, by the floor set of `last_run`; `null`: it is not known, or nothing is pushed.
    pub(crate) first_push_events: Option<u64>,
    /// Their bytes (estimate).
    pub(crate) first_push_bytes: Option<u64>,
}

// docs/spec/config.md#filters.
/// One kind of `--kinds`.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct KindLine {
    /// The kind number.
    pub(crate) kind: u16,
    /// `full`, `lean`, `meta` or `skip`.
    pub(crate) level: String,
    /// The rule that decides it, as the file writes it: `"7" = "meta"`, `ephemeral: skip unless named`.
    pub(crate) rule: String,
    /// `<file>:<line>` or `default`.
    pub(crate) origin: String,
    /// The NIP-01 class: `regular`, `replaceable`, `ephemeral`, `addressable` or `(none)`.
    pub(crate) class: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) enum ConfigCheckFormat {
    #[serde(rename = "bigbrotr.config.check/1")]
    V1,
}

// docs/spec/config.md#init-files.
/// What the installation will need, estimated from the seed list.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct EstimateDoc {
    /// `false`: every kind is `skip`, so collect does not run: the census measures the relays, no event is stored, and
    /// the numbers of events and of the disk are 0.
    pub(crate) collects: bool,
    /// The relays that collect will read.
    pub(crate) relays: u64,
    /// The computed need of the answers.
    pub(crate) memory_need_bytes: u64,
    /// A relay that is not on the seed list counts as one of the largest.
    pub(crate) events_per_day: u64,
    /// The relays are a choice from the seed list, which does not say how many of their events are the same:
    /// `events_per_day` and the sizes on the disk are an upper bound.
    pub(crate) events_at_most: bool,
    /// The `# date:` of the seed list; `null`: this build has none, and the file names its relays.
    pub(crate) seeds_date: Option<String>,
    /// Why the bytes of an event, of the disk and of the guard are `null`: the line of the header that is missing or
    /// wrong.
    pub(crate) bytes_unknown: Option<String>,
    /// The bytes of the stored events; `null` when the header of the seed list does not have them.
    pub(crate) bytes_per_event: Option<Groups>,
    /// The same without the contents above 16 KiB of kinds that people do not read. They are most of what differs
    /// between two archives, so the bytes are expected between these and those of `bytes_per_event`.
    pub(crate) bytes_per_event_low: Option<Groups>,
    /// The share of each kind group in the events of the network.
    pub(crate) event_share: Option<Shares>,
    /// Only some kinds of a group are stored, and the header knows no single kind: the bytes are an upper bound.
    pub(crate) at_most: bool,
    /// `null`: the seed list does not have every relay of the answer.
    pub(crate) month_bytes: Option<u64>,
    /// The same without the large contents that people do not read: the low end of the estimate.
    pub(crate) month_bytes_low: Option<u64>,
    /// The events that history will fetch; null when it is not known.
    pub(crate) history_events: Option<u64>,
    /// The disk that the events of history need, in bytes; null when it is not known.
    pub(crate) history_bytes: Option<u64>,
    /// The same without the large contents that people do not read: the low end of the estimate.
    pub(crate) history_bytes_low: Option<u64>,
    /// The bytes of `history_bytes` that `since` does not cut: the newest profile, contact list and relay list of each
    /// author from before it. 0 where `since` leaves none out; null when it is not known.
    pub(crate) history_present_bytes: Option<u64>,
    // docs/spec/deploy.md#target-room.
    /// What a backup target needs once history ended, by the high end of the estimate: the events of history and 1.3
    /// times those of a month, for the versions of the month in hand. `month_bytes` more each month. Null when it is not
    /// known.
    pub(crate) backup_target_bytes: Option<u64>,
    /// `disk_free_min` when the largest partition is a month of these events; `null` for a percent.
    pub(crate) disk_free_min_bytes: Option<u64>,
    /// The free space at which history stops when the largest partition is a month of these events; `null` also for a
    /// `disk_free_min` in percent.
    pub(crate) history_guard_bytes: Option<u64>,
    /// `null` when history does not fit, a number of it is not known, or nothing is stored.
    pub(crate) months_to_history_guard: Option<u64>,
    /// The bytes that live subscriptions receive in a month; null when it is not known.
    pub(crate) live_month_bytes: Option<u64>,
    /// `null`: `since = "none"`, or the seed list does not have every relay.
    pub(crate) history_download: Option<HistoryDownload>,
    /// The cost of the text index; `null` with search off.
    pub(crate) search: Option<SearchPlan>,
    /// What `content_max = "16KiB"` would save; `null` when the file leaves it out already, or no number is known.
    pub(crate) large_content: Option<LargePlan>,
}

// docs/spec/config.md#content-max.
/// The contents above 16 KiB of kinds that people do not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub(crate) struct LargePlan {
    /// Where the numbers come from.
    pub(crate) source: Source,
    /// The events that hold them; `null` for an estimate.
    pub(crate) events: Option<u64>,
    /// Their bytes on the disk, in the archive or in the history that this file asks for.
    pub(crate) bytes: u64,
    /// Their bytes in a month of new events; `null` for an archive.
    pub(crate) month_bytes: Option<u64>,
}

/// Where the numbers of the search or of the large contents come from. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    /// The seed list: the archive holds none, or was not read.
    Estimate,
    /// The text that the archive holds.
    Archive,
}

// docs/spec/config.md#search-cost.
/// What the search takes: its column and its text index.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(crate) struct SearchPlan {
    pub(crate) source: Source,
    /// Why the numbers are `null`.
    pub(crate) unknown: Option<String>,
    /// The disk for the text of the archive, or of the history that this file asks for.
    pub(crate) disk_bytes: Option<u64>,
    /// The disk for a month of new events; `null` for an archive.
    pub(crate) month_bytes: Option<u64>,
    /// The text of the largest part of `events`, uncompressed; the text of a month before there is data.
    pub(crate) largest_text_bytes: Option<u64>,
    /// The memory of the index for such a part.
    pub(crate) index_memory_bytes: Option<u64>,
    /// The `memory` that holds it; `null` when the file sets the part of ClickHouse below it.
    pub(crate) memory_bytes: Option<u64>,
    /// The part has more text than any that was measured: the two numbers of memory are the least.
    pub(crate) at_least: bool,
    /// The numbers are an upper bound: those of every kind, for the seed list does not know those of the listed ones, or
    /// those of `events_at_most`.
    pub(crate) at_most: bool,
}

impl SearchPlan {
    /// `content`: the compressed bytes of the text; `month`: those of a month of new events; `largest`: the text of the
    /// largest part.
    pub(crate) fn of(
        source: Source,
        content: u64,
        month: Option<u64>,
        largest: u64,
        layout: &Layout,
    ) -> SearchPlan {
        let row = IndexRow::of(largest);
        SearchPlan {
            source,
            unknown: None,
            disk_bytes: Some(index_bytes(content)),
            month_bytes: month.map(index_bytes),
            largest_text_bytes: Some(largest),
            index_memory_bytes: Some(row.index),
            memory_bytes: row.memory(layout),
            at_least: largest > row.text,
            at_most: false,
        }
    }

    fn estimate(text: &Result<Text, String>, layout: &Layout) -> SearchPlan {
        match text {
            Ok(t) => SearchPlan {
                at_most: t.at_most,
                ..SearchPlan::of(
                    Source::Estimate,
                    t.history,
                    Some(t.month),
                    t.largest,
                    layout,
                )
            },
            Err(why) => SearchPlan {
                source: Source::Estimate,
                unknown: Some(why.clone()),
                disk_bytes: None,
                month_bytes: None,
                largest_text_bytes: None,
                index_memory_bytes: None,
                memory_bytes: None,
                at_least: false,
                at_most: false,
            },
        }
    }
}

// docs/spec/data.md#kind-group-ids.
/// Bytes per stored event, by kind group; 0 for a group that is not stored.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Groups {
    /// The bytes of an event of an encrypted kind.
    pub(crate) encrypted: u64,
    /// The bytes of an event of an application kind.
    pub(crate) app: u64,
    /// The bytes of an event of a social kind.
    pub(crate) social: u64,
    /// The bytes of an event of any other kind.
    pub(crate) other: u64,
    /// The whole record, over every stored event.
    pub(crate) total: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct Shares {
    /// The share of the encrypted kinds.
    pub(crate) encrypted: f64,
    /// The share of the application kinds.
    pub(crate) app: f64,
    /// The share of the social kinds.
    pub(crate) social: f64,
    /// The share of the other kinds.
    pub(crate) other: f64,
}

impl Groups {
    /// `groups` in the order of `Group::ALL`.
    fn of([encrypted, app, social, other]: [u64; 4], total: u64) -> Groups {
        Groups {
            encrypted,
            app,
            social,
            other,
            total,
        }
    }
}

impl EstimateDoc {
    /// `about 610 to 673 GB`, each size by `text`; `at most 673 GB` for an upper bound.
    pub(crate) fn sized(
        &self,
        low: Option<u64>,
        high: u64,
        text: impl Fn(u64) -> String,
    ) -> String {
        if self.at_most {
            return format!("at most {}", text(high));
        }
        format!("about {}", range(text(low.unwrap_or(high)), text(high)))
    }

    /// What history takes on the disk, once.
    pub(crate) fn once(&self) -> Option<String> {
        Some(self.on_disk(self.history_bytes_low, self.history_bytes?))
    }

    /// What history takes beside the time from `since` on: the present state of people from before it.
    pub(crate) fn present(&self) -> Option<String> {
        let bytes = self.history_present_bytes.filter(|bytes| *bytes > 0)?;
        Some(format!(
            "of it {} are older profiles, contact and relay lists",
            disk_size(bytes)
        ))
    }

    /// What a month of new events takes on the disk.
    pub(crate) fn monthly(&self) -> Option<String> {
        Some(self.on_disk(self.month_bytes_low, self.month_bytes?))
    }

    /// `sized` for the disk of the events, whose number can be an upper bound too.
    fn on_disk(&self, low: Option<u64>, high: u64) -> String {
        match self.events_at_most {
            true => format!("at most {}", disk_size(high)),
            false => self.sized(low, high, disk_size),
        }
    }

    /// `free`: the bytes that the data folder can still take.
    pub(crate) fn of(config: &Config, derived: &Derived, free: Option<u64>) -> EstimateDoc {
        let share = |ppm: u64| crate::render::form::float(ppm) / 1e6;
        let per_event = derived.estimate.as_ref().ok().map(|e| &e.per_event);
        let disk = derived.estimate.as_ref().ok().and_then(|e| e.disk.as_ref());
        let guarded = disk.filter(|_| !matches!(config.disk_free_min, DiskFreeMin::Percent(_)));
        EstimateDoc {
            collects: derived.collects,
            relays: derived.load.relays,
            memory_need_bytes: derived.memory_need(),
            events_per_day: derived.load.events_per_day,
            events_at_most: derived.load.at_most,
            seeds_date: derived.seeds_date.clone(),
            bytes_unknown: derived.estimate.as_ref().err().cloned(),
            bytes_per_event: per_event.map(|p| Groups::of(p.groups, p.total())),
            bytes_per_event_low: per_event
                .map(|p| Groups::of(std::array::from_fn(|i| p.groups[i] - p.large[i]), p.low())),
            event_share: per_event.map(|p| Shares {
                encrypted: share(p.share[0]),
                app: share(p.share[1]),
                social: share(p.share[2]),
                other: share(p.share[3]),
            }),
            at_most: per_event.is_some_and(|p| p.at_most),
            month_bytes: disk.map(|d| d.month),
            month_bytes_low: disk.map(|d| d.month - d.large_month),
            backup_target_bytes: disk.map(|d| d.backup_target(config.backups)),
            history_events: disk.map(|d| d.history_events),
            history_bytes: disk.map(|d| d.history),
            history_bytes_low: disk.map(|d| d.history - d.large_history),
            history_present_bytes: disk.map(|d| d.present),
            disk_free_min_bytes: guarded.map(|d| d.refuse),
            history_guard_bytes: guarded.map(|d| d.guard),
            months_to_history_guard: guarded
                .filter(|_| derived.collects)
                .zip(free)
                .and_then(|(d, free)| d.months(free)),
            live_month_bytes: derived.load.known.then(|| derived.load.live_month()),
            history_download: derived.history_download.clone(),
            search: derived
                .text
                .as_ref()
                .map(|text| SearchPlan::estimate(text, &derived.layout)),
            large_content: disk.filter(|d| d.large_month > 0).map(|d| LargePlan {
                source: Source::Estimate,
                events: None,
                bytes: d.large_history,
                month_bytes: Some(d.large_month),
            }),
        }
    }
}

impl ConfigCheckDoc {
    /// `around`: `around::compare`; `asked`: the kinds of `--kinds`; `setup`: the open gaps (`config::setup_gaps`).
    /// The caller adds `exposed`.
    pub(crate) fn new(
        file: String,
        checked: Checked,
        around: Around,
        strict: bool,
        asked: &[u16],
        setup: Vec<String>,
        install: Option<Install>,
    ) -> ConfigCheckDoc {
        let (files, roles, changes, public) = match install {
            Some(i) => (Some(i.files), i.applied, i.changes, i.public_name),
            None => (None, Applied::default(), Vec::new(), None),
        };
        let not_applied = roles.not_applied();
        let stale = files.as_ref().is_some_and(|f| !f.generated_current);
        let name = std::path::Path::new(&file)
            .file_name()
            .map_or_else(|| file.clone(), |n| n.to_string_lossy().into_owned());
        let read = checked.valid.as_ref();
        let kinds: Vec<KindLine> = read
            .map(|(c, _)| {
                asked
                    .iter()
                    .map(|&k| {
                        let d = c.kinds.decide(k);
                        KindLine {
                            kind: k,
                            level: kinds::level_name(d.level).into(),
                            rule: d.rule,
                            origin: d
                                .line
                                .map_or_else(|| "default".into(), |l| format!("{name}:{l}")),
                            class: kinds::class_name(bigbrotr_core::Kind(k).class()).into(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let relays_see = read.map_or_else(
            || config::Identity::default().relays_see(),
            |(c, _)| c.identity.relays_see(),
        );
        let loaded = read.map(|(c, d)| config::loaded(c, d, Some(d)));
        let estimate = checked.valid.as_ref().map(|(config, derived)| {
            let free = files.as_ref().and_then(|f| f.free_bytes);
            let mut estimate = EstimateDoc::of(config, derived, free);
            if let Some(of_archive) = around.search {
                estimate.search = Some(of_archive);
            }
            estimate.large_content = around.large.or(estimate.large_content);
            estimate
        });
        let (memory, collect, disk, traffic, filters) = match loaded {
            Some(l) => (
                Some(l.memory),
                l.collect,
                Some(l.disk),
                Some(l.traffic),
                Some(l.filters),
            ),
            None => (None, None, None, None, None),
        };
        ConfigCheckDoc {
            format: ConfigCheckFormat::V1,
            ok: checked.errors.is_empty() && !(strict && !checked.warnings.is_empty()),
            file,
            hash: checked.hash,
            values: checked.values,
            registry_relays: around.relays,
            keep: around.keep,
            publish: around.publish,
            rank: around.rank,
            memory,
            collect,
            disk,
            traffic,
            estimate,
            filters,
            kinds,
            relays_see,
            exposed: None,
            config_applied: roles.all(),
            collect_since_ms: roles
                .collect_since_ms
                .filter(|_| roles.collect == Some(false)),
            then: read.map_or_else(Vec::new, |(config, _)| {
                probes(&changes, &config.serve, public.as_deref())
            }),
            changes,
            apply: if stale || !not_applied.is_empty() {
                apply_steps()
            } else {
                Vec::new()
            },
            not_applied: not_applied.into_iter().map(str::to_owned).collect(),
            setup,
            files,
            errors: checked.errors,
            warnings: checked.warnings,
            notes: checked.notes,
        }
    }

    /// docs/spec/cli.md#exit-codes: 2 with an error, 3 with a warning under `--strict`.
    pub(crate) fn exit(&self) -> u8 {
        if !self.errors.is_empty() {
            2
        } else if self.ok {
            0
        } else {
            3
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    /// Property: each name of `schema json` belongs to one type: `schema json` prints the first entry of a name, so
    /// a second entry is never printed. Source of truth: docs/spec/cli.md#json-contract, one schema name per shape.
    #[test]
    fn each_document_name_is_listed_once() {
        let mut seen = HashSet::new();
        let twice: Vec<&str> = super::documents()
            .into_iter()
            .map(|d| d.name)
            .filter(|name| !seen.insert(*name))
            .collect();
        assert_eq!(twice, Vec::<&str>::new());
    }

    /// The names in backquotes in `text`, outside its blocks of code.
    fn names(text: &str) -> impl Iterator<Item = &str> {
        let prose = text.split("```").step_by(2);
        let lines = prose.flat_map(str::lines);
        lines.flat_map(|line| line.split('`').skip(1).step_by(2))
    }

    fn is_name(text: &str) -> bool {
        let of_name = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
        text.starts_with(|c: char| c.is_ascii_lowercase()) && text.chars().all(of_name)
    }

    /// Whether `a.b` is a file, a view, a table, a column or a counter of the kernel.
    fn is_of_another(name: &str) -> bool {
        const FILES: [&str; 9] = [
            ".toml",
            ".restored",
            ".md",
            ".json",
            ".yaml",
            ".html",
            ".txt",
            ".gz",
            ".sql",
        ];
        const NAMESPACES: [&str; 2] = ["bb.", "system."];
        const OTHERS: [&str; 3] = ["memory.current", "users.d", "collect_stop.clean"];
        FILES.iter().any(|end| name.ends_with(end))
            || NAMESPACES.iter().any(|start| name.starts_with(start))
            || OTHERS.contains(&name)
    }

    /// Property: each field that the specification of the pages and of the terminal names is a key of a document, so no
    /// page and no text is drawn from a field that nothing gives: every `a.b`; every single name of a column "Reads",
    /// a key of the documents of its page; and every one of a column "Field of", a key of that document. The names in
    /// brackets are not looked at: the tables are there. No field waits for its document. Source of truth: the schemas of
    /// the documents.
    #[test]
    fn every_drawn_field_exists() {
        let mut of: HashMap<&str, HashSet<String>> = HashMap::new();
        for document in super::documents() {
            of.insert(document.name, ends_of(&(document.schema)()));
        }
        // what `relay show` adds to the document (`RelayShown`)
        let shown = of.get_mut("relay").unwrap();
        shown.extend(ends_of(&schemars::schema_for!(crate::status::RelayNow)));
        shown.extend(["now", "collect", "auth"].map(str::to_owned));
        let has = |documents: &[&str], name: &str| documents.iter().any(|d| of[*d].contains(name));
        let all: Vec<&str> = of.keys().copied().collect();
        let web = include_str!("../../../docs/spec/web.md");
        let cli = include_str!("../../../docs/spec/cli.md");
        let (mut read, mut none) = (0, Vec::new());
        for (file, text) in [("web.md", web), ("cli.md", cli)] {
            assert!(!text.contains("provisional"), "{file}");
            let dotted = names(text)
                .map(|name| name.replace("[]", ""))
                .filter(|name| {
                    name.contains('.') && name.split('.').all(is_name) && !is_of_another(name)
                });
            for name in dotted {
                read += 1;
                none.extend((!has(&all, &name)).then(|| format!("{file}: {name}")));
            }
        }
        for (page, name) in columns(web, |cell| cell == "Reads") {
            read += 1;
            let documents: &[&str] = match page {
                "Relay page" => &["relay", "stats.relay", "meta"],
                "Author page" => &["author", "meta"],
                _ => &all,
            };
            none.extend((!has(documents, name)).then(|| format!("{page} reads {name}")));
        }
        let mut of_a_command = 0;
        for document in &all {
            let heading = format!("Field of `bigbrotr.{document}/1`");
            for (_, name) in columns(cli, |cell| cell == heading) {
                of_a_command += 1;
                none.extend((!has(&[*document], name)).then(|| format!("{heading}: {name}")));
            }
        }
        assert!(of_a_command > 30, "{of_a_command}");
        assert!(none.is_empty(), "no document has them: {none:#?}");
        assert!(read > 100, "{read}");
    }

    /// Every key of a schema, with each end of its path: `a.b.c`, `b.c`, `c`.
    fn ends_of(schema: &schemars::Schema) -> HashSet<String> {
        let mut ends = HashSet::new();
        for path in bigbrotr_core::doc::keys(schema.as_value()).into_keys() {
            let path = path.replace("[]", "");
            let of_path = path.match_indices('.').map(|(i, _)| &path[i + 1..]);
            ends.extend(of_path.map(str::to_owned));
            ends.insert(path);
        }
        ends
    }

    /// The single names of each column of `text` whose heading `is_it`, outside its brackets, each with the title over its
    /// table.
    fn columns(text: &str, is_it: impl Fn(&str) -> bool) -> Vec<(&str, &str)> {
        let mut found = Vec::new();
        let (mut title, mut place) = ("", None);
        for line in text.lines() {
            let line = line.trim_start();
            if !line.starts_with('|') {
                place = None;
                if line.starts_with('#') {
                    title = line.trim_start_matches('#').trim();
                }
                continue;
            }
            let mut cells = line.split('|').map(str::trim);
            match place {
                None => place = Some(cells.position(&is_it)),
                Some(None) => {}
                Some(Some(at)) => {
                    let cell = cells.nth(at).unwrap_or_default();
                    // a bracket opens and closes inside one cell
                    let outside =
                        cell.split('(')
                            .enumerate()
                            .map(|(i, part)| match part.rsplit_once(')') {
                                Some((_, after)) if i > 0 => after,
                                None if i > 0 => "",
                                _ => part,
                            });
                    let of_cell =
                        (outside.flat_map(names)).filter(|name| is_name(name) && *name != "null");
                    found.extend(of_cell.map(|name| (title, name)));
                }
            }
        }
        found
    }
}
