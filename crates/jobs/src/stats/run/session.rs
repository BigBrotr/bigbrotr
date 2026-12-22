//! The PostgreSQL session of a job (docs/spec/data.md#postgresql, "Job lock"): it holds the job locks, and each write
//! that rests on a lock goes through it. The client never connects again, so an answer on it proves that the session
//! has held its locks since it took them.

use std::time::SystemTime;

use bigbrotr_store::pg::rows::derived::{self, Derived};
use tokio_postgres::{Client, NoTls};

use super::{Job, failed, open};
use crate::Error;

pub struct Session {
    pub(crate) pg: Client,
}

impl Session {
    pub async fn open(job: Job<'_>) -> Result<Session, Error> {
        let (pg, connection) = tokio_postgres::connect(job.postgres_url, NoTls)
            .await
            .map_err(pg_failed("connect for a job lock"))?;
        // An end of the connection shows as the error of the next statement on the client.
        tokio::spawn(connection);
        Ok(Session { pg })
    }

    /// Takes the job lock `name` when it is free. It ends with the session, so a crash frees it.
    pub async fn try_lock(&self, name: &str) -> Result<bool, Error> {
        self.pg
            .query_one(
                "SELECT pg_try_advisory_lock(hashtext($1)::bigint)",
                &[&name],
            )
            .await
            .map(|row| row.get(0))
            .map_err(pg_failed(format!("take the job lock {name}")))
    }

    /// Frees the job lock `name`, and proves that this session held it to here.
    pub async fn unlock(&self, name: &str) -> Result<(), Error> {
        let at = || format!("free the job lock {name}");
        let held: bool = self
            .pg
            .query_one("SELECT pg_advisory_unlock(hashtext($1)::bigint)", &[&name])
            .await
            .map_err(pg_failed(at()))?
            .get(0);
        if held {
            Ok(())
        } else {
            Err(Error::LostLock {
                name: name.to_owned(),
            })
        }
    }

    /// Proves that the session still holds its locks.
    pub async fn prove(&self) -> Result<(), Error> {
        self.pg
            .execute("SELECT 1", &[])
            .await
            .map(|_| ())
            .map_err(pg_failed("prove the job lock"))
    }

    /// Queues the job `name` for maintain, unless it waits already.
    pub async fn queue(&self, name: &str) -> Result<(), Error> {
        self.pg
            .execute(
                "INSERT INTO job (name, state) SELECT $1, 'queued' \
                 WHERE NOT EXISTS (SELECT 1 FROM job WHERE name = $1 AND state = 'queued')",
                &[&name],
            )
            .await
            .map(|_| ())
            .map_err(pg_failed(format!("queue the job {name}")))
    }

    /// Writes `row` as the checkpoint of its table (docs/spec/statistics.md#checkpoint): first to ClickHouse, then to
    /// PostgreSQL, the authority, so a committed `done_ins` never points past rows that were lost. It waits for no
    /// go-ahead: no pause falls between the mark of a `sum` table and its checkpoint
    /// (docs/spec/statistics.md#sum-once).
    pub async fn checkpoint(&self, job: Job<'_>, row: &Derived) -> Result<(), Error> {
        const KIND: &str = "derived_state";
        let ms = row
            .updated
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let params = [
            ("tbl", row.tbl.as_str().into()),
            ("done_ins", row.done_ins.into()),
            ("epoch", row.epoch.into()),
            ("canon", row.canon.into()),
            ("canon_removed", row.canon_removed.into()),
            ("kept_months", row.kept_months.clone().into()),
            ("state", row.state.as_str().into()),
            ("updated", ms.into()),
        ];
        let sql = "INSERT INTO derived_state \
                   (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
                   SELECT {tbl:String}, {done_ins:UInt16}, {epoch:UInt32}, {canon:UInt32}, {canon_removed:UInt32}, \
                          {kept_months:Array(UInt32)}, {state:String}, fromUnixTimestamp64Milli({updated:Int64})";
        open(job.store, sql, &params, KIND)?
            .execute()
            .await
            .map_err(failed(KIND))?;
        Ok(derived::put(&self.pg, row).await?)
    }
}

pub(crate) fn pg_failed(at: impl Into<String>) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let at = at.into();
    move |source| Error::Store(bigbrotr_store::Error::Postgres { at, source })
}
