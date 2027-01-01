//! The command `migrate` and its document `bigbrotr.migrate/1` (docs/spec/cli.md#migrate): `--dry-run`, the check of
//! the backup before a migration (docs/spec/deploy.md#upgrade).

use std::time::SystemTime;

use bigbrotr_core::{clock, unix_ms};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Done, Migration, Options, access};
use crate::pg::rows::installation;
use crate::{Engine, Error, Store, ch_error, pg_error};

/// `bigbrotr migrate`: the flags of docs/spec/cli.md#migrate.
#[derive(clap::Args, Debug, Default)]
pub struct MigrateCmd {
    /// Print each pending migration; apply nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Apply without a backup of the last day; a rollback is then impossible
    #[arg(long)]
    pub no_backup: bool,
}

impl MigrateCmd {
    /// The command of the binary.
    pub async fn run(self, store: &Store) -> Result<MigrateDoc, Error> {
        let o = Options {
            dry_run: self.dry_run,
            has_target: crate::save::url().is_some(),
            no_backup: self.no_backup,
            ..Options::new()
        };
        let doc = super::run(store, &o).await?;
        for a in &doc.applied {
            tracing::info!(engine = %a.engine, version = a.version, name = %a.name, "migration applied");
        }
        if doc.statistics == FileState::Applied {
            tracing::info!(counted_again = %doc.counted_again.join(", "), "statistics.sql applied");
        }
        if doc.views == FileState::Applied {
            tracing::info!("views.sql applied: the views of ClickHouse");
        }
        Ok(doc)
    }
}

// docs/spec/cli.md#migrate.
/// `bigbrotr.migrate/1`: what one `migrate` applied, or with `--dry-run` what it would apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MigrateDoc {
    // The first two keys of a command document (docs/spec/cli.md#json-contract): serde writes the fields in order.
    pub format: MigrateFormat,
    pub ok: bool,
    /// The migrations this run applied, in order; empty when nothing was pending, and with `--dry-run`.
    pub applied: Vec<Applied>,
    /// With `--dry-run`: each pending migration, in the order of application; else empty.
    pub pending: Vec<Planned>,
    // docs/spec/data.md#statistics-file.
    /// The statistics tables of ClickHouse, each made new when this binary has it in another form.
    pub statistics: FileState,
    /// The statistics tables whose numbers are counted again for that: those made new, and those made from them.
    pub counted_again: Vec<String>,
    // docs/spec/data.md#views-file.
    /// The views of ClickHouse, which hold no row.
    pub views: FileState,
    // docs/spec/data.md#access-file.
    /// The users, rights and limits with which ClickHouse started. `pending`, only with `--dry-run`: they are of another
    /// build, and it starts again with those of this one before `migrate` runs. `null`: a ClickHouse that no `apply` configured.
    pub access: Option<FileState>,
    /// The check of the backup before the migrations.
    pub backup: BackupCheck,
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
    /// The number of the migration.
    pub version: u32,
    /// The name part of the file, `record` of `0001_record.sql`.
    pub name: String,
}

/// What a run did with a file of ClickHouse that is no migration. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileState {
    /// What it makes is that of this binary.
    Current,
    /// It was of another build, or a run stopped in it: this run applied it.
    Applied,
    /// The same with `--dry-run`: the next run applies it.
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaAfter {
    /// The number of the last migration of ClickHouse.
    pub clickhouse: u32,
    /// The number of the last migration of PostgreSQL.
    pub postgres: u32,
}

/// One pending migration as `--dry-run` prints it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Planned {
    /// `clickhouse` or `postgres`.
    pub engine: String,
    /// `NNNN_<name>`.
    pub name: String,
}

// docs/spec/deploy.md#upgrade.
/// The backup before a migration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackupCheck {
    /// What the check found.
    pub result: BackupResult,
    /// The time of the last backup, in Unix milliseconds; `null`: there is none, or nobody asked.
    pub saved_ms: Option<i64>,
}

/// What the check of the backup found. An open list.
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
    /// The last backup is of the last day.
    Found,
    /// There is none of the last day. Only with `--dry-run`: a run without the flag exits 2.
    Missing,
}

async fn rights(store: &Store) -> Result<Option<FileState>, Error> {
    let is_of_this_build = access::is_of_this_build(store.clickhouse()).await?;
    Ok(is_of_this_build.map(|yes| state(!yes, FileState::Pending)))
}

fn state(waited: bool, now: FileState) -> FileState {
    if waited { now } else { FileState::Current }
}

/// `--dry-run`: reads the ledgers and the backup; writes nothing and takes no lock.
pub(super) async fn plan(store: &Store, o: &Options<'_>) -> Result<MigrateDoc, Error> {
    let mut pending = super::waiting(store, o.files, super::On::Any).await?;
    one_record(store, pending.last).await?;
    pending.todo.read_counted_again(store).await?;
    let backup = backup_check(store, o, &pending.todo.files).await?;
    let planned = |(engine, m): &(Engine, &Migration)| Planned {
        engine: engine.name().to_owned(),
        name: m.full_name(),
    };
    Ok(MigrateDoc {
        format: MigrateFormat::V1,
        ok: true,
        applied: Vec::new(),
        pending: pending.todo.files.iter().map(planned).collect(),
        statistics: state(pending.todo.statistics.is_some(), FileState::Pending),
        counted_again: pending.todo.counted_again,
        views: state(pending.todo.views.is_some(), FileState::Pending),
        access: rights(store).await?,
        backup,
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
    Ok(MigrateDoc {
        format: MigrateFormat::V1,
        ok: true,
        applied: done
            .applied
            .files
            .iter()
            .map(|(engine, m)| Applied {
                engine: engine.name().to_owned(),
                version: m.version,
                name: m.name.to_owned(),
            })
            .collect(),
        pending: Vec::new(),
        statistics: state(done.applied.statistics.is_some(), FileState::Applied),
        counted_again: done.applied.counted_again.clone(),
        views: state(done.applied.views.is_some(), FileState::Applied),
        access: rights(store).await?,
        backup: done.backup.clone(),
        schema: SchemaAfter {
            clickhouse: o.files.last(Engine::ClickHouse),
            postgres: o.files.last(Engine::Postgres),
        },
    })
}

/// Both engines have the same record, or both have none yet. `last`: the last version in the ledger of ClickHouse and of
/// PostgreSQL, 0 without one. An engine that began again on an empty disk is refused before anything is written: the relays
/// have other numbers in a new PostgreSQL, so each copy would be of another relay, and what the old one knows to be read is
/// not in a new ClickHouse.
pub(super) async fn one_record(store: &Store, last: [u32; 2]) -> Result<(), Error> {
    let [clickhouse, postgres] = last;
    let lost = if postgres == 0 {
        (record_rows(store).await? > 0).then_some(("PostgreSQL", "ClickHouse"))
    } else {
        let had = installation::database(store.postgres()).await?;
        let is_other = had.is_some() && (clickhouse == 0 || had != database(store).await?);
        is_other.then_some(("ClickHouse", "PostgreSQL"))
    };
    lost.map_or(Ok(()), |(lost, has)| {
        Err(Error::MigrateRefused {
            reason: format!(
                "{lost} has not the record of this installation, which {has} still knows: its disk was lost, is not mounted or is \
                 another one"
            ),
            fix: "mount the disk that it had, then: bigbrotr apply\n\
                  bigbrotr init --restore <target>: the record comes back, in a new folder\n\
                  bigbrotr init, in a new folder: without a backup the record begins again"
                .to_owned(),
        })
    })
}

/// The id that ClickHouse gave to its database when it was made; `None`: there is no such database.
pub(crate) async fn database(store: &Store) -> Result<Option<String>, Error> {
    let sql = "SELECT toString(uuid) FROM system.databases WHERE name = currentDatabase()";
    let id = store.clickhouse().query(sql).fetch_optional().await;
    id.map_err(ch_error("read the id of the database"))
}

/// The backup check, in its order: nothing pending, `--no-backup`, no target, no record row, then the time of the last
/// backup. None of the last day is exit 2, before anything is written; with `--dry-run` it is `Missing`.
pub(super) async fn backup_check(
    store: &Store,
    o: &Options<'_>,
    todo: &[(Engine, &Migration)],
) -> Result<BackupCheck, Error> {
    let check = |result| BackupCheck {
        result,
        saved_ms: None,
    };
    if todo.is_empty() {
        return Ok(check(BackupResult::NotNeeded));
    }
    if o.no_backup {
        tracing::warn!(
            "migrate --no-backup: no backup before the migrations, so a rollback is impossible"
        );
        return Ok(check(BackupResult::Skipped));
    }
    if !o.has_target {
        return Ok(check(BackupResult::NoTarget));
    }
    if record_rows(store).await? == 0 {
        return Ok(check(BackupResult::NoRecordRows));
    }
    // Before its first file PostgreSQL has no table that says it.
    let is_new = |(engine, m): &(Engine, &Migration)| *engine == Engine::Postgres && m.version == 1;
    let saved = match todo.iter().any(is_new) {
        true => None,
        false => last_backup(store).await?,
    };
    let saved_ms = saved.map(|(at, _)| unix_ms(at));
    match saved {
        Some((_, true)) => Ok(BackupCheck {
            result: BackupResult::Found,
            saved_ms,
        }),
        _ if o.dry_run => Ok(BackupCheck {
            result: BackupResult::Missing,
            saved_ms,
        }),
        _ => Err(Error::MigrateRefused {
            reason: "a migration is pending, and there is no backup of the last day".to_owned(),
            fix: "bigbrotr backup now, then again; or bigbrotr migrate --no-backup, and a rollback is then impossible"
                .to_owned(),
        }),
    }
}

/// The time of the last backup, and whether it is of the last day.
async fn last_backup(store: &Store) -> Result<Option<(SystemTime, bool)>, Error> {
    let at = "read the time of the last backup";
    let row = store
        .postgres()
        .query_opt(
            "SELECT ended_at, ended_at > $1::timestamptz - interval '1 day' FROM installation WHERE ended_at IS NOT NULL",
            &[&clock::now()],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .transpose()
        .map_err(pg_error(at))
}

/// The rows of the record tables: those on the storage policy `record`.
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
