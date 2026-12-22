//! The parts of the record tables: the parts that the engine set aside, and the block ranges of maintain's daily
//! `part_snapshot` that no active part holds (docs/spec/cli.md#doctor, docs/spec/data.md#unclean-stop).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Error, Store, ch_error, pg_error};

/// The check of `part_snapshot` against the active parts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Parts {
    /// The time of maintain's last daily snapshot, RFC 3339.
    pub snapshot_at: String,
    /// Block ranges of the snapshot that lie in no active part of their partition, and whose partition no `prune`
    /// dropped since the snapshot: a part lost in a move or a restore.
    pub uncovered: u64,
}

/// The broken or unexpected parts of the record tables in `system.detached_parts`: parts that the engine found
/// damaged and set aside (`broken`, `broken-on-start`, `unexpected`, ...). A part that a user detached has no reason,
/// and a part of a derived table is rebuilt from the record, so neither counts. The record tables are those on the
/// storage policy `record`. `doctor` prints the count as `detached_parts`, and maintain's `RecordPartBroken` fires on
/// it (docs/spec/flow.md#alerts). It needs `SELECT` on `system.detached_parts`: a user without it gets the engine's
/// `ACCESS_DENIED`, never 0.
pub async fn broken_parts(store: &Store) -> Result<u64, Error> {
    store
        .clickhouse()
        .query(
            "SELECT count() FROM system.detached_parts WHERE database = currentDatabase() \
             AND (startsWith(reason, 'broken') OR startsWith(reason, 'unexpected')) \
             AND table IN (SELECT name FROM system.tables \
               WHERE database = currentDatabase() AND storage_policy = 'record')",
        )
        .fetch_one()
        .await
        .map_err(ch_error("read the detached parts"))
}

/// One row of `part_snapshot`.
struct Snapped {
    tbl: String,
    partition: String,
    min_block: i64,
    max_block: i64,
    at_ms: i64,
}

#[derive(clickhouse::Row, Deserialize)]
struct Active {
    table: String,
    partition_id: String,
    min_block_number: i64,
    max_block_number: i64,
}

/// A partition that a drop of `prune_log` (`months`, `provenance`) names, with the time of its last version.
#[derive(clickhouse::Row, Deserialize)]
struct Dropped {
    tbl: String,
    month: u32,
    updated_ms: i64,
}

/// `None` with no snapshot. Each range of the snapshot must lie inside one active part of the same table and
/// partition: a merge only joins ranges and a mutation keeps the range, so a part never leaves its range uncovered.
pub(super) async fn snapshot(store: &Store) -> Result<Option<Parts>, Error> {
    let rows = store
        .postgres()
        .query(
            "SELECT tbl, partition, min_block, max_block, (extract(epoch FROM at) * 1000)::bigint, \
               to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
             FROM part_snapshot ORDER BY at",
            &[],
        )
        .await
        .map_err(pg_error("read the part snapshot"))?;
    let Some(last) = rows.last() else {
        return Ok(None);
    };
    let snapshot_at: String = last.get(5);
    let snapped: Vec<Snapped> = rows
        .iter()
        .map(|r| Snapped {
            tbl: r.get(0),
            partition: r.get(1),
            min_block: r.get(2),
            max_block: r.get(3),
            at_ms: r.get(4),
        })
        .collect();
    let mut tables: Vec<&str> = snapped.iter().map(|s| s.tbl.as_str()).collect();
    tables.sort_unstable();
    tables.dedup();
    let ch = store.clickhouse();
    let active: Vec<Active> = ch
        .query(
            "SELECT table, partition_id, min_block_number, max_block_number FROM system.parts \
             WHERE active AND database = currentDatabase() AND has(?, table)",
        )
        .bind(&tables)
        .fetch_all()
        .await
        .map_err(ch_error("read the active parts"))?;
    // After the parts: a prune writes its row before it drops a partition, so a partition gone from the read above
    // has its row in this one.
    let dropped: Vec<Dropped> = ch
        .query(
            "SELECT tbl, month, toUnixTimestamp64Milli(updated) AS updated_ms FROM prune_log FINAL \
             ARRAY JOIN tables AS tbl ARRAY JOIN JSONExtract(arg, 'Array(UInt32)') AS month \
             WHERE what IN ('months', 'provenance')",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the dropped partitions"))?;
    let uncovered = snapped
        .iter()
        .filter(|s| {
            let covered = active.iter().any(|a| {
                a.table == s.tbl
                    && a.partition_id == s.partition
                    && a.min_block_number <= s.min_block
                    && a.max_block_number >= s.max_block
            });
            let pruned = s.partition.parse::<u32>().is_ok_and(|month| {
                dropped
                    .iter()
                    .any(|d| d.tbl == s.tbl && d.month == month && d.updated_ms >= s.at_ms)
            });
            !covered && !pruned
        })
        .count();
    Ok(Some(Parts {
        snapshot_at,
        uncovered: u64::try_from(uncovered).unwrap_or(u64::MAX),
    }))
}
