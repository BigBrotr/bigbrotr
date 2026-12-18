//! `collect_fence`: the one row with the token that a writer of collect compares when it takes its lock again
//! (docs/spec/collect.md#collect-fence). The first take of the lock by each writer and each prune that removes events
//! write a new token; a later take of the same writer reads it.

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

/// Writes a new random token and returns it. A table with no row is an error: no writer may hold the lock without a
/// fence, and no prune may take a fence as replaced.
pub async fn replace(c: &impl GenericClient) -> Result<String, Error> {
    one(
        c,
        "UPDATE collect_fence SET token = gen_random_uuid() WHERE id = 1 RETURNING token::text",
        "replace the collect fence token",
    )
    .await
}

/// The token now; a table with no row is an error, as for `replace`.
pub async fn read(c: &impl GenericClient) -> Result<String, Error> {
    one(
        c,
        "SELECT token::text FROM collect_fence WHERE id = 1",
        "read the collect fence token",
    )
    .await
}

async fn one(c: &impl GenericClient, sql: &str, at: &str) -> Result<String, Error> {
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    get(&row, 0, at)
}
