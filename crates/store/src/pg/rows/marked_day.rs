//! `marked_day`: an insert day whose locator rows were skipped (a locator insert past its deadline, collect) or may
//! be lost (the repair after an unclean stop, maintain). maintain rebuilds the day; a read that misses while a mark is
//! open answers "index incomplete" (docs/spec/flow.md#epoch).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{get, text_enum};
use crate::{Error, pg_error};

text_enum! {
    /// The locators. `by_arrival` is never marked: it is written with the bodies.
    Locator {
        IdIndex = "id_index",
        Tags = "tags",
        ByTime = "by_time",
        ByAuthor = "by_author",
        ByArrival = "by_arrival",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub tbl: Locator,
    /// The insert day, days since 1970-01-01 UTC.
    pub ins: i32,
    pub since: SystemTime,
}

/// Marks the insert day `ins` of `tbl` at `since`. A day already marked keeps its first `since`: the rows are
/// missing from that time on. Returns whether the mark is new.
pub async fn mark(
    c: &impl GenericClient,
    tbl: Locator,
    ins: i32,
    since: SystemTime,
) -> Result<bool, Error> {
    let added = c
        .execute(
            "INSERT INTO marked_day (tbl, ins, since) VALUES ($1, $2, $3) ON CONFLICT (tbl, ins) DO NOTHING",
            &[&tbl.as_str(), &ins, &since],
        )
        .await
        .map_err(pg_error("mark an insert day"))?;
    Ok(added == 1)
}

/// The open marks, by table and day.
pub async fn list(c: &impl GenericClient) -> Result<Vec<Mark>, Error> {
    let at = "read the marked days";
    let rows = c
        .query(
            "SELECT tbl, ins, since FROM marked_day ORDER BY tbl, ins",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Mark {
                tbl: get(r, 0, at)?,
                ins: get(r, 1, at)?,
                since: get(r, 2, at)?,
            })
        })
        .collect()
}
