//! `repeats`: the rows of each record partition that repeat a stored key. The writer adds them in the epoch transaction;
//! maintain takes off what it read when it has compacted the partition. When to compact is its rule, not this one.

use tokio_postgres::GenericClient;

use super::{get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    Table {
        Events = "events",
        CopyChanges = "copy_changes",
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

/// The counters of one partition, as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repeats {
    pub table: Table,
    pub part: i32,
    pub rows: i64,
}

pub async fn list(c: &impl GenericClient) -> Result<Vec<Repeats>, Error> {
    let at = "read the harm counters";
    c.query(
        "SELECT tbl, part, rows FROM repeats ORDER BY tbl, part",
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
        })
    })
    .collect()
}

/// The partition was compacted: its counter loses `rows`, what was read before the rewrite. The writer adds rows at any
/// time; what came during the rewrite stays, because its rows can be in parts that the rewrite did not take.
pub async fn reset(c: &impl GenericClient, tbl: Table, part: i32, rows: i64) -> Result<(), Error> {
    c.execute(
        "UPDATE repeats SET rows = greatest(rows - $3, 0) WHERE tbl = $1 AND part = $2",
        &[&tbl.as_str(), &part, &rows],
    )
    .await
    .map_err(pg_error("reset the counters of a compacted partition"))?;
    Ok(())
}
