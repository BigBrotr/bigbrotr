//! `collect_stop`: the one row with the clean-stop mark of collect that the day closure reads
//! (docs/spec/statistics.md#clean-stop, docs/spec/data.md#postgresql). The first take of the collect lock by each writer
//! clears it; the chain of collect sets it when it ends normally.

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

/// Writes `clean`. A table with no row is an error: no writer may take the lock, or end, with a mark it did not write.
pub async fn write(c: &impl GenericClient, clean: bool) -> Result<(), Error> {
    let at = if clean {
        "set the clean-stop mark"
    } else {
        "clear the clean-stop mark"
    };
    c.query_one(
        "UPDATE collect_stop SET clean = $1 WHERE id = 1 RETURNING clean",
        &[&clean],
    )
    .await
    .map(drop)
    .map_err(pg_error(at))
}

/// The mark now; a table with no row is an error, as for `write`.
pub async fn read(c: &impl GenericClient) -> Result<bool, Error> {
    let at = "read the clean-stop mark";
    let row = c
        .query_one("SELECT clean FROM collect_stop WHERE id = 1", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}
