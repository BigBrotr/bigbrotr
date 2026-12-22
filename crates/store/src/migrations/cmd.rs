//! The command `migrate` and its document `bigbrotr.migrate/1` (docs/spec/cli.md#migrate): `--dry-run`, the check of
//! the backup before a migration, and `--confirm` of the rewrite of a heavy migration (docs/spec/deploy.md#upgrade).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{BackupTarget, Done, Files, Kind, Migration, Options, TargetOf, statements};
use crate::ops::backup::manifest::{Manifest, ManifestFormat};
use crate::pg::rows::job;
use crate::{Engine, Error, Store, ch_error, pg_error};

/// The rate of a rewrite in the estimate of `--dry-run`, bytes on disk per second (start value: the example of
/// docs/spec/cli.md#migrate, 0.31 TB in about 50 min).
const REWRITE_BYTES_PER_S: u64 = 100_000_000;

/// `bigbrotr migrate`: the flags of docs/spec/cli.md#migrate.
#[derive(clap::Args, Debug, Default)]
pub struct MigrateCmd {
    /// Print each pending migration with its type, rows, disk needed and an estimate; apply nothing
    #[arg(long, conflicts_with = "confirm")]
    pub dry_run: bool,
    /// Consent to the rewrite of a heavy migration, by the full name that --dry-run prints (NNNN_<name>)
    #[arg(long, value_name = "MIGRATION")]
    pub confirm: Option<String>,
    /// Apply without the backup pre-<version>; a rollback is then impossible
    #[arg(long)]
    pub no_backup: bool,
}

impl MigrateCmd {
    /// The command of the binary: the backup target from `BIGBROTR_BACKUP_URL` and
    /// `BIGBROTR_BACKUP_CREDENTIALS_FILE`, as `backup run` reads them; an empty or unset URL is no target.
    pub async fn run(self, store: &Store) -> Result<MigrateDoc, Error> {
        let url = std::env::var("BIGBROTR_BACKUP_URL").unwrap_or_default();
        let target: &TargetOf = &|| BackupTarget::parse(&url, crate::ops::backup::credentials);
        let o = Options {
            dry_run: self.dry_run,
            confirm: self.confirm.as_deref(),
            backup: (!url.is_empty()).then_some(target),
            no_backup: self.no_backup,
            ..Options::new()
        };
        let doc = super::run(store, &o).await?;
        for a in &doc.applied {
            tracing::info!(engine = %a.engine, version = a.version, name = %a.name, "migration applied");
        }
        Ok(doc)
    }
}

/// `bigbrotr.migrate/1`: what one `migrate` applied, or with `--dry-run` what it would apply
/// (docs/spec/cli.md#migrate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrateDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: MigrateFormat,
    pub ok: bool,
    /// The migrations this run applied, in order; empty when nothing was pending, and with `--dry-run`.
    pub applied: Vec<Applied>,
    /// With `--dry-run`: each pending migration, in the order of application; else empty.
    pub pending: Vec<Planned>,
    /// The check of the backup before the migrations.
    pub backup: BackupCheck,
    /// Each heavy migration in the ledger after the run, with the state of its rewrite.
    pub rewrites: Vec<Rewrite>,
    /// The last migration of each engine in the ledger after the run.
    pub schema: SchemaAfter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum MigrateFormat {
    #[serde(rename = "bigbrotr.migrate/1")]
    V1,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Applied {
    /// `clickhouse` or `postgres`.
    pub engine: String,
    pub version: u32,
    /// The name part of the file, `record` of `0001_record.sql`.
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaAfter {
    pub clickhouse: u32,
    pub postgres: u32,
}

/// One pending migration as `--dry-run` prints it. An online one has no rewrite: every count is 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Planned {
    /// `clickhouse` or `postgres`.
    pub engine: String,
    /// `NNNN_<name>`, the name that `--confirm` takes.
    pub name: String,
    pub kind: Kind,
    /// The tables that the rewrite changes.
    pub tables: Vec<String>,
    /// Their active partitions, rows and bytes on disk now.
    pub partitions: u64,
    pub rows: u64,
    pub bytes: u64,
    /// The free disk that the rewrite needs at most: it rewrites one partition at a time, so the largest one.
    pub needs_free_bytes: u64,
    /// The free bytes now on the disks of those tables, the smallest of them; `null` when none was read.
    pub free_bytes: Option<u64>,
    /// The time of the rewrite at `REWRITE_BYTES_PER_S`, in seconds (estimate).
    pub estimate_s: u64,
}

/// The backup `pre-<release>` before a migration (docs/spec/deploy.md#upgrade).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupCheck {
    pub result: BackupResult,
    /// The tag that the check looks for, `pre-<version of this binary without its suffix>`.
    pub tag: String,
    /// The id of the newest complete backup with the tag, or of the backup that the installation was restored from.
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BackupResult {
    /// Nothing is pending: nothing was read.
    NotNeeded,
    /// No backup target is set: `upgrade` has asked before.
    NoTarget,
    /// The record holds no row: there is nothing to lose.
    NoRecordRows,
    /// `--no-backup`: a rollback is then impossible.
    Skipped,
    /// `restore` made this installation from a backup, and no migration ran and no epoch was written since: that backup
    /// is the way back.
    Restored,
    Found,
    /// Only with `--dry-run`: a run without the flag exits 2.
    Missing,
}

/// The rewrite of one heavy migration in the ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Rewrite {
    /// `NNNN_<name>`.
    pub name: String,
    /// `waiting` for `--confirm`, else the state of its `job` row: `queued`, `running`, `done` or `failed`.
    pub state: String,
}

/// `--dry-run`: reads the ledgers, the backup and the size of each rewrite; writes nothing and takes no lock.
pub(super) async fn plan(store: &Store, o: &Options<'_>) -> Result<MigrateDoc, Error> {
    let pending = super::pending(store, o.files, super::On::Any).await?;
    let backup = backup_check(store, o, &pending.todo).await?;
    let mut planned = Vec::with_capacity(pending.todo.len());
    for (engine, m) in &pending.todo {
        planned.push(size(store, *engine, m).await?);
    }
    Ok(MigrateDoc {
        format: MigrateFormat::V1,
        ok: true,
        applied: Vec::new(),
        pending: planned,
        backup,
        rewrites: rewrites(store, o.files, &pending.clickhouse).await?,
        schema: SchemaAfter {
            clickhouse: pending.last[0],
            postgres: pending.last[1],
        },
    })
}

/// The document of a run that applied.
pub(super) async fn doc(
    store: &Store,
    o: &Options<'_>,
    done: &Done<'_>,
) -> Result<MigrateDoc, Error> {
    let in_ledger: Vec<u32> = o.files.clickhouse.iter().map(|m| m.version).collect();
    Ok(MigrateDoc {
        format: MigrateFormat::V1,
        ok: true,
        applied: done
            .applied
            .iter()
            .map(|(engine, m)| Applied {
                engine: engine.name().to_owned(),
                version: m.version,
                name: m.name.to_owned(),
            })
            .collect(),
        pending: Vec::new(),
        backup: done.backup.clone(),
        rewrites: rewrites(store, o.files, &in_ledger).await?,
        schema: SchemaAfter {
            clickhouse: o.files.last(Engine::ClickHouse),
            postgres: o.files.last(Engine::Postgres),
        },
    })
}

/// The size of the rewrite of one pending migration, from `system.parts` and `system.disks`.
async fn size(store: &Store, engine: Engine, m: &Migration) -> Result<Planned, Error> {
    let mut p = Planned {
        engine: engine.name().to_owned(),
        name: m.full_name(),
        kind: m.kind(),
        tables: m.parts().1.map(tables).unwrap_or_default(),
        partitions: 0,
        rows: 0,
        bytes: 0,
        needs_free_bytes: 0,
        free_bytes: None,
        estimate_s: 0,
    };
    if p.tables.is_empty() {
        return Ok(p);
    }
    let ch = store.clickhouse();
    let at = format!("read the size of the rewrite of {}", p.name);
    (p.partitions, p.rows, p.bytes, p.needs_free_bytes) = ch
        .query(
            "SELECT count(), sum(rows), sum(bytes), max(bytes) FROM ( \
               SELECT sum(rows) AS rows, sum(bytes_on_disk) AS bytes FROM system.parts \
               WHERE database = currentDatabase() AND active AND table IN ? GROUP BY table, partition_id)",
        )
        .bind(&p.tables)
        .fetch_one()
        .await
        .map_err(ch_error(at.clone()))?;
    p.free_bytes = ch
        .query(
            "SELECT minOrNull(free_space) FROM system.disks WHERE name IN ( \
               SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name IN ( \
                 SELECT storage_policy FROM system.tables WHERE database = currentDatabase() AND name IN ?))",
        )
        .bind(&p.tables)
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    p.estimate_s = p.bytes.div_ceil(REWRITE_BYTES_PER_S);
    Ok(p)
}

/// The tables that the statements of a rewrite name after `ALTER TABLE` or `OPTIMIZE TABLE`, each once, without a
/// database or quotes.
fn tables(rewrite: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in statements(rewrite) {
        let words: Vec<&str> = s
            .lines()
            .filter(|l| !l.trim_start().starts_with("--"))
            .flat_map(str::split_whitespace)
            .collect();
        if let [verb, table, name, ..] = words.as_slice()
            && (verb.eq_ignore_ascii_case("ALTER") || verb.eq_ignore_ascii_case("OPTIMIZE"))
            && table.eq_ignore_ascii_case("TABLE")
        {
            let name = name.rsplit('.').next().unwrap_or(name).trim_matches('`');
            if !out.iter().any(|t| t == name) {
                out.push(name.to_owned());
            }
        }
    }
    out
}

/// The backup check of docs/spec/deploy.md#upgrade, in its order: nothing pending, `--no-backup`, no target, no record
/// row, a restore since the last migration, then the manifests at the target. No backup with the tag is exit 2, before
/// anything is written; with `--dry-run` it is `Missing`.
pub(super) async fn backup_check(
    store: &Store,
    o: &Options<'_>,
    todo: &[(Engine, &Migration)],
) -> Result<BackupCheck, Error> {
    let tag = pre_tag(o.release);
    let (result, id) = if todo.is_empty() {
        (BackupResult::NotNeeded, None)
    } else if o.no_backup {
        tracing::warn!(tag = %tag, "migrate --no-backup: no backup before the migrations, so a rollback is impossible");
        (BackupResult::Skipped, None)
    } else if let Some(target) = o.backup {
        if record_rows(store).await? == 0 {
            (BackupResult::NoRecordRows, None)
        } else if let Some(id) = restored(store, todo).await? {
            (BackupResult::Restored, Some(id))
        } else {
            let target = target()?;
            match tagged(&target, &tag).await? {
                Some(id) => (BackupResult::Found, Some(id)),
                None if o.dry_run => (BackupResult::Missing, None),
                None => {
                    let shown = target.shown();
                    return Err(Error::MigrateRefused {
                        reason: format!(
                            "a migration is pending, the record holds rows, and the backup target {shown} holds no \
                             complete backup tagged {tag}: run bigbrotr backup run --tag {tag} first"
                        ),
                        fix: format!(
                            "bigbrotr backup run --tag {tag}; or bigbrotr migrate --no-backup, and a rollback is \
                             then impossible"
                        ),
                    });
                }
            }
        }
    } else {
        (BackupResult::NoTarget, None)
    };
    Ok(BackupCheck { result, tag, id })
}

/// The backup that `restore` made this installation from, when its mark (the `done` row of the job `restore`) is newer
/// than each migration in both ledgers and each epoch in `batch`, whose rows are those of the backup: what came in after
/// the restore is in no backup yet. `None` while PostgreSQL has no schema, so no table `job`.
async fn restored(store: &Store, todo: &[(Engine, &Migration)]) -> Result<Option<String>, Error> {
    if todo
        .iter()
        .any(|(engine, m)| *engine == Engine::Postgres && m.version == 1)
    {
        return Ok(None);
    }
    let pg = store.postgres();
    let Some((ended, Some(id))) = job::last_done(pg, job::RESTORE).await? else {
        return Ok(None);
    };
    let at = "read the times of the last migration and the last epoch";
    let postgres: Option<SystemTime> = pg
        .query_one(
            "SELECT greatest((SELECT max(applied) FROM schema_migrations), (SELECT max(w) FROM batch))",
            &[],
        )
        .await
        .and_then(|r| r.try_get(0))
        .map_err(pg_error(at))?;
    let clickhouse: u64 = store
        .clickhouse()
        .query("SELECT toUInt64(greatest(toUnixTimestamp64Milli(max(applied)), 0)) FROM schema_migrations")
        .fetch_one()
        .await
        .map_err(ch_error(at))?;
    let clickhouse = UNIX_EPOCH + Duration::from_millis(clickhouse);
    let last = postgres.map_or(clickhouse, |p| p.max(clickhouse));
    Ok((ended > last).then_some(id))
}

/// The tag of the backup before the migrations of `release`: `pre-` and the version without its suffix, the part before
/// the first `-`, as `upgrade` takes it, so a candidate build `0.2.0-next` asks for `pre-0.2.0`
/// (docs/spec/deploy.md#upgrade, docs/spec/cli.md#upgrade).
fn pre_tag(release: &str) -> String {
    let version = release.split_once('-').map_or(release, |(v, _)| v);
    format!("pre-{version}")
}

/// The rows of the record tables: those on the storage policy `record`, as `backup run` copies them.
async fn record_rows(store: &Store) -> Result<u64, Error> {
    store
        .clickhouse()
        .query(
            "SELECT toUInt64(sum(ifNull(total_rows, 0))) FROM system.tables \
             WHERE database = currentDatabase() AND storage_policy = 'record'",
        )
        .fetch_one()
        .await
        .map_err(ch_error("count the rows of the record tables"))
}

/// The id of the newest complete backup with `tag`: a manifest `backups/<id>/BACKUP.json` of format 1 whose id is its
/// folder. A file that is no such manifest is not that backup; `backup verify` judges it.
async fn tagged(target: &BackupTarget, tag: &str) -> Result<Option<String>, Error> {
    let mut found = None;
    for id in target.children("backups").await? {
        let Some(bytes) = target.get(&format!("backups/{id}/BACKUP.json")).await? else {
            continue;
        };
        let Ok(m) = serde_json::from_slice::<Manifest>(&bytes) else {
            continue;
        };
        if m.format == ManifestFormat::V1 && m.id == id && m.tag.as_deref() == Some(tag) {
            // `children` is sorted, and an id is a UTC time: the last one is the newest.
            found = Some(id);
        }
    }
    Ok(found)
}

/// The heavy ClickHouse migration that `--confirm=<name>` names, by its full name.
pub(super) fn confirmed<'a>(files: Files<'a>, name: &str) -> Result<&'a Migration, Error> {
    files
        .clickhouse
        .iter()
        .find(|m| m.kind() == Kind::Heavy && m.full_name() == name)
        .ok_or_else(|| Error::MigrateRefused {
            reason: format!("--confirm={name} names no heavy migration of this binary"),
            fix:
                "bigbrotr migrate --dry-run prints each pending migration with its full name and type"
                    .to_owned(),
        })
}

/// The `job` row of the rewrite of `m`, which maintain runs.
fn rewrite_job(m: &Migration) -> String {
    format!("migrate:clickhouse/{}", m.full_name())
}

/// Queues the rewrite of `m` for maintain, once: a second `--confirm` finds the row and adds none. After a rewrite that
/// ended `failed`, the next `--confirm` queues it again.
pub(super) async fn queue(store: &Store, m: &Migration) -> Result<(), Error> {
    let args = serde_json::json!({ "engine": "clickhouse", "version": m.version, "name": m.name });
    job::queue_once(store.postgres(), &rewrite_job(m), &args).await?;
    Ok(())
}

/// The heavy files among `versions` of the ClickHouse ledger, each with the state of its rewrite.
async fn rewrites(
    store: &Store,
    files: Files<'_>,
    versions: &[u32],
) -> Result<Vec<Rewrite>, Error> {
    let heavy: Vec<&Migration> = files
        .clickhouse
        .iter()
        .filter(|m| m.kind() == Kind::Heavy && versions.contains(&m.version))
        .collect();
    if heavy.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = heavy.iter().map(|m| rewrite_job(m)).collect();
    let states = job::states(store.postgres(), &names).await?;
    Ok(heavy
        .iter()
        .zip(&names)
        .map(|(m, job)| Rewrite {
            name: m.full_name(),
            state: states
                .iter()
                .find(|(name, _)| name == job)
                .map_or("waiting", |(_, state)| state.as_str())
                .to_owned(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::tables;

    // Property: the tables of a rewrite are the names after ALTER TABLE and OPTIMIZE TABLE, each once, without database
    // or quotes; other statements and comments name none. Source of truth: the statement forms of the ClickHouse
    // manual (ALTER, OPTIMIZE), read by hand.
    #[test]
    fn rewrite_tables_from_alter_and_optimize() {
        let sql = "-- ALTER TABLE comment\nALTER TABLE bigbrotr.tags MATERIALIZE COLUMN v;\n\
                   alter table `events` UPDATE x = 1 WHERE 1;\nOPTIMIZE TABLE tags FINAL;\nSELECT 1";
        assert_eq!(tables(sql), ["tags", "events"]);
        assert!(tables("").is_empty());
    }
}
