//! `derived`: the checkpoint of each derived table (docs/spec/statistics.md#checkpoint). The jobs decide each value;
//! this keeps them.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{get as column, text_enum};
use crate::{Error, pg_error};

text_enum! {
    State {
        Ok = "ok",
        Rebuilding = "rebuilding",
        Failed = "failed",
    }
}

/// One row. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derived {
    pub tbl: String,
    /// The last insert day done.
    pub done_insert_day: i32,
    /// The rebuild number. The run of a whole table of the month end sees by it that a table that it reads was rebuilt
    /// between two of its chunks.
    pub epoch: i32,
    /// The insert day up to which rows are rolled up; of `by_arrival`, up to which they are gone.
    pub rolled: i32,
    pub state: State,
    pub updated: SystemTime,
}

impl Derived {
    /// The first row of `tbl`, with no day done and no rebuild.
    pub fn first(tbl: &str, state: State, updated: SystemTime) -> Derived {
        Derived {
            tbl: tbl.to_owned(),
            done_insert_day: 0,
            epoch: 0,
            rolled: 0,
            state,
            updated,
        }
    }
}

/// The row of `tbl`, or `None` before its first job.
pub async fn get(c: &impl GenericClient, tbl: &str) -> Result<Option<Derived>, Error> {
    let at = "read a derived checkpoint";
    let row = c
        .query_opt(
            "SELECT tbl, done_insert_day, epoch, rolled, state, updated FROM derived WHERE tbl = $1",
            &[&tbl],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        Ok(Derived {
            tbl: column(&r, 0, at)?,
            done_insert_day: column(&r, 1, at)?,
            epoch: column(&r, 2, at)?,
            rolled: column(&r, 3, at)?,
            state: column(&r, 4, at)?,
            updated: column(&r, 5, at)?,
        })
    })
    .transpose()
}

/// The names of the rows, in order.
pub(crate) async fn names(c: &impl GenericClient) -> Result<Vec<String>, Error> {
    let at = "read the names of the derived tables";
    c.query("SELECT tbl FROM derived ORDER BY tbl", &[])
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| super::get(r, 0, at))
        .collect()
}

/// Writes `d` as the row of its table: a new row, or every column of the row that has it. `since` keeps the time of the
/// first write whose state is not `ok`, until one is.
pub async fn put(c: &impl GenericClient, d: &Derived) -> Result<(), Error> {
    put_with(c, d, &[]).await
}

/// `put`, and in the same statement those of the job rows `done` that still run are done: a process that dies has written
/// both or none, so no rebuild that ended is made again.
pub async fn put_with(c: &impl GenericClient, d: &Derived, done: &[i64]) -> Result<(), Error> {
    c.execute(
        "WITH ended AS (UPDATE job SET state = 'done', ended = $6 WHERE id = ANY($7) AND state = 'running') \
         INSERT INTO derived AS d (tbl, done_insert_day, epoch, rolled, state, since, updated) \
         VALUES ($1, $2, $3, $4, $5, CASE WHEN $5 <> 'ok' THEN $6::timestamptz END, $6) \
         ON CONFLICT (tbl) DO UPDATE SET \
           since = CASE WHEN EXCLUDED.state <> 'ok' THEN coalesce(d.since, EXCLUDED.updated) END, done_insert_day = EXCLUDED.done_insert_day, \
           epoch = EXCLUDED.epoch, rolled = EXCLUDED.rolled, state = EXCLUDED.state, updated = EXCLUDED.updated",
        &[
            &d.tbl,
            &d.done_insert_day,
            &d.epoch,
            &d.rolled,
            &d.state.as_str(),
            &d.updated,
            &done,
        ],
    )
    .await
    .map_err(pg_error("put a derived checkpoint"))?;
    Ok(())
}
