//! `installation`: the one row with the id of this record (docs/spec/data.md#postgresql). A backup target names the
//! installation that writes to it by this id (docs/spec/deploy.md#target-owner): random, no secret, and nothing in it
//! says whose installation it is.

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

/// The id, a UUID in lower case.
pub async fn id(c: &impl GenericClient) -> Result<String, Error> {
    let at = "read the id of the installation";
    let row = c
        .query_one("SELECT id::text FROM installation WHERE one", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Gives the record a new id: a restored record is not the one that wrote the backup, which can still run.
pub async fn renew(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "INSERT INTO installation (one) VALUES (true) \
         ON CONFLICT (one) DO UPDATE SET id = gen_random_uuid()",
        &[],
    )
    .await
    .map(drop)
    .map_err(pg_error("write a new id of the installation"))
}
