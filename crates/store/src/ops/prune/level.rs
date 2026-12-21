//! `prune --kind K --to lean|meta [--before M]` (docs/spec/data.md#prune, "Order of `--to`"): step 2 inserts the
//! poorer copy of each row of kind K above the target, with the same `ins`, one partition at a time; step 3 deletes
//! the richer rows with a lightweight delete. `level` feeds the version of `events`, so `ALTER … UPDATE level` is
//! refused by the engine, and between the two steps the richer row wins by the version rule: a crash loses nothing.
//! The bodies stay, so collect is not paused.

use serde::{Deserialize, Serialize};

use super::{Lock, Month, Plan, Poorer, delete_marked, freed};
use crate::ops::PER_PARTITION;
use crate::{Error, Store, ch_error};

/// The rows of a kind above a level, and the level they are written at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rewrite {
    pub(crate) kind: u16,
    pub(crate) to: Poorer,
    /// Only the rows whose `created_at` is before this month.
    pub(crate) before: Option<Month>,
}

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
        let to = match a.to.as_str() {
            "lean" => Poorer::Lean,
            "meta" => Poorer::Meta,
            _ => return None,
        };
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

    /// The levels richer than the target, richest first.
    fn richer(self) -> &'static [&'static str] {
        match self.to {
            Poorer::Lean => &["full"],
            Poorer::Meta => &["full", "lean"],
        }
    }

    /// The rows of the kind at `levels`, before the month of `--before`.
    fn rows(self, levels: &[&str]) -> String {
        let levels: Vec<String> = levels.iter().map(|l| format!("'{l}'")).collect();
        let before = self.before.map_or(String::new(), |m| {
            format!(" AND created_at < {}", m.start_s())
        });
        format!(
            "kind = {} AND level IN ({}){before}",
            self.kind,
            levels.join(", ")
        )
    }

    /// The columns that the poorer copy writes in place of the stored ones (docs/spec/data.md#levels): `lean` has no
    /// content, `meta` no content and no tags, and a signature of zeros.
    fn poorer_columns(self) -> &'static str {
        match self.to {
            Poorer::Lean => "sig, tags, ''",
            Poorer::Meta => "toFixedString('', 64), CAST([] AS Array(Array(String))), ''",
        }
    }

    /// The columns that the compaction frees.
    fn freed_columns(self) -> &'static [&'static str] {
        match self.to {
            Poorer::Lean => &["content"],
            Poorer::Meta => &["content", "tags", "sig"],
        }
    }
}

/// The `created_at` of the partition `p`: before 2020, from 2040, or one month (docs/spec/data.md#partitions).
fn window(p: u32) -> String {
    match p {
        0 => "created_at < 1577836800".to_owned(),
        1 => "created_at >= 2208988800".to_owned(),
        _ => {
            let m = Month::of_value(p);
            format!(
                "created_at >= {} AND created_at < {}",
                m.start_s(),
                m.next().start_s()
            )
        }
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
    let found: Vec<Found> = store
        .clickhouse()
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
        bytes: freed(store, "events", rewrite.freed_columns(), &per_partition).await?,
        events: Some(n),
        levels,
        ..Plan::default()
    })
}

/// The partitions that hold rows of the kind at `levels`, smallest on disk first (docs/spec/data.md#prune, "Rewrites
/// under a full disk"): each rewrite takes room until maintain compacts it, so the most partitions fit first.
async fn partitions(store: &Store, rewrite: Rewrite, levels: &[&str]) -> Result<Vec<u32>, Error> {
    store
        .clickhouse()
        .query(&format!(
            "SELECT k.p FROM (SELECT DISTINCT toUInt32(_partition_id) AS p FROM events WHERE {}) AS k \
             LEFT JOIN (SELECT toUInt32(partition_id) AS p, sum(bytes_on_disk) AS b FROM system.parts \
                        WHERE active AND database = currentDatabase() AND table = 'events' GROUP BY p) AS s \
             USING p ORDER BY s.b, k.p",
            rewrite.rows(levels)
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the partitions to rewrite"))
}

/// Step 2: the poorer copy of each row above the target, with its `ins`, one partition at a time under a proof of
/// the lock: one `INSERT` writes into one partition, below the engine's limit of partitions per insert. A step that
/// runs again writes the same rows, which merge into one.
pub(super) async fn insert(store: &Store, lock: &Lock, rewrite: Rewrite) -> Result<(), Error> {
    let ch = store.clickhouse();
    for p in partitions(store, rewrite, rewrite.richer()).await? {
        lock.prove().await?;
        ch.query(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT kind, pubkey, created_at, id, {}, content_len, '{}', ins FROM events FINAL \
             WHERE {} AND {} {PER_PARTITION}",
            rewrite.poorer_columns(),
            rewrite.to.as_str(),
            window(p),
            rewrite.rows(rewrite.richer())
        ))
        .execute()
        .await
        .map_err(ch_error(format!(
            "write the {} rows of kind {}",
            rewrite.to.as_str(),
            rewrite.kind
        )))?;
    }
    Ok(())
}

/// Step 3: the richer rows, one partition at a time. A richer row goes only when its poorer copy is there, so a row
/// that a writer adds after step 2 is never lost. Returns the rows deleted, each id once.
pub(super) async fn delete(store: &Store, lock: &Lock, rewrite: Rewrite) -> Result<u64, Error> {
    let mut deleted = 0;
    for p in partitions(store, rewrite, rewrite.richer()).await? {
        let filter = format!(
            "{} AND {} AND (created_at, id) IN (SELECT created_at, id FROM events WHERE {} AND {})",
            window(p),
            rewrite.rows(rewrite.richer()),
            window(p),
            rewrite.rows(&[rewrite.to.as_str()])
        );
        deleted += delete_marked(store, lock, "events", &filter, "id").await?;
    }
    Ok(deleted)
}

/// The partitions whose rows are at the target now, oldest first, for the rebuild job of `tags`.
pub(super) async fn months(store: &Store, rewrite: Rewrite) -> Result<Vec<u32>, Error> {
    let mut months = partitions(store, rewrite, &[rewrite.to.as_str()]).await?;
    months.sort_unstable();
    Ok(months)
}

#[cfg(test)]
mod tests {
    use super::{Rewrite, window};
    use crate::calendar::Month;
    use crate::ops::prune::Poorer;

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
