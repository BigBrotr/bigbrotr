//! `prune --import <N>` (docs/spec/data.md#prune, "One import run"): it undoes one import. Step 1 writes the keys of the
//! events that only the run brought into `prune_keys`; step 2 deletes each sighting with `src = N`, and the transitions
//! of those events; step 3 deletes the events. The end deletes what step 2 names again, then the `imports` row, and
//! queues the rebuild of each statistics table: an import is not an observation.
//!
//! Every step after the first names the keys that have no sighting left. So an event that collect or another import saw
//! again, after an action that stopped in the middle, stays with its new sighting.

use std::num::NonZeroU16;

use schemars::JsonSchema;
use serde::Serialize;

use super::keys::{self, PARTITION, Rows};
use super::{Form, Lock, POINTERS, Plan, Stop, freed, parts, room, window};
use crate::calendar::date;
use crate::ops::{OFF_DAYS, rebuild};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::batch;
use crate::pg::rows::job::{self, State};
use crate::pg::rows::marked_day::Locator;
use crate::pg::rows::open_epoch::BodyWriter;
use crate::pg::rows::repeats::Table;
use crate::writer::Runs;
use crate::{Error, Store, ch_error};

/// The import run of `--import`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ImportDoc {
    /// Its number, the `src` of its sightings.
    pub import_id: u16,
    /// Where its rows came from: `jsonl:<name>` or `export:<name>`; `null` when the installation knows no such run, or
    /// only its sightings, after a restore.
    pub source: Option<String>,
    /// The day on which it started, `YYYY-MM-DD` UTC; `null` with no `source`.
    pub day: Option<String>,
    /// Its sightings, each key once: all of them go.
    pub sightings: u64,
    /// The events with no sighting but its own that stay: they were here with provenance off, or `prune --provenance`
    /// took their sightings, so collect can have brought them.
    pub events_kept: u64,
}

/// The error of `--import` while a process writes the run `run`: it would write more rows after the prune.
pub(super) fn runs_now(run: NonZeroU16) -> Error {
    Error::CollectNotStopped {
        detail: format!("import {run} runs now, in another process; nothing was changed"),
        fix: format!("stop import {run} with Ctrl-C, then run the prune again"),
    }
}

/// The job lock of the run `run`, held over its removal, so that no process goes on with it; `None` while a process
/// writes it.
pub(super) async fn hold(store: &Store, run: NonZeroU16) -> Result<Option<JobLock>, Error> {
    JobLock::try_take(store, Key::import(run)).await
}

/// What the run `run` wrote in the partition `p`, one row per event that it saw: `n` of its sightings; `only`: no other
/// source saw the event; `local`: of these, one whose body can be of collect, which writes no sighting with provenance
/// `off`, and whose sightings `prune --provenance` removes.
fn by_event(run: NonZeroU16, p: u32) -> String {
    let window = window(p);
    format!(
        "SELECT created_at, id, min(src) = {run} AND max(src) = {run} AS only, \
           only AND (created_at, id) IN (SELECT created_at, id FROM events WHERE {window} AND {local}) AS local, \
           uniqExactIf((relay, method), src = {run}) AS n \
         FROM sightings WHERE {window} GROUP BY created_at, id",
        local = local(p),
    )
}

/// The bodies of the partition `p` that collect can have written with no sighting, or whose sightings a prune removed:
/// no row says who brought them.
fn local(p: u32) -> String {
    format!(
        "(ins IN ({OFF_DAYS}) OR ins <= (SELECT max(intDiv(toUnixTimestamp64Milli(updated), 86400000)) FROM prune_log \
           FINAL WHERE what = 'provenance' AND has(JSONExtract(arg, 'Array(UInt32)'), {p})))"
    )
}

/// The events of the partition `p` that a run which did not end stored under one of `epochs` and gave no sighting yet:
/// an export folder brings every event before the first sighting.
fn unseen(epochs: &[i64], p: u32) -> String {
    let window = window(p);
    let brought = format!(
        "{window} AND (created_at, substring(id, 1, 8)) IN \
           (SELECT created_at, id8 FROM by_arrival WHERE epoch IN {epochs:?} AND {window})"
    );
    format!(
        "SELECT DISTINCT created_at, id FROM events WHERE {brought} AND NOT {local} \
           AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {brought})",
        local = local(p),
    )
}

/// The keys of the events of the partition `p` that go with the run `run`.
fn keys_sql(run: NonZeroU16, epochs: &[i64], p: u32) -> String {
    let seen = format!(
        "SELECT created_at, id FROM ({}) WHERE only AND NOT local",
        by_event(run, p)
    );
    if epochs.is_empty() {
        return seen;
    }
    format!("{seen} UNION ALL {}", unseen(epochs, p))
}

/// The key of `sightings` is the order of its rows, so a partition of any size is grouped as it is read
/// (docs/spec/statistics.md#rebuild).
const IN_ORDER: &str = "SETTINGS optimize_aggregation_in_order = 1";

/// The epochs of a run that did not end; none of one that is done, whose events all have a sighting.
async fn open_epochs(store: &Store, run: NonZeroU16) -> Result<Vec<i64>, Error> {
    let pg = store.postgres();
    match job::import(pg, run).await? {
        Some(row) if row.state != State::Done => {
            batch::epochs_of(pg, BodyWriter::Import(run)).await
        }
        _ => Ok(Vec::new()),
    }
}

/// The partitions with a sighting of the run `run`.
async fn sighted(store: &Store, run: NonZeroU16) -> Result<Vec<u32>, Error> {
    store
        .clickhouse()
        .query(
            "SELECT DISTINCT toUInt32(_partition_id) AS p FROM sightings WHERE src = ? ORDER BY p",
        )
        .bind(run.get())
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions of the import"))
}

/// The partitions with a sighting of the run `run`, or an event of one of `epochs`.
async fn partitions(store: &Store, run: NonZeroU16, epochs: &[i64]) -> Result<Vec<u32>, Error> {
    let mut all = sighted(store, run).await?;
    if !epochs.is_empty() {
        let brought: Vec<u32> = store
            .clickhouse()
            .query(&format!(
                "SELECT DISTINCT {PARTITION} AS p FROM by_arrival WHERE epoch IN {epochs:?}"
            ))
            .fetch_all()
            .await
            .map_err(ch_error(
                "read the partitions of an import that did not end",
            ))?;
        all.extend(brought);
        all.sort_unstable();
        all.dedup();
    }
    Ok(all)
}

/// The source and the start of the run `run`, in Unix milliseconds: its `imports` row, or before that row its job row.
async fn named(store: &Store, run: NonZeroU16) -> Result<Option<(String, i64)>, Error> {
    let row: Option<(String, i64)> = store
        .clickhouse()
        .query("SELECT source, toUnixTimestamp64Milli(started) FROM imports FINAL WHERE id = ?")
        .bind(run.get())
        .fetch_optional()
        .await
        .map_err(ch_error("read the imports row"))?;
    if row.is_some() {
        return Ok(row);
    }
    let job = job::import(store.postgres(), run).await?;
    Ok(job.map(|job| {
        let started = job.started.and_then(|at| {
            let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
            i64::try_from(since.as_millis()).ok()
        });
        let source = job
            .source
            .unwrap_or_else(|| "a source not read yet".to_owned());
        (source, started.unwrap_or(0))
    }))
}

/// What goes with the run `run`: its sightings, the events that only it brought and their transitions, per partition,
/// and an estimate of the space that the compaction of those partitions frees. Refused while a process writes the run.
pub(super) async fn plan(store: &Store, run: NonZeroU16) -> Result<Plan, Error> {
    if store.what_runs(BodyWriter::Import(run)).await? == Runs::Lock {
        return Err(runs_now(run));
    }
    let named = named(store, run).await?;
    let epochs = open_epochs(store, run).await?;
    if !epochs.is_empty() && store.look(Locator::ByArrival).await?.complete().is_err() {
        return Err(Error::PruneIndexIncomplete {
            detail: format!(
                "import {run} did not end, and only by_arrival names the events that it stored before their \
                 sightings; by_arrival is incomplete now; nothing was changed"
            ),
            fix: "bigbrotr rebuild by_arrival, if no rebuild of it runs; then the same prune"
                .to_owned(),
        });
    }
    let audited = parts(store, &["transitions"]).await?;
    let ch = store.clickhouse();
    let (mut events, mut sightings, mut transitions) = (Vec::new(), Vec::new(), Vec::new());
    let at = "count the rows of the import";
    let mut kept = 0;
    for p in partitions(store, run, &epochs).await? {
        let (seen, mut n, stay): (u64, u64, u64) = ch
            .query(&format!(
                "SELECT sum(n), countIf(only AND NOT local), countIf(local) FROM ({}) {IN_ORDER}",
                by_event(run, p)
            ))
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        if !epochs.is_empty() {
            n += ch
                .query(&format!("SELECT count() FROM ({})", unseen(&epochs, p)))
                .fetch_one::<u64>()
                .await
                .map_err(ch_error(at))?;
        }
        sightings.push((p, seen));
        events.push((p, n));
        kept += stay;
        if n > 0 && audited.iter().any(|part| part.value == p) {
            let (table, key) = POINTERS[1];
            let n: u64 = ch
                .query(&format!(
                    "SELECT uniqExact({key}) FROM {} WHERE {} AND (created_at, id) IN ({}) {IN_ORDER}",
                    table.as_str(),
                    window(p),
                    keys_sql(run, &epochs, p)
                ))
                .fetch_one()
                .await
                .map_err(ch_error(at))?;
            transitions.push((p, n));
        }
    }
    let of = |rows: &[(u32, u64)]| rows.iter().map(|(_, n)| n).sum::<u64>();
    let bytes = freed(store, "events", &[], &events).await?
        + freed(store, "sightings", &[], &sightings).await?
        + freed(store, "transitions", &[], &transitions).await?;
    let months: Vec<u32> = events
        .iter()
        .zip(&sightings)
        .filter(|((_, events), (_, sightings))| events + sightings > 0)
        .map(|((p, _), _)| *p)
        .collect();
    let (source, day) = named
        .map(|(source, ms)| (source, date(u64::try_from(ms).unwrap_or(0) / 86_400_000)))
        .unzip();
    Ok(Plan {
        form: (source.is_some() || !months.is_empty()).then_some(Form::Import(run)),
        months,
        rows: of(&events) + of(&sightings) + of(&transitions),
        bytes,
        events: Some(of(&events)),
        import: Some(ImportDoc {
            import_id: run.get(),
            source,
            day,
            sightings: of(&sightings),
            events_kept: kept,
        }),
        ..Plan::default()
    })
}

/// Step 1: the keys of the events that go, into `prune_keys` with `run` = `id`, one partition at a time.
pub(super) async fn write(
    store: &Store,
    lock: &Lock,
    id: u64,
    run: NonZeroU16,
) -> Result<(), Error> {
    let epochs = open_epochs(store, run).await?;
    for p in partitions(store, run, &epochs).await? {
        lock.prove().await?;
        store
            .clickhouse()
            .query(&format!(
                "INSERT INTO prune_keys (run, created_at, id) SELECT {id}, created_at, id FROM ({}) {IN_ORDER}",
                keys_sql(run, &epochs, p)
            ))
            .execute()
            .await
            .map_err(ch_error("write the keys of the import"))?;
    }
    Ok(())
}

/// The rows of `table` that belong to a key of `id` with no sighting left.
fn gone(id: u64, months: &[u32], table: Table, key: &'static str) -> Rows {
    Rows::new(table, key, months, |p| {
        let keys = keys::keys(id, p);
        format!(
            "{keys} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {} AND {keys})",
            window(p)
        )
    })
}

/// The rows of `POINTERS` that go: the sightings of the run first, as the transitions are those of the keys that have
/// none left.
async fn pointer_rows(
    store: &Store,
    id: u64,
    run: NonZeroU16,
    months: &[u32],
) -> Result<[Rows; 2], Error> {
    let [(sightings, sighting), (transitions, transition)] = POINTERS;
    let sighted = sighted(store, run).await?;
    Ok([
        Rows::new(sightings, sighting, &sighted, |_| format!("src = {run}")),
        gone(id, months, transitions, transition),
    ])
}

/// Step 2, and again at the end. The job row goes first: from here on the same source is a new run, so no process goes
/// on with this one. Returns the rows removed, each key once.
pub(super) async fn pointers(
    store: &Store,
    lock: &Lock,
    id: u64,
    run: NonZeroU16,
) -> Result<u64, Stop> {
    lock.prove().await?;
    job::forget_import(store.postgres(), run).await?;
    let months = keys::months(store, id).await?;
    let mut removed = 0;
    for rows in pointer_rows(store, id, run, &months).await? {
        removed += rows.delete(store, lock).await?;
    }
    Ok(removed)
}

/// Step 3: the events of the keys. Returns the events removed, each id once.
pub(super) async fn events(store: &Store, lock: &Lock, id: u64) -> Result<u64, Stop> {
    let months = keys::months(store, id).await?;
    gone(id, &months, Table::Events, "id")
        .delete(store, lock)
        .await
}

/// The next partition that the steps after `step` delete from, with its table. Before step 1 it is the smallest
/// partition of `events` in a month of the run, as for the other forms by key.
pub(super) async fn next(
    store: &Store,
    id: u64,
    run: NonZeroU16,
    step: u8,
) -> Result<Option<(&'static str, u32)>, Error> {
    if step == 0 {
        let found = sighted(store, run).await?;
        let first = room::smallest_first(store, "events", found).await?;
        return Ok(first.first().map(|&p| ("events", p)));
    }
    let months = keys::months(store, id).await?;
    let [sightings, transitions] = pointer_rows(store, id, run, &months).await?;
    let events = gone(id, &months, Table::Events, "id");
    let steps = match step {
        1 => vec![sightings, transitions, events],
        2 => vec![events, sightings, transitions],
        _ => vec![sightings, transitions],
    };
    keys::first_left(store, &steps).await
}

/// The end: the rebuild jobs of the statistics tables, and then the `imports` row, by which the cut of an answer names
/// the run. Returns the names of the jobs.
pub(super) async fn forget(
    store: &Store,
    lock: &Lock,
    id: u64,
    run: NonZeroU16,
) -> Result<Vec<String>, Error> {
    lock.prove().await?;
    let cause = serde_json::json!({ "prune": id });
    let statistics = rebuild::queue_statistics(store, store.postgres(), &cause).await?;
    lock.prove().await?;
    store
        .clickhouse()
        .query("DELETE FROM imports WHERE id = ?")
        .bind(run.get())
        .execute()
        .await
        .map_err(ch_error("delete the imports row"))?;
    Ok(statistics
        .queued
        .iter()
        .map(|table| format!("rebuild:{table}"))
        .collect())
}
