//! `prune --import <N>` (docs/spec/data.md#prune, "One import run"): it undoes one import. Step 1 writes the keys of the
//! events that only the run brought into `prune_keys`; step 2 deletes each sighting with `src = N`, and the transitions
//! of those events; step 3 deletes the events. The end deletes what step 2 names again, then the `imports` row, and
//! queues the rebuild of each statistics table: an import is not an observation.
//!
//! Which events go: the table of docs/spec/data.md#prune-import-events. Every step after the first names the keys that
//! have no sighting left and are not `local` now. So an event that collect or another import saw again, after an action
//! that stopped in the middle, stays. `prune_kept` names each one that stays with no sighting (`kept`): step 1 those that
//! are `local` then, the end those that became it since. An import of a folder that did not end counts on events with no
//! sighting of its own yet, so each other one reads its source again from the start (`cut_off`).

use std::num::NonZeroU16;

use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::kept;
use super::keys::{self, PARTITION, Rows};
use super::{Form, Lock, POINTERS, Plan, SAMPLES, Stop, freed, room, window};
use crate::calendar::{date, day};
use crate::ops::{OFF_DAYS, PER_PARTITION, bulk, rebuild};
use crate::pg::lock::{JobLock, Key};
use crate::pg::rows::job::{self, State};
use crate::pg::rows::open_epoch::BodyWriter;
use crate::pg::rows::part_snapshot;
use crate::pg::rows::repeats::Table;
use crate::writer::Runs;
use crate::{Error, Store, ch_error};

/// The import run of `--import`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
    /// The events with no sighting but its own that stay: since they came, provenance was off or `prune --provenance`
    /// took their sightings, so collect can have received them too with no trace.
    pub events_kept: u64,
    /// The other imports of a folder that did not end. The prune can take events that they count on, so each of them reads
    /// its source again from the start when it goes on.
    pub start_over: Vec<u16>,
}

/// What `--import` undoes, as `arg` of its `prune_log` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::ops) struct Undo {
    pub(super) import: NonZeroU16,
    /// The insert day on which a run that did not end started: it can have events with no sighting, as an export folder
    /// brings every event before the first sighting. `None` for a run that is done: each of its events has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    since: Option<u16>,
    /// The kinds that an import stored at `meta` and that have such an event still (`name_left`); `None` until the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    meta: Option<Vec<u16>>,
    /// Those of the kinds 5 and 62 that `meta` names no more: `deletion` lacks the tags that another import gave to such
    /// an event until its next rebuild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unread: Vec<u16>,
}

impl Undo {
    /// The run `import` as its job row says it, which the steps delete.
    pub(super) async fn of(store: &Store, import: NonZeroU16) -> Result<Undo, Error> {
        let row = job::import(store.postgres(), import).await?;
        let open = row.filter(|row| row.state != State::Done);
        // `Store::import` alone writes the row, with the time of its start; day 0 takes every event with no sighting.
        let since = open.map(|row| row.started.map_or(0, |at| day(unix_ms(at))));
        Ok(Undo {
            import,
            since,
            meta: None,
            unread: Vec::new(),
        })
    }
}

/// The error of `--import` while a process writes the run `run`: it would write more rows after the prune.
pub(super) fn runs_now(run: NonZeroU16) -> Error {
    Error::CollectNotStopped {
        detail: format!("import {run} runs now, in another process"),
        fix: format!("stop import {run} with Ctrl-C, then run the prune again"),
    }
}

/// The job lock of the run `run`, held over its removal, so that no process goes on with it; `None` while a process
/// writes it.
pub(super) async fn hold(store: &Store, run: NonZeroU16) -> Result<Option<JobLock>, Error> {
    JobLock::try_take(store, Key::import(run)).await
}

/// What the run `run` wrote in the partition `p`, one row per event that it saw: `n` of its sightings; `only`: no other
/// source has a sighting of the event; `local`: of these, one that collect can have received too (`local`).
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

/// The bodies of the partition `p` that collect can have received with no trace: they were here on a day with
/// provenance `off`, on which collect writes no sighting of a new event and nothing for a copy of a known one, or
/// before a prune took the sightings of the month. No row says who else brought them. With no such day the limit is day
/// 0, on which no body came.
fn local(p: u32) -> String {
    format!(
        "(ins <= (SELECT max(off) FROM ({OFF_DAYS})) \
           OR ins <= (SELECT max(intDiv(toUnixTimestamp64Milli(updated), 86400000)) FROM prune_log \
             FINAL WHERE what = 'provenance' AND has(JSONExtract(arg, 'Array(UInt32)'), {p})))"
    )
}

/// The events of the partition `p` with no sighting that came on the insert day `since` or later, and whether each is
/// `local`. Inside the pause those that are not are of the run that is undone: collect ends an epoch with a sighting of
/// each body, and another import that did not end writes its own again (`cut_off`).
fn unseen(since: u16, p: u32) -> String {
    let rows = format!("{} AND ins >= {since}", window(p));
    format!(
        "SELECT created_at, id, max({local}) AS local FROM events WHERE {rows} \
           AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {rows}) GROUP BY created_at, id",
        local = local(p),
    )
}

/// The keys of the events of the partition `p` that no other source has, by whether collect can have received them too:
/// those that are not `local` go with the run of `undo`, and the others stay.
fn keys_sql(undo: &Undo, p: u32, local: bool) -> String {
    let not = if local { "" } else { "NOT " };
    let seen = format!(
        "SELECT created_at, id FROM ({}) WHERE only AND {not}local",
        by_event(undo.import, p)
    );
    match undo.since {
        None => seen,
        Some(since) => format!(
            "{seen} UNION ALL SELECT created_at, id FROM ({}) WHERE {not}local",
            unseen(since, p)
        ),
    }
}

/// The key of `sightings` is the order of its rows, so a partition of any size is grouped as it is read
/// (docs/spec/statistics.md#rebuild).
pub(super) const IN_ORDER: &str = "SETTINGS optimize_aggregation_in_order = 1";

/// The partitions with a sighting of the run `run`.
async fn sighted(store: &Store, run: NonZeroU16) -> Result<Vec<u32>, Error> {
    bulk::limited(store.clickhouse())
        .query(
            "SELECT DISTINCT toUInt32(_partition_id) AS p FROM sightings WHERE src = ? ORDER BY p",
        )
        .bind(run.get())
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions of the import"))
}

/// The partitions with a sighting of the run of `undo`, or an event that it can have brought with none.
async fn partitions(store: &Store, undo: &Undo) -> Result<Vec<u32>, Error> {
    let mut all = sighted(store, undo.import).await?;
    if let Some(since) = undo.since {
        let brought: Vec<u32> = bulk::limited(store.clickhouse())
            .query(&format!(
                "SELECT DISTINCT {PARTITION} AS p FROM events WHERE ins >= {since}"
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
    Ok(job.and_then(|job| Some((job.source?, unix_ms(job.started?)))))
}

/// The other imports that `--import run` sets back to their start (`cut_off`); refused while a process writes one.
async fn others(store: &Store, run: NonZeroU16) -> Result<Vec<u16>, Error> {
    let mut others = Vec::new();
    for other in job::open_folders(store.postgres()).await? {
        if other == run {
            continue;
        }
        if store.what_runs(BodyWriter::Import(other)).await? == Runs::Lock {
            return Err(Error::CollectNotStopped {
                detail: format!(
                    "import {other} runs now, in another process, and can count on events that go with import {run}"
                ),
                fix: format!(
                    "let import {other} end, or stop it with Ctrl-C; then run the prune again"
                ),
            });
        }
        others.push(other.get());
    }
    Ok(others)
}

/// What goes with the run `run`: its sightings, the events that only it brought, their transitions and their samples,
/// per partition, and an estimate of the space that the compaction of those partitions frees. Refused while a process
/// writes the run.
pub(super) async fn plan(store: &Store, run: NonZeroU16) -> Result<Plan, Error> {
    if store.what_runs(BodyWriter::Import(run)).await? == Runs::Lock {
        return Err(runs_now(run));
    }
    let start_over = others(store, run).await?;
    let named = named(store, run).await?;
    let undo = Undo::of(store, run).await?;
    let ch = bulk::limited(store.clickhouse());
    let (mut events, mut sightings) = (Vec::new(), Vec::new());
    let mut pointers = [POINTERS[1], SAMPLES].map(|(table, key)| (table.as_str(), key, Vec::new()));
    let at = "count the rows of the import";
    let mut kept = 0;
    for p in partitions(store, &undo).await? {
        let (seen, mut n, mut stay): (u64, u64, u64) = ch
            .query(&format!(
                "SELECT sum(n), countIf(only AND NOT local), countIf(local) FROM ({}) {IN_ORDER}",
                by_event(run, p)
            ))
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        if let Some(since) = undo.since {
            let (goes, stays): (u64, u64) = ch
                .query(&format!(
                    "SELECT countIf(NOT local), countIf(local) FROM ({})",
                    unseen(since, p)
                ))
                .fetch_one()
                .await
                .map_err(ch_error(at))?;
            n += goes;
            stay += stays;
        }
        sightings.push((p, seen));
        events.push((p, n));
        kept += stay;
        for (table, key, found) in pointers.iter_mut().filter(|_| n > 0) {
            let of_month: Vec<(u32, u64)> = ch
                .query(&format!(
                    "SELECT toUInt32(_partition_id) AS part, uniqExact({key}) FROM {table} \
                     WHERE {} AND (created_at, id) IN ({}) GROUP BY part {IN_ORDER}",
                    window(p),
                    keys_sql(&undo, p, false)
                ))
                .fetch_all()
                .await
                .map_err(ch_error(at))?;
            found.extend(of_month);
        }
    }
    let of = |rows: &[(u32, u64)]| rows.iter().map(|(_, n)| n).sum::<u64>();
    let mut rows = of(&events) + of(&sightings);
    let mut bytes = freed(store, "events", &[], &events).await?
        + freed(store, "sightings", &[], &sightings).await?;
    for (table, _, found) in &pointers {
        rows += of(found);
        bytes += freed(store, table, &[], found).await?;
    }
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
        form: (source.is_some() || !months.is_empty()).then_some(Form::Import(undo)),
        months,
        rows,
        bytes,
        events: Some(of(&events)),
        import: Some(ImportDoc {
            import_id: run.get(),
            source,
            day,
            sightings: of(&sightings),
            events_kept: kept,
            start_over,
        }),
        ..Plan::default()
    })
}

/// Before the first step of the action `id`, and before the next one of an action that stopped: no process goes on with a
/// run whose rows go. The job row of `run` is deleted, so the same source is a new run from here on; each other import of a
/// folder that did not end reads its source from the start, and writes again what it counted on.
pub(super) async fn cut_off(
    store: &Store,
    lock: &Lock,
    id: u64,
    run: NonZeroU16,
) -> Result<(), Error> {
    lock.prove().await?;
    job::forget_import(store.postgres(), id, run).await?;
    job::start_over(store.postgres()).await
}

/// Step 1: the keys of the events that go, into `prune_keys` with `run` = `id`, and those of the events that stay with no
/// sighting, into `prune_kept`; one partition at a time.
pub(super) async fn write(store: &Store, lock: &Lock, id: u64, undo: &Undo) -> Result<(), Error> {
    for p in partitions(store, undo).await? {
        lock.prove().await?;
        bulk::limited(store.clickhouse())
            .query(&format!(
                "INSERT INTO prune_keys (run, created_at, id) SELECT {id}, created_at, id FROM ({}) {IN_ORDER}",
                keys_sql(undo, p, false)
            ))
            .execute()
            .await
            .map_err(ch_error("write the keys of the import"))?;
        kept::write(store, lock, p, &keys_sql(undo, p, true)).await?;
    }
    Ok(())
}

/// The keys of `id` of the partition `p` with no sighting left, as a filter of what goes with them. `local` is asked
/// again: collect can have run with provenance `off` since step 1, when the action stopped in the middle.
fn gone(id: u64, p: u32) -> String {
    let (window, keys) = (window(p), keys::keys(id, p));
    format!(
        "{keys} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {window} AND {keys}) \
         AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {window} AND {keys} AND {local})",
        local = local(p),
    )
}

/// The events that go.
fn event_rows(id: u64, months: &[u32]) -> Rows {
    Rows::new(Table::Events, "id", months, |p| gone(id, p))
}

/// The rows that go and point to an event: the sightings of the run first, as the others are those of the keys that
/// have none left.
async fn pointer_rows(
    store: &Store,
    id: u64,
    run: NonZeroU16,
    months: &[u32],
) -> Result<[Rows; 3], Error> {
    let [(sightings, sighting), (transitions, transition)] = POINTERS;
    let sighted = sighted(store, run).await?;
    let of_month = |p: u32| format!("{} AND {}", window(p), gone(id, p));
    Ok([
        Rows::new(sightings, sighting, &sighted, |_| format!("src = {run}")),
        Rows::new(transitions, transition, months, |p| gone(id, p)),
        keys::samples(store, months.iter().map(|&p| of_month(p)).collect()).await?,
    ])
}

/// Step 2, and again at the end. Returns the rows removed, each key once.
pub(super) async fn pointers(
    store: &Store,
    lock: &Lock,
    id: u64,
    run: NonZeroU16,
) -> Result<u64, Stop> {
    let months = keys::months(store, id).await?;
    let mut removed = 0;
    for rows in pointer_rows(store, id, run, &months).await? {
        removed += rows.delete(store, lock).await?;
    }
    Ok(removed)
}

/// Step 3: the events of the keys, one partition at a time, inside the pause. Each delete takes the events that it removes
/// off the number of the stored ones (docs/spec/data.md#recount): also those that came back since a stop, which their
/// writer counted again. Returns the events removed, each id once.
pub(super) async fn events(store: &Store, lock: &Lock, id: u64) -> Result<u64, Stop> {
    let pg = store.postgres();
    let of = |p: u32| event_rows(id, &[p]);
    if let Some(job::Going { p, n, absent, top }) = job::going(pg, id).await? {
        // With no event left to delete, each came back or stayed: their writers saw them again, or they are `local` now.
        let ran = went(store, id, p).await? > absent
            || of(p).count(store).await? == 0 && versions(store, p).await?.0 > top;
        lock.prove().await?;
        job::uncount(pg, id, if ran { n } else { 0 }).await?;
    }
    let months = keys::months(store, id).await?;
    let mut removed = 0;
    for p in room::smallest_first(store, "events", months).await? {
        let n = of(p).count(store).await?;
        if n > 0 {
            // Before `goes`: a stop for room can last long, and collect then sees these events again.
            room::check(store, "events", p, None).await?;
            let absent = went(store, id, p).await?;
            let top = versions(store, p).await?.1;
            lock.prove().await?;
            job::goes(pg, id, job::Going { p, n, absent, top }).await?;
            removed += of(p).delete(store, lock).await?;
            // Without the lock another process can have counted this delete.
            lock.prove().await?;
            job::uncount(pg, id, n).await?;
        }
    }
    Ok(removed)
}

/// The end: each event of the keys that is still here with no sighting became `local` since step 1, and `prune_kept` names
/// it too.
pub(super) async fn left(store: &Store, lock: &Lock, id: u64) -> Result<(), Error> {
    for p in keys::months(store, id).await? {
        let (window, keys) = (window(p), keys::keys(id, p));
        let left = format!(
            "SELECT created_at, id FROM events WHERE {window} AND {keys} AND (created_at, id) NOT IN \
             (SELECT created_at, id FROM sightings WHERE {window} AND {keys})"
        );
        kept::write(store, lock, p, &left).await?;
    }
    Ok(())
}

/// The next partition that the steps after `step` delete from, with its table. Before step 1 it is the smallest
/// partition of `events` in a month of the run, as for the other forms by key.
pub(super) async fn next(
    store: &Store,
    id: u64,
    undo: &Undo,
    step: u8,
) -> Result<Option<(&'static str, u32)>, Error> {
    if step == 0 {
        let found = partitions(store, undo).await?;
        let first = room::smallest_first(store, "events", found).await?;
        return Ok(first.first().map(|&p| ("events", p)));
    }
    let months = keys::months(store, id).await?;
    let pointers = pointer_rows(store, id, undo.import, &months).await?;
    keys::first_left(store, step, pointers, event_rows(id, &months)).await
}

/// Puts into `undo` the kinds of which the record holds an event at `meta` now, of those that the `imports` row of the
/// run and the last prune of an import name: an event that another source has too stays when its import goes, with no
/// tags, and then no `imports` row says so. A row that is not there, or whose kinds are not known, stands for any kind.
/// After a stop the row of this action names them, as the `imports` row can be gone.
pub(super) async fn name_left(store: &Store, id: u64, undo: &mut Undo) -> Result<(), Error> {
    let at = "read the kinds at meta of the imports";
    let ch = store.clickhouse();
    let kinds: Option<Vec<u16>> = match &undo.meta {
        Some(kinds) => Some(kinds.clone()),
        None => {
            let row: Option<Vec<Option<u16>>> = ch
                .query("SELECT meta_kinds FROM imports FINAL WHERE id = ?")
                .bind(undo.import.get())
                .fetch_optional()
                .await
                .map_err(ch_error(at))?;
            let last: Option<String> = ch
                .query(
                    "SELECT arg FROM prune_log FINAL WHERE what = 'import' AND id < ? ORDER BY id DESC LIMIT 1",
                )
                .bind(id)
                .fetch_optional()
                .await
                .map_err(ch_error(at))?;
            let of_last = last.map_or(Some(Vec::new()), |arg| {
                serde_json::from_str::<Undo>(&arg).ok()?.meta
            });
            let of_run: Option<Vec<u16>> = row.and_then(|kinds| kinds.into_iter().collect());
            of_run.zip(of_last).map(|(run, last)| [run, last].concat())
        }
    };
    let of = match &kinds {
        Some(kinds) if kinds.is_empty() => {
            undo.meta = Some(Vec::new());
            return Ok(());
        }
        Some(kinds) => {
            let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
            format!(" AND kind IN ({})", kinds.join(", "))
        }
        None => String::new(),
    };
    let left: Vec<u16> = ch
        .query(&format!(
            "SELECT DISTINCT kind FROM events FINAL WHERE level = 'meta'{of} ORDER BY kind {PER_PARTITION}"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the kinds with an event at meta"))?;
    let is_named = |kind: &u16| kinds.as_ref().is_none_or(|kinds| kinds.contains(kind));
    undo.unread
        .extend([5, 62].iter().filter(|k| is_named(k) && !left.contains(k)));
    undo.meta = Some(left);
    Ok(())
}

/// The events of the keys of the partition `p` that are not here any more.
async fn went(store: &Store, id: u64, p: u32) -> Result<u64, Error> {
    let (window, keys) = (window(p), keys::keys(id, p));
    bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT uniqExact(created_at, id) FROM prune_keys WHERE run = {id} AND {window} \
             AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {window} AND {keys})"
        ))
        .fetch_one()
        .await
        .map_err(ch_error("count the events that went with the import"))
}

/// The lowest and the highest data version of the parts of `events` in the partition `p`: a delete gives each part a new
/// one, above that of every part before it, and a part written later has a higher one still.
async fn versions(store: &Store, p: u32) -> Result<(u64, u64), Error> {
    store
        .clickhouse()
        .query(
            "SELECT min(data_version), max(data_version) FROM system.parts WHERE active AND rows > 0 \
             AND database = currentDatabase() AND table = 'events' AND toUInt32(partition_id) = ?",
        )
        .bind(p)
        .fetch_one()
        .await
        .map_err(ch_error("read the data versions of the events"))
}

/// The end: the rebuild jobs of the statistics tables, and then the `imports` row, by which the cut of an answer names
/// the run; its part leaves the part snapshot, as with every delete (`delete_marked`). Returns the names of the jobs.
pub(super) async fn forget(
    store: &Store,
    lock: &Lock,
    id: u64,
    run: NonZeroU16,
) -> Result<Vec<String>, Error> {
    job::no_difference(store.postgres(), id).await?;
    let cause = serde_json::json!({ "prune": id });
    let statistics = rebuild::queue_statistics(store, store.postgres(), &cause).await?;
    lock.prove().await?;
    let of_run = format!("id = {run}");
    store
        .clickhouse()
        .query(&format!("DELETE FROM imports WHERE {of_run}"))
        .execute()
        .await
        .map_err(ch_error("delete the imports row"))?;
    keys::gone(store, "imports", &of_run).await?;
    part_snapshot::forget(store.postgres(), "imports", &["all"]).await?;
    Ok(statistics
        .queued
        .iter()
        .map(|table| format!("rebuild:{table}"))
        .collect())
}
