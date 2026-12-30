//! `repeats`: the harm counters of each record partition (docs/spec/data.md#compaction). The writer adds the repeated
//! rows in the epoch transaction; maintain marks a prune, and takes off what it read when it has compacted the
//! partition. When to compact is maintain's rule, not this one.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    Table {
        Events = "events",
        Sightings = "sightings",
        Transitions = "transitions",
        Samples = "samples",
    }
}

/// Adds `rows` repeated rows to the partition `part` of `tbl` (YYYYMM, 0 or 1). Inside the epoch transaction the add
/// commits with the epoch or not at all. Two adds at once both count: the second waits on the row lock of the first.
/// A sum past `bigint` fails, and leaves the row as it was.
pub async fn add(c: &impl GenericClient, tbl: Table, part: i32, rows: u64) -> Result<(), Error> {
    // u64 has no PostgreSQL type: the text cast refuses a value past bigint, as the sum does.
    c.execute(
        "INSERT INTO repeats AS r (tbl, part, rows) VALUES ($1, $2, $3::text::bigint) \
         ON CONFLICT (tbl, part) DO UPDATE SET rows = r.rows + EXCLUDED.rows",
        &[&tbl.as_str(), &part, &rows.to_string()],
    )
    .await
    .map_err(pg_error("add repeated rows"))?;
    Ok(())
}

/// Records a prune with lightweight deletes on the partition at `at`.
pub async fn mark_pruned(
    c: &impl GenericClient,
    tbl: Table,
    part: i32,
    at: SystemTime,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO repeats (tbl, part, pruned_at) VALUES ($1, $2, $3) \
         ON CONFLICT (tbl, part) DO UPDATE SET pruned_at = EXCLUDED.pruned_at",
        &[&tbl.as_str(), &part, &at],
    )
    .await
    .map_err(pg_error("mark a pruned partition"))?;
    Ok(())
}

/// The counters of one partition, as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repeats {
    pub table: Table,
    pub part: i32,
    pub rows: i64,
    pub pruned_at: Option<SystemTime>,
    /// The end of the last compaction; `None` before the first.
    pub compacted_at: Option<SystemTime>,
}

pub async fn list(c: &impl GenericClient) -> Result<Vec<Repeats>, Error> {
    let at = "read the harm counters";
    c.query(
        "SELECT tbl, part, rows, pruned_at, compacted_at FROM repeats ORDER BY tbl, part",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        Ok(Repeats {
            table: get(r, 0, at)?,
            part: get(r, 1, at)?,
            rows: get(r, 2, at)?,
            pruned_at: get(r, 3, at)?,
            compacted_at: get(r, 4, at)?,
        })
    })
    .collect()
}

/// The partition was compacted at `at`: its counters lose `rows` and `pruned_at`, what was read before the rewrite, in
/// one statement. The writer adds rows in its epoch transaction and a prune marks a partition at any time; what came
/// during the rewrite stays, because its rows can be in parts that the rewrite did not take. A partition that had no
/// counter gets a row too: the next backup starts a new base for it by `compacted_at`.
pub async fn reset(
    c: &impl GenericClient,
    tbl: Table,
    part: i32,
    rows: i64,
    pruned_at: Option<SystemTime>,
    at: SystemTime,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO repeats AS r (tbl, part, compacted_at) VALUES ($1, $2, $5) \
         ON CONFLICT (tbl, part) DO UPDATE SET rows = greatest(r.rows - $3, 0), \
           pruned_at = CASE WHEN r.pruned_at IS NOT DISTINCT FROM $4 THEN NULL ELSE r.pruned_at END, \
           compacted_at = EXCLUDED.compacted_at",
        &[&tbl.as_str(), &part, &rows, &pruned_at, &at],
    )
    .await
    .map_err(pg_error("reset the counters of a compacted partition"))?;
    Ok(())
}
