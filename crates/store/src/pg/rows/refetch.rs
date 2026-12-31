//! `refetch`: the stored ids that a refetch asks again for a richer body, one row an id (docs/spec/collect.md#refetch).
//! The job of the kind writes them page by page (docs/spec/cli.md#refetch), collect asks the relays of each and deletes
//! the row once an acknowledged epoch holds the body, or once the id had its attempts.

use tokio_postgres::GenericClient;
use tokio_postgres::types::ToSql;

use super::get;
use crate::pg::Again;
use crate::{Error, Store, pg_error};

/// The answers without it after which an id leaves, shared by its relays (docs/spec/collect.md#refetch).
pub const ATTEMPTS: u8 = 3;

/// One row: the relays that can hold the id, the one to ask first at the front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: [u8; 32],
    pub relays: Vec<i32>,
}

/// Adds the rows of the job `job`. Returns the rows added.
pub async fn insert(c: &impl GenericClient, job: i64, rows: &[Row]) -> Result<u64, Error> {
    // One statement takes no list of lists of different lengths: each relay goes beside its id.
    let (ids, relays): (Vec<&[u8]>, Vec<i32>) = rows
        .iter()
        .flat_map(|r| r.relays.iter().map(|relay| (&r.id[..], *relay)))
        .unzip();
    c.execute(
        "INSERT INTO refetch (job, id, relays) \
         SELECT $1, id, array_agg(relay ORDER BY n) \
         FROM unnest($2::bytea[], $3::integer[]) WITH ORDINALITY AS u(id, relay, n) GROUP BY id",
        &[&job, &ids, &relays],
    )
    .await
    .map_err(pg_error("insert the rows of a refetch"))
}

/// Deletes every row of the job `job`. Returns the rows deleted.
pub async fn delete_job(c: &impl GenericClient, job: i64) -> Result<u64, Error> {
    delete_of(c, "job = $1", &job).await
}

/// Deletes the rows of `ids`. Returns the rows deleted.
pub async fn delete(c: &impl GenericClient, ids: &[&[u8]]) -> Result<u64, Error> {
    delete_of(c, "id = ANY($1)", &ids).await
}

/// Deletes the rows that `of` names. It locks them in key order: two statements at once on the same rows end in no
/// deadlock.
async fn delete_of(
    c: &impl GenericClient,
    of: &str,
    param: &(dyn ToSql + Sync),
) -> Result<u64, Error> {
    let sql = format!(
        "DELETE FROM refetch r USING (SELECT job, id FROM refetch WHERE {of} ORDER BY job, id FOR UPDATE) AS d \
         WHERE r.job = d.job AND r.id = d.id"
    );
    c.execute(&sql, &[param])
        .await
        .map_err(pg_error("delete rows of a refetch"))
}

/// The rows of the job `job`.
pub async fn count_job(c: &impl GenericClient, job: i64) -> Result<i64, Error> {
    let at = "count the rows of a refetch";
    let row = c
        .query_one("SELECT count(*) FROM refetch WHERE job = $1", &[&job])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// `count_job` on the connection of the store: `status` says how many events of the job are done.
pub async fn left(store: &Store, job: i64) -> Result<u64, Error> {
    let read = async |pg: &tokio_postgres::Client| count_job(pg, job).await;
    let rows = store.postgres_run(Again::Always, read).await?;
    Ok(u64::try_from(rows).unwrap_or(0))
}

/// The rows of every job: few, as each job bounds its own (docs/spec/collect.md#refetch).
pub async fn count(c: &impl GenericClient) -> Result<i64, Error> {
    let at = "count the rows of the refetches";
    let row = c
        .query_one("SELECT count(*) FROM refetch", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Every row, the oldest job first, then by id. A row whose id is not 32 bytes, which no door writes, is left out.
pub async fn read(c: &impl GenericClient) -> Result<Vec<Row>, Error> {
    let at = "read the rows of the refetches";
    let rows = c
        .query("SELECT id, relays FROM refetch ORDER BY job, id", &[])
        .await
        .map_err(pg_error(at))?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: Vec<u8> = get(r, 0, at)?;
        if let Ok(id) = <[u8; 32]>::try_from(id) {
            let relays = get(r, 1, at)?;
            out.push(Row { id, relays });
        }
    }
    Ok(out)
}
