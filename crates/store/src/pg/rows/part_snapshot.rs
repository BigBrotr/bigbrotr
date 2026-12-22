//! `part_snapshot`: the active parts of the record tables at maintain's last daily snapshot, which `doctor` checks
//! against the parts of the engine (docs/spec/data.md#postgresql).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

/// One active part, as `system.parts` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub tbl: String,
    pub partition: String,
    pub min_block: i64,
    pub max_block: i64,
    pub rows: i64,
}

/// Replaces every row with `parts`, all at `at`. One statement: a reader sees the old snapshot or the new one, never
/// a part of each, and a failure (two parts with one key) keeps the old one whole. Returns the rows written.
pub async fn replace(c: &impl GenericClient, at: SystemTime, parts: &[Part]) -> Result<u64, Error> {
    let tbl: Vec<&str> = parts.iter().map(|p| p.tbl.as_str()).collect();
    let partition: Vec<&str> = parts.iter().map(|p| p.partition.as_str()).collect();
    let min_block: Vec<i64> = parts.iter().map(|p| p.min_block).collect();
    let max_block: Vec<i64> = parts.iter().map(|p| p.max_block).collect();
    let rows: Vec<i64> = parts.iter().map(|p| p.rows).collect();
    // The count reads every deleted row, so the DELETE ends before the first INSERT: a part that keeps its key
    // replaces its old row.
    c.execute(
        "WITH gone AS (DELETE FROM part_snapshot RETURNING 1), done AS (SELECT count(*) FROM gone) \
         INSERT INTO part_snapshot (tbl, partition, min_block, max_block, rows, at) \
         SELECT p.*, $6 FROM unnest($1::text[], $2::text[], $3::bigint[], $4::bigint[], $5::bigint[]) AS p, done",
        &[&tbl, &partition, &min_block, &max_block, &rows, &at],
    )
    .await
    .map_err(pg_error("replace the part snapshot"))
}

/// One part of the snapshot, with the time of the snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapped {
    pub part: Part,
    /// Unix milliseconds.
    pub at_ms: i64,
    /// The same time as `YYYY-MM-DDTHH:MM:SSZ`.
    pub at_utc: String,
}

/// Every row, the newest snapshot last.
pub async fn list(c: &impl GenericClient) -> Result<Vec<Snapped>, Error> {
    let at = "read the part snapshot";
    c.query(
        "SELECT tbl, partition, min_block, max_block, rows, (extract(epoch FROM at) * 1000)::bigint, \
           to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
         FROM part_snapshot ORDER BY at",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Snapped {
            part: Part {
                tbl: get(r, 0, at)?,
                partition: get(r, 1, at)?,
                min_block: get(r, 2, at)?,
                max_block: get(r, 3, at)?,
                rows: get(r, 4, at)?,
            },
            at_ms: get(r, 5, at)?,
            at_utc: get(r, 6, at)?,
        })
    })
    .collect()
}
