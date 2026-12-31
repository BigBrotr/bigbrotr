//! `bigbrotr restore <id>` (docs/spec/deploy.md#restore, docs/spec/cli.md#backup): one backup written into empty
//! engines, under the job lock `backup`. It never merges into a running record: engines that hold a row are refused
//! with exit 2 and nothing changed. The order: the confirmation, the empty check, the schema check,
//! `bigbrotr.toml.restored`, the migrations up to the backup's schema (tables, users, grants, profiles and views that
//! no backup holds), the user step (the passwords of the secret files), the ClickHouse tables with no month, the
//! PostgreSQL files, each month from its piece and chain, what a damaged month costs (`lost`), `reconcile`, the sample
//! check, and the removal of the events without a restored sighting and the marks of their insert days. Each partition
//! is proven as it comes back, by the way of `backup verify` (`Bring`). No backup holds a locator: each is `rebuilding`
//! from the first row on, until its whole rebuild ends. A restore does not continue: the table `restore_mark` names one
//! that stopped.

pub(crate) mod lost;

use std::collections::BTreeMap;
use std::future::{Future, pending};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use bigbrotr_core::shell_word;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use self::lost::Damaged;
use self::lost::{WHOLE, empty as empty_partition, hopeless, missing_whole, older, settle};
use super::backup::manifest::{Manifest, TableEntry};
use super::backup::piece::{Bring, Pieces};
use super::backup::target::{BACKUP_TRIES, Target, failed, safe_segment};
use super::backup::verify::{NO_DROP_LIMIT, copy_files};
use super::backup::{Backups, LOCK_WAIT, Lock};
use super::bulk::{self, Ids};
use super::progress::{self, Bar};
use super::prune::{kept, window};
use super::publication;
use super::rebuild::{self, Left, Statistics};
use super::reconcile::{self, ReconcileDoc};
use super::scrub::{self, ScrubDoc};
use super::stop::Stop;
use super::view_tables;
use super::{
    Begin, Facts, OFF_DAYS, OpsReport, PER_PARTITION, Plan, REBUILT, doctor, gigabytes,
    gigabytes_up, sighted, thousands,
};
use crate::canon;
use crate::disk::{self, DiskFreeMin, PartitionSize, Volume};
use crate::disk_sync;
use crate::migrations::users::{UserError, set_users};
use crate::migrations::{self, Files, Options};
use crate::pg::lock::{self, Key};
use crate::pg::rows::derived::Derived;
use crate::pg::rows::role_status;
use crate::pg::rows::{installation, job, seen};
use crate::writer::doubt;
use crate::{Engine, Error, Store, ch_error, count, interrupt, pg_error};

/// `bigbrotr restore` (docs/spec/cli.md#command-tree): `<ID> [--confirm=<id>] [--from URL] [--dry-run]`.
#[derive(clap::Args, Debug)]
pub struct Args {
    /// The backup id, or a tag: the newest backup with it
    #[arg(value_name = "ID", value_parser = name)]
    pub id: String,
    /// The id of the backup, also when <ID> is its tag: the confirmation in a script
    #[arg(long, value_name = "ID", value_parser = name)]
    pub confirm: Option<String>,
    /// An s3:// backup target, before .env names BIGBROTR_BACKUP_URL
    #[arg(long, value_name = "URL")]
    pub from: Option<String>,
    /// Print the plan and write nothing
    #[arg(long)]
    pub dry_run: bool,
    #[arg(skip)]
    pub facts: Facts,
}

/// A backup id or a tag has the characters of a tag of `backup run`, so a refusal or a fix that names it holds no
/// other byte (docs/spec/security.md#output).
fn name(s: &str) -> Result<String, String> {
    super::backup::tag(s)
        .map_err(|_| "a backup id or tag is 1 to 64 of A-Z, a-z, 0-9, '-', '_' and '.'".to_owned())
}

impl Args {
    /// The command of the binary: the target of `--from`, else of `Facts`; the secret files, the users and the path of
    /// `bigbrotr.toml.restored` of `Facts`. Ctrl-C stops it.
    pub async fn run(self, store: &Store, begin: Begin<'_>) -> Result<OpsReport, Error> {
        let Args {
            id,
            confirm,
            from,
            dry_run,
            facts,
        } = self;
        let target = target(&facts, from.as_deref())?;
        if dry_run {
            return plan(store, &target, &id, from.as_deref())
                .await
                .map(|d| OpsReport::RestorePlan(Box::new(d)));
        }
        let users: Vec<&str> = facts.users.iter().map(String::as_str).collect();
        let r = Restore {
            id: &id,
            from: from.as_deref(),
            confirm: confirm.as_deref(),
            secrets: &facts.secrets,
            users: &users,
            config_out: &facts.restored,
            lock_wait: LOCK_WAIT,
            s3_tries: BACKUP_TRIES,
            sample: SAMPLE,
        };
        run_until(store, &target, &r, begin, interrupt::ctrl_c())
            .await
            .map(|d| OpsReport::Restore(Box::new(d)))
    }
}

/// The target of a restore: the one of `--from`, else of `facts`.
pub fn target(facts: &Facts, from: Option<&str>) -> Result<Target, Error> {
    facts.target_from(from).map_err(own)
}

/// An error of a part that `backup` shares, as one of the restore: a person sees which command it stopped.
fn own(e: Error) -> Error {
    match e {
        Error::BackupRefused { reason, fix } => Error::RestoreRefused { reason, fix },
        Error::BackupFailed { detail, fix } => Error::RestoreFailed { detail, fix },
        e => e,
    }
}

/// The whole command that restores the backup `id` of `from`, confirmed.
fn command(id: &str, from: Option<&str>) -> String {
    format!("bigbrotr restore {id}{} --confirm={id}", from_word(from))
}

/// The `--from` of a command on the target of this restore; empty for the one of `.env`.
fn from_word(from: Option<&str>) -> String {
    from.map_or_else(String::new, |url| format!(" --from {}", shell_word(url)))
}

/// The rows of `events` whose id and signature a restore computes again (start value, docs/spec/cli.md#backup).
pub const SAMPLE: u64 = 100_000;

/// The tables that `migrate` itself fills: the ledgers of each engine, `kinds` of ClickHouse and the table that a stopped
/// write of it leaves, and four of PostgreSQL with one row each; and the mark of a restore. They are no sign of a
/// running record. The test `restore::refuses_non_empty` (a pair that only `migrate` filled restores) fails when it
/// fills another table.
const SEEDED: [&str; 9] = [
    "schema_migrations",
    "schema_views",
    "chain_token",
    "collect_fence",
    "collect_stop",
    "installation",
    "restore_mark",
    "kinds",
    "kinds_next",
];

/// What a restore needs besides the store and the target.
#[derive(Clone, Debug)]
pub struct Restore<'a> {
    /// The backup id, or a tag: the newest backup with it.
    pub id: &'a str,
    /// `--from`, for the command that a refusal gives.
    pub from: Option<&'a str>,
    /// `--confirm`: the id of the backup that `id` names, never its tag (docs/spec/cli.md#backup).
    pub confirm: Option<&'a str>,
    /// The folder of the secret files `ch_<user>` of the user step.
    pub secrets: &'a Path,
    /// The SQL users of the user step (`migrations::users::USERS` in the binary).
    pub users: &'a [&'a str],
    /// Where the `bigbrotr.toml` of the backup goes: `bigbrotr.toml.restored` of the install folder.
    pub config_out: &'a Path,
    pub lock_wait: Duration,
    /// How often a `RESTORE` asks an S3 target that does not answer: `BACKUP_TRIES`, and fewer in a test.
    pub s3_tries: u32,
    pub sample: u64,
}

/// `bigbrotr.restore.plan/1`: what a restore writes, before its question (`restore --dry-run`). Both engines are empty:
/// for others the command is refused as the restore is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlanDoc {
    pub format: PlanFormat,
    /// The target holds every file of the backup, by names and sizes.
    pub ok: bool,
    /// Whether a person may stop the restore, and what a stop leaves.
    pub stop: Stop,
    /// The id of the backup, which the confirmation takes.
    pub id: String,
    /// The tag of the backup; null with none.
    pub tag: Option<String>,
    /// The schema of the backup.
    pub schema_clickhouse: u32,
    /// The number of the last migration of PostgreSQL in the backup.
    pub schema_postgres: u32,
    /// The partitions of the record tables, and the bytes that they take in ClickHouse.
    pub partitions: u64,
    /// The bytes that the restore will write.
    pub bytes: u64,
    /// The disk of ClickHouse, which holds more than these bytes.
    pub room: Room,
    /// The PostgreSQL tables that the restore will fill.
    pub postgres_tables: u64,
    /// The parts of the backup that lack a file at the target, and the older backup that each one will come from. A changed
    /// byte is not seen here: only the restore, which reads the data, finds it.
    pub damaged: Vec<Damaged>,
    /// The engines that the restore writes into.
    pub engines: doctor::Engines,
}

/// The room on the disk of ClickHouse for a restored record and what comes after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Room {
    /// The free space now.
    pub free_bytes: u64,
    /// What the locators and the statistics took when the backup was made: they are built again after the restore.
    pub rebuilt_bytes: u64,
    /// The free space at which history stops, with `disk_free_min = "auto"` and the largest month of the backup.
    pub history_guard_bytes: u64,
    /// What the disk lacks for the backup, the tables that are built again and that free space; 0 with room for all.
    pub missing_bytes: u64,
}

impl Room {
    /// The room on a disk with `volume` for the tables of a backup and for `rebuilt` bytes that are built again; `None`
    /// when a restore would not come to its end there (`needs`).
    fn of(tables: &[TableEntry], rebuilt: u64, volume: Volume) -> Option<Room> {
        volume.free.checked_sub(needs(tables))?;
        let parts: Vec<PartitionSize> = tables
            .iter()
            .map(|e| PartitionSize {
                table: e.table.clone(),
                partition: e.partition.clone(),
                parts: 1,
                rows: e.rows,
                bytes: e.bytes,
                record: e.partition != WHOLE,
            })
            .collect();
        let history = disk::thresholds(DiskFreeMin::Auto.value(volume, &parts)).history;
        let left = volume.free - bytes(tables);
        Some(Room {
            free_bytes: volume.free,
            rebuilt_bytes: rebuilt,
            history_guard_bytes: history,
            missing_bytes: history.saturating_add(rebuilt).saturating_sub(left),
        })
    }
}

/// What a restore of `tables` writes into ClickHouse.
fn bytes(tables: &[TableEntry]) -> u64 {
    let each = tables.iter().map(|e| e.bytes);
    each.fold(0, u64::saturating_add)
}

/// What a restore of `tables` needs on the disk of ClickHouse: their bytes, and 1.1 times the largest month. It ends with a
/// `DELETE` of the events that the backup has with no sighting (`orphans`), and ClickHouse starts one only with that much
/// free for a part: with less it waits, with no error (measured on 26.8.73: a part of 143 MB, 146 MB free).
fn needs(tables: &[TableEntry]) -> u64 {
    let months = tables.iter().filter(|e| e.partition != WHOLE);
    let largest = months.map(|e| e.bytes).max().unwrap_or(0);
    [largest, largest.div_ceil(10)]
        .into_iter()
        .fold(bytes(tables), u64::saturating_add)
}

/// The refusal of a disk that the restore of the backup `m` would fill: it would stop after hours and start again at zero,
/// or never end.
fn too_small(m: &Manifest, volume: Volume, from: Option<&str>) -> Error {
    let (takes, needs) = (bytes(&m.tables), needs(&m.tables));
    Error::RestoreRefused {
        reason: format!(
            "backup {} takes {} on the disk and its restore needs {} more to end, and the disk of ClickHouse has {} free",
            m.id,
            gigabytes_up(takes),
            gigabytes_up(needs.saturating_sub(takes)),
            gigabytes(volume.free)
        ),
        fix: format!(
            "free {} there, or name a folder on a larger disk in BIGBROTR_DATA of .env and start the engines there: \
             bigbrotr config env && docker compose up -d clickhouse postgres; then {}",
            gigabytes_up(needs.saturating_sub(volume.free)),
            command(&m.id, from)
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum PlanFormat {
    #[serde(rename = "bigbrotr.restore.plan/1")]
    V1,
}

/// `bigbrotr.restore/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RestoreDoc {
    pub format: RestoreFormat,
    /// No part of the backup is damaged, and the sample check found no bad row.
    pub ok: bool,
    /// What the plan said of a stop.
    pub stop: Stop,
    /// The id of the backup.
    pub id: String,
    /// The tag of the backup; null with none.
    pub tag: Option<String>,
    /// The schema of the backup, which the restored ledgers hold; `migrate` at the next start brings it to this binary.
    pub schema_clickhouse: u32,
    /// The number of the last migration of PostgreSQL in the backup.
    pub schema_postgres: u32,
    /// The PostgreSQL tables loaded and their rows.
    pub postgres_tables: u64,
    /// The rows of the PostgreSQL tables that were restored.
    pub postgres_rows: u64,
    /// Per record table, in the order of the restore: the partitions that came back and their rows.
    pub tables: Vec<TableRestored>,
    /// The parts of the backup that are damaged, and what stands in their place. The record says nothing of these months
    /// that it cannot prove, and collect asks the relays for them again.
    pub damaged: Vec<Damaged>,
    pub reconcile: ReconcileDoc,
    pub scrub: ScrubDoc,
    // docs/spec/data.md#write-chain.
    /// The rows of `events` removed for want of a restored sighting.
    pub orphans_removed: u64,
    /// The statistics tables of the backup, whose rebuild from the restored record waits for maintain.
    pub statistics_queued: Vec<String>,
    /// The statistics tables that the backup names and its schema does not have: nothing rebuilds them.
    pub statistics_unknown: Vec<String>,
    /// The path of `bigbrotr.toml.restored`; `null` when the target holds no `bigbrotr.toml` of the backup.
    pub config: Option<String>,
    /// The publications that the file of the backup has on and the written one off: `NIP-66`, `NIP-85`.
    pub publication_off: Vec<PublicationOff>,
}

// docs/spec/deploy.md#restore.
/// A publication that waits for the operator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PublicationOff {
    /// `NIP-66` or `NIP-85`.
    pub name: String,
    /// The table whose `enabled` turns it on again: `[census.publish]`.
    pub table: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum RestoreFormat {
    #[serde(rename = "bigbrotr.restore/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TableRestored {
    pub table: String,
    /// The partitions that were restored.
    pub partitions: u64,
    /// The rows that were restored.
    pub rows: u64,
}

/// The `stop` of a restore: the next one refuses engines that hold rows (`empty`).
pub fn stop() -> Stop {
    Stop::not_safe("a restore starts again at zero: run it in tmux")
}

/// The plan of a restore of the backup `id`: each check up to the question, and nothing written, the named collection
/// of the target neither.
pub async fn plan(
    store: &Store,
    target: &Target,
    id: &str,
    from: Option<&str>,
) -> Result<PlanDoc, Error> {
    plan_of(store, target, id, from).await.map_err(own)
}

async fn plan_of(
    store: &Store,
    target: &Target,
    id: &str,
    from: Option<&str>,
) -> Result<PlanDoc, Error> {
    let found = backups(target).await?;
    let m = found.named(id, target)?;
    m.same_schema_files()?;
    // No lock is held here, so a mark can be of a restore that runs now.
    let runs = lock::held(store.postgres(), &Key::BACKUP).await?;
    empty(store, m, runs, from).await?;
    let there = Pieces::read(target).await?;
    PlanDoc::of(
        store,
        target,
        &Source {
            all: &found.all,
            there: &there,
            m,
        },
        from,
    )
    .await
}

/// The backups at `target`, with a warning for each one that does not read: no month of it can stand in for a damaged one.
async fn backups(target: &Target) -> Result<Backups, Error> {
    let found = Backups::read(target).await?;
    found.warn();
    Ok(found)
}

/// What a restore takes the record from: the backup `m`, the older ones among `all` for a month that is damaged in it,
/// and the files that the target holds.
struct Source<'a> {
    all: &'a [Manifest],
    there: &'a Pieces,
    m: &'a Manifest,
}

/// `run_until` with no plan to print and no stop.
pub async fn run(store: &Store, target: &Target, r: &Restore<'_>) -> Result<RestoreDoc, Error> {
    run_until(store, target, r, &mut |_| {}, pending()).await
}

/// One restore: `begin` gets the plan before the first write, and `stop` ends the restore where it stands: Ctrl-C in
/// the binary.
pub async fn run_until(
    store: &Store,
    target: &Target,
    r: &Restore<'_>,
    begin: Begin<'_>,
    stop: impl Future<Output = ()>,
) -> Result<RestoreDoc, Error> {
    whole_run(store, target, r, begin, stop).await.map_err(own)
}

async fn whole_run(
    store: &Store,
    target: &Target,
    r: &Restore<'_>,
    begin: Begin<'_>,
    stop: impl Future<Output = ()>,
) -> Result<RestoreDoc, Error> {
    let found = backups(target).await?;
    // It answers, and a restore that ends starts again from zero.
    let target = &target.patient(r.s3_tries);
    let m = found.named(r.id, target)?;
    confirmed(r, m)?;
    // Before the lock and the collection of the target: nothing is written for a backup of other schema files.
    m.same_schema_files()?;
    // The engines may be empty, so the lock writes no `job` row: there is no table for it yet.
    let lock = Lock::bare(store, r.lock_wait).await?;
    let work = async {
        // Under the lock (`Target::write_collection`).
        target.write_collection(store.clickhouse()).await?;
        let there = Pieces::read(target).await?;
        let of = Source {
            all: &found.all,
            there: &there,
            m,
        };
        let doc = restore(store, target, &of, r, &lock, begin).await?;
        let more = uncounted(store, lock.pg()).await?;
        Ok::<_, Error>((doc, more))
    };
    let Some(result) = interrupt::until(stop, work).await else {
        // The session of the lock first: its open transaction would hold the reads of the check.
        drop(lock);
        return Err(interrupted(store, m, r.from).await);
    };
    let (doc, more) = result?;
    ended(lock.pg(), &doc, more).await?;
    Ok(doc)
}

/// The events of the restored record less those that the counts of the writers say. These came with the backup: they
/// have the events of a lost month and those removed before it, and none that came while it ran.
async fn uncounted(store: &Store, pg: &tokio_postgres::Client) -> Result<i64, Error> {
    let events: i64 = bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT toInt64(count()) FROM events FINAL {PER_PARTITION}, {}",
            scrub::KEYS
        ))
        .fetch_one()
        .await
        .map_err(ch_error("count the restored events"))?;
    Ok(events.saturating_sub(seen::counted(pg).await?.unwrap_or(0)))
}

/// The end of a restore in one transaction, so no reader sees a restore that is done and marked, or neither: the `job`
/// row that `migrate` takes for the backup before a migration (docs/spec/deploy.md#upgrade), the daily backup of maintain,
/// which is due at once (`job::backup_is_due`), `more`, the events that `uncounted` found, and the drop of the mark. A
/// damaged month does not hold the row back: the record says what it lost, and the backup is the one before the migration
/// all the same. A wrong id or signature does.
async fn ended(pg: &tokio_postgres::Client, doc: &RestoreDoc, more: i64) -> Result<(), Error> {
    let at = || pg_error("write the end of the restore");
    pg.batch_execute("BEGIN").await.map_err(at())?;
    if doc.scrub.ok {
        let args = serde_json::json!({ "id": doc.id });
        job::done(pg, job::RESTORE, &args, SystemTime::now()).await?;
    }
    if more != 0 {
        let args = serde_json::json!({ "events": more });
        job::done(pg, job::RECOUNT, &args, SystemTime::now()).await?;
    }
    job::backup_is_due(pg).await?;
    pg.batch_execute("DROP TABLE restore_mark; COMMIT")
        .await
        .map_err(at())
}

/// Marks the engines as those of a restore of backup `id` (docs/spec/cli.md#backup): a table beside the schema files,
/// made before the first row of the backup and dropped with the last write (`ended`), or when nothing of the backup stays
/// (`undo`). So engines with the mark hold a part of the backup.
async fn mark(pg: &tokio_postgres::Client, id: &str) -> Result<(), Error> {
    let at = || pg_error("mark the restore");
    pg.batch_execute("CREATE TABLE IF NOT EXISTS restore_mark (id text NOT NULL)")
        .await
        .map_err(at())?;
    pg.execute(
        "WITH old AS (DELETE FROM restore_mark) INSERT INTO restore_mark VALUES ($1)",
        &[&id],
    )
    .await
    .map_err(at())?;
    Ok(())
}

/// The backup of the mark: its restore runs now, or it stopped and the record is a part of the backup. `None`: no mark.
pub(crate) async fn marked(pg: &tokio_postgres::Client) -> Result<Option<String>, Error> {
    let at = || pg_error("read the mark of a restore");
    let there: bool = pg
        .query_one("SELECT to_regclass('restore_mark') IS NOT NULL", &[])
        .await
        .map_err(at())?
        .get(0);
    if !there {
        return Ok(None);
    }
    let id = pg
        .query_opt("SELECT id FROM restore_mark LIMIT 1", &[])
        .await
        .map_err(at())?;
    Ok(id.map(|r| r.get(0)))
}

/// Refuses engines whose record is a part of a backup: its restore stopped, or runs now. `migrate` of the binary asks
/// this first, and every role waits for `migrate`, so none writes into such a record.
pub async fn whole(store: &Store) -> Result<(), Error> {
    let pg = store.postgres();
    let Some(id) = marked(pg).await? else {
        return Ok(());
    };
    let (reason, fix) = if lock::held(pg, &Key::BACKUP).await? {
        (running(&id), WAIT)
    } else {
        (stopped(&id), AGAIN)
    };
    Err(Error::MigrateRefused {
        reason,
        fix: fix.to_owned(),
    })
}

/// What a command says of a restore that stopped, and `AGAIN`, the way on.
pub(crate) fn stopped(id: &str) -> String {
    format!("a restore of {id} stopped here. A restore does not continue")
}

pub(crate) const AGAIN: &str = "docker compose down, delete the data folder (BIGBROTR_DATA in .env, ./data by default), \
                                run bigbrotr config env, start the engines and run the restore again";

/// What a command says of a restore that runs now, and `WAIT`, the way on.
pub(crate) fn running(id: &str) -> String {
    format!("a restore of {id} runs here now: the record is not whole until it ends")
}

const WAIT: &str = "wait for its end";

/// What a stop left, by the check of the next restore: engines with no row, or a part of the backup.
async fn interrupted(store: &Store, m: &Manifest, from: Option<&str>) -> Error {
    let (done, fix) = match empty(store, m, false, from).await {
        Ok(()) => {
            // Stopped between the mark and the first row: a new record can start here too.
            unmark(store.postgres()).await.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "the mark of the restore stays: the next restore takes it away");
            });
            (
                format!(
                    "the restore of {} stopped before its first row: the engines are still empty",
                    m.id
                ),
                command(&m.id, from),
            )
        }
        Err(Error::RestoreRefused { reason, fix }) => (reason, fix),
        Err(e) => (
            format!(
                "{}, and the check of the engines failed: {e}",
                stopped(&m.id)
            ),
            AGAIN.to_owned(),
        ),
    };
    Error::Interrupted { done, fix }
}

async fn restore(
    store: &Store,
    target: &Target,
    of: &Source<'_>,
    r: &Restore<'_>,
    lock: &Lock,
    begin: Begin<'_>,
) -> Result<RestoreDoc, Error> {
    let m = of.m;
    empty(store, m, false, r.from).await?;
    let plan = PlanDoc::of(store, target, of, r.from).await?;
    begin(&Plan::Restore(Box::new(plan)));
    let (config, publication_off) = write_config(target, m, r.config_out).await?;
    let files = known(m);
    migrations::run(
        store,
        &Options {
            files,
            restore: true,
            ..Options::new()
        },
    )
    .await?;
    let since = store.disk().since();
    set_users(store, r.secrets, r.users, None)
        .await
        .map_err(|e| match e {
            UserError::Secret { .. } => Error::RestoreRefused {
                reason: format!("{e}; the engines hold the schema of the backup and no data"),
                fix: "write the secret file (one line, the password; owned by the user that runs bigbrotr, mode \
                      0600), then run restore again"
                    .to_owned(),
            },
            UserError::Engine(e) => e,
        })?;
    let mut record = Record::of(store, target, of, r).await?;
    mark(lock.pg(), &m.id).await?;
    let first = async {
        record.whole().await?;
        // The migrations made the dictionary, and loaded it, before its rows were back.
        canon::load(store).await?;
        load_postgres(store, lock.pg(), target, of, r.from).await
    };
    let loaded = match first.await {
        Ok(loaded) => loaded,
        // Nothing of the backup stays, so the restore of another one, or of this one again, starts at once.
        Err(e) => {
            undo(store, lock.pg(), m).await?;
            return Err(e);
        }
    };
    for row in &loaded.states {
        rebuild::copy_state(store, row).await?;
    }
    record.months().await?;
    let (tables, damaged) = (record.done, record.damaged);
    settle(store, lock.pg(), m, &damaged).await?;
    view_tables::fill(store.clickhouse(), SystemTime::now()).await?;
    let reconcile = reconcile::run(store).await?;
    let scrub = scrub::check(
        store,
        Some(r.sample),
        None::<super::progress::Bar<std::io::Sink>>,
    )
    .await?;
    // An import that had not ended can have events of its first day with no sighting. They go too, so a folder is read from
    // its start again.
    let open = job::first_unended(lock.pg(), false).await?;
    let cuts = m.epoch.insert_day.into_iter();
    let orphans_removed = match cuts.chain(open.map(|(_, day)| day)).min() {
        Some(cut) => orphans(store, cut).await?,
        None => 0,
    };
    job::start_over(lock.pg()).await?;
    doubt::merge_restored(store).await?;
    store.disk().sync(since).await?;
    Ok(RestoreDoc {
        format: RestoreFormat::V1,
        ok: scrub.ok && damaged.is_empty(),
        stop: stop(),
        id: m.id.clone(),
        tag: m.tag.clone(),
        schema_clickhouse: m.schema.clickhouse,
        schema_postgres: m.schema.postgres,
        postgres_tables: loaded.tables,
        postgres_rows: loaded.rows,
        tables,
        damaged,
        reconcile,
        scrub,
        orphans_removed,
        statistics_queued: loaded.statistics.queued,
        statistics_unknown: loaded.statistics.unknown,
        config,
        publication_off,
    })
}

/// Writes the `bigbrotr.toml` of the backup to `out`, with each publication off, and returns its path and what it
/// turned off; no path when the target holds none. It goes before the first write into the engines: a folder that does
/// not take the file stops the restore while they are empty, so the same command runs again. A file that the target
/// lost stops nothing, since the record is whole without it and no other run would find it. A restore that fails later
/// leaves the file, and the next one writes it again.
async fn write_config(
    target: &Target,
    m: &Manifest,
    out: &Path,
) -> Result<(Option<String>, Vec<PublicationOff>), Error> {
    let Some(rel) = m.config.iter().find(|c| *c == "config/bigbrotr.toml") else {
        return Ok((None, Vec::new()));
    };
    let path = format!("backups/{}/{rel}", m.id);
    let Some(bytes) = target.get(&path).await? else {
        tracing::warn!(
            "{path} is named by the manifest and missing at the target: the restore goes on without it; write \
             bigbrotr.toml by hand"
        );
        return Ok((None, Vec::new()));
    };
    let (bytes, turned_off) = match std::str::from_utf8(&bytes) {
        Ok(text) => {
            let (text, off) = publication::off(text, &m.id);
            (text.into_bytes(), off)
        }
        Err(_) => (bytes, Vec::new()),
    };
    std::fs::write(out, bytes).map_err(|e| {
        let reason = format!("{} cannot be written: {e}", out.display());
        // Space can come back by itself: exit 1. A folder of another user cannot: exit 2 (docs/spec/cli.md#exit-codes).
        if matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded) {
            Error::RestoreFailed {
                detail: format!("{reason}; nothing was restored"),
                fix: "free space in its folder, then run restore again".to_owned(),
            }
        } else {
            Error::RestoreRefused {
                reason,
                fix: "make its folder writable by the user that runs bigbrotr, then run restore again"
                    .to_owned(),
            }
        }
    })?;
    let turned_off = turned_off.into_iter().map(|(table, name)| PublicationOff {
        name: name.to_owned(),
        table,
    });
    Ok((Some(out.display().to_string()), turned_off.collect()))
}

/// The confirmation of docs/spec/cli.md#backup: `--confirm` is the id of the backup, also when the command names it by
/// its tag. Else the command stops before the job lock and the engines (exit 2) and names the flag with the id, as the
/// other confirmations of the binary do (docs/spec/cli.md#rules). The store asks no question, on a terminal neither.
fn confirmed(r: &Restore<'_>, m: &Manifest) -> Result<(), Error> {
    if r.confirm == Some(m.id.as_str()) {
        return Ok(());
    }
    let reason = match r.confirm {
        None => format!(
            "restore writes backup {} into the engines and needs its id as the confirmation",
            m.id
        ),
        Some(given) => format!(
            "--confirm={given} is not the id of backup {}: the confirmation is the id, also when the command names \
             the backup by its tag",
            m.id
        ),
    };
    Err(Error::RestoreRefused {
        reason,
        fix: command(&m.id, r.from),
    })
}

/// The roles stop first: one that runs would start on the new engines while the restore fills them.
const ELSEWHERE: &str = "on a new host, or here after docker compose down and with a new data folder (BIGBROTR_DATA \
                         in .env): bigbrotr config env, docker compose up -d clickhouse postgres, then";

/// The refusal of engines that are not empty, for `what` they hold: rows of a restore that stopped, or with `runs` of
/// the one that runs now, or a record. `again` is the command for engines that are empty.
async fn not_empty(store: &Store, runs: bool, again: &str, what: String) -> Error {
    let (reason, fix) = match marked(store.postgres()).await {
        Err(e) => return e,
        Ok(Some(id)) if runs => (running(&id), WAIT.to_owned()),
        Ok(Some(id)) => (stopped(&id), format!("{AGAIN}: {again}")),
        Ok(None) => (
            format!(
                "{what}. restore writes only into empty engines; it never merges into a running record"
            ),
            format!("{ELSEWHERE}: {again}"),
        ),
    };
    Error::RestoreRefused { reason, fix }
}

/// The empty check (docs/spec/cli.md#backup): no table of the ClickHouse database and none of the PostgreSQL schema holds
/// a row but those that `migrate`, a restore and a refused `backup run` write, and no ledger is past the backup's schema. Else exit
/// 2, and nothing was changed (`not_empty`).
async fn empty(store: &Store, m: &Manifest, runs: bool, from: Option<&str>) -> Result<(), Error> {
    let again = command(&m.id, from);
    let refuse = |what: String| not_empty(store, runs, &again, what);
    let ch = store.clickhouse();
    let (database, table, rows): (String, String, u64) = ch
        .query(
            "SELECT currentDatabase(), name, coalesce(total_rows, 0) AS n FROM system.tables \
             WHERE database = currentDatabase() AND name NOT IN ? ORDER BY n DESC, name LIMIT 1",
        )
        .bind(SEEDED.as_slice())
        .fetch_optional()
        .await
        .map_err(ch_error("read the tables of the database"))?
        .unwrap_or_default();
    if rows > 0 {
        return Err(refuse(format!(
            "clickhouse database {database} is not empty ({} rows in {table})",
            thousands(rows)
        ))
        .await);
    }
    let pg = store.postgres();
    let tables: Vec<String> = pg
        .query(
            "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema() ORDER BY 1",
            &[],
        )
        .await
        .map_err(pg_error("list the PostgreSQL tables"))?
        .iter()
        .map(|row| row.get(0))
        .collect();
    for table in tables.iter().filter(|t| !SEEDED.contains(&t.as_str())) {
        if !safe_segment(table) {
            return Err(refuse(format!("postgres holds the table {table:?}")).await);
        }
        let but = if table == "job" {
            format!("WHERE NOT {}", job::OF_NO_RECORD)
        } else {
            String::new()
        };
        let any: bool = pg
            .query_one(
                &format!("SELECT EXISTS (SELECT 1 FROM \"{table}\" {but})"),
                &[],
            )
            .await
            .map_err(pg_error(format!("read the PostgreSQL table {table}")))?
            .get(0);
        if any {
            return Err(refuse(format!("postgres table {table} is not empty")).await);
        }
    }
    let pending = migrations::migrate(store, migrations::Mode::Check).await?;
    for (engine, backup) in [
        (Engine::ClickHouse, m.schema.clickhouse),
        (Engine::Postgres, m.schema.postgres),
    ] {
        let last = migrations::list(engine).last().map_or(0, |x| x.version);
        let applied = migrations::list(engine)
            .iter()
            .filter(|x| !pending.iter().any(|p| p.is(engine, x)))
            .map(|x| x.version)
            .max()
            .unwrap_or(0);
        if backup > last {
            return Err(Error::RestoreRefused {
                reason: format!(
                    "backup {} has the {engine} schema {backup:04}; this binary knows {last:04}",
                    m.id
                ),
                // The files that the backup has are those of this binary (`same_schema_files`): a newer build made it.
                fix: "restore with the version that made the backup, or a newer one".to_owned(),
            });
        }
        if applied > backup {
            return Err(refuse(format!(
                "the {engine} ledger holds migration {applied:04}, past the schema {backup:04} of backup {}",
                m.id
            ))
            .await);
        }
    }
    Ok(())
}

/// The migrations of this binary up to the schema of the backup, so the tables that the pieces and files fill have the
/// form they were copied from.
fn known(m: &Manifest) -> Files<'static> {
    let upto = |engine: Engine, version: u32| {
        let list = migrations::list(engine);
        &list[..list.partition_point(|x| x.version <= version)]
    };
    let clickhouse = upto(Engine::ClickHouse, m.schema.clickhouse);
    // The views name the columns of the last schema, and the statistics are those that the views read.
    let whole = clickhouse.len() == migrations::list(Engine::ClickHouse).len();
    Files {
        clickhouse,
        postgres: upto(Engine::Postgres, m.schema.postgres),
        statistics: Files::BINARY.statistics.filter(|_| whole),
        views: Files::BINARY.views.filter(|_| whole),
    }
}

/// Moves the sequence of each column that has one (`serial`, identity) above the rows of its table. `COPY` brings the
/// ids and leaves the sequences at their start, so the next row, such as the next job, would take an id that is there.
/// A table with no row moves nothing. `reconcile` then looks at the ids that only ClickHouse holds.
const IDS_ABOVE_ROWS: &str = "\
DO $$
DECLARE s record;
BEGIN
  FOR s IN
    SELECT c.relname AS tbl, a.attname AS col, pg_get_serial_sequence(quote_ident(c.relname), a.attname) AS seq
    FROM pg_class AS c JOIN pg_attribute AS a ON a.attrelid = c.oid
    WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind = 'r' AND a.attnum > 0 AND NOT a.attisdropped
  LOOP
    IF s.seq IS NOT NULL THEN
      EXECUTE format('SELECT setval(%L, max(%I)) FROM %I', s.seq, s.col, s.tbl);
    END IF;
  END LOOP;
END $$";

/// The host that made the backup can have published newer events of these addresses since: a publication that is turned
/// on again signs them anew, and sends none of the backup.
const NO_NIP66: &str = "DELETE FROM own_events WHERE publication = 'nip66'";

/// The NIP-85 events of the backup stay, as the keys that a later run deletes. Their relays can hold newer ones, so the
/// signing of maintain (`jobs::nip85`) dates every event after this time (docs/spec/nip85.md#signing).
const NIP85_AFTER: &str = "\
WITH said AS (SELECT jsonb_build_object('after', ceil(extract(epoch FROM now()))::bigint) AS after),
up AS (UPDATE job SET checkpoint = coalesce(checkpoint, '{}') || said.after FROM said
       WHERE id = (SELECT max(id) FROM job WHERE name = 'nip85') RETURNING id)
INSERT INTO job (name, state, started, ended, checkpoint)
SELECT 'nip85', 'done', now(), now(), said.after FROM said WHERE NOT EXISTS (SELECT FROM up)";

/// Every PostgreSQL file of the backup, checked by its BLAKE3 and loaded in one transaction with the state of the
/// locators (`rebuild::lost`) and the jobs and the state of the statistics tables (`rebuild::queue_statistics`,
/// `rebuild::statistics_lost`): a file that fails leaves no row of any.
async fn load_postgres(
    store: &Store,
    pg: &tokio_postgres::Client,
    target: &Target,
    of: &Source<'_>,
    from: Option<&str>,
) -> Result<Loaded, Error> {
    let m = of.m;
    pg.batch_execute("BEGIN")
        .await
        .map_err(pg_error("begin the PostgreSQL load"))?;
    let loaded = async {
        let live: String = pg
            .query_one("SELECT current_schema()::text", &[])
            .await
            .map_err(pg_error("read the schema"))?
            .get(0);
        let loaded = copy_files(pg, target, m, &live).await?;
        pg.batch_execute(IDS_ABOVE_ROWS)
            .await
            .map_err(pg_error("move the sequences above the loaded rows"))?;
        pg.batch_execute(NO_NIP66)
            .await
            .map_err(pg_error("remove the NIP-66 events of the backup"))?;
        pg.batch_execute(NIP85_AFTER)
            .await
            .map_err(pg_error("date the NIP-85 events after the restore"))?;
        role_status::without_statistics(pg).await?;
        job::without_failures(pg).await?;
        // The installation that wrote the backup can still run: its target is not the one of this record until a person
        // says so.
        installation::renew(pg).await?;
        let mut states = rebuild::lost(pg, &REBUILT).await?;
        let cause = serde_json::json!({ "cause": "restore" });
        let statistics = rebuild::queue_statistics(store, pg, &cause).await?;
        states.extend(rebuild::statistics_lost(pg, &statistics.queued, Left::Nothing).await?);
        Ok::<_, Error>((loaded, states, statistics))
    }
    .await;
    // A file that fails can fail those that name its rows: the one whose own bytes are wrong is the cause.
    let bad = match &loaded {
        Ok((per_file, ..)) => per_file
            .iter()
            .zip(&m.postgres)
            .filter_map(|((_, detail), f)| Some((f.table.as_str(), detail.as_deref()?)))
            .min_by_key(|(_, detail)| !detail.starts_with("blake3: ")),
        Err(_) => None,
    };
    if loaded.is_err() || bad.is_some() {
        let _ = pg.batch_execute("ROLLBACK").await;
    }
    if let Some((table, detail)) = bad {
        let table = format!("the PostgreSQL table {table}");
        let hopeless = hopeless(target, (of.all, of.there), (m, from), (&table, detail));
        return Err(hopeless.await?);
    }
    let (per_file, states, statistics) = loaded?;
    pg.batch_execute("COMMIT")
        .await
        .map_err(pg_error("end the PostgreSQL load"))?;
    Ok(Loaded {
        tables: count(m.postgres.len()),
        rows: per_file.iter().filter_map(|(rows, _)| *rows).sum(),
        states,
        statistics,
    })
}

/// What `load_postgres` wrote.
struct Loaded {
    tables: u64,
    rows: u64,
    /// The new state of each locator and each statistics table, for `derived_state`.
    states: Vec<Derived>,
    statistics: Statistics,
}

/// The table that takes the ClickHouse ledger of the backup until one `EXCHANGE TABLES` puts it in the place of the
/// ledger that `migrate` wrote. A role, `doctor` or `backup run` reads the ledger while a restore runs: an emptied
/// ledger would read as schema 0000 to it and to a `migrate`, which then applies every file again (#1876). A restore
/// stopped before the exchange leaves this table, and its rows: the empty check refuses the next restore, as it refuses
/// the record tables that such a restore filled before.
const LEDGER: &str = "schema_migrations";
const LEDGER_RESTORED: &str = "schema_migrations_restored";

/// The ClickHouse tables of the record as they come back.
struct Record<'a> {
    store: &'a Store,
    target: &'a Target,
    of: &'a Source<'a>,
    r: &'a Restore<'a>,
    database: String,
    ids: Ids,
    /// The entries of the manifest by table, in the order of the backup.
    tables: Vec<(&'a str, Vec<&'a TableEntry>)>,
    done: Vec<TableRestored>,
    damaged: Vec<Damaged>,
    /// In MB; `None` where no person looks.
    bar: Option<Bar<std::io::Stderr>>,
}

impl<'a> Record<'a> {
    async fn of(
        store: &'a Store,
        target: &'a Target,
        of: &'a Source<'a>,
        r: &'a Restore<'a>,
    ) -> Result<Record<'a>, Error> {
        let database: String = store
            .clickhouse()
            .query("SELECT currentDatabase()")
            .fetch_one()
            .await
            .map_err(ch_error("read the name of the database"))?;
        if !safe_segment(&database) {
            return Err(failed(format!(
                "the database {database:?} has a name no restore can take"
            )));
        }
        let mut by_table: BTreeMap<&str, Vec<&TableEntry>> = BTreeMap::new();
        for e in &of.m.tables {
            by_table.entry(e.table.as_str()).or_default().push(e);
        }
        let order = super::backup::ORDER;
        let mut tables: Vec<_> = by_table.into_iter().collect();
        tables
            .sort_by_key(|(table, _)| order.iter().position(|t| t == table).unwrap_or(order.len()));
        let bytes = of.m.tables.iter().map(|e| e.bytes).sum::<u64>();
        Ok(Record {
            store,
            target,
            of,
            r,
            ids: Ids::new(&database),
            database,
            done: tables
                .iter()
                .map(|(table, _)| TableRestored {
                    table: (*table).to_owned(),
                    partitions: 0,
                    rows: 0,
                })
                .collect(),
            tables,
            damaged: Vec::new(),
            bar: progress::shown()
                .then(|| Bar::new(std::io::stderr(), "restore", "MB", bytes.div_ceil(MB))),
        })
    }

    /// The tables with no month, each proven, and the ledger in its place. A damaged one is the end of the restore:
    /// without a registry or a configuration log the rest is no record.
    async fn whole(&mut self) -> Result<(), Error> {
        for i in 0..self.tables.len() {
            let (table, entries) = &self.tables[i];
            let Some(&e) = entries.iter().find(|e| e.partition == WHOLE) else {
                continue;
            };
            let table = *table;
            if let Some(bad) = self.prove(self.of.m, e).await? {
                let of = (self.of.all, self.of.there);
                let m = (self.of.m, self.r.from);
                return Err(hopeless(self.target, of, m, (table, &bad)).await?);
            }
            self.back(i, e);
        }
        let ch = self.store.clickhouse();
        if self.tables.iter().any(|(table, _)| *table == LEDGER) {
            ch.query(&format!("EXCHANGE TABLES {LEDGER} AND {LEDGER_RESTORED}"))
                .execute()
                .await
                .map_err(ch_error("put the ledger of the backup in place"))?;
            disk_sync::exchanged(ch, LEDGER).await?;
            ch.query(&format!("DROP TABLE {LEDGER_RESTORED} SYNC"))
                .execute()
                .await
                .map_err(ch_error("drop the ledger that migrate wrote"))?;
        }
        Ok(())
    }

    /// The months of every table, each proven. For a damaged one, the newest older piece that passes, else none.
    async fn months(&mut self) -> Result<(), Error> {
        for i in 0..self.tables.len() {
            let entries: Vec<&TableEntry> = self.tables[i].1.clone();
            for e in entries.into_iter().filter(|e| e.partition != WHOLE) {
                let Some(detail) = self.prove(self.of.m, e).await? else {
                    self.back(i, e);
                    continue;
                };
                tracing::warn!(
                    table = e.table,
                    partition = e.partition,
                    "damaged in the backup: {detail}"
                );
                let mut instead = None;
                for (other, older) in older(self.of.all, self.of.m, self.of.there, e) {
                    if self.prove(other, older).await?.is_none() {
                        self.back(i, older);
                        instead = Some(other);
                        break;
                    }
                }
                self.damaged.push(Damaged::of(e, detail, instead));
            }
            self.merges(self.tables[i].0).await?;
        }
        if let Some(bar) = self.bar.take() {
            bar.finish();
        }
        Ok(())
    }

    /// Counts the partition of `e` as one that came back.
    fn back(&mut self, table: usize, e: &TableEntry) {
        self.done[table].partitions += 1;
        self.done[table].rows += e.rows;
        if let Some(bar) = &mut self.bar {
            bar.add(e.bytes.div_ceil(MB));
        }
    }

    /// Brings the partition of `e`, an entry of `m`, into its table and proves it (`Bring::prove`); one that does not pass
    /// leaves no row. Returns why it did not.
    async fn prove(&self, m: &Manifest, e: &TableEntry) -> Result<Option<String>, Error> {
        let ch = self.store.clickhouse();
        let (into, make) = match e.table.as_str() {
            LEDGER => (LEDGER_RESTORED, true),
            table => (table, false),
        };
        let again = command(&self.of.m.id, self.r.from);
        let (left, again) = if e.partition == WHOLE {
            let left = "nothing of the backup stays in the engines";
            (left.to_owned(), again)
        } else {
            (stopped(&self.of.m.id), format!("{AGAIN}: {again}"))
        };
        let fix = format!(
            "bigbrotr backup list{}: it reads the target; when it answers, {again}",
            from_word(self.r.from)
        );
        let bring = Bring {
            ch,
            ids: &self.ids,
            kind: "restore",
            target: self.target,
            m,
            left: &left,
            fix: &fix,
        };
        let brought = bring.prove(e, &self.database, into, make).await?;
        if brought.bad.is_some() && !make {
            empty_partition(ch, into, &e.partition).await?;
        }
        if e.partition == WHOLE && !make {
            self.merges(into).await?;
        }
        Ok(brought.bad)
    }

    /// Starts the merges of `table` again, which `Bring::prove` stopped for its count.
    async fn merges(&self, table: &str) -> Result<(), Error> {
        let sql = format!("SYSTEM START MERGES `{}`.`{table}`", self.database);
        let started = self.store.clickhouse().query(&sql).execute().await;
        started.map_err(ch_error(format!("start the merges of {table}")))
    }
}

/// One MB, the unit of the bar.
const MB: u64 = 1_000_000;

/// Takes every row of the backup out of the engines again: those of the tables with no month, the only ones before the
/// PostgreSQL files are in, and then the mark. So the engines are as `migrate` left them.
async fn undo(store: &Store, pg: &tokio_postgres::Client, m: &Manifest) -> Result<(), Error> {
    let ch = store.clickhouse();
    let whole = m
        .tables
        .iter()
        .filter(|e| e.partition == WHOLE && e.table != LEDGER);
    let mut sqls = vec![format!("DROP TABLE IF EXISTS {LEDGER_RESTORED} SYNC")];
    for e in whole {
        sqls.push(format!("TRUNCATE TABLE `{}` SYNC {NO_DROP_LIMIT}", e.table));
        sqls.push(format!("SYSTEM START MERGES `{}`", e.table));
    }
    for sql in sqls {
        let undone = ch.query(&sql).execute().await;
        undone.map_err(ch_error("take the rows of the damaged backup out again"))?;
    }
    unmark(pg).await
}

/// The end of the mark, when the engines hold no row of the backup.
async fn unmark(pg: &tokio_postgres::Client) -> Result<(), Error> {
    pg.batch_execute("DROP TABLE IF EXISTS restore_mark")
        .await
        .map_err(pg_error("remove the mark of the restore"))
}

/// docs/spec/data.md#write-chain, "After a restore": for each insert day at and after the cut whose provenance was
/// `all` (`config_log`, `OFF_DAYS`), the events with no restored sighting at or after the cut are removed, but for those
/// that a prune left with none (`sighted`, `prune::kept`). A statement holds the keys of one of these days in one month: the
/// cut can be far back, and all that was seen since fits in no memory. Returns the rows removed.
async fn orphans(store: &Store, cut: i32) -> Result<u64, Error> {
    let ch = store.clickhouse();
    let at = || ch_error("remove the events without a restored sighting");
    let days: Vec<(u16, u32)> = ch
        .query(&format!(
            "SELECT DISTINCT ins, toUInt32(_partition_id) AS p FROM events \
             WHERE ins >= ? AND ins NOT IN ({OFF_DAYS}) ORDER BY ins, p"
        ))
        .bind(cut)
        .fetch_all()
        .await
        .map_err(at())?;
    let mut removed = 0;
    for (day, month) in days {
        let of_day = format!("ins = {day} AND {}", window(month));
        let filter = format!(
            "{of_day} AND {} AND {} AND (created_at, id) NOT IN ( \
               SELECT created_at, id FROM sightings \
               WHERE ins >= {cut} AND (created_at, id) IN (SELECT created_at, id FROM events WHERE {of_day}))",
            sighted(),
            kept::unnamed(&of_day)
        );
        let n: u64 = ch
            // The events, not their copies: an unmerged repeat row is one event (docs/spec/data.md#exact-counts).
            .query(&format!(
                "SELECT count() FROM (SELECT 1 FROM events WHERE {filter} GROUP BY kind, pubkey, created_at, id)"
            ))
            .fetch_one()
            .await
            .map_err(at())?;
        if n > 0 {
            // `transitions` is copied after `sightings`, so an event of which the backup has no sighting can have a
            // transition. It goes first, as in a prune: it points to the event.
            for delete in [
                format!(
                    "DELETE FROM transitions WHERE (created_at, id) IN (SELECT created_at, id FROM events WHERE {filter})"
                ),
                format!("DELETE FROM events WHERE {filter}"),
            ] {
                ch.query(&delete).execute().await.map_err(at())?;
            }
            removed += n;
        }
    }
    Ok(removed)
}

impl PlanDoc {
    /// The plan of the restore `of`. A backup whose tables with no month, or whose PostgreSQL files, are not all at the
    /// target is refused as the restore of it is (`hopeless`), and so is one that the disk has no room for.
    async fn of(
        store: &Store,
        target: &Target,
        of: &Source<'_>,
        from: Option<&str>,
    ) -> Result<PlanDoc, Error> {
        let (m, there) = (of.m, of.there);
        if let Some((table, what)) = missing_whole(target, m, there).await? {
            return Err(hopeless(target, (of.all, there), (m, from), (&table, &what)).await?);
        }
        let volume = disk::volume(store).await?;
        let room = Room::of(&m.tables, m.rebuilt_bytes, volume)
            .ok_or_else(|| too_small(m, volume, from))?;
        let damaged: Vec<Damaged> = m
            .tables
            .iter()
            .filter_map(|e| {
                let what = there.missing(m, e)?;
                let instead = older(of.all, m, there, e).first().map(|(other, _)| *other);
                Some(Damaged::of(e, what, instead))
            })
            .collect();
        Ok(PlanDoc {
            format: PlanFormat::V1,
            ok: damaged.is_empty(),
            stop: stop(),
            id: m.id.clone(),
            tag: m.tag.clone(),
            schema_clickhouse: m.schema.clickhouse,
            schema_postgres: m.schema.postgres,
            partitions: count(m.tables.len()),
            bytes: bytes(&m.tables),
            room,
            postgres_tables: count(m.postgres.len()),
            damaged,
            engines: doctor::engines(store).await?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Room, TableEntry, Volume, WHOLE, orphans};
    use crate::testkit::TempDb;

    const GB: u64 = 1_000_000_000;

    // Property: the removal after a restore holds the keys of one insert day in one month, and not those of all that was
    // seen since the cut, which is far back where an import had not ended for long. With 3 M sightings since, and a limit
    // that their keys do not fit in, the events of the day with no sighting go, in both months, and the other one stays.
    // Source of truth: the rows written here.
    #[tokio::test]
    async fn the_time_since_the_cut_takes_no_memory() {
        const DAY: i32 = 20_100;
        let db = TempDb::new().await;
        let ch = db.clickhouse();
        for sql in [
            format!(
                "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
                 SELECT 1, SHA256('author'), created_at, SHA256(name), 'full', {DAY} \
                 FROM values('name String, created_at UInt64', ('seen', 1733011200), ('not', 1733011201), ('nor', 1730419200))"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT 1733011200, SHA256('seen'), 1, 'import', 1, now64(3), {DAY}, 1"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT 1733011200 + number % 86400, SHA256(toString(number)), 1, 'live', 0, now64(3), {DAY} + 9, 1 \
                 FROM numbers(3000000)"
            ),
        ] {
            ch.query(&sql).execute().await.unwrap();
        }
        let limit = "max_threads = 2, max_untracked_memory = 0, max_memory_usage = 80000000";
        let store = db.store_limited(limit).await;
        assert_eq!(orphans(&store, DAY).await.unwrap(), 2);
        let left = "SELECT count(), any(id) = SHA256('seen') FROM events";
        let left: (u64, bool) = ch.query(left).fetch_one().await.unwrap();
        assert_eq!(left, (1, true));
    }

    // Property (docs/spec/deploy.md#restore-room): a backup that leaves 1.1 times its largest month free has a plan, and with
    // one byte less it has none; what is missing is the free space at which history stops, 5/3 of 10 GB or of 1.2 times the
    // largest month, with the tables that are built again, down to 0. A table with no month is no month. Source of truth:
    // the sums done here by hand.
    #[test]
    fn the_room_of_a_backup() {
        let entry = |partition: &str, gb: u64| TableEntry {
            table: "events".to_owned(),
            partition: partition.to_owned(),
            rows: 1,
            bytes: gb * GB,
            content: String::new(),
            compacted_ms: None,
            piece: String::new(),
            chain: Vec::new(),
        };
        let tables = [entry("202501", 60), entry("202502", 100), entry(WHOLE, 300)];
        let of = |tables: &[TableEntry], rebuilt: u64, free: u64| {
            let total = 4_000 * GB;
            let room = Room::of(tables, rebuilt, Volume { free, total })?;
            assert_eq!((room.free_bytes, room.rebuilt_bytes), (free, rebuilt));
            Some((room.history_guard_bytes, room.missing_bytes))
        };
        // 1.2 x 100 GB x 5/3.
        let guard = 200 * GB;
        for (free, want) in [
            (570 * GB - 1, None),
            (570 * GB, Some((guard, 240 * GB))),
            (810 * GB - 1, Some((guard, 1))),
            (810 * GB, Some((guard, 0))),
            (4_000 * GB, Some((guard, 0))),
        ] {
            assert_eq!(of(&tables, 150 * GB, free), want, "{free}");
        }
        let floor = 16_666_666_666;
        assert_eq!(of(&[], 0, 0), Some((floor, floor)));
    }
}
