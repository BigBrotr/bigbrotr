//! `statement_wait`: the roles that wait for ClickHouse to take a statement (docs/spec/data.md#postgresql). Each writes
//! its row at each 10 s of the wait and never deletes it: a row that is not new is of a wait that is over.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::coordination::Coordination;
use crate::governor::ROW_FRESH;
use crate::pg::Again;
use crate::{Error, pg_error};

/// A role, and since when the oldest of its refused statements waits.
pub type Waits = Vec<(String, SystemTime)>;

async fn upsert(
    c: &impl GenericClient,
    role: &str,
    since: SystemTime,
    at: SystemTime,
) -> Result<(), Error> {
    c.execute(
        "INSERT INTO statement_wait (role, since, at) VALUES ($1, $2, $3) \
         ON CONFLICT (role) DO UPDATE SET since = EXCLUDED.since, at = EXCLUDED.at",
        &[&role, &since, &at],
    )
    .await
    .map_err(pg_error("write the wait of a role"))?;
    Ok(())
}

async fn list(c: &impl GenericClient, now: SystemTime) -> Result<Waits, Error> {
    let at = "read the waits of the roles";
    let from = now.checked_sub(ROW_FRESH).unwrap_or(SystemTime::UNIX_EPOCH);
    c.query(
        "SELECT role, since FROM statement_wait WHERE at >= $1 ORDER BY since, role",
        &[&from],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok((get(r, 0, at)?, get(r, 1, at)?)))
    .collect()
}

impl Coordination {
    /// `role` waits at `at` for ClickHouse to take a statement, since `since`.
    pub async fn waits_for_clickhouse(
        &self,
        role: &str,
        since: SystemTime,
        at: SystemTime,
    ) -> Result<(), Error> {
        self.run(Again::Always, |c| async move {
            let written = upsert(&c, role, since, at).await;
            (c, written)
        })
        .await
    }

    /// The roles that wait at `now`, the longest wait first.
    pub async fn statement_waits(&self, now: SystemTime) -> Result<Waits, Error> {
        self.run(Again::Always, |c| async move {
            let waits = list(&c, now).await;
            (c, waits)
        })
        .await
    }
}
