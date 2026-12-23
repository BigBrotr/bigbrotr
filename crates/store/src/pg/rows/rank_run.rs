//! `rank_run`: the numbers of the ranking computations, `rank_runs.run` (docs/spec/statistics.md#rank).

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

/// The number of a new computation, larger than every one before it. No other call gets it, also when the transaction
/// of `c` rolls back.
pub async fn next(c: &impl GenericClient) -> Result<u32, Error> {
    let at = "take the number of a rank run";
    // oid is the unsigned 32-bit type of PostgreSQL: a number that `rank_runs.run` cannot hold is an error there
    let row = c
        .query_one("SELECT nextval('rank_run')::oid", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}
