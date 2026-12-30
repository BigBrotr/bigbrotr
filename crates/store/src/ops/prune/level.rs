//! One kind of `prune --kinds <list> --to lean|meta [--before M]` (docs/spec/data.md#prune, "Order of `--to`"): step 2
//! inserts the poorer copy of each row of kind K above the target, with the same `ins`, one partition at a time; step 3
//! deletes the richer rows with a lightweight delete. `level` feeds the version of `events`, so `ALTER … UPDATE level`
//! is refused by the engine, and between the two steps the richer row wins by the version rule: a crash loses nothing.
//! The bodies stay, so collect is not paused.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{Copied, Lock, Month, Plan, Poorer, Stop, delete_marked, freed, room, window};
use crate::ops::{PER_PARTITION, bulk};
use crate::pg::rows::repeats::Table;
use crate::writer::{Rewrite, bodies_end};
use crate::{Error, Store, ch_error};

/// The most times that a run looks for richer rows after its delete: a collect that still stores the kind above the target
/// adds one at any time.
const ROUNDS: u8 = 5;

/// The `arg` of a `level` row: the kind list, the target level, and the month of `--before` as its partition value.
#[derive(Serialize, Deserialize)]
struct LevelArg {
    kinds: Vec<u16>,
    to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<u32>,
}

impl Rewrite {
    /// `{"kinds":[4],"to":"lean","before":202501}` (docs/spec/data.md#small-record).
    pub(super) fn arg(self) -> String {
        serde_json::to_string(&LevelArg {
            kinds: vec![self.kind],
            to: self.to.as_str().to_owned(),
            before: self.before.map(Month::value),
        })
        .unwrap_or_default()
    }

    pub(super) fn parse(arg: &str) -> Option<Rewrite> {
        let a: LevelArg = serde_json::from_str(arg).ok()?;
        let to = Poorer::named(&a.to)?;
        match a.kinds[..] {
            [kind] => Some(Rewrite {
                kind,
                to,
                before: a.before.map(Month::of_value),
            }),
            _ => None,
        }
    }

    pub(super) fn describe(self) -> String {
        let before = self
            .before
            .map_or(String::new(), |m| format!(" before {m}"));
        format!("level kind {} → {}{before}", self.kind, self.to.as_str())
    }
}

/// The rows of each partition that the rewrite changes: after the merge of each key (`FINAL`, one partition at a
/// time, as a key lives in one partition), the rows whose surviving version is richer than the target, and their
/// levels; with the space that the compaction frees, an estimate.
pub(super) async fn plan(store: &Store, rewrite: Rewrite) -> Result<Plan, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Found {
        p: u32,
        n: u64,
        levels: Vec<String>,
    }
    let found: Vec<Found> = bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT toUInt32(_partition_id) AS p, count() AS n, groupUniqArray(toString(level)) AS levels \
             FROM events FINAL WHERE {} GROUP BY p ORDER BY p {PER_PARTITION}",
            rewrite.rows(rewrite.richer())
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the rows to rewrite"))?;
    if found.is_empty() {
        return Ok(Plan {
            events: Some(0),
            ..Plan::default()
        });
    }
    let per_partition: Vec<(u32, u64)> = found.iter().map(|f| (f.p, f.n)).collect();
    let n: u64 = per_partition.iter().map(|(_, n)| n).sum();
    let levels = rewrite
        .richer()
        .iter()
        .filter(|l| found.iter().any(|f| f.levels.iter().any(|x| x == *l)))
        .map(|l| (*l).to_owned())
        .collect();
    Ok(Plan {
        form: Some(super::Form::Level(rewrite)),
        months: per_partition.iter().map(|(p, _)| *p).collect(),
        rows: n,
        bytes: freed(store, "events", rewrite.to.freed_columns(), &per_partition).await?,
        events: Some(n),
        levels,
        ..Plan::default()
    })
}

/// The partitions that hold rows that `filter` finds, oldest first.
async fn partitions(store: &Store, filter: &str) -> Result<Vec<u32>, Error> {
    bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT DISTINCT toUInt32(_partition_id) AS p FROM events WHERE {filter} ORDER BY p"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions to rewrite"))
}

/// Whether `events` holds a row that `filter` finds; it stops at the first.
async fn any(store: &Store, filter: &str) -> Result<bool, Error> {
    bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT count() > 0 FROM (SELECT 1 FROM events WHERE {filter} LIMIT 1)"
        ))
        .fetch_one()
        .await
        .map_err(ch_error("read the rows to rewrite"))
}

/// The partitions of the richer rows where `rows` (`Rewrite::uncopied` or `Rewrite::copied` of it) finds a row, smallest
/// first: what a step has left. A partition with nothing left needs no room.
async fn left(
    store: &Store,
    rewrite: Rewrite,
    rows: impl Fn(u32) -> String,
) -> Result<Vec<u32>, Error> {
    let richer = partitions(store, &rewrite.rows(rewrite.richer())).await?;
    let mut left = Vec::new();
    for p in room::smallest_first(store, "events", richer).await? {
        if any(store, &rows(p)).await? {
            left.push(p);
        }
    }
    Ok(left)
}

/// The next partition that the steps after `step` rewrite: of the copies (step 2), then of the deletes (step 3).
pub(super) async fn next(
    store: &Store,
    rewrite: Rewrite,
    step: u8,
    copied: &Copied,
) -> Result<Option<u32>, Error> {
    let uncopied = |p| rewrite.uncopied(&window(p), copied.has(p));
    if step < 2
        && let Some(&p) = left(store, rewrite, uncopied).await?.first()
    {
        return Ok(Some(p));
    }
    Ok(left(store, rewrite, |p| rewrite.copied(&window(p)))
        .await?
        .first()
        .copied())
}

/// Step 2: the poorer copy of each row above the target that has none yet, with its `ins`, one partition at a time,
/// smallest first, each under a check of its room and a proof of the lock: one `INSERT` writes into one partition,
/// below the engine's limit of partitions per insert. A step that runs again writes only the copies still missing, by
/// `copied`, so a run that stopped for room takes no room twice.
pub(super) async fn insert(
    store: &Store,
    lock: &Lock,
    rewrite: Rewrite,
    copied: &mut Copied,
) -> Result<(), Stop> {
    for p in left(store, rewrite, |p| {
        rewrite.uncopied(&window(p), copied.has(p))
    })
    .await?
    {
        room::check(store, "events", p, None).await?;
        lock.prove().await?;
        rewrite.copy(store, p, copied.has(p)).await?;
        copied.add(p);
    }
    Ok(())
}

/// Step 3: the richer rows, one partition at a time, smallest first, each under a check of its room. A richer row
/// goes only when its poorer copy is there, so a row that a writer adds after step 2 is never lost. Two things leave a
/// richer row, and it takes both steps again: a merge between the steps, which keeps the richer row and not its poorer
/// copy; and a copy of a cut block or epoch (docs/spec/flow.md#doubt) that began before the delete, which brings its
/// richer rows back at its end. One that begins later reads none, so those that run have ended first. Returns the rows
/// deleted.
pub(super) async fn delete(
    store: &Store,
    lock: &Lock,
    rewrite: Rewrite,
    bound: Duration,
) -> Result<u64, Stop> {
    let mut deleted = delete_copied(store, lock, rewrite).await?;
    let left = bodies_end(store, bound).await?;
    if left > 0 {
        return Err(Stop::Failed(Error::CollectNotStopped {
            detail: format!(
                "the inserts of an import or of collect, which can bring the richer rows back, did not end in {} s: \
                 {left} still run in ClickHouse",
                bound.as_secs()
            ),
            fix: "run the same prune again: it goes on where it stopped".to_owned(),
        }));
    }
    for _ in 0..ROUNDS {
        if !any(store, &rewrite.rows(rewrite.richer())).await? {
            break;
        }
        let since = store.disk().since();
        insert(store, lock, rewrite, &mut Copied::All).await?;
        store.disk().sync(since).await?;
        deleted += delete_copied(store, lock, rewrite).await?;
    }
    Ok(deleted)
}

async fn delete_copied(store: &Store, lock: &Lock, rewrite: Rewrite) -> Result<u64, Stop> {
    let mut deleted = 0;
    for p in left(store, rewrite, |p| rewrite.copied(&window(p))).await? {
        room::check(store, "events", p, None).await?;
        deleted += delete_marked(
            store,
            lock,
            Table::Events,
            &rewrite.copied(&window(p)),
            "id",
        )
        .await?;
    }
    Ok(deleted)
}

/// The partitions whose rows are at the target now, oldest first, for the rebuild job of `tags`.
pub(super) async fn months(store: &Store, rewrite: Rewrite) -> Result<Vec<u32>, Error> {
    partitions(store, &rewrite.rows(&[rewrite.to.as_str()])).await
}

#[cfg(test)]
mod tests {
    use crate::calendar::Month;
    use crate::ops::prune::{Poorer, window};
    use crate::writer::Rewrite;

    // Property: the window of a partition holds exactly its created_at: before 2020, from 2040, or the month, and the
    // rows of `--to meta` are those of the two richer levels. Source of truth: the partition expression of
    // docs/spec/data.md#events (1577836800 = 2020-01-01, 2208988800 = 2040-01-01, 1730419200 = 2024-11-01 and
    // 1733011200 = 2024-12-01, `date -u -d <day> +%s`) and docs/spec/data.md#levels.
    #[test]
    fn windows_and_levels() {
        assert_eq!(window(0), "created_at < 1577836800");
        assert_eq!(window(1), "created_at >= 2208988800");
        assert_eq!(
            window(202_411),
            "created_at >= 1730419200 AND created_at < 1733011200"
        );
        let meta = Rewrite {
            kind: 4,
            to: Poorer::Meta,
            before: Month::parse("2025-01").ok(),
        };
        assert_eq!(
            meta.rows(meta.richer()),
            "kind = 4 AND level IN ('full', 'lean') AND created_at < 1735689600"
        );
    }
}
