//! `bigbrotr doctor`: the engines, the schema, the data counts, the six record invariants, the parts of the record
//! tables and the free disk; then one finding per problem and their count (docs/spec/cli.md#doctor). It writes
//! nothing. The two invariants that read the record come from `invariant_day` for the days that the day job checked and
//! are read on the record for the open days; a closed day that it has not checked is named, and `--full` reads every
//! day. Without `--full` each read has a bound, and over it `doctor` reads a part and names it
//! (docs/spec/cli.md#doctor-bound).

mod backup;
mod day;
mod open;
mod parts;
mod probe;

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{MissingWord, SetupGap, Sightings, Verdict, every_key_required};
use bigbrotr_core::service::{self, Service};
use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use day::{CHECKS, Days, Limits};
pub use day::{
    Day, closed_days, is_closed, last_closed, last_removal, off_days, put_checks, unread_folder,
};
pub(super) use day::{memory_of, unsighted_from};
pub use open::InvariantsPart;
pub use parts::{Parts, broken_parts};
pub use probe::{DiskSpeed, DiskState, HostProbe, MemoryRoom, ProcessorSpeed};

use super::apply_steps;
use super::progress::{self, Bar};
use super::prune::{Run, kept};
use super::stop::Stop;
use super::{Facts, PER_PARTITION, rebuild, reconcile, restore};
use crate::applied::{self, Applied, File};
use crate::calendar;
use crate::canon;
use crate::client::Client;
use crate::disk_sync::EpochSync;
use crate::locator::Locator;
use crate::migrations::{self, Mode, Step};
use crate::pg::Again;
use crate::pg::lock;
use crate::pg::rows::batch;
use crate::pg::rows::epoch_journal::{self, Journal};
use crate::pg::rows::governor::{self, Bulk};
use crate::pg::rows::invariant_day::{self, Invariant as DayCheck};
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::role_status;
use crate::writer::live_journals;
use crate::writer::{Lane, Lanes};
use crate::{Engine, Error, Store, ch_error, disk, pg_error};

/// What `doctor` found. A section that was not checked is absent, never null.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DoctorDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: DoctorFormat,
    /// No finding is a problem and, with `--strict`, none a warning.
    pub ok: bool,
    /// Whether a person may stop the run, and what a stop leaves; only with `--full`, which runs long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
    // docs/spec/cli.md#judges.
    /// `verdict` of `bigbrotr.status/1`: whether the installation works, which no check of the record says. Absent when
    /// no status row can be read, as before the first start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// Absent when no census runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub census: Option<CensusRounds>,
    /// Absent when the working folder is not the install folder of the file of `-c` (v0.3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<ConfigState>,
    pub engines: Engines,
    /// The migrations of each engine.
    pub schema: Schemas,
    /// `null` while a migration is pending: the record tables may not exist yet.
    pub data: Option<Data>,
    /// `null` while a migration is pending.
    pub invariants: Option<Invariants>,
    // docs/spec/data.md#prune-kept.
    /// The events with no sighting that `prune --import` kept, as collect can have received them with no trace:
    /// `events_without_sighting` counts none of them. Absent when there is none, and while a migration is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events_kept_by_prune: Option<u64>,
    /// The last insert day whose two record checks come from `invariant_day`, `YYYY-MM-DD`; the open days were read on
    /// the record by this run. Absent when no closed day is stored, and with `--full`, which reads every day on the
    /// record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invariants_checked_to: Option<String>,
    /// The closed insert days that the two record checks do not cover: the day job has not reached them yet. Absent
    /// when there is none, and with `--full`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invariants_not_checked: Option<NotChecked>,
    /// The part of the open insert days that this run checked, when they have more rows than its bound: `--full` checks
    /// all. Absent when it checked all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invariants_part: Option<InvariantsPart>,
    /// Broken or unexpected parts of record tables that the engine set aside; absent while a migration is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detached_parts: Option<u64>,
    /// The daily part snapshot against the active parts; absent with no snapshot or while a migration is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<Parts>,
    pub disk: DiskFree,
    /// The speed of this host against the need of the configured relays; only with `--probe`, which measures it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<HostProbe>,
    /// Absent with no backup target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupState>,
    /// The parts of the installation that are not set up, as in `bigbrotr.status/1`: neither a warning nor a problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<Vec<SetupGap>>,
    /// The bind folders that another uid owns, so a service of the installation cannot write in them; absent with none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrong_folders: Option<Vec<String>>,
    /// The `prune` or `keep` action that is `running` in `prune_log`; absent when none is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prune: Option<PruneInProgress>,
    /// One finding per problem or warning, with the commands to go on.
    pub findings: Vec<Finding>,
    pub summary: Summary,
}

/// The key of the finding on the roles that do not run.
pub const ROLES_STOPPED: &str = "roles_stopped";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum DoctorFormat {
    #[serde(rename = "bigbrotr.doctor/1")]
    V1,
}

/// How far the census is: a fact, no check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CensusRounds {
    /// The end of its newest round of checks, one every 5 min; null before the first.
    pub last_round_ms: Option<i64>,
}

/// Closed insert days with no stored check, `YYYY-MM-DD`, both ends included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NotChecked {
    /// The first of the days.
    pub from: String,
    /// The last of the days.
    pub to: String,
}

// docs/spec/config.md#reload.
/// The file of `-c` and whether the roles run it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub struct ConfigState {
    /// The path of the file, as `-c` names it.
    pub path: String,
    /// The first 8 hex digits of the SHA-256 of its bytes; null when it cannot be read.
    pub hash: Option<String>,
    /// `config check` finds no error in it.
    pub valid: bool,
    /// Every role that runs has loaded what the install folder gives it now; null with no role to compare. The finding
    /// `config` names the roles that have not.
    pub config_applied: Option<bool>,
    /// No input of `config env` changed after its last run; null with an error in the file or in the folder.
    pub generated_current: Option<bool>,
}

/// A doctor that runs has reached both engines: an engine that does not answer is exit 1 before any document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Engines {
    /// What ClickHouse said.
    pub clickhouse: EngineState,
    /// What PostgreSQL said.
    pub postgres: EngineState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EngineState {
    /// The engine answered.
    pub reachable: bool,
    /// The version that the server reports, `26.8.1.1` or `18.1`.
    pub version: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Schemas {
    /// The migrations of ClickHouse.
    pub clickhouse: SchemaState,
    /// The migrations of PostgreSQL.
    pub postgres: SchemaState,
    // docs/spec/data.md#statistics-file.
    /// The statistics tables of ClickHouse are those of this binary. `false`: of another build, or `migrate` stopped in
    /// them.
    pub statistics: bool,
    // docs/spec/data.md#views-file.
    /// The views, the rights and the limits of ClickHouse are those of this binary. `false`: of another build, or
    /// `migrate` stopped in them.
    pub views: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaState {
    /// The last migration that the ledger holds; 0 for none.
    pub applied: u32,
    /// The last migration that this binary knows.
    pub expected: u32,
    // docs/spec/data.md#migrations.
    /// Every ledger row names a file of this binary with its fingerprint. A ledger that differs is exit 2 before any
    /// document, as in every command.
    pub hashes_match: bool,
}

// docs/spec/data.md#exact-counts.
/// How much the record holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Data {
    /// `false`: over the bound of a run without `--full`, `events` counts the rows of the parts, where a row that no
    /// merge has joined yet is there more than once.
    pub exact: bool,
    /// The events of the record, each id once when `exact`.
    pub events: u64,
    /// The one count of sightings, their relays and the first and the last arrival, as in `bigbrotr.status/1`.
    pub sightings: Sightings,
}

// docs/spec/data.md#write-chain.
/// Rules that the record holds to; each counts the rows that break it and must be 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Invariants {
    /// Event keys `(created_at, id)` of `sightings` with no row in `events`.
    pub sightings_without_event: u64,
    // docs/spec/data.md#write-chain.
    /// The events with no sighting, without those of the days and the months that keep no sighting. An event whose
    /// sighting the next start of collect writes is a warning, not counted here.
    pub events_without_sighting: u64,
    /// Final `sessions` rows whose `ended` is after W, the `w` of the newest `batch` row of collect: a claim of
    /// coverage that no acknowledged epoch holds.
    pub sessions_beyond_data: u64,
    // docs/spec/collect.md#start-stop-crash.
    /// Cursors after W, which `reconcile` moves back to it.
    pub cursors_beyond_acknowledged: u64,
    /// Relays that a `sightings` or `sessions` row cites with no copy in the ClickHouse table `relays`.
    pub relays_missing_in_clickhouse: u64,
    /// PostgreSQL sequences whose next value gives an id that ClickHouse already holds: `relay` against
    /// `relays.id`, `session_id` (blocks of 1,000) against `sessions.id`, `import_id` against `imports.id`,
    /// `sightings.src` and the runs that `prune --import` removed, `rank_run` against `rank_runs.run`.
    pub identity_sequences_behind_data: u64,
}

// docs/spec/data.md#prune-restart.
/// An action of `prune_log` that stopped in the middle or runs now. While it is there, `sightings_without_event` and
/// `events_without_sighting` keep their values and count as no problem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PruneInProgress {
    /// The `prune_log` id.
    pub id: u64,
    /// The form: the `what` of its row, `months` (`--before`), `keep`, `provenance`, `kind`, `level`, `author`, `id` or
    /// `import`.
    pub what: String,
    /// The months of a drop (`months`, `provenance`), `YYYYMM`; 0 is every `created_at` before 2020. Empty for the
    /// other forms.
    pub months: Vec<u32>,
    /// The last step finished, 0 to 3.
    pub step: u8,
}

// docs/spec/flow.md#disk.
/// The disk of the record, with the thresholds of `disk_free_min` (`Facts`) on the record now (`disk::thresholds`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DiskFree {
    pub free_bytes: u64,
    /// The free part of the file system, 0 to 1.
    pub free_ratio: f64,
    /// Below this free space ClickHouse refuses inserts. The three guards are absent when the app read no
    /// `disk_free_min`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refuse_bytes: Option<u64>,
    /// Below it every live subscription closes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_guard_bytes: Option<u64>,
    /// Below it history, rebuilds, compaction and `backup verify` stop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_guard_bytes: Option<u64>,
    /// How the rows of an epoch come onto the disk; absent while a migration is pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch_sync: Option<EpochSync>,
}

// docs/spec/deploy.md#backup-verify.
/// The backup at its target and the `backup verify` cycle; absent with no target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupState {
    /// The kind of the target, `file` or `s3`: never its path, bucket or credentials.
    pub target: String,
    /// The start of the newest complete backup, to the minute of its id; `null` with none.
    pub last_ok_ms: Option<i64>,
    /// The daily proof of the newest backup.
    pub verify: VerifyState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VerifyState {
    /// The partitions of the newest backup proven in the current cycle, and all its partitions.
    pub cycle_done: u64,
    /// The partitions of the newest backup.
    pub cycle_total: u64,
    /// The newest failed proof; `null` with none.
    pub last_failure_ms: Option<i64>,
    /// The start of the last proven backup: every partition and PostgreSQL file of the newest one was proven on it or on
    /// a later one. `null` while a partition has no passed proof.
    pub last_proven_ms: Option<i64>,
    /// The partitions of the newest backup with no passed proof.
    pub unproven: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    /// What the finding is about, as a path: a key of this document (`invariants.sessions_beyond_data`), or a setting
    /// of `bigbrotr.toml` (`serve.access`).
    pub key: String,
    pub severity: Severity,
    /// What was found, with the number.
    pub detail: String,
    /// The ways forward, the most likely first. None deletes data.
    pub fix: Vec<String>,
}

/// A bind folder that another uid owns, as the app found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrongFolder {
    pub path: String,
    pub detail: String,
    pub fix: Vec<String>,
}

/// How bad a finding is: a `warning` does not fail the command, but under `--strict`. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Problem,
    Warning,
}

/// The checks of this run: each engine, each schema and, when measured, each invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Summary {
    /// The checks that passed.
    pub ok: u32,
    /// The checks that gave a warning.
    pub warn: u32,
    /// The checks that failed.
    pub fail: u32,
}

/// A finding names at most this many stored insert days one by one.
const STORED_DAYS_NAMED: usize = 5;
/// The fix of the three invariants that `reconcile` repairs (docs/spec/cli.md#doctor); `RECONCILE_AGAIN` follows it.
pub const RECONCILE: &str = "bigbrotr reconcile: repairs this from the record and deletes nothing; then bigbrotr doctor shows 0";
const RECONCILE_AGAIN: &str = "bigbrotr doctor --report > report.json: if it comes back after reconcile, open an issue and attach the file";
/// The fix of an invariant that no command repairs: the record lost rows that it acknowledged.
const REPORT: &str = "bigbrotr doctor --report > report.json: open an issue and attach the file";

/// What a run of doctor reads besides the engines: the bound of its wait for the epoch in flight, the insert day of
/// today, `--full`, and the facts outside the store that the app gives (`Facts`).
pub struct Args {
    pub wait: Duration,
    pub today: Day,
    pub full: bool,
    /// The most rows of a read without `--full` before `doctor` reads less (docs/spec/cli.md#doctor-bound).
    pub rows: u64,
    /// The time of the sample that the read of part of the open days takes.
    pub sample: Duration,
    pub disk_free_min: Option<disk::DiskFreeMin>,
    /// The ClickHouse share of `[resources] memory` in bytes, which sets the memory limit of the reads of the record
    /// checks (`day::memory`); `None` with no checked configuration file.
    pub clickhouse_share: Option<u64>,
    /// The backup target, or the error that reading it gave; `None` with no target.
    pub target: Option<Result<crate::ops::backup::target::Target, Error>>,
}

impl Args {
    /// The run of a test: today, no `--full`, `disk_free_min` "auto", no ClickHouse share, no backup target, and
    /// `wait` in place of `ACK_WAIT`, so a test takes the bound away, or reaches it, with no wall clock.
    #[cfg(feature = "testkit")]
    pub fn waiting(wait: Duration) -> Args {
        Args {
            wait,
            today: day::today(),
            full: false,
            rows: day::ROWS,
            sample: Duration::from_secs(3_600),
            disk_free_min: Some(disk::DiskFreeMin::Auto),
            clickhouse_share: None,
            target: None,
        }
    }
}

/// `doctor`, with the facts outside the store that the app gives (`Facts`): `disk_free_min` and the ClickHouse share of
/// the checked configuration file, the backup target, and what stands in front of serve.
pub async fn run(store: &Store, full: bool, facts: &Facts) -> Result<DoctorDoc, Error> {
    let mut doc = check(
        store,
        Args {
            wait: ACK_WAIT,
            today: day::today(),
            full,
            rows: day::ROWS,
            sample: open::TIME,
            disk_free_min: facts.config.as_ref().map(|c| c.disk_free_min),
            clickhouse_share: facts.config.as_ref().map(|c| c.clickhouse_share),
            target: match facts.target() {
                Err(Error::NoBackupTarget) => None,
                read => Some(read),
            },
        },
    )
    .await?;
    doc.setup.clone_from(&facts.setup);
    if let Some(file) = &facts.file {
        doc.compare(file, applied(store, file).await?);
    }
    if facts.public_without_proxy {
        doc.warn(public_without_proxy());
    }
    if let Some(old) = facts.compose.as_deref().and_then(old_compose) {
        doc.warn(old);
    }
    doc.folders(&facts.folders);
    Ok(doc)
}

/// Whether each role runs `file`, from the status rows of now.
async fn applied(store: &Store, file: &File) -> Result<Applied, Error> {
    let Some(installed) = &file.installed else {
        return Ok(Applied::default());
    };
    let (governor, roles) = store
        .postgres_run(Again::Always, |pg| async move {
            Ok((governor::read(pg).await?, role_status::list(pg).await?))
        })
        .await?;
    let now_ms = unix_ms(SystemTime::now());
    Ok(Applied::of(installed, governor.as_ref(), &roles, now_ms))
}

/// The warning of a public serve with nothing in front of it (docs/spec/cli.md#doctor).
fn public_without_proxy() -> Finding {
    Finding {
        key: "serve.access".to_owned(),
        severity: Severity::Warning,
        detail: "public mode without a proxy: serve answers everybody with no TLS in front of it, and it cannot tell \
                 one visitor from another"
            .to_owned(),
        fix: vec![
            "set COMPOSE_PROFILES=proxy and BIGBROTR_DOMAIN in .env, then: bigbrotr config env && docker compose up -d"
                .to_owned(),
            "with a reverse proxy of your own, write its address in [serve] trusted_proxies".to_owned(),
        ],
    }
}

/// The first Compose plugin that stops the roles before it makes an engine again (docs/spec/deploy.md#compose-versions).
const COMPOSE: &str = "2.29.4";

/// The warning of a Compose plugin before `COMPOSE` (docs/spec/cli.md#doctor). `found`: what `docker compose version
/// --short` prints, also with the suffix of a distribution; a text that starts with no number says nothing.
fn old_compose(found: &str) -> Option<Finding> {
    let numbers = |version: &str| -> Vec<u32> {
        version
            .trim_start_matches('v')
            .split(|c: char| !c.is_ascii_digit())
            .map_while(|n| n.parse().ok())
            .collect()
    };
    let version = numbers(found);
    (!version.is_empty() && version < numbers(COMPOSE)).then(|| Finding {
        key: "compose".to_owned(),
        severity: Severity::Warning,
        detail: format!(
            "the Compose plugin is {found}, and {COMPOSE} is the first that stops the roles before it makes an engine \
             again: with this one a change of memory stops ClickHouse under them, and collect has no clean stop"
        ),
        fix: vec![format!(
            "take docker-compose-plugin {COMPOSE} or newer from the packages of Docker: \
             https://docs.docker.com/engine/install/"
        )],
    })
}

/// `doctor` with the `Args` of a test.
#[cfg(feature = "testkit")]
pub async fn run_with(store: &Store, args: Args) -> Result<DoctorDoc, Error> {
    // Boxed: this future is part of the future of each such test.
    Box::pin(check(store, args)).await
}

/// What a run reads of the record, once the schema is current.
struct Record {
    data: Data,
    invariants: Invariants,
    /// The part of the open days that was checked, when not all of them were.
    part: Option<InvariantsPart>,
    /// The events that a prune kept with no sighting (`prune::kept`).
    kept: u64,
    checked_to: Option<Day>,
    /// The closed days with no stored check, oldest first.
    not_checked: Vec<Day>,
    /// Per check of `CHECKS`, the stored days with a count above 0.
    stored_days: [Vec<Day>; 2],
    /// The epochs that a stopped collect cut after their bodies.
    cuts: Vec<Cut>,
    /// The import of a folder that did not end, whose events are in no count of `events_without_sighting`, and its day.
    unread: Option<(BodyWriter, Day)>,
    detached: u64,
    /// The error code with which the relay map did not load.
    map_failed: Option<String>,
    parts: Option<Parts>,
    prune: Option<Run>,
    /// The locators that lack rows of stored events until their whole rebuild ends (`rebuild::due`).
    incomplete: Vec<Locator>,
    /// The open blocks of imports whose process ended: the run, how many, and the number of the first.
    cut_blocks: Vec<(BodyWriter, i64, i64)>,
    /// Collect stopped without a clean stop and has not started since: the first insert day that it keeps open and
    /// the time of its last batch.
    unclean: Option<(Day, String)>,
}

async fn check(store: &Store, args: Args) -> Result<DoctorDoc, Error> {
    let Args {
        wait,
        today,
        full,
        rows,
        sample,
        disk_free_min,
        clickhouse_share,
        target,
    } = args;
    let engines = engines(store).await?;
    let pending = migrations::migrate(store, Mode::Check).await?;
    let schema = Schemas::of(&pending);
    let record = if pending.is_empty() {
        // The row is read before and after the counts: an action that ran at any time during them leaves the two
        // invariants that it raises uncounted.
        let before = Run::running(store).await?.into_iter().next();
        let memory = day::memory(clickhouse_share);
        let limits = if full {
            Limits::full(memory)
        } else {
            Limits::bounded(memory, rows, WHOLE_S)
        };
        let data = data(store, limits).await?;
        let days = checked_days(store, today, full).await?;
        let (invariants, stored_days, found) =
            invariants(store, (wait, sample), &days, limits).await?;
        let (checked_to, not_checked) = match days {
            Checked::Every => (None, Vec::new()),
            Checked::Open { stored, left, .. } => (stored, left),
        };
        let kept = kept::count(&limits.client(store.clickhouse())).await?;
        let detached = broken_parts(store).await?;
        let map_failed = canon::failure(store).await?;
        let parts = parts::snapshot(store).await?;
        let after = Run::running(store).await?.into_iter().next();
        let incomplete = rebuild::due(store.postgres()).await?;
        let cut_blocks = open_epoch::left_by_imports(store.postgres()).await?;
        let unclean = day::unclean_stop(store.postgres(), today).await?;
        Some(Record {
            data,
            invariants,
            part: found.part,
            kept,
            checked_to,
            not_checked,
            stored_days,
            cuts: found.cuts,
            unread: found.unread,
            detached,
            map_failed,
            parts,
            prune: after.or(before),
            incomplete,
            cut_blocks,
            unclean,
        })
    } else {
        None
    };
    let restoring = match restore::marked(store.postgres()).await? {
        Some(id) => Some((id, lock::held(store.postgres(), &lock::Key::BACKUP).await?)),
        None => None,
    };
    let volume = disk::volume(store).await?;
    let guards = match disk_free_min {
        Some(min) => Some(disk::thresholds(
            min.value(volume, &disk::partitions(store).await?),
        )),
        None => None,
    };
    let backup = match target {
        None => None,
        Some(target) => Some(backup::read(store, target).await),
    };
    Ok(DoctorDoc::new(
        engines,
        schema,
        record,
        restoring,
        DiskFree {
            free_bytes: volume.free,
            free_ratio: volume.free_ratio(),
            refuse_bytes: guards.as_ref().map(|g| g.refuse),
            collection_guard_bytes: guards.as_ref().map(|g| g.collection),
            history_guard_bytes: guards.as_ref().map(|g| g.history),
            epoch_sync: EpochSync::read(store.clickhouse()).await?,
        },
        backup,
    ))
}

impl DoctorDoc {
    /// Adds the `config` part: `file` against what the roles loaded. What is left to do is one warning, never a
    /// problem: the record is whole, and the rest is a step of the operator.
    fn compare(&mut self, file: &File, roles: Applied) {
        let current = file.installed.as_ref().map(|i| i.current);
        self.config = Some(ConfigState {
            path: file.path.clone(),
            hash: file.hash.clone(),
            valid: file.error.is_none(),
            config_applied: roles.all(),
            generated_current: current,
        });
        let left = applied::left(&roles.not_applied(), current);
        let (detail, fix) = if file.error.is_some() {
            (
                format!("{} is not valid", file.path),
                vec!["bigbrotr config check".to_owned()],
            )
        } else if left.is_empty() {
            self.summary.ok += 1;
            return;
        } else {
            (left.join(" · "), apply_steps())
        };
        self.warn(Finding {
            key: "config".to_owned(),
            severity: Severity::Warning,
            detail,
            fix,
        });
    }

    /// Adds what `status` says of the installation: its verdict, how far the census is, the one count of sightings, and as
    /// warnings the statistics that failed and the roles that do not run. The exit code is that of the record.
    pub fn installation(
        &mut self,
        (verdict, census, stopped): (Option<Verdict>, Option<CensusRounds>, &[Service]),
        failed: Option<Finding>,
        sightings: Sightings,
        strict: bool,
    ) {
        (self.verdict, self.census) = (verdict, census);
        if let Some(data) = &mut self.data {
            data.sightings = sightings;
        }
        if let Some(failed) = failed {
            self.warn(failed);
            self.ok &= !strict;
        }
        if stopped.is_empty() {
            return;
        }
        let names: Vec<&str> = stopped.iter().map(|s| s.name()).collect();
        self.warn(Finding {
            key: ROLES_STOPPED.to_owned(),
            severity: Severity::Warning,
            detail: names.join(", "),
            fix: vec![service::start(stopped)],
        });
        self.ok &= !strict;
    }

    /// One more finding, a warning.
    fn warn(&mut self, finding: Finding) {
        self.findings.push(finding);
        self.summary.warn += 1;
    }

    /// Adds the wrong bind folders, first: a service that cannot write in its folder can be the cause of the others.
    fn folders(&mut self, wrong: &[WrongFolder]) {
        if wrong.is_empty() {
            return;
        }
        self.ok = false;
        self.summary.fail += u32::try_from(wrong.len()).unwrap_or(u32::MAX);
        self.wrong_folders = Some(wrong.iter().map(|f| f.path.clone()).collect());
        let findings = wrong.iter().map(|f| Finding {
            key: "wrong_folders".to_owned(),
            severity: Severity::Problem,
            detail: f.detail.clone(),
            fix: f.fix.clone(),
        });
        self.findings.splice(0..0, findings);
    }

    fn new(
        engines: Engines,
        schema: Schemas,
        record: Option<Record>,
        // The backup of the mark `restore_mark`, and whether its restore runs now.
        restoring: Option<(String, bool)>,
        disk: DiskFree,
        backup: Option<backup::Read>,
    ) -> DoctorDoc {
        let mut findings = schema.findings();
        let mut checks = 4;
        let backup = backup.map(|read| {
            checks += 1;
            findings.extend(read.finding);
            read.state
        });
        match &restoring {
            Some((id, true)) => findings.push(Finding {
                key: "data".to_owned(),
                severity: Severity::Warning,
                detail: restore::running(id),
                fix: vec!["wait for its end, then run doctor again".to_owned()],
            }),
            // The record is whole by none of the checks below: a partition that was not restored leaves no trace in it.
            Some((id, false)) => {
                checks += 1;
                findings.push(Finding {
                    key: "data".to_owned(),
                    severity: Severity::Problem,
                    detail: restore::stopped(id),
                    fix: vec![restore::AGAIN.to_owned()],
                });
            }
            None => {}
        }
        let running = record.as_ref().and_then(|r| r.prune.clone());
        if let Some(run) = &running {
            findings.push(Finding {
                key: "prune".to_owned(),
                severity: Severity::Warning,
                detail: run.progress(),
                fix: vec![
                    "the next start of maintain finishes it; bigbrotr prune finishes it before its own action"
                        .to_owned(),
                ],
            });
        }
        if let Some(r) = &record {
            checks += 7 + u32::from(r.parts.is_some()) + u32::from(r.map_failed.is_some());
            for invariant in Invariant::ALL {
                let n = r.invariants.get(invariant);
                // A prune removes the rows that point to an event before the event: between its steps the two
                // invariants of the write chain can be above 0 (docs/spec/data.md#prune-restart).
                let check = invariant.record_check();
                if n > 0 && !(running.is_some() && check.is_some()) {
                    let days = check.map_or(&[][..], |i| &r.stored_days[i][..]);
                    findings.push(invariant_finding(invariant, n, days));
                }
            }
            for cut in &r.cuts {
                findings.push(cut.finding());
            }
            if let Some((run @ BodyWriter::Import(n), day)) = r.unread {
                findings.push(Finding {
                    key: "invariants.events_without_sighting".to_owned(),
                    severity: Severity::Warning,
                    detail: format!(
                        "{run} has not ended, and a folder brings its sightings after its last event: the events of the \
                         insert days from {} on are checked for a sighting when it has ended",
                        day::date(day)
                    ),
                    fix: vec![
                        "where it stopped, the same import command goes on".to_owned(),
                        format!("bigbrotr prune --import {n}"),
                    ],
                });
            }
            for (run, blocks, first) in &r.cut_blocks {
                findings.push(Finding {
                    key: "imports".to_owned(),
                    severity: Severity::Warning,
                    detail: format!(
                        "{run} ended in the middle of a write: {blocks} of its blocks are open, the first since {}. \
                         maintain writes the rows that they lack and closes them, or the import does when it goes on; \
                         until then sort=arrived_ms shows nothing newer",
                        calendar::utc(*first)
                    ),
                    // The second has the reason of a block that stays open at each tick.
                    fix: vec![Service::Maintain.start(), Service::Maintain.log()],
                });
            }
            // The last closed day waits some minutes for the day job each night, which is no fault.
            if let [first, .., last] = r.not_checked[..] {
                findings.push(Finding {
                    key: "invariants_not_checked".to_owned(),
                    severity: Severity::Warning,
                    detail: format!(
                        "the closed insert days {} to {} are not checked: the day job of maintain has not reached them, \
                         so the two invariants of the events and the sightings do not cover them",
                        day::date(first),
                        day::date(last)
                    ),
                    fix: vec![
                        Service::Maintain.log(),
                        "bigbrotr doctor --full".to_owned(),
                    ],
                });
            }
            if let Some((d, at)) = &r.unclean {
                // `collect-unclean-stop` (docs/spec/cli.md#doctor): every later day stays open, so no check of them is
                // stored (docs/spec/statistics.md#clean-stop).
                findings.push(Finding {
                    key: "invariants_checked_to".to_owned(),
                    severity: Severity::Warning,
                    detail: format!(
                        "insert days from {} are open: collect stopped without a clean stop after its batch of {at} \
                         and has not started since; its next start closes them",
                        day::date(*d)
                    ),
                    fix: vec![Service::Collect.start()],
                });
            }
            if !r.incomplete.is_empty() {
                let names: Vec<&str> = r.incomplete.iter().map(|l| l.as_str()).collect();
                findings.push(Finding {
                    key: "derived".to_owned(),
                    severity: Severity::Warning,
                    detail: format!(
                        "{} not complete after a restore, a broken part or a rebuild that has not ended; maintain \
                         rebuilds each one whole, id_index first, and until then a search that misses answers \"index \
                         incomplete\", never \"not found\"",
                        names.join(", ")
                    ),
                    // The first starts a maintain that does not run, and changes nothing for one that does; the second
                    // has the error of a rebuild that fails each time.
                    fix: vec![
                        Service::Maintain.start(),
                        Service::Maintain.log(),
                    ],
                });
            }
            if let Some(code) = &r.map_failed {
                findings.push(Finding {
                    key: "relay_map".to_owned(),
                    severity: Severity::Problem,
                    detail: format!(
                        "ClickHouse did not load the relay map (code {code}): every count by relay ends with an error, \
                         and no number is wrong; maintain tries again every 10 seconds, and its log says why it cannot"
                    ),
                    fix: vec![Service::Maintain.start(), Service::Maintain.log()],
                });
            }
            if r.detached > 0 {
                findings.push(Finding {
                    key: "detached_parts".to_owned(),
                    severity: Severity::Problem,
                    detail: format!(
                        "{} broken or unexpected parts of record tables are set aside by the engine: their rows are not in the record, and a record row cannot be rebuilt",
                        r.detached
                    ),
                    fix: vec![
                        "delete nothing; if the rows matter, restore into a new data folder: bigbrotr restore"
                            .to_owned(),
                        REPORT.to_owned(),
                    ],
                });
            }
            if let Some(p) = r.parts.as_ref().filter(|p| p.uncovered > 0) {
                findings.push(Finding {
                    key: "parts.uncovered".to_owned(),
                    severity: Severity::Problem,
                    detail: format!(
                        "{} block ranges of the part snapshot of {} lie in no active part: a part was lost in a move",
                        p.uncovered, calendar::utc(p.snapshot_ms)
                    ),
                    fix: vec![
                        "delete nothing; after a move, compare the folders: rsync -aHAXn --itemize-changes <old>/ <new>/"
                            .to_owned(),
                        "else restore into a new data folder: bigbrotr restore".to_owned(),
                        REPORT.to_owned(),
                    ],
                });
            }
        }
        let of = |severity: Severity| {
            u32::try_from(findings.iter().filter(|f| f.severity == severity).count())
                .unwrap_or(u32::MAX)
        };
        let (warn, fail) = (of(Severity::Warning), of(Severity::Problem));
        let invariants_not_checked = record.as_ref().and_then(|r| {
            let (first, last) = r.not_checked.first().zip(r.not_checked.last())?;
            Some(NotChecked {
                from: day::date(*first),
                to: day::date(*last),
            })
        });
        let (data, invariants, part, kept, invariants_checked_to, detached_parts, parts) =
            match record {
                Some(r) => (
                    Some(r.data),
                    Some(r.invariants),
                    r.part,
                    (r.kept > 0).then_some(r.kept),
                    r.checked_to.map(day::date),
                    Some(r.detached),
                    r.parts,
                ),
                None => (None, None, None, None, None, None, None),
            };
        DoctorDoc {
            format: DoctorFormat::V1,
            ok: fail == 0,
            stop: None,
            verdict: None,
            census: None,
            config: None,
            engines,
            schema,
            data,
            invariants,
            events_kept_by_prune: kept,
            invariants_checked_to,
            invariants_not_checked,
            invariants_part: part,
            detached_parts,
            parts,
            disk,
            probe: None,
            backup,
            setup: None,
            wrong_folders: None,
            prune: running.map(|r| PruneInProgress {
                id: r.id,
                what: r.form.what().to_owned(),
                months: r.form.months().to_vec(),
                step: r.step,
            }),
            findings,
            summary: Summary {
                ok: checks - fail.min(checks),
                warn,
                fail,
            },
        }
    }
}

// docs/spec/data.md#write-chain.
/// Rules that the record holds to; each counts the rows that break it and must be 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Invariant {
    SightingsWithoutEvent,
    EventsWithoutSighting,
    SessionsBeyondData,
    CursorsBeyondAcknowledged,
    RelaysMissingInClickhouse,
    IdentitySequencesBehindData,
}

impl Invariant {
    const ALL: [Invariant; 6] = [
        Invariant::SightingsWithoutEvent,
        Invariant::EventsWithoutSighting,
        Invariant::SessionsBeyondData,
        Invariant::CursorsBeyondAcknowledged,
        Invariant::RelaysMissingInClickhouse,
        Invariant::IdentitySequencesBehindData,
    ];

    /// The key of the document.
    fn key(self) -> &'static str {
        match self {
            Invariant::SightingsWithoutEvent => "sightings_without_event",
            Invariant::EventsWithoutSighting => "events_without_sighting",
            Invariant::SessionsBeyondData => "sessions_beyond_data",
            Invariant::CursorsBeyondAcknowledged => "cursors_beyond_acknowledged",
            Invariant::RelaysMissingInClickhouse => "relays_missing_in_clickhouse",
            Invariant::IdentitySequencesBehindData => "identity_sequences_behind_data",
        }
    }

    /// The place in `CHECKS` of the two that read the record, which a prune between its steps raises and doctor then
    /// does not count, and whose days `invariant_day` stores.
    fn record_check(self) -> Option<usize> {
        CHECKS.iter().position(|c| c.as_str() == self.key())
    }
}

impl Invariants {
    fn get(&self, i: Invariant) -> u64 {
        match i {
            Invariant::SightingsWithoutEvent => self.sightings_without_event,
            Invariant::EventsWithoutSighting => self.events_without_sighting,
            Invariant::SessionsBeyondData => self.sessions_beyond_data,
            Invariant::CursorsBeyondAcknowledged => self.cursors_beyond_acknowledged,
            Invariant::RelaysMissingInClickhouse => self.relays_missing_in_clickhouse,
            Invariant::IdentitySequencesBehindData => self.identity_sequences_behind_data,
        }
    }

    /// The six keys and values, in the order of the document.
    pub fn list(&self) -> [(&'static str, u64); 6] {
        Invariant::ALL.map(|i| (i.key(), self.get(i)))
    }
}

/// The finding of an invariant above 0; `days` are the stored insert days with a count above 0, which it names.
fn invariant_finding(invariant: Invariant, n: u64, days: &[Day]) -> Finding {
    let (detail, fix) = match invariant {
        Invariant::SightingsWithoutEvent => (
            format!(
                "{n} event keys have sightings and no event row: a sighting is never written before its body, so the record lost event rows it acknowledged, or a restore was partial"
            ),
            &[REPORT][..],
        ),
        Invariant::EventsWithoutSighting => (
            format!(
                "{n} events have no sighting: a crash between the two writes of an event leaves a few, and collect fetches them again"
            ),
            &[REPORT][..],
        ),
        Invariant::SessionsBeyondData => (
            format!(
                "{n} closed sessions end after W, the watermark of the last acknowledged epoch: they claim coverage that no acknowledged epoch holds"
            ),
            &[REPORT][..],
        ),
        Invariant::CursorsBeyondAcknowledged => (
            format!(
                "{n} cursors claim live events that the record does not hold: the record lost rows after they were acknowledged, or a restore was partial"
            ),
            &[RECONCILE, RECONCILE_AGAIN][..],
        ),
        Invariant::RelaysMissingInClickhouse => (
            format!(
                "{n} relays are cited by record rows and have no copy in the ClickHouse table relays"
            ),
            &[RECONCILE, RECONCILE_AGAIN][..],
        ),
        Invariant::IdentitySequencesBehindData => (
            format!(
                "{n} PostgreSQL sequences give an id that ClickHouse already holds, so an id can be used twice"
            ),
            &[RECONCILE, RECONCILE_AGAIN][..],
        ),
    };
    let detail = match days {
        [] => detail,
        [first, ..] if days.len() > STORED_DAYS_NAMED => format!(
            "{detail}; stored for {} insert days from {}",
            days.len(),
            day::date(*first)
        ),
        _ => {
            let named: Vec<String> = days.iter().map(|d| day::date(*d)).collect();
            format!("{detail}; stored for insert days {}", named.join(", "))
        }
    };
    Finding {
        key: format!("invariants.{}", invariant.key()),
        severity: Severity::Problem,
        detail,
        fix: fix.iter().map(|f| (*f).to_owned()).collect(),
    }
}

/// Both engines answer: an engine that does not is an error.
pub(crate) async fn engines(store: &Store) -> Result<Engines, Error> {
    let clickhouse: String = store
        .clickhouse()
        .query("SELECT version()")
        .fetch_one()
        .await
        .map_err(ch_error("read the version"))?;
    let postgres: String = store
        .postgres()
        .query_one("SHOW server_version", &[])
        .await
        .map_err(pg_error("read the version"))?
        .get(0);
    // `18.1 (Debian 18.1-1.pgdg13+1)`: the version is the first word.
    let postgres = postgres.split_whitespace().next().unwrap_or_default();
    Ok(Engines {
        clickhouse: EngineState {
            reachable: true,
            version: clickhouse,
        },
        postgres: EngineState {
            reachable: true,
            version: postgres.to_owned(),
        },
    })
}

impl Schemas {
    /// The schema of each engine, from the migrations that `migrate` in `Mode::Check` found pending.
    pub(crate) fn of(pending: &[Step]) -> Schemas {
        Schemas {
            clickhouse: schema_state(Engine::ClickHouse, pending),
            postgres: schema_state(Engine::Postgres, pending),
            statistics: !pending.contains(&Step::Statistics),
            views: !pending.contains(&Step::Views),
        }
    }

    /// One problem per engine whose schema is behind this binary. `scrub` and `reconcile` give the same and run
    /// nothing (docs/spec/cli.md#short-commands).
    pub(crate) fn findings(&self) -> Vec<Finding> {
        // A schema that is behind has no file of this binary beside it either: one problem says it.
        let is_beside = self.clickhouse.applied == self.clickhouse.expected;
        let files = [
            (
                "statistics",
                self.statistics,
                "the statistics tables of clickhouse",
            ),
            (
                "views",
                self.views,
                "the views, the rights and the limits of clickhouse",
            ),
        ];
        [
            (Engine::ClickHouse, self.clickhouse),
            (Engine::Postgres, self.postgres),
        ]
        .into_iter()
        .filter(|(_, s)| s.applied < s.expected)
        .map(|(engine, s)| {
            let is = format!(
                "the {engine} schema is at {:04} and this binary expects {:04}",
                s.applied, s.expected
            );
            (engine.to_string(), is)
        })
        .chain(
            (files.into_iter())
                .filter(|(_, stands, _)| is_beside && !stands)
                .map(|(key, _, what)| {
                    (
                        key.to_owned(),
                        format!("{what} are not those of this binary"),
                    )
                }),
        )
        .map(|(key, is)| Finding {
            key: format!("schema.{key}"),
            severity: Severity::Problem,
            detail: format!("{is}: the record is not checked"),
            fix: vec!["bigbrotr migrate".to_owned()],
        })
        .collect()
    }
}

/// `pending` came from a ledger that matched every file, so the hashes match.
fn schema_state(engine: Engine, pending: &[Step]) -> SchemaState {
    let known = migrations::list(engine);
    let applied = known
        .iter()
        .filter(|m| !pending.iter().any(|p| p.is(engine, m)))
        .map(|m| m.version)
        .max()
        .unwrap_or(0);
    SchemaState {
        applied,
        expected: known.last().map_or(0, |m| m.version),
        hashes_match: true,
    }
}

/// The events, each once; over the bound of `limits` the rows of the active parts, which the engine keeps in memory.
/// The sightings are not counted here: what is said of them is one read for every surface (`installation`).
async fn data(store: &Store, limits: Limits) -> Result<Data, Error> {
    let ch = store.clickhouse();
    let every = format!("SELECT count() FROM events FINAL {PER_PARTITION}, {limits}");
    let events = ch.query(&every).fetch_one().await;
    let events = events.map_err(ch_error("count the events"));
    let of_parts = events.as_ref().is_err_and(day::over);
    let events: u64 = match of_parts {
        false => events?,
        true => ch
            .query(
                "SELECT sum(rows) FROM system.parts \
                 WHERE active AND database = currentDatabase() AND table = 'events'",
            )
            .fetch_one()
            .await
            .map_err(ch_error("count the rows of the events"))?,
    };
    Ok(Data {
        exact: !of_parts,
        events,
        sightings: Sightings::none(MissingWord::NotRead),
    })
}

/// The insert days that the two record checks of a run cover.
enum Checked {
    /// `--full`: every day, read on the record.
    Every,
    /// The stored days up to `stored`, and the open days, after `closed`, read on the record. `left`: the closed days
    /// that neither covers, because the day job has not reached them.
    Open {
        stored: Option<Day>,
        closed: Day,
        left: Vec<Day>,
    },
}

async fn checked_days(store: &Store, today: Day, full: bool) -> Result<Checked, Error> {
    if full {
        return Ok(Checked::Every);
    }
    let closed = day::last_closed(store, today).await?;
    // A stored check counts only for a closed day: a row of a day that is not closed, written by hand or by a clock
    // ahead, could hide rows that the day still gets.
    let pg = store.postgres();
    let stored = invariant_day::last_whole(pg, closed).await?;
    let first = match stored {
        Some(last) => Some(last + 1),
        None => batch::first_day(pg).await?,
    };
    let left = first.map_or_else(Vec::new, |first| (first..=closed).collect());
    Ok(Checked::Open {
        stored,
        closed,
        left,
    })
}

/// What the two record checks found on the insert days that a run reads on the record.
struct Found {
    /// `sightings_without_event`, `events_without_sighting`.
    counts: [u64; 2],
    cuts: Vec<Cut>,
    part: Option<InvariantsPart>,
    /// `unread_folder`, whose events are in no count.
    unread: Option<(BodyWriter, Day)>,
}

/// The six invariants, the two that read the record on the days `checked`; per check the stored days above 0, and what the
/// days that the run read gave; each read of the record has `limits`. `Error::EpochInFlight` when an epoch of collect is
/// still in flight after `wait`: then no count of `events_without_sighting` is true, and none is given.
async fn invariants(
    store: &Store,
    (wait, sample): (Duration, Duration),
    checked: &Checked,
    limits: Limits,
) -> Result<(Invariants, [Vec<Day>; 2], Found), Error> {
    let ch = store.clickhouse();
    let pg = store.postgres();
    let (stored, closed) = match checked {
        Checked::Every => (None, None),
        Checked::Open { stored, closed, .. } => (*stored, Some(*closed)),
    };
    let stored = match stored {
        Some(d) => day::stored(pg, d).await?,
        None => Default::default(),
    };
    let found = match (every_key(store, wait, closed, limits).await, closed) {
        (Err(e), Some(closed)) if day::over(&e) => {
            let found = open::sample(store, closed, limits.memory, sample).await?;
            Found {
                counts: found.counts,
                cuts: found.cuts,
                part: Some(found.part),
                unread: found.unread,
            }
        }
        (read, _) => read?,
    };
    let sightings_without_event = stored[0].0 + found.counts[0];
    let events_without_sighting = stored[1].0 + found.counts[1];
    let relays_missing_in_clickhouse = relays_missing(ch, limits).await?;

    // A writer can commit while doctor reads. It writes the ClickHouse rows of an epoch, then moves W and the
    // cursors in one PostgreSQL transaction, and an id leaves its sequence before its row reaches ClickHouse. So
    // each ClickHouse read that a PostgreSQL value bounds comes before that value, and W, the cursors and the
    // sequences come from one snapshot: an epoch that commits between two reads is never a fault. The epoch of a
    // session after W can still be in flight, so W is read again once that epoch is over.
    let pg = store.postgres();
    // Each W only grows: a session after that of the snapshot below is after this one too.
    let w_before = w_now(pg).await?;
    let ended: Vec<(String, i64)> = ch
        .query(
            "SELECT toString(method) AS m, toUnixTimestamp64Milli(ended) FROM sessions FINAL WHERE status != 'open' \
             AND ended > fromUnixTimestamp64Milli(multiIf(m = 'live', ?, m = 'neg', ?, ?))",
        )
        .bind(written(&w_before, "live"))
        .bind(written(&w_before, "neg"))
        .bind(written(&w_before, "req"))
        .fetch_all()
        .await
        .map_err(ch_error("read the sessions after W"))?;
    let (relay_max, session_max, rank_max): (u32, u64, u32) = ch
        .query(
            "SELECT assumeNotNull((SELECT max(id) FROM relays)), assumeNotNull((SELECT max(id) FROM sessions)), \
                    assumeNotNull((SELECT max(run) FROM rank_runs))",
        )
        .fetch_one()
        .await
        .map_err(ch_error("read the largest ids"))?;
    let import_max = match import_max(ch, true, limits).await {
        Err(e) if day::over(&e) => import_max(ch, false, limits).await?,
        read => read?,
    };

    let progress = Progress::read(store).await?;
    let beyond = |w: &Lanes<i64>| {
        let after = |(method, ended): &&(String, i64)| *ended > written(w, method);
        ended.iter().filter(after).count()
    };
    let sessions_beyond_data = match beyond(&progress.w) {
        0 => 0,
        _ => {
            settle(store, wait).await?;
            beyond(&w_now(pg).await?)
        }
    };
    // The value n of `session_id` gives the ids 1000 n to 1000 n + 999 (crate::pg::SessionIds).
    let behind = [
        i128::from(progress.relay_next) <= i128::from(relay_max),
        i128::from(progress.session_next) * 1000 <= i128::from(session_max),
        i128::from(progress.import_next) <= i128::from(import_max),
        i128::from(progress.rank_next) <= i128::from(rank_max),
    ];

    let invariants = Invariants {
        sightings_without_event,
        events_without_sighting,
        sessions_beyond_data: crate::count(sessions_beyond_data),
        cursors_beyond_acknowledged: progress.cursors_beyond,
        relays_missing_in_clickhouse,
        identity_sequences_behind_data: behind.iter().map(|b| u64::from(*b)).sum(),
    };
    let [(_, sightings_days), (_, events_days)] = stored;
    Ok((invariants, [sightings_days, events_days], found))
}

/// The highest number of an import, with or without the read of every sighting.
async fn import_max(ch: &Client, sightings: bool, limits: Limits) -> Result<u16, Error> {
    let highest = reconcile::highest_import(sightings);
    ch.query(&limits.on(&format!("SELECT {highest}")))
        .fetch_one()
        .await
        .map_err(ch_error("read the highest import"))
}

/// The two record checks on every key of the insert days after `after`; `None`: of the whole record (`--full`).
async fn every_key(
    store: &Store,
    wait: Duration,
    after: Option<Day>,
    limits: Limits,
) -> Result<Found, Error> {
    let ch = store.clickhouse();
    let pg = store.postgres();
    // `--full` reads every day, one `created_at` partition at a time; else the open days as one range. Each check reads
    // them in parts of the keys that fit its memory limit (`day::parts`).
    let full = after.is_none();
    let unread = unread_folder(store).await?;
    let days = Days {
        after,
        to: None,
        partition: None,
        keys: None,
        unread: unread.map(|(_, day)| day),
    };
    let partitions: Vec<Option<u32>> = if full {
        record_partitions(ch).await?.into_iter().map(Some).collect()
    } else {
        vec![None]
    };
    let mut bar = (full && progress::shown()).then(|| {
        Bar::new(
            std::io::stderr(),
            "invariants",
            "partitions",
            u64::try_from(partitions.len()).unwrap_or(u64::MAX),
        )
    });
    // The writer acknowledges the events of an epoch before its sightings, so one read can find the bodies of the
    // epoch in flight with no sighting. A key counts only when a second read, after that epoch is over, finds it
    // too; a sighting is never written before its body, so its second read needs no wait.
    let mut first: [Vec<(Days, HashSet<Key>)>; 2] = Default::default();
    for partition in partitions {
        for (check, found) in CHECKS.into_iter().zip(&mut first) {
            let at = read_at(check, limits.memory);
            let read = |sql: &str| ch.query(sql);
            for part in day::parts(read, check, Days { partition, ..days }, limits, &at).await? {
                if full {
                    room(store).await?;
                }
                let keys = keys(ch, check, part, limits).await?;
                if !keys.is_empty() {
                    found.push((part, keys));
                }
            }
        }
        if let Some(bar) = bar.as_mut() {
            bar.add(1);
        }
    }
    if let Some(bar) = bar {
        bar.finish();
    }
    // The journal is read only once the writer has stopped: beside a live collect a row is the epoch in flight, which
    // the wait has seen acknowledged. It is read before the second read of the bodies: a start of collect that
    // completes a row between the two has written its sightings before it deleted the row, so no cut body counts,
    // and a row that the second read finds sighted gives no warning (docs/spec/data.md#write-chain).
    let [first_sightings, first_events] = first;
    let mut journal: Vec<Journal> = Vec::new();
    // The events of the epochs that the next start writes again whole: a power cut can have taken their bodies too.
    let mut again: HashSet<Key> = HashSet::new();
    let found = !first_sightings.is_empty() || !first_events.is_empty();
    if found && settle(store, wait).await? == Ended::Stopped {
        // Of each row the entries of these bodies alone, one row in memory at a time.
        let keys: HashSet<&Key> = first_events.iter().flat_map(|(_, keys)| keys).collect();
        let mut see = |mut row: Journal| {
            row.entries.retain(|e| keys.contains(&entry_key(e)));
            match journal.last_mut() {
                Some(last) if last.epoch == row.epoch => last.entries.extend(row.entries),
                _ => journal.push(row),
            }
        };
        epoch_journal::each(pg, &mut see).await?;
        live_journals(pg, |row| {
            again.extend(row.entries.iter().map(entry_key));
            see(row);
        })
        .await?;
    }
    let mut without_event = 0;
    let mut events_again = HashSet::new();
    // An import can have started since the first read.
    let unread = match unread {
        None => unread_folder(store).await?,
        found => found,
    };
    for (part, sightings) in first_sightings {
        let still = still(ch, sightings, CHECKS[0], part, limits).await?;
        without_event += crate::count(still.iter().filter(|key| !again.contains(key)).count());
    }
    for (part, events) in first_events {
        let part = Days {
            unread: unread.map(|(_, day)| day),
            ..part
        };
        events_again.extend(still(ch, events, CHECKS[1], part, limits).await?);
    }
    let (events_cut, cuts) = cut(&events_again, &journal);
    Ok(Found {
        counts: [without_event, events_cut],
        cuts,
        part: None,
        unread,
    })
}

/// The most seconds of a read without `--full` before `doctor` reads less (start value).
const WHOLE_S: u64 = 30;

/// The longest wait of a part of `--full` for the governor (start value): the run ends whatever the load is.
const ROOM_WAIT: Duration = Duration::from_secs(60);
const ROOM_POLL: Duration = Duration::from_secs(2);

/// Waits while the governor of a live collect holds bulk work, so that `--full` reads in the room that the writer
/// leaves. With no live collect, or with no row of its last 30 s, nothing says that there is no room.
async fn room(store: &Store) -> Result<(), Error> {
    let start = tokio::time::Instant::now();
    while start.elapsed() < ROOM_WAIT && store.collect_locked().await? {
        let row = governor::read(store.postgres()).await?;
        match row {
            Some(r)
                if r.bulk != Bulk::MayStart && crate::governor::fresh(&r, SystemTime::now()) =>
            {
                tokio::time::sleep(ROOM_POLL).await;
            }
            _ => break,
        }
    }
    Ok(())
}

/// The relays that `sightings` and `sessions` name and `relays` does not hold. Over the bound those of `sessions` alone:
/// a relay gives a sighting only in a session, and `sessions` has one row for thousands of sightings.
async fn relays_missing(ch: &Client, limits: Limits) -> Result<u64, Error> {
    let count = |rows: &str, limits: Limits| {
        let sql = limits.on(&format!(
            "SELECT uniqExact(relay) FROM ({rows}) WHERE relay NOT IN (SELECT id FROM relays)"
        ));
        async move {
            ch.query(&sql)
                .fetch_one::<u64>()
                .await
                .map_err(ch_error("count the relays missing in clickhouse"))
        }
    };
    let all = "SELECT relay FROM sightings UNION ALL SELECT relay FROM sessions";
    match count(all, limits).await {
        Err(e) if day::over(&e) => {
            count("SELECT relay FROM sessions", Limits::full(limits.memory)).await
        }
        read => read,
    }
}

/// The `created_at` partitions of `events` and `sightings`, as the values of `PARTITION BY` (0, 1 or `YYYYMM`).
async fn record_partitions(ch: &Client) -> Result<Vec<u32>, Error> {
    ch.query(
        "SELECT DISTINCT toUInt32(partition_id) AS p FROM system.parts \
         WHERE active AND database = currentDatabase() AND table IN ('events', 'sightings') ORDER BY p",
    )
    .fetch_all()
    .await
    .map_err(ch_error("read the partitions of the record"))
}

/// An epoch that collect stopped in after its `events` step: its `epoch_journal` rows hold the sightings of bodies
/// that have none, and the next start of collect writes them (docs/spec/cli.md#doctor, `epoch-cut`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cut {
    epoch: u64,
    /// The sightings of the epoch whose body has none, one per id, relay and method, as the start writes them.
    sightings: u64,
    /// `false` from a sample: `sightings` are those of every body of the epoch, the most that the start writes.
    whole: bool,
}

impl Cut {
    fn finding(self) -> Finding {
        Finding {
            key: "invariants.events_without_sighting".to_owned(),
            severity: Severity::Warning,
            detail: format!(
                "collect stopped in the middle of the write {}; its next start writes the {}{} sightings that are missing",
                self.epoch,
                if self.whole { "" } else { "at most " },
                self.sightings
            ),
            fix: vec![Service::Collect.start()],
        }
    }
}

/// The bodies with no sighting that `again` holds and no epoch of the journal holds, and per epoch that holds one of
/// them its cut. An epoch with no such body gives no cut: its bodies were not written, or they have their sightings. A
/// torn row never reaches here: `epoch_journal::each` refuses it, so no key of it hides a body.
fn cut(again: &HashSet<Key>, journal: &[Journal]) -> (u64, Vec<Cut>) {
    let journaled: HashSet<Key> = journal
        .iter()
        .flat_map(|r| r.entries.iter().map(entry_key))
        .collect();
    let cuts = journal
        .iter()
        .filter_map(|row| {
            let sightings = sightings(row, |e| again.contains(&entry_key(e)));
            (sightings > 0).then(|| Cut {
                epoch: row.epoch,
                sightings: crate::count(sightings),
                whole: true,
            })
        })
        .collect();
    let held = again.iter().filter(|k| journaled.contains(k)).count();
    (crate::count(again.len() - held), cuts)
}

/// The sightings that the start of collect writes for the entries `of` of `row`: one per id, relay and method.
fn sightings(row: &Journal, of: impl Fn(&epoch_journal::Entry) -> bool) -> usize {
    let of: HashSet<([u8; 32], u32, i8)> = row
        .entries
        .iter()
        .filter(|e| e.sighted() && of(e))
        .map(|e| (e.id, e.relay, e.method))
        .collect();
    of.len()
}

/// An event key.
#[derive(Debug, PartialEq, Eq, Hash, clickhouse::Row, Deserialize)]
struct Key {
    created_at: u64,
    id: [u8; 32],
}

fn entry_key(e: &epoch_journal::Entry) -> Key {
    Key {
        created_at: e.created_at,
        id: e.id,
    }
}

/// The longest wait for the epoch in flight. Start value: a chain has no deadline (docs/spec/flow.md#epoch), and the
/// staging host gave a chain of 29 s and an epoch unacknowledged for 169 s; 300 s is above both, and it is the wait
/// of `migrate` for the schema lock (docs/spec/deploy.md#upgrade).
const ACK_WAIT: Duration = Duration::from_secs(300);
const ACK_POLL: Duration = Duration::from_millis(100);

/// The keys that break `check` on `days` (`day::keys_sql`), read with `limits`. The keys stay in this
/// file: doctor prints counts only. The keys of the first read are held in this process, about 50 to 90 B each in the
/// set; the second read streams. A healthy record has none but the epoch in flight and the rows that a crash cut.
async fn keys(
    ch: &Client,
    check: DayCheck,
    days: Days,
    limits: Limits,
) -> Result<HashSet<Key>, Error> {
    Ok(ch
        .query(&limits.on(&day::keys_sql(check, days)))
        .fetch_all::<Key>()
        .await
        .map_err(ch_error(read_at(check, limits.memory)))?
        .into_iter()
        .collect())
}

/// The keys of `first` that a read of `check` on `days`, with `limits`, now finds again, each once.
async fn still(
    ch: &Client,
    mut first: HashSet<Key>,
    check: DayCheck,
    days: Days,
    limits: Limits,
) -> Result<HashSet<Key>, Error> {
    let mut found = HashSet::new();
    if first.is_empty() {
        return Ok(found);
    }
    let mut again = ch
        .query(&limits.on(&day::keys_sql(check, days)))
        .fetch::<Key>();
    while let Some(key) = again
        .next()
        .await
        .map_err(ch_error(read_at(check, limits.memory)))?
    {
        if let Some(key) = first.take(&key) {
            found.insert(key);
        }
    }
    Ok(found)
}

/// How the wait for the epoch in flight ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// Collect acknowledged an epoch after the one that was newest at the call.
    Acknowledged,
    /// The writer of collect has stopped: nothing of it can still land, and what it left is in the record.
    Stopped,
}

/// What the read of `check` with the memory limit `memory` is called in an error.
fn read_at(check: DayCheck, memory: u64) -> String {
    format!(
        "read the {} with a memory limit of {memory} B",
        check.as_str().replace('_', " ")
    )
}

/// Waits until every epoch of collect that was in flight at the call is over: it is acknowledged, or the writer of
/// collect has stopped: no session holds the collect lock and no insert with a chain id runs
/// (docs/spec/data.md#writer-stopped). An epoch takes its number before its first row and gives it back with its
/// acknowledgement, so the open numbers of the two lanes are the epochs in flight (docs/spec/flow.md#epoch-number).
/// `Error::EpochInFlight` when `wait` ends first: a count taken then would hold the bodies of that epoch, and a 0 in
/// its place would hide a real fault. The read of the chain inserts needs the column `query_id` of
/// `system.processes`; its error is the error of the call, never a stopped writer.
async fn settle(store: &Store, wait: Duration) -> Result<Ended, Error> {
    let pg = store.postgres();
    let State { mut open, live } = epoch_state(pg).await?;
    let called = tokio::time::Instant::now();
    let in_flight = |open: &[i64], waited: Duration| Error::EpochInFlight {
        epoch: open.first().copied(),
        waited_s: waited.as_secs(),
    };
    // A writer that has stopped at the call ends the wait before its bound, so a bound of 0 still gives the count. The
    // read of the processes at the call has the bound of `ACK_WAIT` whatever `wait` is, and its time counts in
    // `wait`: a hung read never hangs the caller.
    if !live
        && tokio::time::timeout(ACK_WAIT, store.chain_inserts_running())
            .await
            .map_err(|_| in_flight(&open, ACK_WAIT))??
            == 0
    {
        return Ok(Ended::Stopped);
    }
    if live && open.is_empty() {
        return Ok(Ended::Acknowledged);
    }
    tracing::info!(
        epochs = ?open,
        "waiting for collect to acknowledge the epochs in flight"
    );
    let over = async {
        loop {
            tokio::time::sleep(ACK_POLL).await;
            let now = epoch_state(pg).await?;
            open.retain(|number| now.open.contains(number));
            if now.live && open.is_empty() {
                return Ok(Ended::Acknowledged);
            }
            // The lock first: an insert that a start sends after the free lock was read belongs to a live writer,
            // which writes the journal row of its epoch before its bodies.
            if !now.live && store.chain_inserts_running().await? == 0 {
                return Ok(Ended::Stopped);
            }
        }
    };
    let ended = tokio::time::timeout(wait.saturating_sub(called.elapsed()), over).await;
    ended.unwrap_or_else(|_| Err(in_flight(&open, wait)))
}

/// What PostgreSQL says of the epochs of collect.
struct State {
    /// The open numbers of both lanes, the oldest first.
    open: Vec<i64>,
    /// A session holds the collect lock of this database.
    live: bool,
}

async fn epoch_state(pg: &tokio_postgres::Client) -> Result<State, Error> {
    let row = pg
        .query_one(
            &format!(
                "SELECT ARRAY(SELECT epoch FROM open_epoch WHERE writer IN ('live', 'bulk') ORDER BY epoch), {}",
                lock::Key::COLLECT.held_sql()
            ),
            &[],
        )
        .await
        .map_err(pg_error("read the epochs in flight and the collect lock"))?;
    Ok(State {
        open: row.get(0),
        live: row.get(1),
    })
}

/// W of `lane` in milliseconds as a `bigint` value, 0 before its first acknowledged epoch.
fn w_ms(lane: Lane) -> String {
    format!(
        "(SELECT coalesce((extract(epoch FROM max(w)) * 1000)::bigint, 0) FROM batch WHERE writer = '{}')",
        lane.as_str()
    )
}

/// The W of each lane now.
async fn w_now(pg: &tokio_postgres::Client) -> Result<Lanes<i64>, Error> {
    let row = pg
        .query_one(
            &format!("SELECT {}, {}", w_ms(Lane::Live), w_ms(Lane::Bulk)),
            &[],
        )
        .await
        .map_err(pg_error("read W"))?;
    Ok(Lanes {
        live: row.get(0),
        bulk: row.get(1),
    })
}

/// The time up to which the rows of a session with `method` are written: the W of the lane that writes it. A `req`
/// session is a recovery of the live lane or a walk of history, and its row does not say which: the later of the two.
fn written(w: &Lanes<i64>, method: &str) -> i64 {
    match method {
        "live" => w.live,
        "neg" => w.bulk,
        _ => w.live.max(w.bulk),
    }
}

/// W, the cursors above it and the next value of each id sequence, from one PostgreSQL statement and so one snapshot.
struct Progress {
    /// The W of each lane.
    w: Lanes<i64>,
    relay_next: i64,
    session_next: i64,
    import_next: i64,
    rank_next: i64,
    /// The cursors above W.
    cursors_beyond: u64,
}

impl Progress {
    async fn read(store: &Store) -> Result<Progress, Error> {
        let row = store
            .postgres()
            .query_one(
                &format!(
                    "SELECT {}, {}, \
                     (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM relay_id_seq), \
                     (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM session_id), \
                     (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM import_id), \
                     (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM rank_run), \
                     (SELECT count(*) FROM cursor WHERE pos > {})",
                    w_ms(Lane::Live),
                    w_ms(Lane::Bulk),
                    w_ms(Lane::Live)
                ),
                &[],
            )
            .await
            .map_err(pg_error("read W, the cursors and the sequences"))?;
        let at = |i: usize| row.get::<_, i64>(i);
        Ok(Progress {
            w: Lanes {
                live: at(0),
                bulk: at(1),
            },
            relay_next: at(2),
            session_next: at(3),
            import_next: at(4),
            rank_next: at(5),
            cursors_beyond: u64::try_from(at(6)).unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Invariant, invariant_finding, old_compose};

    // Property: a Compose plugin before 2.29.4 is a warning that names it, also with the `v` or the suffix of a
    // distribution; that version, a newer one and a text that is no version give none. Source of truth: the versions
    // here, in the forms that Docker, Debian, Ubuntu and Docker Desktop give them.
    #[test]
    fn an_old_compose_is_named() {
        let named = |found| old_compose(found).map(|f| f.detail.contains(found));
        for old in [
            "2.29.3",
            "v2.17.0",
            "2.26.1-4",
            "2.24.6+ds1-0ubuntu1~22.04.1",
            "1.29.2",
            "2.9.10",
        ] {
            assert_eq!(named(old), Some(true), "{old}");
        }
        for good in [
            "2.29.4",
            "2.29.7-desktop.1",
            "2.30.0",
            "v2.40.3",
            "5.8.1",
            "",
            "dev",
        ] {
            assert_eq!(named(good), None, "{good}");
        }
    }

    // Property: a finding of a record check names the stored insert days above 0, up to five one by one, and above
    // five their count and the first. Source of truth: the days given here and `date -u` of each.
    #[test]
    fn finding_names_the_stored_days() {
        let detail =
            |days: &[i32]| invariant_finding(Invariant::EventsWithoutSighting, 1, days).detail;
        assert!(!detail(&[]).contains("stored"));
        assert!(
            detail(&[20_796, 20_798]).ends_with("; stored for insert days 2026-12-09, 2026-12-11")
        );
        let many: Vec<i32> = (20_796..20_802).collect();
        assert!(detail(&many).ends_with("; stored for 6 insert days from 2026-12-09"));
    }
}
