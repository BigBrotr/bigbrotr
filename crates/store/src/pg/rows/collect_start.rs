//! `collect_start`: the `rules_version` that stood when the running process of collect began: what it calls known it found
//! in the record since then. It is null from the first step of a start, which writes again what the process before left,
//! until the last one, before an event is judged.

use bigbrotr_core::clock;
use tokio_postgres::GenericClient;

use super::get;
use crate::{Error, pg_error};

pub(crate) async fn begins(c: &impl GenericClient) -> Result<(), Error> {
    write(c, "SELECT 1, $1::timestamptz, NULL::bigint").await
}

pub(crate) async fn is_ready(c: &impl GenericClient) -> Result<(), Error> {
    write(
        c,
        "SELECT 1, $1::timestamptz, version FROM rules_version WHERE id = 1",
    )
    .await
}

async fn write(c: &impl GenericClient, row: &str) -> Result<(), Error> {
    let sql = format!(
        "INSERT INTO collect_start (id, at, rules) {row} \
         ON CONFLICT (id) DO UPDATE SET at = excluded.at, rules = excluded.rules"
    );
    let done = c.execute(&sql, &[&clock::now()]).await;
    done.map(drop)
        .map_err(pg_error("write the start of collect"))
}

/// `None` while a start goes on, and before the first one.
pub(crate) async fn read(c: &impl GenericClient) -> Result<Option<i64>, Error> {
    let at = "read the start of collect";
    let sql = "SELECT max(rules) FROM collect_start";
    get(&c.query_one(sql, &[]).await.map_err(pg_error(at))?, 0, at)
}
