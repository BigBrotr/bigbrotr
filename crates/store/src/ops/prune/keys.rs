//! One kind of `prune --kinds <list> [--before M]`, `--author <pubkey>` and `--id <ref>` (docs/spec/data.md#prune, "By
//! kind, by author, by id"): step 1 writes the keys of the events that the selection finds into
//! `prune_keys`; step 2 deletes their sightings, transitions and samples, step 3 the events, each with a lightweight
//! delete that names the rows by the keys; the end deletes those of step 2 again and then the run's keys.
//! Space returns when maintain compacts each marked partition.

use bigbrotr_core::{EventId, PubKey};
use serde::{Deserialize, Serialize};

use super::{
    Beside, Form, Lock, Month, POINTERS, Plan, Run, SAMPLES, Stop, delete_marked, freed, npub,
    parts, room, window,
};
use crate::locator::Locator;
use crate::locator::{Incomplete, Look};
use crate::migrations::Target;
use crate::ops::bulk;
use crate::pg::rows::repeats::Table;
use crate::{Error, Store, ch_error};

/// The most keys of a run in one set of a read of `samples`.
const SET: u64 = 1_000_000;

/// Which events a form by key removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Select {
    /// Every stored row of a kind, with `before` only those whose `created_at` is before that month.
    Kind {
        kind: u16,
        before: Option<Month>,
    },
    Author(PubKey),
    Id(EventId),
}

/// The `arg` of a `kind` row: the kind list and the month of `--before` as its partition value.
#[derive(Serialize, Deserialize)]
struct KindArg {
    kinds: Vec<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<u32>,
}

impl Select {
    pub(super) fn what(self) -> &'static str {
        match self {
            Select::Kind { .. } => "kind",
            Select::Author(_) => "author",
            Select::Id(_) => "id",
        }
    }

    /// `{"kinds":[4],"before":202501}`, `"<pubkey hex>"`, `["<id hex>"]` (docs/spec/data.md#small-record).
    pub(super) fn arg(self) -> String {
        match self {
            Select::Kind { kind, before } => serde_json::to_string(&KindArg {
                kinds: vec![kind],
                before: before.map(Month::value),
            }),
            Select::Author(pubkey) => serde_json::to_string(&hex::encode(pubkey.0)),
            Select::Id(id) => serde_json::to_string(&[hex::encode(id.0)]),
        }
        .unwrap_or_default()
    }

    pub(crate) fn parse(what: &str, arg: &str) -> Option<Select> {
        let bytes = |text: &str| -> Option<[u8; 32]> { hex::decode(text).ok()?.try_into().ok() };
        match what {
            "kind" => {
                let a: KindArg = serde_json::from_str(arg).ok()?;
                match a.kinds[..] {
                    [kind] => Some(Select::Kind {
                        kind,
                        before: a.before.map(Month::of_value),
                    }),
                    _ => None,
                }
            }
            "author" => {
                let text: String = serde_json::from_str(arg).ok()?;
                bytes(&text).map(|b| Select::Author(PubKey(b)))
            }
            "id" => match serde_json::from_str::<Vec<String>>(arg).ok()?.as_slice() {
                [text] => bytes(text).map(|b| Select::Id(EventId(b))),
                _ => None,
            },
            _ => None,
        }
    }

    /// The rows of `events` that the selection finds. One id is read through `id_index` (docs/spec/data.md#locators):
    /// its `(kind, created_at)` are the first columns of the key of `events`, where a read by `id` alone scans every
    /// row. The hex comes from the decoded bytes, so no text of the user reaches the SQL.
    fn find(self) -> String {
        match self {
            Select::Kind { kind, before } => match before {
                Some(m) => format!("kind = {kind} AND created_at < {}", m.start_s()),
                None => format!("kind = {kind}"),
            },
            Select::Author(pubkey) => format!("pubkey = unhex('{}')", hex::encode(pubkey.0)),
            Select::Id(id) => {
                let hex = hex::encode(id.0);
                format!(
                    "(kind, created_at) IN (SELECT kind, created_at FROM id_index \
                     WHERE id8 = substring(unhex('{hex}'), 1, 8)) AND id = unhex('{hex}')"
                )
            }
        }
    }

    pub(super) fn describe(self) -> String {
        match self {
            Select::Kind {
                kind,
                before: Some(m),
            } => format!("kind {kind} before {m}"),
            Select::Kind { kind, before: None } => format!("kind {kind}"),
            Select::Author(pubkey) => format!("author {}", npub(pubkey)),
            Select::Id(id) => format!("id {}", hex::encode(id.0)),
        }
    }
}

/// The keys of the run `id` with a `created_at` of the partition `p`, as a filter of `events` and of what points to
/// them.
pub(super) fn keys(id: u64, p: u32) -> String {
    format!(
        "(created_at, id) IN (SELECT created_at, id FROM prune_keys WHERE run = {id} AND {})",
        window(p)
    )
}

/// What the selection removes: its events and the rows that point to them per partition, each key once,
/// and an estimate of the space that the compaction of those partitions frees. `Err(PruneIndexIncomplete)` when `--id`
/// finds no event while `id_index` is incomplete: it can be stored where the index does not reach it yet
/// (docs/spec/data.md#locators).
pub(super) async fn plan(store: &Store, select: Select) -> Result<Plan, Error> {
    let ch = bulk::limited(store.clickhouse());
    let find = select.find();
    let before = look(store, select).await?;
    let events: Vec<(u32, u64)> = ch
        .query(&format!(
            "SELECT toUInt32(_partition_id) AS p, uniqExact(id) FROM events WHERE {find} GROUP BY p ORDER BY p"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the events to remove"))?;
    // An author is removed for the time to come too (docs/spec/data.md#stays-removed): the row of each action moves that
    // time on, also with no stored event.
    let is_author = matches!(select, Select::Author(_));
    let removed_at_ms = if is_author {
        last_start(store, select).await?
    } else {
        None
    };
    if events.is_empty() {
        if let Some(lacks) = is_hidden(store, select, before).await? {
            let (why, fix) = match lacks.progress {
                Some(_) => (
                    "id_index finds no stored event with this id, but it is incomplete now, so the event can be stored",
                    "bigbrotr rebuild id_index, if no rebuild of it runs; then the same prune",
                ),
                None => (
                    "an event with this id is being stored now",
                    "the same prune in a minute",
                ),
            };
            return Err(Error::PruneIndexIncomplete {
                detail: format!("{why}; nothing was changed"),
                fix: fix.to_owned(),
                progress: lacks.progress,
            });
        }
        return Ok(Plan {
            form: is_author.then_some(Form::Keys(select)),
            events: Some(0),
            removed_at_ms,
            ..Plan::default()
        });
    }
    let n: u64 = events.iter().map(|(_, n)| n).sum();
    let mut rows = n;
    let mut bytes = freed(store, "events", &[], &events).await?;
    for (table, key) in POINTERS.into_iter().chain([SAMPLES]) {
        let table = table.as_str();
        let pointers: Vec<(u32, u64)> = ch
            .query(&format!(
                "SELECT toUInt32(_partition_id) AS p, uniqExact({key}) FROM {table} \
                 WHERE (created_at, id) IN (SELECT created_at, id FROM events WHERE {find}) GROUP BY p"
            ))
            .fetch_all()
            .await
            .map_err(ch_error(format!("read the {table} to remove")))?;
        rows += pointers.iter().map(|(_, n)| n).sum::<u64>();
        bytes += freed(store, table, &[], &pointers).await?;
    }
    Ok(Plan {
        form: Some(Form::Keys(select)),
        months: events.iter().map(|(p, _)| *p).collect(),
        rows,
        bytes,
        events: Some(n),
        removed_at_ms,
        ..Plan::default()
    })
}

/// The start of the newest action on `select`, in Unix milliseconds; `None`: there was none.
async fn last_start(store: &Store, select: Select) -> Result<Option<i64>, Error> {
    store
        .clickhouse()
        .query("SELECT maxOrNull(toUnixTimestamp64Milli(at)) FROM prune_log WHERE what = ? AND arg = ?")
        .bind(select.what())
        .bind(select.arg())
        .fetch_one()
        .await
        .map_err(ch_error("read the last removal of the author"))
}

/// The look at `id_index` before `select` is read through it; `None` for a selection that reads no locator.
async fn look(store: &Store, select: Select) -> Result<Option<Look>, Error> {
    match select {
        Select::Id(_) => store.look(Locator::IdIndex).await.map(Some),
        Select::Kind { .. } | Select::Author(_) => Ok(None),
    }
}

/// What the index lacks when `select`, which found no event since the look `before`, can have missed one, as for a lookup
/// by id.
async fn is_hidden(
    store: &Store,
    select: Select,
    before: Option<Look>,
) -> Result<Option<Incomplete>, Error> {
    let (Some(before), Select::Id(id)) = (before, select) else {
        return Ok(None);
    };
    let of = format!("id8 = unhex('{}')", hex::encode(&id.0[..8]));
    let target = Target {
        database: store.database().await?.to_owned(),
        reads_threads: 1,
    };
    let found: bool = store
        .clickhouse()
        .query(&target.statement(&before.unfinished(&of)))
        .fetch_one()
        .await
        .map_err(ch_error("read the epochs that are not done"))?;
    let later = store.look_again(before.locator).await?;
    Ok(before.proves_absence(&later, found).err())
}

/// Whether a run waits for `id_index`: at step 0 the index finds no event of `--id`, and it can hide one.
pub(super) async fn waits(store: &Store, run: &Run) -> Result<bool, Error> {
    let Form::Keys(select @ Select::Id(_)) = run.form else {
        return Ok(false);
    };
    if run.step > 0 {
        return Ok(false);
    }
    let before = look(store, select).await?;
    Ok(!any(store, "events", &select.find()).await?
        && is_hidden(store, select, before).await?.is_some())
}

/// Step 1: the keys of the events that the selection finds, into `prune_keys` with `run` = `id`, under a proof of the
/// lock. A step that runs again writes the same keys and the table keeps one row per key, so the statement compares
/// none: a `DISTINCT` needs more memory than the plan did, and past the limit the row stays `running`.
/// `Err(IndexIncomplete)` when no key was written because `id_index` can hide the event since the plan: with no key the
/// later steps remove nothing.
pub(super) async fn write(store: &Store, lock: &Lock, id: u64, select: Select) -> Result<(), Stop> {
    lock.prove().await?;
    let before = look(store, select).await?;
    bulk::limited(store.clickhouse())
        .query(&format!(
            "INSERT INTO prune_keys (run, kind, pubkey, created_at, id) \
             SELECT {id}, kind, pubkey, created_at, id FROM events WHERE {}",
            select.find()
        ))
        .execute()
        .await
        .map_err(ch_error("write the keys of the prune"))?;
    if before.is_some()
        && months(store, id).await?.is_empty()
        && let Some(lacks) = is_hidden(store, select, before).await?
    {
        return Err(Stop::IndexIncomplete(lacks));
    }
    Ok(())
}

/// What a step deletes from one table: the partitions that can hold such a row, each with the filter of its rows.
pub(super) struct Rows {
    table: Table,
    /// The columns by which `uniqExact` counts a row once.
    key: &'static str,
    partitions: Vec<(u32, String)>,
}

impl Rows {
    pub(super) fn new(
        table: Table,
        key: &'static str,
        partitions: &[u32],
        filter: impl Fn(u32) -> String,
    ) -> Rows {
        let of = |&p: &u32| (p, format!("{} AND {}", window(p), filter(p)));
        Rows {
            table,
            key,
            partitions: partitions.iter().map(of).collect(),
        }
    }

    /// The partitions that still hold a row to delete, smallest first: what the step has left. A partition with nothing
    /// left needs no room.
    async fn left(&self, store: &Store) -> Result<Vec<(u32, &str)>, Error> {
        let table = self.table.as_str();
        let all = self.partitions.iter().map(|(p, _)| *p).collect();
        let mut left = Vec::new();
        for next in room::smallest_first(store, table, all).await? {
            for (p, filter) in self.partitions.iter().filter(|(p, _)| *p == next) {
                if any(store, table, filter).await? {
                    left.push((*p, filter.as_str()));
                }
            }
        }
        Ok(left)
    }

    /// The rows that `delete` removes now, each key once.
    pub(super) async fn count(&self, store: &Store) -> Result<u64, Error> {
        let (table, key) = (self.table.as_str(), self.key);
        let mut rows = 0;
        for (_, filter) in &self.partitions {
            rows += bulk::limited(store.clickhouse())
                .query(&format!(
                    "SELECT uniqExact({key}) FROM {table} WHERE {filter}"
                ))
                .fetch_one::<u64>()
                .await
                .map_err(ch_error(format!("count the rows of {table} to delete")))?;
        }
        Ok(rows)
    }

    /// Deletes the rows, one partition at a time, each under a check of its room (docs/spec/flow.md#disk): a lightweight
    /// delete frees its space only when maintain compacts the partition. Returns the rows removed, each key once.
    pub(super) async fn delete(&self, store: &Store, lock: &Lock) -> Result<u64, Stop> {
        let mut removed = 0;
        for (p, filter) in self.left(store).await? {
            room::check(store, self.table.as_str(), p, None).await?;
            removed +=
                delete_marked(store, lock, self.table, filter, self.key, Beside::Nobody).await?;
        }
        Ok(removed)
    }
}

/// The first partition that the deletes after `step` still have a row in, with its table: `pointers` (step 2), `events`
/// (step 3), `pointers` again (the end).
pub(super) async fn first_left(
    store: &Store,
    step: u8,
    pointers: [Rows; 3],
    events: Rows,
) -> Result<Option<(&'static str, u32)>, Error> {
    let (before, after) = match step {
        1 => (None, Some(events)),
        2 => (Some(events), None),
        _ => (None, None),
    };
    for rows in before.iter().chain(&pointers).chain(&after) {
        if let Some((p, _)) = rows.left(store).await?.first() {
            return Ok(Some((rows.table.as_str(), *p)));
        }
    }
    Ok(None)
}

/// The rows of `samples` that `filters` find, which point to an event. An event has its checks in any partition of the
/// table, and maintain writes each one again on its own, so every delete needs the room of the largest.
pub(super) async fn samples(store: &Store, filters: Vec<String>) -> Result<Rows, Error> {
    let (table, key) = SAMPLES;
    let asked = parts(store, &[table.as_str()]).await?;
    let largest = asked.iter().max_by_key(|p| p.bytes).map(|p| p.value);
    let of = |filter| largest.map(|largest| (largest, filter));
    Ok(Rows {
        table,
        key,
        partitions: filters.into_iter().filter_map(of).collect(),
    })
}

/// The keys of the run `id` as filters of `samples`, in sets of `SET` at most, however many one month, author or kind has:
/// each filter is a read of the whole table. `FINAL`, as a run that goes on writes its keys again: a merge of the two
/// copies between two sets would move the keys of the second one.
async fn sets(store: &Store, id: u64) -> Result<Vec<String>, Error> {
    let keys: u64 = bulk::limited(store.clickhouse())
        .query("SELECT count() FROM prune_keys FINAL WHERE run = ?")
        .bind(id)
        .fetch_one()
        .await
        .map_err(ch_error("count the keys of the prune"))?;
    let filter = |set: u64| {
        format!(
            "(created_at, id) IN (SELECT created_at, id FROM prune_keys FINAL WHERE run = {id} \
             ORDER BY created_at, id LIMIT {SET} OFFSET {})",
            set * SET
        )
    };
    Ok((0..keys.div_ceil(SET)).map(filter).collect())
}

/// The rows of the keys that point to an event.
async fn pointer_rows(store: &Store, id: u64, months: &[u32]) -> Result<[Rows; 3], Error> {
    let [sightings, transitions] =
        POINTERS.map(|(table, key)| Rows::new(table, key, months, |p| keys(id, p)));
    let samples = samples(store, sets(store, id).await?).await?;
    Ok([sightings, transitions, samples])
}

/// The events of the keys, by the key of `events`, so the engine reads only their granules.
fn event_rows(id: u64, months: &[u32]) -> Rows {
    Rows::new(Table::Events, "id", months, |p| {
        format!(
            "(kind, pubkey, created_at, id) IN \
             (SELECT kind, pubkey, created_at, id FROM prune_keys WHERE run = {id} AND {})",
            window(p)
        )
    })
}

/// Step 2, and again at the end: the rows of the keys that point to an event. Returns the rows removed.
pub(super) async fn pointers(store: &Store, lock: &Lock, id: u64) -> Result<u64, Stop> {
    let mut removed = 0;
    for rows in pointer_rows(store, id, &months(store, id).await?).await? {
        removed += rows.delete(store, lock).await?;
    }
    Ok(removed)
}

/// Step 3: the events of the keys. Returns the events removed, each id once.
pub(super) async fn events(store: &Store, lock: &Lock, id: u64) -> Result<u64, Stop> {
    let months = months(store, id).await?;
    event_rows(id, &months).delete(store, lock).await
}

/// The next partition that the steps after `step` delete from, with its table, in the order of the steps: the rows that
/// point to an event (step 2), the events (step 3), the first ones again (the end). Before step 1 no key is written, so
/// it is the smallest partition of the events that the selection finds, which holds more than the sightings and the
/// transitions of its month.
pub(super) async fn next(
    store: &Store,
    id: u64,
    select: Select,
    step: u8,
) -> Result<Option<(&'static str, u32)>, Error> {
    if step == 0 {
        let found: Vec<u32> = bulk::limited(store.clickhouse())
            .query(&format!(
                "SELECT DISTINCT toUInt32(_partition_id) AS p FROM events WHERE {}",
                select.find()
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the partitions of the events to remove"))?;
        let first = room::smallest_first(store, "events", found).await?;
        return Ok(first.first().map(|&p| ("events", p)));
    }
    let months = months(store, id).await?;
    let pointers = pointer_rows(store, id, &months).await?;
    first_left(store, step, pointers, event_rows(id, &months)).await
}

/// Whether `table` holds a row that `filter` finds; it stops at the first.
pub(super) async fn any(store: &Store, table: &str, filter: &str) -> Result<bool, Error> {
    bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT count() > 0 FROM (SELECT 1 FROM {table} WHERE {filter} LIMIT 1)"
        ))
        .fetch_one()
        .await
        .map_err(ch_error(format!("read the rows to remove from {table}")))
}

/// Looks that a delete of the rows of `table` that `filter` finds is made: the engine can say so when it is not
/// (`Error::NotDeleted`).
pub(super) async fn gone(store: &Store, table: &'static str, filter: &str) -> Result<(), Error> {
    if any(store, table, filter).await? {
        return Err(Error::NotDeleted { table });
    }
    Ok(())
}

/// The partition of `events` and `POINTERS` that holds a `created_at` (docs/spec/data.md#partitions), as SQL.
pub(super) const PARTITION: &str = "toUInt32(multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, \
                                    toYYYYMM(toDateTime(least(created_at, 4294967295)))))";

/// The partitions of the keys of the run `id`, for the rebuild jobs of the locators.
pub(super) async fn months(store: &Store, id: u64) -> Result<Vec<u32>, Error> {
    bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT DISTINCT {PARTITION} AS p FROM prune_keys WHERE run = ? ORDER BY p"
        ))
        .bind(id)
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions of the keys"))
}

/// The end: the run's rows of `prune_keys` go (docs/spec/data.md#prune-restart), under a proof of the lock.
pub(super) async fn forget(store: &Store, lock: &Lock, id: u64) -> Result<(), Error> {
    lock.prove().await?;
    store
        .clickhouse()
        .query("DELETE FROM prune_keys WHERE run = ?")
        .bind(id)
        .execute()
        .await
        .map_err(ch_error("delete the keys of the prune"))
}

#[cfg(test)]
mod tests {
    use super::{SET, Select, sets};
    use crate::calendar::Month;
    use crate::testkit::TempDb;

    // Property: the keys of a run are cut by their number and by nothing that a stranger chooses: 2.4 M events of one
    // second, written twice as by a run that goes on, make sets of 1 M, 1 M and 0.4 M keys, each key in one set and none
    // of another run. Source of truth: the keys written here.
    #[tokio::test]
    async fn no_set_is_as_large_as_a_month() {
        let db = TempDb::new().await;
        for (run, keys) in [(1, 2_400_000), (1, 2_400_000), (2, 10)] {
            let sql = format!(
                "INSERT INTO prune_keys (run, created_at, id) \
                 SELECT {run}, 1733011200, SHA256(toString(number)) FROM numbers({keys})"
            );
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let filters = sets(db.store(), 1).await.unwrap();
        // Each filter is `(created_at, id) IN (<the keys of the set>)`.
        let of_sets: Vec<&str> = filters
            .iter()
            .map(|filter| filter.split_once(" IN ").unwrap().1)
            .collect();
        let mut found = Vec::new();
        for set in &of_sets {
            let sql = format!("SELECT count() FROM {set}");
            found.push(
                db.clickhouse()
                    .query(&sql)
                    .fetch_one::<u64>()
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(found, [SET, SET, 400_000]);
        let all = of_sets.join(" UNION ALL ");
        let sql = format!("SELECT uniqExact(id) FROM ({all})");
        let keys: u64 = db.clickhouse().query(&sql).fetch_one().await.unwrap();
        assert_eq!(keys, 2_400_000);
    }

    // Property: the selection of a kind N of `--kinds` with `--before M` keeps the rows of N whose created_at is before
    // the first second of M. Source of truth: docs/spec/config.md#prune (the kind form with --before);
    // 2025-01-01T00:00:00Z = 1735689600 (`date -u -d 2025-01-01 +%s`).
    #[test]
    fn kind_before_a_month() {
        let m = Month::parse("2025-01").ok();
        assert_eq!(
            Select::Kind { kind: 4, before: m }.find(),
            "kind = 4 AND created_at < 1735689600"
        );
    }
}
