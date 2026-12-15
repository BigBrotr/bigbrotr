//! `repeats`: the harm counters of each record partition (docs/spec/data.md#compaction). The writer adds the repeated
//! rows in the epoch transaction; maintain marks a prune and resets a compacted partition. When to compact is
//! maintain's rule, not this one.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Table {
        Events = "events",
        Sightings = "sightings",
        Transitions = "transitions",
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

/// The partition was compacted: `rows` back to 0 and `pruned_at` to NULL. Returns whether it had a row.
pub async fn reset(c: &impl GenericClient, tbl: Table, part: i32) -> Result<bool, Error> {
    let changed = c
        .execute(
            "UPDATE repeats SET rows = 0, pruned_at = NULL WHERE tbl = $1 AND part = $2",
            &[&tbl.as_str(), &part],
        )
        .await
        .map_err(pg_error("reset a compacted partition"))?;
    Ok(changed == 1)
}
