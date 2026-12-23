//! `bigbrotr restore <id>` (docs/spec/deploy.md#restore, docs/spec/cli.md#backup): one backup written into empty
//! engines, under the job lock `backup`. It never merges into a running record: engines that hold a row are refused
//! with exit 2 and nothing changed. The order: the confirmation, the empty check, the schema check,
//! `bigbrotr.toml.restored`, the migrations up to the backup's schema (tables, users, grants, profiles and views that
//! no backup holds), the user step (the passwords of the secret files), the PostgreSQL files, each partition from its
//! piece and chain, `reconcile`, the sample check, and the removal of the events without a restored sighting and the
//! marks of their insert days. No backup holds a locator: each is `rebuilding` from the first row on, until its whole
//! rebuild ends. A restore does not continue: the table `restore_mark` names one that stopped.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::future::{Future, pending};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use bigbrotr_core::shell_word;
use schemars::JsonSchema;
use serde::Serialize;

use super::backup::manifest::{Manifest, TableEntry};
use super::backup::target::{Target, failed, safe_segment};
use super::backup::verify::{PgFile, copy_files};
use super::backup::{LOCK_WAIT, Lock, manifests, named};
use super::prune::kept;
use super::publication;
use super::rebuild::{self, Statistics};
use super::reconcile::{self, ReconcileDoc};
use super::scrub::{self, ScrubDoc};
use super::stop::Stop;
use super::{
    Begin, Facts, LOCATORS, Marks, OFF_DAYS, OpsReport, Plan, REBUILT, doctor, sighted, thousands,
};
use crate::migrations::users::{UserError, set_users};
use crate::migrations::{self, Files, Options};
use crate::pg::lock::{self, Key};
use crate::pg::rows::derived::Derived;
use crate::pg::rows::{job, marked_day};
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

/// A refusal of a part that `backup` shares, as one of the restore: a person sees which command it stopped.
fn own(e: Error) -> Error {
    match e {
        Error::BackupRefused { reason, fix } => Error::RestoreRefused { reason, fix },
        e => e,
    }
}

/// The whole command that restores the backup `id` of `from`, confirmed.
fn command(id: &str, from: Option<&str>) -> String {
    let from = from.map_or_else(String::new, |url| format!(" --from {}", shell_word(url)));
    format!("bigbrotr restore {id}{from} --confirm={id}")
}

/// The rows of `events` whose id and signature a restore computes again (start value, docs/spec/cli.md#backup).
pub const SAMPLE: u64 = 100_000;

/// The tables that `migrate` itself fills: the ledger of each engine, `kinds` of ClickHouse and the table that a stopped
/// write of it leaves, and three of PostgreSQL with one row each; and the mark of a restore. They are no sign of a
/// running record. The test `restore::refuses_non_empty` (a pair that only `migrate` filled restores) fails when it
/// fills another table.
const SEEDED: [&str; 7] = [
    "schema_migrations",
    "chain_token",
    "collect_fence",
    "collect_stop",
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
    pub sample: u64,
}

/// `bigbrotr.restore.plan/1`: what a restore writes, before its question (`restore --dry-run`). Both engines are empty:
/// for others the command is refused as the restore is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlanDoc {
    pub format: PlanFormat,
    pub ok: bool,
    /// Whether a person may stop the restore, and what a stop leaves.
    pub stop: Stop,
    /// The id of the backup, which the confirmation takes.
    pub id: String,
    pub tag: Option<String>,
    /// The schema of the backup.
    pub schema_clickhouse: u32,
    pub schema_postgres: u32,
    /// The partitions of the record tables, and the bytes that they take in ClickHouse.
    pub partitions: u64,
    pub bytes: u64,
    pub postgres_tables: u64,
    /// The engines that the restore writes into.
    pub engines: doctor::Engines,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum PlanFormat {
    #[serde(rename = "bigbrotr.restore.plan/1")]
    V1,
}

/// `bigbrotr.restore/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RestoreDoc {
    pub format: RestoreFormat,
    /// The sample check found no bad row.
    pub ok: bool,
    /// What the plan said of a stop.
    pub stop: Stop,
    pub id: String,
    pub tag: Option<String>,
    /// The schema of the backup, which the restored ledgers hold; `migrate` at the next start brings it to this binary.
    pub schema_clickhouse: u32,
    pub schema_postgres: u32,
    /// The PostgreSQL tables loaded and their rows.
    pub postgres_tables: u64,
    pub postgres_rows: u64,
    /// Per record table, in the order of the restore: its partitions and the rows of the manifest.
    pub tables: Vec<TableRestored>,
    pub reconcile: ReconcileDoc,
    pub scrub: ScrubDoc,
    /// The rows of `events` removed for want of a restored sighting (docs/spec/data.md#write-chain).
    pub orphans_removed: u64,
    /// The insert days at and after the cut marked for the locators.
    pub days_marked: u64,
    /// The statistics tables of the backup, whose rebuild from the restored record waits for maintain.
    pub statistics_queued: Vec<String>,
    /// The statistics tables that the backup names and its schema does not have: nothing rebuilds them.
    pub statistics_unknown: Vec<String>,
    /// The path of `bigbrotr.toml.restored`; `null` when the target holds no `bigbrotr.toml` of the backup.
    pub config: Option<String>,
    /// The publications that the file of the backup has on and the written one off: `NIP-66`, `NIP-85`.
    pub publication_off: Vec<PublicationOff>,
}

/// A publication that waits for the operator (docs/spec/deploy.md#restore).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PublicationOff {
    /// `NIP-66` or `NIP-85`.
    pub name: String,
    /// The table whose `enabled` turns it on again: `[census.publish]`.
    pub table: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub enum RestoreFormat {
    #[serde(rename = "bigbrotr.restore/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct TableRestored {
    pub table: String,
    pub partitions: u64,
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
    let (all, _) = manifests(target).await.map_err(own)?;
    let m = named(&all, id, target)?;
    m.same_schema_files().map_err(own)?;
    // No lock is held here, so a mark can be of a restore that runs now.
    let runs = lock::held(store.postgres(), &Key::BACKUP).await?;
    empty(store, m, runs, from).await?;
    PlanDoc::of(store, m).await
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
    let (all, _) = manifests(target).await.map_err(own)?;
    let m = named(&all, r.id, target)?;
    confirmed(r, m)?;
    // Before the lock and the collection of the target: nothing is written for a backup of other schema files.
    m.same_schema_files().map_err(own)?;
    // The engines may be empty, so the lock writes no `job` row: there is no table for it yet.
    let lock = Lock::bare(store, r.lock_wait).await?;
    let work = async {
        // Under the lock (`Target::write_collection`).
        let collection = target.write_collection(store.clickhouse()).await;
        collection.map_err(own)?;
        restore(store, target, m, r, &lock, begin).await
    };
    let Some(result) = interrupt::until(stop, work).await else {
        // The session of the lock first: its open transaction would hold the reads of the check.
        drop(lock);
        return Err(interrupted(store, m, r.from).await);
    };
    let doc = result?;
    ended(lock.pg(), &doc).await?;
    Ok(doc)
}

/// The end of a restore in one transaction, so no reader sees a restore that is done and marked, or neither: the `job`
/// row that `migrate` takes for the backup before a migration (docs/spec/deploy.md#upgrade), for a sample with no bad
/// row, and the drop of the mark.
async fn ended(pg: &tokio_postgres::Client, doc: &RestoreDoc) -> Result<(), Error> {
    let at = || pg_error("write the end of the restore");
    pg.batch_execute("BEGIN").await.map_err(at())?;
    if doc.ok {
        let args = serde_json::json!({ "id": doc.id });
        job::done(pg, job::RESTORE, &args, SystemTime::now()).await?;
    }
    pg.batch_execute("DROP TABLE restore_mark; COMMIT")
        .await
        .map_err(at())
}

/// Marks the engines as those of a restore of backup `id` (docs/spec/cli.md#backup): a table beside the schema files,
/// made in the transaction that writes the first rows of the backup (`load_postgres`) and dropped with the last write
/// (`ended`). So engines with the mark hold a part of the backup, and a restore that failed before its first row leaves
/// none: a new record can start there.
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
        Ok(()) => (
            format!(
                "the restore of {} stopped before its first row: the engines are still empty",
                m.id
            ),
            command(&m.id, from),
        ),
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
    m: &Manifest,
    r: &Restore<'_>,
    lock: &Lock,
    begin: Begin<'_>,
) -> Result<RestoreDoc, Error> {
    empty(store, m, false, r.from).await?;
    begin(&Plan::Restore(Box::new(PlanDoc::of(store, m).await?)));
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
    let loaded = load_postgres(store, lock.pg(), target, m).await?;
    for row in &loaded.locators {
        rebuild::copy_state(store, row).await?;
    }
    let tables = restore_clickhouse(store, target, m).await?;
    let reconcile = reconcile::run(store).await?;
    let scrub = scrub::check(
        store,
        Some(r.sample),
        None::<super::progress::Bar<std::io::Sink>>,
    )
    .await?;
    let (orphans_removed, days_marked) = match m.epoch.insert_day {
        Some(cut) => orphans(store, cut).await?,
        None => (0, 0),
    };
    Ok(RestoreDoc {
        format: RestoreFormat::V1,
        ok: scrub.ok,
        stop: stop(),
        id: m.id.clone(),
        tag: m.tag.clone(),
        schema_clickhouse: m.schema.clickhouse,
        schema_postgres: m.schema.postgres,
        postgres_tables: loaded.tables,
        postgres_rows: loaded.rows,
        tables,
        reconcile,
        scrub,
        orphans_removed,
        days_marked,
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
            Error::BackupFailed {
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
            .filter(|x| {
                !pending
                    .iter()
                    .any(|p| p.engine == engine && p.version == x.version)
            })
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
    Files {
        clickhouse: upto(Engine::ClickHouse, m.schema.clickhouse),
        postgres: upto(Engine::Postgres, m.schema.postgres),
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

/// Every PostgreSQL file of the backup, checked by its BLAKE3 and loaded in one transaction with the mark of the
/// restore, the state of the locators (`rebuild::lost`) and the jobs of the statistics tables
/// (`rebuild::queue_statistics`): a file that fails leaves no row of any.
async fn load_postgres(
    store: &Store,
    pg: &tokio_postgres::Client,
    target: &Target,
    m: &Manifest,
) -> Result<Loaded, Error> {
    let mut files: Vec<PgFile<'_>> = Vec::new();
    for f in &m.postgres {
        files.push((
            f,
            target.get(&format!("backups/{}/{}", m.id, f.file)).await?,
        ));
    }
    pg.batch_execute("BEGIN")
        .await
        .map_err(pg_error("begin the PostgreSQL load"))?;
    let loaded = async {
        let live: String = pg
            .query_one("SELECT current_schema()::text", &[])
            .await
            .map_err(pg_error("read the schema"))?
            .get(0);
        mark(pg, &m.id).await?;
        let loaded = copy_files(pg, &live, &files).await?;
        pg.batch_execute(IDS_ABOVE_ROWS)
            .await
            .map_err(pg_error("move the sequences above the loaded rows"))?;
        let locators = rebuild::lost(pg, &REBUILT).await?;
        let cause = serde_json::json!({ "cause": "restore" });
        let statistics = rebuild::queue_statistics(store, pg, &cause).await?;
        Ok::<_, Error>((loaded, locators, statistics))
    }
    .await;
    let bad = match &loaded {
        Ok((per_file, ..)) => per_file
            .iter()
            .zip(&m.postgres)
            .find_map(|((_, detail), f)| detail.as_ref().map(|d| format!("{}: {d}", f.table))),
        Err(e) => Some(e.to_string()),
    };
    if let Some(bad) = bad {
        let _ = pg.batch_execute("ROLLBACK").await;
        return Err(failed(format!(
            "the PostgreSQL files of backup {} do not load ({bad}); no row of them was kept",
            m.id
        )));
    }
    pg.batch_execute("COMMIT")
        .await
        .map_err(pg_error("end the PostgreSQL load"))?;
    let (per_file, locators, statistics) = loaded.unwrap_or_default();
    Ok(Loaded {
        tables: count(files.len()),
        rows: per_file.iter().filter_map(|(rows, _)| *rows).sum(),
        locators,
        statistics,
    })
}

/// What `load_postgres` wrote.
struct Loaded {
    tables: u64,
    rows: u64,
    /// The new state of each locator, for `derived_state`.
    locators: Vec<Derived>,
    statistics: Statistics,
}

/// The table that takes the ClickHouse ledger of the backup until one `EXCHANGE TABLES` puts it in the place of the
/// ledger that `migrate` wrote. A role, `doctor` or `backup run` reads the ledger while a restore runs: an emptied
/// ledger would read as schema 0000 to it and to a `migrate`, which then applies every file again (#1876). A restore
/// stopped before the exchange leaves this table, and its rows: the empty check refuses the next restore, as it refuses
/// the record tables that such a restore filled before.
const LEDGER_RESTORED: &str = "schema_migrations_restored";

/// Each partition from its piece with its chain, in the order of the backup. The backup's own ledger replaces the one
/// that `migrate` just wrote, so `migrate` after the restore sees the backup's migrations; the ledger is whole at each
/// moment, the one of `migrate` until the exchange and the one of the backup after it.
async fn restore_clickhouse(
    store: &Store,
    target: &Target,
    m: &Manifest,
) -> Result<Vec<TableRestored>, Error> {
    let ch = store.clickhouse();
    let database: String = ch
        .query("SELECT currentDatabase()")
        .fetch_one()
        .await
        .map_err(ch_error("read the name of the database"))?;
    if !safe_segment(&database) || !safe_segment(&m.database) {
        return Err(failed(format!(
            "the database {database:?} or {:?} has a name no restore can take",
            m.database
        )));
    }
    let ledger = m.tables.iter().any(|e| e.table == "schema_migrations");
    let mut by_table: BTreeMap<&str, Vec<&TableEntry>> = BTreeMap::new();
    for e in &m.tables {
        if !safe_segment(&e.table) {
            return Err(failed(format!(
                "the manifest names the table {:?}",
                e.table
            )));
        }
        by_table.entry(e.table.as_str()).or_default().push(e);
    }
    let mut order: Vec<&str> = super::backup::ORDER
        .iter()
        .copied()
        .filter(|t| by_table.contains_key(t))
        .collect();
    order.extend(
        by_table
            .keys()
            .filter(|t| !super::backup::ORDER.contains(t)),
    );
    let mut out = Vec::new();
    for table in order {
        let entries = by_table.remove(table).unwrap_or_default();
        let into = if table == "schema_migrations" {
            LEDGER_RESTORED
        } else {
            table
        };
        for e in &entries {
            // `allow_different_table_def`: the settings of a table differ, as maintain writes the engine refusal of
            // `disk_free_min` into it; the columns do not (`same_schema_files`).
            ch.query(&format!(
                "RESTORE TABLE `{}`.`{table}` AS `{database}`.`{into}` FROM {} \
                 SETTINGS allow_non_empty_tables = 1, allow_different_table_def = 1",
                m.database,
                target.clickhouse(&e.piece)
            ))
            .execute()
            .await
            .map_err(ch_error(format!(
                "RESTORE of {table} partition {}",
                e.partition
            )))?;
        }
        out.push(TableRestored {
            table: table.to_owned(),
            partitions: u64::try_from(entries.len()).unwrap_or(u64::MAX),
            rows: entries.iter().map(|e| e.rows).sum(),
        });
    }
    if ledger {
        ch.query(&format!(
            "EXCHANGE TABLES schema_migrations AND {LEDGER_RESTORED}"
        ))
        .execute()
        .await
        .map_err(ch_error("put the ledger of the backup in place"))?;
        ch.query(&format!("DROP TABLE {LEDGER_RESTORED} SYNC"))
            .execute()
            .await
            .map_err(ch_error("drop the ledger that migrate wrote"))?;
    }
    Ok(out)
}

/// docs/spec/data.md#write-chain, "After a restore": for each insert day at and after the cut whose provenance was
/// `all` (`config_log`, `OFF_DAYS`), the events with no restored sighting at or after the cut are removed, but for those
/// that a prune left with none (`sighted`, `prune::kept`); each such day that holds events is marked for the locators.
/// Returns the rows removed and the days marked.
async fn orphans(store: &Store, cut: i32) -> Result<(u64, u64), Error> {
    let ch = store.clickhouse();
    let at = || ch_error("remove the events without a restored sighting");
    let days: Vec<u16> = ch
        .query(&format!(
            "SELECT DISTINCT ins FROM events WHERE ins >= ? AND ins NOT IN ({OFF_DAYS}) ORDER BY ins"
        ))
        .bind(cut)
        .fetch_all()
        .await
        .map_err(at())?;
    let mut removed = 0;
    let mut marked = 0;
    let now = SystemTime::now();
    for day in days {
        let of_day = format!("ins = {day}");
        let filter = format!(
            "{of_day} AND {} AND {} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE ins >= {cut})",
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
        for locator in LOCATORS {
            marked_day::mark(store.postgres(), locator, i32::from(day), now).await?;
        }
        marked += 1;
    }
    Ok((removed, marked))
}

impl PlanDoc {
    async fn of(store: &Store, m: &Manifest) -> Result<PlanDoc, Error> {
        Ok(PlanDoc {
            format: PlanFormat::V1,
            ok: true,
            stop: stop(),
            id: m.id.clone(),
            tag: m.tag.clone(),
            schema_clickhouse: m.schema.clickhouse,
            schema_postgres: m.schema.postgres,
            partitions: count(m.tables.len()),
            bytes: m.tables.iter().map(|e| e.bytes).sum(),
            postgres_tables: count(m.postgres.len()),
            engines: doctor::engines(store).await?,
        })
    }
}

impl RestoreDoc {
    /// The text of docs/spec/cli.md#backup, from this document alone: no password is in it.
    pub fn render(&self, marks: Marks) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "schema     backup ch {:04} · pg {:04}; migrate brings it to this binary at start {}",
            self.schema_clickhouse, self.schema_postgres, marks.ok
        );
        let _ = writeln!(
            s,
            "postgres   {} tables loaded · {} rows",
            self.postgres_tables,
            thousands(self.postgres_rows)
        );
        for t in &self.tables {
            let _ = writeln!(
                s,
                "{:<10} {} partitions, each from its piece and chain · {} rows",
                t.table,
                t.partitions,
                thousands(t.rows)
            );
        }
        s.push_str(&self.reconcile.text());
        let _ = writeln!(
            s,
            "scrub      sample of {} events: bad id {} · bad signature {} {}",
            thousands(self.scrub.checked),
            thousands(self.scrub.bad_id),
            thousands(self.scrub.bad_sig),
            marks.of(self.scrub.ok)
        );
        let _ = writeln!(
            s,
            "orphans    {} events without a restored sighting removed (written after sightings was copied); collect \
             fetches them again · {} insert days marked for the locators",
            thousands(self.orphans_removed),
            self.days_marked
        );
        match &self.config {
            Some(path) => {
                let _ = writeln!(
                    s,
                    "config     wrote {path} (the file of the backup); compare, then: mv {path} bigbrotr.toml"
                );
            }
            None => s.push_str(
                "config     no bigbrotr.toml of this backup at the target: write bigbrotr.toml by hand before bigbrotr \
                 config env\n",
            ),
        }
        if !self.publication_off.is_empty() {
            let all = |of: fn(&PublicationOff) -> &str| {
                let all: Vec<&str> = self.publication_off.iter().map(of).collect();
                all.join(", ")
            };
            let _ = writeln!(
                s,
                "publish    off after the restore: {}; to publish again: enabled = true in {}",
                all(|p| &p.name),
                all(|p| &p.table)
            );
        }
        s.push_str(
            "derived    no backup holds the locators: maintain rebuilds each one whole,\n           id_index first and \
             by_arrival last; until then a search that\n           misses and a walk by arrival answer \"index \
             incomplete\", never\n           \"not found\"\n           to rebuild one now: bigbrotr rebuild <locator>\n",
        );
        if !self.statistics_queued.is_empty() {
            s.push_str("           statistics: maintain rebuilds them after start\n");
        }
        if !self.statistics_unknown.is_empty() {
            let names: Vec<String> = self
                .statistics_unknown
                .iter()
                .map(|name| name.escape_debug().to_string())
                .collect();
            let _ = writeln!(
                s,
                "           not rebuilt: the schema has no table {}",
                names.join(", ")
            );
        }
        let _ = writeln!(
            s,
            "{} restored {} · next: bigbrotr config env, then docker compose up -d, then bigbrotr doctor",
            marks.of(self.ok),
            self.id
        );
        s
    }
}
