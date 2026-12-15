//! `migration_announce`: at most one row (`id = 1`), while `migrate` waits for the schema lock
//! (docs/spec/deploy.md#upgrade). Every role reads it at each governor tick.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announce {
    /// The name of the last migration to apply, e.g. `NNNN_relay_alias`.
    pub version: String,
    pub at: SystemTime,
}

/// Writes the row: a second write replaces it, so the table never holds two.
pub async fn write(c: &impl GenericClient, a: &Announce) -> Result<(), Error> {
    c.execute(
        "INSERT INTO migration_announce (id, version, at) VALUES (1, $1, $2) \
         ON CONFLICT (id) DO UPDATE SET version = EXCLUDED.version, at = EXCLUDED.at",
        &[&a.version, &a.at],
    )
    .await
    .map_err(pg_error("write the migration announce"))?;
    Ok(())
}

/// The row, or `None` when no migration waits.
pub async fn read(c: &impl GenericClient) -> Result<Option<Announce>, Error> {
    let at = "read the migration announce";
    let row = c
        .query_opt(
            "SELECT version, at FROM migration_announce WHERE id = 1",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| {
        Ok(Announce {
            version: get(&r, 0, at)?,
            at: get(&r, 1, at)?,
        })
    })
    .transpose()
}

/// Deletes the row. Returns whether there was one.
pub async fn delete(c: &impl GenericClient) -> Result<bool, Error> {
    let gone = c
        .execute("DELETE FROM migration_announce", &[])
        .await
        .map_err(pg_error("delete the migration announce"))?;
    Ok(gone > 0)
}
