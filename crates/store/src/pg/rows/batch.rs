//! `batch`: one row per acknowledged epoch, the history of W. The epoch transaction writes it (`pg::commit_epoch`);
//! `status` reads the newest rows of collect (docs/spec/flow.md#status, docs/spec/data.md#postgresql).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use super::open_epoch::BodyWriter;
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

/// Writes the row of the acknowledged epoch `epoch` of `writer`, inside the transaction of its acknowledgement, and
/// returns the id of that transaction.
pub(crate) async fn add(
    c: &impl GenericClient,
    writer: BodyWriter,
    epoch: u64,
    w_ms: i64,
    ins: u16,
    rows: u64,
    chain_ms: u64,
) -> Result<String, Error> {
    c.query_one(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES ($1, $2, timestamptz 'epoch' + $3::bigint * interval '1 millisecond', $4, $5, $6) \
         RETURNING pg_current_xact_id()::text",
        &[
            &i64::try_from(epoch).unwrap_or(i64::MAX),
            &writer.to_string(),
            &w_ms,
            &i32::from(ins),
            &i64::try_from(rows).unwrap_or(i64::MAX),
            &i32::try_from(chain_ms).unwrap_or(i32::MAX),
        ],
    )
    .await
    .map(|r| r.get(0))
    .map_err(pg_error("write the batch row"))
}

/// The last acknowledged epoch of each insert day, of any writer, in the order of the days: (`ins`, `epoch`).
pub(crate) async fn last_of_days(c: &impl GenericClient) -> Result<Vec<(i32, i64)>, Error> {
    let at = "read the last epoch of each insert day";
    c.query(
        "SELECT ins, max(epoch) FROM batch GROUP BY ins ORDER BY ins",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok((get(r, 0, at)?, get(r, 1, at)?)))
    .collect()
}

/// The numbers of the epochs of `writer`: the acknowledged ones, and those that are still open.
pub(crate) async fn epochs_of(
    c: &impl GenericClient,
    writer: BodyWriter,
) -> Result<Vec<i64>, Error> {
    let at = "read the epochs of a writer";
    c.query(
        "SELECT epoch FROM batch WHERE writer = $1 UNION SELECT epoch FROM open_epoch WHERE writer = $1",
        &[&writer.to_string()],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| get(r, 0, at))
    .collect()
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
