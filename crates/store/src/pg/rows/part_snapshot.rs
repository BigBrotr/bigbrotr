//! `part_snapshot`: the active parts of the record tables at maintain's last daily snapshot, which `doctor` checks
//! against the parts of the engine (docs/spec/data.md#postgresql).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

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
