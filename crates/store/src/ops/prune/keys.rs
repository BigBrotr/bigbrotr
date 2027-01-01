//! One kind of `prune --kinds <list> [--before M]`, `--author <pubkey>` and `--id <ref>` (docs/spec/data.md#prune, "By
//! kind, by author, by id"): step 1 writes the keys of the events that the selection finds into
//! `prune_keys`; step 2 deletes their copies, step 3 the events, each with a lightweight
//! delete that names the rows by the keys; the end deletes those of step 2 again and then the run's keys.
//! Space returns when maintain compacts each marked partition.

use bigbrotr_core::{EventId, PubKey};
use serde::{Deserialize, Serialize};

use super::room::{Next, Writes};
use super::{Beside, COPIES, Form, Lock, Month, Plan, Run, Stop, delete_marked, freed, npub, room};
use crate::locator::{Incomplete, Locator, Look, short_key};
use crate::migrations::Target;
use crate::ops::bulk;
use crate::partition::only;
use crate::pg::rows::repeats::Table;
use crate::writer::doubt::in_one_go;
use crate::{Error, Store, ch_error};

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

    /// The rows of `events` that the selection finds. One id is read through `ids` (docs/spec/data.md#locators):
    /// its `(kind, created_at)` are the first columns of the key of `events`, where a read by `id` alone scans every
    /// row. The hex comes from the decoded bytes, so no text of the user reaches the SQL.
    pub(super) fn find(self) -> String {
        match self {
            Select::Kind { kind, before } => match before {
                Some(m) => format!("kind = {kind} AND created_at < {}", m.start_s()),
                None => format!("kind = {kind}"),
            },
            Select::Author(pubkey) => format!(
                "pk4 = unhex('{}') AND pubkey = unhex('{}')",
                hex::encode(&pubkey.0[..4]),
                hex::encode(pubkey.0)
            ),
            Select::Id(id) => {
                let (start, id) = (hex::encode(&id.0[..8]), hex::encode(id.0));
                format!(
                    "(kind, created_at) IN (SELECT kind, created_at FROM ids WHERE id8 = unhex('{start}')) \
                     AND id = unhex('{id}')"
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

/// The keys of the run `id` in the partition `p`, as a filter of `events` and of what points to
/// them.
pub(super) fn keys(id: u64, p: u32) -> String {
    format!(
        "(created_at, id) IN (SELECT created_at, id FROM prune_keys WHERE run = {id} AND {})",
        only(p)
    )
}

/// What the selection removes: its events and the rows that point to them per partition, each key once,
/// and an estimate of the space that the compaction of those partitions frees. `Err(PruneIndexIncomplete)` when `--id`
/// finds no event while `ids` is incomplete: it can be stored where the index does not reach it yet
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
                    "ids finds no stored event with this id, but it is incomplete now, so the event can be stored",
                    "bigbrotr rebuild ids, if no rebuild of it runs; then the same prune",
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
    let (table, key) = (COPIES.0.as_str(), COPIES.1);
    let copies: Vec<(u32, u64)> = ch
        .query(&format!(
            "SELECT toUInt32(_partition_id) AS p, uniqExact({key}) FROM {table} \
             WHERE (created_at, id) IN (SELECT created_at, id FROM events WHERE {find}) GROUP BY p"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("count the copies to remove"))?;
    let rows = n + copies.iter().map(|(_, n)| n).sum::<u64>();
    let bytes =
        freed(store, "events", &[], &events).await? + freed(store, table, &[], &copies).await?;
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

/// The look at `ids` before `select` is read through it; `None` for a selection that reads no locator.
async fn look(store: &Store, select: Select) -> Result<Option<Look>, Error> {
    match select {
        Select::Id(_) => store.look(Locator::Ids).await.map(Some),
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

/// Whether a run waits for `ids`: at step 0 the index finds no event of `--id`, and it can hide one.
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
/// `Err(IndexIncomplete)` when no key was written because `ids` can hide the event since the plan: with no key the
/// later steps remove nothing.
pub(super) async fn write(store: &Store, lock: &Lock, id: u64, select: Select) -> Result<(), Stop> {
    lock.prove().await?;
    let before = look(store, select).await?;
    let ch = bulk::limited(store.clickhouse());
    let keys = format!("SELECT {id}, {KEY} FROM events WHERE {}", select.find());
    in_one_go(ch.query(&format!("INSERT INTO prune_keys {COLUMNS} {keys}")))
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
    /// Of copies: the removal, under which they are kept for the counts.
    removal: Option<u64>,
}

impl Rows {
    /// The copies that `removal` takes.
    pub(super) fn of_copies(
        removal: u64,
        partitions: &[u32],
        filter: impl Fn(u32) -> String,
    ) -> Rows {
        Rows {
            removal: Some(removal),
            ..Rows::new(COPIES.0, COPIES.1, partitions, filter)
        }
    }

    pub(super) fn new(
        table: Table,
        key: &'static str,
        partitions: &[u32],
        filter: impl Fn(u32) -> String,
    ) -> Rows {
        let of = |&p: &u32| (p, format!("{} AND {}", only(p), filter(p)));
        Rows {
            table,
            key,
            partitions: partitions.iter().map(of).collect(),
            removal: None,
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

    /// What the delete of the rows of `filter` writes.
    async fn writes(&self, store: &Store, filter: &str) -> Result<Writes, Error> {
        if self.removal.is_none() {
            return Ok(Writes::Partition);
        }
        let table = self.table.as_str();
        let rows = bulk::limited(store.clickhouse())
            .query(&format!("SELECT count() FROM {table} WHERE {filter}"))
            .fetch_one()
            .await
            .map_err(ch_error(format!("count the rows of {table} to keep")))?;
        Ok(Writes::Both(rows))
    }

    /// Writes the copies of `filter` as they are into `removed_copies`, before they go: the next night takes them out of
    /// the counts. After a stop it writes the same rows again, and the table keeps one of each.
    async fn keep(&self, store: &Store, removal: u64, filter: &str) -> Result<(), Error> {
        bulk::limited(store.clickhouse())
            .query(&format!(
                "INSERT INTO removed_copies (removal, {key}, insert_day, noticed_at, kind) \
                 SELECT {removal}, {key}, insert_day, noticed_at, kind FROM {table} WHERE {filter}",
                key = self.key,
                table = self.table.as_str()
            ))
            .execute()
            .await
            .map_err(ch_error("keep the removed copies for the counts"))
    }

    /// Deletes the rows, one partition at a time, each under a check of its room (docs/spec/flow.md#disk): a lightweight
    /// delete frees its space only when maintain compacts the partition. Returns the rows removed, each key once.
    pub(super) async fn delete(&self, store: &Store, lock: &Lock) -> Result<u64, Stop> {
        let mut removed = 0;
        for (p, filter) in self.left(store).await? {
            let writes = self.writes(store, filter).await?;
            room::check(store, self.table.as_str(), p, writes).await?;
            if let Some(removal) = self.removal {
                self.keep(store, removal, filter).await?;
            }
            removed +=
                delete_marked(store, lock, self.table, filter, self.key, Beside::Nobody).await?;
        }
        Ok(removed)
    }
}

/// The first partition that the deletes after `step` still have a row in, with its table: `pointers` (step 2), `events`
/// (step 3), `pointers` again (the end); and what its delete writes.
pub(super) async fn first_left(
    store: &Store,
    step: u8,
    pointers: Rows,
    events: Rows,
) -> Result<Option<Next>, Error> {
    let (before, after) = match step {
        1 => (None, Some(events)),
        2 => (Some(events), None),
        _ => (None, None),
    };
    for rows in before.iter().chain([&pointers]).chain(&after) {
        if let Some((p, filter)) = rows.left(store).await?.first() {
            let writes = rows.writes(store, filter).await?;
            return Ok(Some((rows.table.as_str(), *p, writes)));
        }
    }
    Ok(None)
}

/// The rows of the keys that point to an event.
fn pointer_rows(id: u64, months: &[u32]) -> Rows {
    Rows::of_copies(id, months, |p| keys(id, p))
}

/// The events of the keys, by the key of `events`, so the engine reads only their granules.
fn event_rows(id: u64, months: &[u32]) -> Rows {
    Rows::new(Table::Events, "id", months, |p| {
        format!(
            "(kind, pk4, pubkey, created_at, id) IN \
             (SELECT kind, {}, pubkey, created_at, id FROM prune_keys WHERE run = {id} AND {})",
            short_key("pubkey", 4),
            only(p)
        )
    })
}

/// Step 2, and again at the end: the rows of the keys that point to an event. Returns the rows removed.
pub(super) async fn pointers(store: &Store, lock: &Lock, id: u64) -> Result<u64, Stop> {
    let months = months(store, id).await?;
    pointer_rows(id, &months).delete(store, lock).await
}

/// Step 3: the events of the keys. Returns the events removed, each id once.
pub(super) async fn events(store: &Store, lock: &Lock, id: u64) -> Result<u64, Stop> {
    let months = months(store, id).await?;
    event_rows(id, &months).delete(store, lock).await
}

/// The next partition that the steps after `step` delete from, with its table, in the order of the steps: the rows that
/// point to an event (step 2), the events (step 3), the first ones again (the end). Before step 1 no key is written, so
/// it is the smallest partition of the events that the selection finds, which holds more than the copies of its month.
pub(super) async fn next(
    store: &Store,
    id: u64,
    select: Select,
    step: u8,
) -> Result<Option<Next>, Error> {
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
        return Ok(first.first().map(|&p| ("events", p, Writes::Partition)));
    }
    let months = months(store, id).await?;
    let pointers = pointer_rows(id, &months);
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

/// The columns of `prune_keys`, and what a row of `events` gives those after `run`.
pub(crate) const COLUMNS: &str = "(run, part, kind, pubkey, created_at, id)";
pub(crate) const KEY: &str = "toUInt32(_partition_id), kind, pubkey, created_at, id";

/// The partitions of the keys of the run `id`, for the rebuild jobs of the locators.
pub(super) async fn months(store: &Store, id: u64) -> Result<Vec<u32>, Error> {
    bulk::limited(store.clickhouse())
        .query(
            "SELECT DISTINCT toUInt32(_partition_id) AS p FROM prune_keys WHERE run = ? ORDER BY p",
        )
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
    use super::Select;
    use crate::calendar::Month;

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
