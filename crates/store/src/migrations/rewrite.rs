//! The rewrite of a heavy migration (docs/spec/cli.md#migrate, "The rewrite of a heavy migration"): the statements of
//! its file after the line `-- rewrite`. `migrate` applies the part before it, `--confirm` queues the `job` row
//! `migrate:clickhouse/NNNN_<name>`, and maintain runs the row, one partition a run (`run`). A heavy file of the
//! ClickHouse ledger with no row waits for consent.
//!
//! Each statement names the partition that it rewrites as `{partition:String}`, for which `run` writes the id. A
//! statement is a mutation, which the engine goes on with after its client is gone and after a `KILL QUERY`, and one
//! that failed makes every later mutation of its table fail: so `end` takes it away (`KILL MUTATION`).

use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{HeavyMigration, HeavyState};
use serde::{Deserialize, Serialize};

use super::{Files, Kind, Migration, Target, statements};
use crate::disk::{self, DiskFreeMin};
use crate::ops::bulk::{Ids, cancelled};
use crate::ops::compact::{self, REPLACED_WAIT};
use crate::pg::Again;
use crate::pg::rows::job::{self, Newest, State};
use crate::{Error, Store, ch_error};

/// The partition in a statement of a rewrite: `ALTER TABLE tags MATERIALIZE COLUMN v IN PARTITION ID {partition:String}`.
pub const PARTITION: &str = "{partition:String}";
/// The kind of the query id of a rewrite, so `bulk::cancel` finds an `OPTIMIZE` and the wait for a mutation.
const BULK: &str = "rewrite";
/// The start of the engine's answer to an `OPTIMIZE` that merged nothing (`compact`).
const NOOP: &str = "Code: 388.";
/// Between two reads of `system.mutations` while the engine ends one.
const KILL_AGAIN: Duration = Duration::from_millis(100);
/// `command` as text that compares: the engine writes a command with other spaces than `formatQuerySingleLine`, and the
/// partition that a killed maintain was at is not known.
const COMMAND: &str =
    r"replaceRegexpAll(replaceRegexpAll(command, '\\s', ''), 'INPARTITIONID\'[^\']*\'', '')";

/// The heavy migrations whose rewrite has not ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Open {
    /// The one with the lowest number, as `maintain.migration` of `bigbrotr.status/1` gives it.
    pub first: Option<HeavyMigration>,
    /// One of them is `queued`, or was left `running`: `run` has work.
    pub due: bool,
}

/// What one `run` did.
#[derive(Debug)]
pub enum Ran {
    /// No rewrite is queued.
    Nothing,
    /// One partition is in the new form; others are left.
    Partition { name: String, partition: String },
    /// The last partition is in the new form, or none was left: the row is `done`.
    Done { name: String },
    /// The parts that the last rewrite replaced are still on disk (docs/spec/data.md#replaced-parts).
    Waits,
    /// The next partition does not fit above the history guard: these bytes are missing. The row keeps its state.
    NoRoom { name: String, missing: u64 },
    /// The engine did not rewrite the partition now: a merge or another mutation of it ran.
    Held,
    /// The engine refused the statement: the row is `failed` with the error, and no mutation of it is left.
    Failed { name: String, error: Error },
}

/// The checkpoint of the row.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Checkpoint {
    /// The last partition in the new form.
    done: Option<Unit>,
    /// The error of a `failed` row.
    error: Option<String>,
}

/// One rewritten partition, and the end of its rewrite in seconds on the clock of ClickHouse.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Unit {
    table: String,
    partition: String,
    end_s: u32,
}

/// The active parts of one partition of a table of the rewrite.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Partition {
    table: String,
    id: String,
    bytes: u64,
}

/// A heavy file of the ledger whose rewrite is not `done`, with its newest `job` row.
struct Row<'a> {
    m: &'a Migration,
    job: Option<Newest>,
    done: Option<Unit>,
}

impl Row<'_> {
    fn due(&self) -> bool {
        let state = self.job.as_ref().map(|j| j.state);
        matches!(state, Some(State::Queued | State::Running))
    }

    fn state(&self) -> HeavyState {
        match self.job.as_ref().map(|j| j.state) {
            None | Some(State::Done) => HeavyState::Waiting,
            Some(State::Queued) => HeavyState::Queued,
            Some(State::Running) => HeavyState::Running,
            // Only a run of a backup is refused.
            Some(State::Failed | State::Refused) => HeavyState::Failed,
        }
    }

    /// The partitions of `all`, which is in the order of the rewrite, after the last one done. A partition that came
    /// after the schema part has the new form already, so one that sorts before the last one done is left out.
    fn left<'p>(&self, all: &'p [Partition]) -> &'p [Partition] {
        let from = self.done.as_ref().map_or(0, |d| {
            all.partition_point(|p| (&p.table, &p.id) <= (&d.table, &d.partition))
        });
        &all[from..]
    }
}

/// The name of the `job` row of the rewrite of `m`.
pub(super) fn job_name(m: &Migration) -> String {
    format!("migrate:clickhouse/{}", m.full_name())
}

fn args(m: &Migration) -> serde_json::Value {
    serde_json::json!({ "engine": "clickhouse", "version": m.version, "name": m.name })
}

/// Queues the rewrite of `m` for maintain, once: a second `--confirm` finds the row and adds none. After a rewrite that
/// ended `failed`, the next `--confirm` queues it again, from the checkpoint of the failed one.
pub(super) async fn queue(store: &Store, m: &Migration) -> Result<(), Error> {
    job::queue_once(store.postgres(), &job_name(m), &args(m)).await?;
    Ok(())
}

/// Writes the row in state `done` for each heavy migration of `files` that has no row and whose tables hold no part:
/// every row written after its schema part has the new form.
pub(super) async fn settle(store: &Store, files: Files<'_>) -> Result<(), Error> {
    let heavy: Vec<&Migration> = files.heavy().collect();
    let names: Vec<String> = heavy.iter().map(|m| job_name(m)).collect();
    if heavy.is_empty() {
        return Ok(());
    }
    let pg = store.postgres();
    let known = job::newest(pg, &names).await?;
    for (m, name) in heavy.iter().zip(&names) {
        if known.iter().all(|k| k.name != *name)
            && partitions(store, &m.rewritten()).await?.is_empty()
        {
            job::done(pg, name, &args(m), SystemTime::now()).await?;
        }
    }
    Ok(())
}

/// The heavy migrations of the ledger whose rewrite has not ended, the lowest number first. It asks no engine while
/// `files` holds no heavy one.
async fn rows<'a>(store: &Store, files: Files<'a>) -> Result<Vec<Row<'a>>, Error> {
    let heavy: Vec<&Migration> = files.heavy().collect();
    if heavy.is_empty() {
        return Ok(Vec::new());
    }
    let ledger: Vec<u32> = store
        .clickhouse()
        .query("SELECT version FROM schema_migrations")
        .fetch_all()
        .await
        .map_err(ch_error("read the ledger"))?;
    let names: &[String] = &heavy.iter().map(|m| job_name(m)).collect::<Vec<_>>();
    let mut jobs = store
        .postgres_run(Again::Always, |c| job::newest(c, names))
        .await?;
    let mut rows = Vec::new();
    for (m, name) in heavy.into_iter().zip(names) {
        let job = jobs
            .iter()
            .position(|j| j.name == *name)
            .map(|i| jobs.swap_remove(i));
        if !ledger.contains(&m.version) || job.as_ref().is_some_and(|j| j.state == State::Done) {
            continue;
        }
        let done = job.as_ref().and_then(|j| {
            serde_json::from_value::<Checkpoint>(j.checkpoint.clone()?)
                .ok()?
                .done
        });
        rows.push(Row { m, job, done });
    }
    Ok(rows)
}

/// The partitions of `tables` with active parts, in the order of the rewrite: by table, then by partition id.
async fn partitions(store: &Store, tables: &[String]) -> Result<Vec<Partition>, Error> {
    let rows: Vec<(String, String, u64)> = store
        .clickhouse()
        .query(
            "SELECT table, partition_id, sum(bytes_on_disk) FROM system.parts \
             WHERE active AND database = currentDatabase() AND table IN ? \
             GROUP BY table, partition_id ORDER BY table, partition_id",
        )
        .bind(tables)
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions of a heavy migration"))?;
    Ok(rows
        .into_iter()
        .map(|(table, id, bytes)| Partition { table, id, bytes })
        .collect())
}

/// The free space that the rewrite of a partition of `bytes` starts with at least: the history guard, and the room of a
/// compaction. `--dry-run` prints it for the largest partition, so its ✓ and the start of the rewrite are one rule.
pub(super) fn needs(history_guard: u64, bytes: u64) -> u64 {
    history_guard.saturating_add(compact::room(bytes))
}

/// The free space that the rewrite of `p` misses now; `None` when there is room.
async fn missing(store: &Store, min: DiskFreeMin, p: &Partition) -> Result<Option<u64>, Error> {
    let volume = disk::volume(store).await?;
    let guard = disk::thresholds(min.value(volume, &disk::partitions(store).await?)).history;
    Ok(needs(guard, p.bytes)
        .checked_sub(volume.free)
        .filter(|bytes| *bytes > 0))
}

/// The heavy migrations of `files` whose rewrite has not ended, from the ledger, the `job` rows and the sizes now.
pub async fn read(store: &Store, files: Files<'_>, min: DiskFreeMin) -> Result<Open, Error> {
    let rows = rows(store, files).await?;
    let Some(first) = rows.first() else {
        return Ok(Open::default());
    };
    let all = partitions(store, &first.m.rewritten()).await?;
    let left = first.left(&all);
    let len = |p: &[Partition]| u64::try_from(p.len()).unwrap_or(u64::MAX);
    Ok(Open {
        due: rows.iter().any(Row::due),
        first: Some(HeavyMigration {
            name: first.m.full_name(),
            state: first.state(),
            partitions: len(&all),
            partitions_done: len(&all) - len(left),
            bytes: all.iter().map(|p| p.bytes).sum(),
            missing_free_bytes: match left.first() {
                Some(p) => missing(store, min, p).await?,
                None => None,
            },
        }),
    })
}

/// One step of the first queued rewrite: it ends what a run that was stopped left in the engine, then rewrites the next
/// partition. The caller holds the job lock of the heavy jobs and has the go-ahead of the governor, so another due job
/// has its turn between two partitions, and each one has a go-ahead of its own.
pub async fn run(store: &Store, files: Files<'_>, min: DiskFreeMin) -> Result<Ran, Error> {
    let rows = rows(store, files).await?;
    let Some(row) = rows.iter().find(|r| r.due()) else {
        return Ok(Ran::Nothing);
    };
    let (Some(job), Some(rewrite)) = (&row.job, row.m.parts().1) else {
        return Ok(Ran::Nothing);
    };
    let (id, name) = (job.id, row.m.full_name());
    end(store, files).await?;
    let all = partitions(store, &row.m.rewritten()).await?;
    let left = row.left(&all);
    let Some(next) = left.first() else {
        ended(store, id, true).await?;
        return Ok(Ran::Done { name });
    };
    if let Some(d) = &row.done {
        let replaced =
            compact::replaced(store, &d.table, &d.partition, d.end_s, REPLACED_WAIT).await?;
        if replaced.parts > 0 && !replaced.past {
            return Ok(Ran::Waits);
        }
    }
    if let Some(missing) = missing(store, min, next).await? {
        return Ok(Ran::NoRoom { name, missing });
    }
    store
        .postgres_run(Again::Always, |c| job::run(c, id, SystemTime::now()))
        .await?;
    let target = Target::of(store.clickhouse()).await?;
    let of_table = statements(rewrite)
        .into_iter()
        .filter(|s| table(s) == Some(next.table.as_str()));
    for statement in of_table {
        match rewrite_partition(store, &target, statement, &next.id).await {
            Ok(true) => {}
            Ok(false) => return Ok(Ran::Held),
            Err(error) if refused(&error) => {
                end(store, files).await?;
                save(store, id, row.done.clone(), Some(error.to_string())).await?;
                ended(store, id, false).await?;
                return Ok(Ran::Failed { name, error });
            }
            Err(e) => return Err(e),
        }
    }
    let done = Unit {
        table: next.table.clone(),
        partition: next.id.clone(),
        end_s: compact::clock(store).await?,
    };
    save(store, id, Some(done), None).await?;
    if left.len() == 1 {
        ended(store, id, true).await?;
        return Ok(Ran::Done { name });
    }
    Ok(Ran::Partition {
        name,
        partition: next.id.clone(),
    })
}

async fn save(
    store: &Store,
    id: i64,
    done: Option<Unit>,
    error: Option<String>,
) -> Result<(), Error> {
    let checkpoint = &serde_json::json!(Checkpoint { done, error });
    store
        .postgres_run(Again::Always, |c| job::save(c, id, checkpoint))
        .await
}

async fn ended(store: &Store, id: i64, done: bool) -> Result<(), Error> {
    store
        .postgres_run(Again::Always, |c| async move {
            job::end(c, &[id], done, SystemTime::now()).await
        })
        .await
}

/// The engine answered with an error of the statement, and not that somebody cancelled it: the next run would get the
/// same answer. A connection that ended says nothing of the statement.
fn refused(e: &Error) -> bool {
    matches!(e, Error::ClickHouse { source, .. }
        if matches!(source, clickhouse::error::Error::BadResponse(_)) && !cancelled(source))
}

/// Runs `statement` on the partition `id` and waits for its end. `false`: the partition is not rewritten, because an
/// `OPTIMIZE` merged nothing, or because the engine stopped while the mutation ran, which answers a success too.
async fn rewrite_partition(
    store: &Store,
    target: &Target,
    statement: &str,
    id: &str,
) -> Result<bool, Error> {
    let ch = store.clickhouse();
    let sql = target
        .statement(statement)
        .replace(PARTITION, &format!("'{id}'"));
    let ran = Ids::new(&target.database)
        .tag(ch.query_raw(&sql), BULK)
        .with_setting("mutations_sync", "1")
        .with_setting("optimize_throw_if_noop", "1")
        .execute()
        .await;
    match ran {
        Ok(()) => Ok(unfinished(store, target, statement).await? == 0),
        Err(clickhouse::error::Error::BadResponse(text)) if text.starts_with(NOOP) => Ok(false),
        Err(e) => Err(ch_error(format!("rewrite the partition {id}"))(e)),
    }
}

/// Ends every mutation of a rewrite of `files` in the engine, and returns when `system.mutations` lists none that is not
/// done. The caller has stopped its jobs. An `OPTIMIZE` is no mutation: `bulk::cancel` ends it.
pub async fn end(store: &Store, files: Files<'_>) -> Result<(), Error> {
    if files.heavy().next().is_none() {
        return Ok(());
    }
    let target = Target::of(store.clickhouse()).await?;
    for statement in files
        .heavy()
        .filter_map(|m| m.parts().1)
        .flat_map(statements)
    {
        while unfinished(store, &target, statement).await? > 0 {
            of_statement(store, &target, statement, "KILL MUTATION", " SYNC")
                .fetch_bytes("TSV")
                .map_err(ch_error("end a rewrite"))?
                .collect()
                .await
                .map_err(ch_error("end a rewrite"))?;
            tokio::time::sleep(KILL_AGAIN).await;
        }
    }
    Ok(())
}

/// The mutations of `statement`, on any partition, that are not done.
async fn unfinished(store: &Store, target: &Target, statement: &str) -> Result<u64, Error> {
    of_statement(
        store,
        target,
        statement,
        "SELECT count() FROM system.mutations",
        "",
    )
    .fetch_one()
    .await
    .map_err(ch_error("read the mutations of a rewrite"))
}

/// `<head> WHERE … <tail>` over the mutations of `statement` that are not done. The command says which they are: a
/// mutation of another statement, such as the `DELETE` of a prune, is never one of them.
fn of_statement(
    store: &Store,
    target: &Target,
    statement: &str,
    head: &str,
    tail: &str,
) -> clickhouse::query::Query {
    let ours = COMMAND.replace("command", "formatQuerySingleLine(?)");
    store
        .clickhouse()
        .query(&format!(
            "{head} WHERE database = currentDatabase() AND table = ? AND NOT is_done AND position({ours}, {COMMAND}) > 0{tail}"
        ))
        .bind(table(statement).unwrap_or_default())
        .bind(target.statement(statement).replace(PARTITION, "''"))
}

/// The table that `statement` rewrites: the name after `ALTER TABLE` or `OPTIMIZE TABLE`, without a database or quotes.
fn table(statement: &str) -> Option<&str> {
    let mut words = statement
        .lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .flat_map(str::split_whitespace);
    let verb = words.next()?;
    if !(verb.eq_ignore_ascii_case("ALTER") || verb.eq_ignore_ascii_case("OPTIMIZE"))
        || !words.next()?.eq_ignore_ascii_case("TABLE")
    {
        return None;
    }
    let name = words.next()?;
    Some(name.rsplit('.').next().unwrap_or(name).trim_matches('`'))
}

impl Migration {
    /// The tables that the rewrite changes, each once.
    pub(super) fn rewritten(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for name in statements(self.parts().1.unwrap_or_default())
            .into_iter()
            .filter_map(table)
        {
            if !out.iter().any(|t| t == name) {
                out.push(name.to_owned());
            }
        }
        out
    }
}

impl<'a> Files<'a> {
    fn heavy(self) -> impl Iterator<Item = &'a Migration> {
        self.clickhouse.iter().filter(|m| m.kind() == Kind::Heavy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the tables of a rewrite are the names after ALTER TABLE and OPTIMIZE TABLE, each once, without database
    // or quotes; other statements and comments name none, and an online file has none. Source of truth: the statement
    // forms of the ClickHouse manual (ALTER, OPTIMIZE), read by hand.
    #[test]
    fn rewrite_tables_from_alter_and_optimize() {
        let file = |sql| Migration {
            version: 2,
            name: "x",
            sql,
        };
        let sql = "-- heavy\nALTER TABLE online_part ADD COLUMN x UInt8;\n-- rewrite\n\
                   -- ALTER TABLE comment\nALTER TABLE bigbrotr.tags MATERIALIZE COLUMN v;\n\
                   alter table `events` UPDATE x = 1 WHERE 1;\nOPTIMIZE TABLE tags FINAL;\nSELECT 1";
        assert_eq!(file(sql).rewritten(), ["tags", "events"]);
        assert!(
            file("-- online\nALTER TABLE t DELETE WHERE 1")
                .rewritten()
                .is_empty()
        );
    }

    // Property: the partitions left are those after the last one done, in the order of the rewrite; a partition that
    // came later and sorts before it is not rewritten, and one that went leaves the others as they were. Source of
    // truth: the lists written by hand.
    #[test]
    fn partitions_after_the_checkpoint() {
        let p = |table: &str, id: &str| Partition {
            table: table.to_owned(),
            id: id.to_owned(),
            bytes: 1,
        };
        let m = Migration {
            version: 2,
            name: "x",
            sql: "-- heavy\n-- rewrite\n",
        };
        let at = |done: Option<(&str, &str)>| Row {
            m: &m,
            job: None,
            done: done.map(|(table, partition)| Unit {
                table: table.to_owned(),
                partition: partition.to_owned(),
                end_s: 0,
            }),
        };
        let all = [
            p("events", "202501"),
            p("events", "202503"),
            p("tags", "202501"),
        ];
        assert_eq!(at(None).left(&all), all);
        assert_eq!(at(Some(("events", "202501"))).left(&all), &all[1..]);
        assert_eq!(at(Some(("events", "202502"))).left(&all), &all[1..]);
        assert_eq!(at(Some(("events", "202503"))).left(&all), &all[2..]);
        assert_eq!(at(Some(("tags", "202501"))).left(&all), []);
        assert_eq!(at(None).left(&[]), []);
    }
}
