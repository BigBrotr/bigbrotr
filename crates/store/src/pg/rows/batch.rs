//! `batch`: one row per acknowledged epoch, the history of W. The epoch transaction writes it (`pg::commit_epoch`);
//! `status` reads the newest rows of collect (docs/spec/flow.md#status, docs/spec/data.md#postgresql).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

/// One row, without its writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub epoch: i64,
    /// Every row of the writer received up to this time is written.
    pub w: SystemTime,
    /// The insert day of the rows of the epoch, days since 1970-01-01 UTC.
    pub ins: i32,
    pub rows: i64,
    pub chain_ms: i32,
}

/// The `n` rows of `writer` with the highest epochs, the highest first. The first epoch after a restart can have a
/// lower `w` than the one before it (`pg::w_ms`), so the order is by epoch, never by `w`.
pub async fn newest(c: &impl GenericClient, writer: &str, n: u32) -> Result<Vec<Batch>, Error> {
    let at = "read the newest batch rows";
    let rows = c
        .query(
            "SELECT epoch, w, ins, rows, chain_ms FROM batch WHERE writer = $1 ORDER BY epoch DESC LIMIT $2",
            &[&writer, &i64::from(n)],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Batch {
                epoch: get(r, 0, at)?,
                w: get(r, 1, at)?,
                ins: get(r, 2, at)?,
                rows: get(r, 3, at)?,
                chain_ms: get(r, 4, at)?,
            })
        })
        .collect()
}
