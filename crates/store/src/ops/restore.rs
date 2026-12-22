//! `bigbrotr restore <id>` (docs/spec/deploy.md#restore, docs/spec/cli.md#backup): one backup written into empty
//! engines, under the job lock `backup`. It never merges into a running record: engines that hold a row are refused
//! with exit 2 and nothing changed. The order: the confirmation, the empty check, the schema check,
//! `bigbrotr.toml.restored`, the migrations up to the backup's schema (tables, users, grants, profiles and views that
//! no backup holds), the user step (the passwords of the secret files), the PostgreSQL files, each partition from its
//! piece and chain, `reconcile`, the sample check, and the removal of the events without a restored sighting and the
//! marks of their insert days. `restore --list` prints the complete backups as `backup list` does.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime};

use schemars::JsonSchema;
use serde::Serialize;

use super::backup::manifest::{Manifest, TableEntry};
use super::backup::target::{Target, failed, safe_segment};
use super::backup::verify::{PgFile, copy_files};
use super::backup::{LOCK_WAIT, Lock, list, manifests, named};
use super::reconcile::{self, ReconcileDoc};
use super::scrub::{self, ScrubDoc};
use super::{Facts, LOCATORS, Marks, OFF_DAYS, OpsReport, thousands};
use crate::migrations::users::{UserError, set_users};
use crate::migrations::{self, Files, Options};
use crate::pg::rows::{job, marked_day};
use crate::{Engine, Error, Store, ch_error, pg_error};

/// `bigbrotr restore` (docs/spec/cli.md#command-tree): `<ID> [--confirm=<id>] [--from URL]` or `--list [--from URL]`.
#[derive(clap::Args, Debug)]
pub struct Args {
    /// The backup id, or a tag: the newest backup with it
    #[arg(
        value_name = "ID",
        required_unless_present = "list",
        conflicts_with = "list",
        value_parser = name
    )]
    pub id: Option<String>,
    /// The complete backups at the target, newest first, as backup list prints them
    #[arg(long)]
    pub list: bool,
    /// The id of the backup, also when <ID> is its tag: the confirmation in a script
    #[arg(long, value_name = "ID", conflicts_with = "list", value_parser = name)]
    pub confirm: Option<String>,
    /// An s3:// backup target, before .env names BIGBROTR_BACKUP_URL
    #[arg(long, value_name = "URL")]
    pub from: Option<String>,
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
    /// `bigbrotr.toml.restored` of `Facts`.
    pub async fn run(self, store: &Store) -> Result<OpsReport, Error> {
        let Args {
            id,
            list: _,
            confirm,
            from,
            mut facts,
        } = self;
        let target = match from {
            None => facts.target()?,
            Some(url) => {
                facts.backup_url = Some(from_target(url, facts.backup_url.as_deref())?);
                // A refusal names the flag that gave the URL.
                facts.target().map_err(|e| match e {
                    Error::BackupRefused { reason, fix } => Error::BackupRefused {
                        reason: reason.replace("BIGBROTR_BACKUP_URL", "--from"),
                        fix: fix.replace("BIGBROTR_BACKUP_URL in .env", "--from"),
                    },
                    other => other,
                })?
            }
        };
        // clap takes an id or `--list`, never both and never neither.
        let Some(id) = id.as_deref() else {
            return list::run(store, &target)
                .await
                .map(|d| OpsReport::Backup(super::backup::Report::List(d)));
        };
        let users: Vec<&str> = facts.users.iter().map(String::as_str).collect();
        let r = Restore {
            id,
            confirm: confirm.as_deref(),
            secrets: &facts.secrets,
            users: &users,
            config_out: &facts.restored,
            lock_wait: LOCK_WAIT,
            sample: SAMPLE,
        };
        run(store, &target, &r)
            .await
            .map(|d| OpsReport::Restore(Box::new(d)))
    }
}

/// `--from` names the target of a new host before `.env` does (docs/spec/cli.md#backup). Once `.env` names one, that is
/// the target of the host: maintain backs up to it and writes it into the one collection `bb_backup` of the host
/// before each backup. So another `--from` is refused, before any write. A `file://` target is the folder that
/// `config env` mounts at `/backups` from `BIGBROTR_BACKUP_URL`, never the folder of a flag: with no
/// `BIGBROTR_BACKUP_URL`, `--from` takes `s3://` only. An empty `BIGBROTR_BACKUP_URL` is no target, as `migrate` reads it.
fn from_target(url: String, set: Option<&str>) -> Result<String, Error> {
    let refused = |reason: &str, fix: &str| Error::BackupRefused {
        reason: reason.to_owned(),
        fix: fix.to_owned(),
    };
    match set.filter(|set| !set.is_empty()) {
        Some(set) if set == url => Ok(url),
        Some(_) => Err(refused(
            "--from names another target than BIGBROTR_BACKUP_URL: every backup and restore of this host goes \
             through the one ClickHouse collection bb_backup, and another target in it would move a backup that runs \
             now",
            "leave out --from: restore reads BIGBROTR_BACKUP_URL; to restore from another target, set \
             BIGBROTR_BACKUP_URL to it in .env, then bigbrotr config env",
        )),
        None if url.starts_with("file://") => Err(refused(
            "--from takes an s3:// target: a file:// target is the folder that bigbrotr config env mounts at /backups \
             from BIGBROTR_BACKUP_URL",
            "set BIGBROTR_BACKUP_URL to the file:// target in .env, then bigbrotr config env (docs/spec/deploy.md#backup)",
        )),
        None => Ok(url),
    }
}

/// The rows of `events` whose id and signature a restore computes again (start value, docs/spec/cli.md#backup).
pub const SAMPLE: u64 = 100_000;

/// The tables that `migrate` itself fills: the ledger of each engine, `kinds` of ClickHouse and the table that a stopped
/// write of it leaves, and three of PostgreSQL with one row each. They are no sign of a running record. The test
/// `restore::refuses_non_empty` (a pair that only `migrate` filled restores) fails when it fills another table.
const SEEDED: [&str; 6] = [
    "schema_migrations",
    "chain_token",
    "collect_fence",
    "collect_stop",
    "kinds",
    "kinds_next",
];

/// What a restore needs besides the store and the target.
#[derive(Clone, Debug)]
pub struct Restore<'a> {
    /// The backup id, or a tag: the newest backup with it.
    pub id: &'a str,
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

/// `bigbrotr.restore/1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RestoreDoc {
    pub format: RestoreFormat,
    /// The sample check found no bad row.
    pub ok: bool,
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
    /// The path of `bigbrotr.toml.restored`; `null` when the target holds no `bigbrotr.toml` of the backup.
    pub config: Option<String>,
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

pub async fn run(store: &Store, target: &Target, r: &Restore<'_>) -> Result<RestoreDoc, Error> {
    let (all, _) = manifests(target).await?;
    let m = named(&all, r.id, target, "restore --list")?;
    confirmed(r, m)?;
    // Before the lock and the collection of the target: nothing is written for a backup of other schema files.
    m.same_schema_files()?;
    // The engines may be empty, so the lock writes no `job` row: there is no table for it yet.
    let lock = Lock::bare(store, r.lock_wait).await?;
    // Under the lock (`Target::write_collection`).
    let result = match target.write_collection(store.clickhouse()).await {
        Ok(()) => restore(store, target, m, r, &lock).await,
        Err(e) => Err(e),
    };
    if let Ok(doc) = &result
        && doc.ok
    {
        // The mark that `migrate` takes for the backup before a migration (docs/spec/deploy.md#upgrade).
        let args = serde_json::json!({ "id": m.id });
        job::done(lock.pg(), job::RESTORE, &args, SystemTime::now()).await?;
    }
    lock.end(result.is_ok()).await?;
    result
}

async fn restore(
    store: &Store,
    target: &Target,
    m: &Manifest,
    r: &Restore<'_>,
    lock: &Lock,
) -> Result<RestoreDoc, Error> {
    empty(store, m).await?;
    let config = write_config(target, m, r.config_out).await?;
    let files = known(m);
    migrations::run(
        store,
        &Options {
            files,
            ..Options::new()
        },
    )
    .await?;
    set_users(store, r.secrets, r.users, None)
        .await
        .map_err(|e| match e {
            UserError::Secret { .. } => Error::BackupRefused {
                reason: format!("{e}; the engines hold the schema of the backup and no data"),
                fix: "write the secret file (one line, the password; owned by the user that runs bigbrotr, mode \
                      0600), then run restore again"
                    .to_owned(),
            },
            UserError::Engine(e) => e,
        })?;
    let (postgres_tables, postgres_rows) = load_postgres(lock.pg(), target, m).await?;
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
        id: m.id.clone(),
        tag: m.tag.clone(),
        schema_clickhouse: m.schema.clickhouse,
        schema_postgres: m.schema.postgres,
        postgres_tables,
        postgres_rows,
        tables,
        reconcile,
        scrub,
        orphans_removed,
        days_marked,
        config,
    })
}

/// Writes the `bigbrotr.toml` of the backup to `out` and returns its path; `None` when the target holds none. It goes
/// before the first write into the engines: a folder that does not take the file stops the restore while they are
/// empty, so the same command runs again. A file that the target lost stops nothing, since the record is whole without
/// it and no other run would find it. A restore that fails later leaves the file, and the next one writes it again.
async fn write_config(target: &Target, m: &Manifest, out: &Path) -> Result<Option<String>, Error> {
    let Some(rel) = m.config.iter().find(|c| *c == "config/bigbrotr.toml") else {
        return Ok(None);
    };
    let path = format!("backups/{}/{rel}", m.id);
    let Some(bytes) = target.get(&path).await? else {
        tracing::warn!(
            "{path} is named by the manifest and missing at the target: the restore goes on without it; write \
             bigbrotr.toml by hand"
        );
        return Ok(None);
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
            Error::BackupRefused {
                reason,
                fix: "make its folder writable by the user that runs bigbrotr, then run restore again"
                    .to_owned(),
            }
        }
    })?;
    Ok(Some(out.display().to_string()))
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
    Err(Error::BackupRefused {
        reason,
        fix: format!("--confirm={}", m.id),
    })
}

const NOT_EMPTY_FIX: &str = "on a new host: docs/spec/deploy.md#restore; to roll back here, or after a restore that \
                            stopped in the middle: a new data folder (BIGBROTR_DATA), then restore again";

/// The empty check (docs/spec/cli.md#backup): no table of the ClickHouse database and none of the PostgreSQL schema holds
/// a row but those that `migrate` writes itself, and no ledger is past the backup's schema. Else exit 2, and nothing was
/// changed.
async fn empty(store: &Store, m: &Manifest) -> Result<(), Error> {
    let refuse = |what: String| Error::BackupRefused {
        reason: format!(
            "{what}. restore writes only into empty engines; it never merges into a running record"
        ),
        fix: NOT_EMPTY_FIX.to_owned(),
    };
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
        )));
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
            return Err(refuse(format!("postgres holds the table {table:?}")));
        }
        let any: bool = pg
            .query_one(&format!("SELECT EXISTS (SELECT 1 FROM \"{table}\")"), &[])
            .await
            .map_err(pg_error(format!("read the PostgreSQL table {table}")))?
            .get(0);
        if any {
            return Err(refuse(format!("postgres table {table} is not empty")));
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
            return Err(Error::BackupRefused {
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
            )));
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

/// Every PostgreSQL file of the backup, checked by its BLAKE3 and loaded in one transaction: a file that fails leaves
/// no row of any. Returns the tables and the rows.
async fn load_postgres(
    pg: &tokio_postgres::Client,
    target: &Target,
    m: &Manifest,
) -> Result<(u64, u64), Error> {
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
        let loaded = copy_files(pg, &live, &files).await?;
        pg.batch_execute(IDS_ABOVE_ROWS)
            .await
            .map_err(pg_error("move the sequences above the loaded rows"))?;
        Ok::<_, Error>(loaded)
    }
    .await;
    let bad = match &loaded {
        Ok(per_file) => per_file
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
    let rows = loaded
        .unwrap_or_default()
        .iter()
        .filter_map(|(rows, _)| *rows)
        .sum();
    Ok((u64::try_from(files.len()).unwrap_or(u64::MAX), rows))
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
            ch.query(&format!(
                "RESTORE TABLE `{}`.`{table}` AS `{database}`.`{into}` FROM {} \
                 SETTINGS allow_non_empty_tables = 1",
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
/// `all` (`config_log`, `OFF_DAYS`), the events with no restored sighting at or after the cut are removed; each such
/// day that holds events is marked for the locators. Returns the rows removed and the days marked.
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
        let filter = format!(
            "ins = {day} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE ins >= {cut})"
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
            ch.query(&format!("DELETE FROM events WHERE {filter}"))
                .execute()
                .await
                .map_err(at())?;
            removed += n;
        }
        for locator in LOCATORS {
            marked_day::mark(store.postgres(), locator, i32::from(day), now).await?;
        }
        marked += 1;
    }
    Ok((removed, marked))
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
        let _ = writeln!(
            s,
            "{} restored {} · next: bigbrotr config env, then docker compose up -d, then bigbrotr doctor",
            marks.of(self.ok),
            self.id
        );
        s
    }
}
