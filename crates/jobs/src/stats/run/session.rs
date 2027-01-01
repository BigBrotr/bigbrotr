//! The PostgreSQL session of a job (docs/spec/data.md#postgresql, "Job lock"): it holds the job locks, and each write
//! that rests on a lock goes through it. The client never connects again, so an answer on it proves that the session
//! has held its locks since it took them.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use bigbrotr_core::{clock, unix_ms};
use bigbrotr_store::pg::rows::derived::{self, Derived};
use serde_json::Value;
use tokio_postgres::{Client, GenericClient, NoTls};

use super::{Job, failed, open};
use crate::Error;

pub struct Session {
    pub(crate) pg: Client,
    /// The tables whose `<table>_slice` this session filled last with a statement that ended well, each with the table that
    /// the slice is a copy of: nothing writes into it any more.
    slices: Mutex<BTreeMap<String, String>>,
}

impl Session {
    pub async fn open(job: Job<'_>) -> Result<Session, Error> {
        let (pg, connection) = tokio_postgres::connect(job.postgres_url, NoTls)
            .await
            .map_err(pg_failed("connect for a job lock"))?;
        // An end of the connection shows as the error of the next statement on the client.
        tokio::spawn(connection);
        Ok(Session {
            pg,
            slices: Mutex::default(),
        })
    }

    /// Takes `<table>_slice` for the next statement. Returns whether it can be used again: it is a copy of `of`, and the
    /// statement that filled it has ended.
    pub(super) fn take_slice(&self, table: &str, of: &str) -> bool {
        let mut slices = self.slices.lock().unwrap_or_else(PoisonError::into_inner);
        slices.remove(table).is_some_and(|made| made == of)
    }

    /// The statement that filled `<table>_slice`, a copy of `of`, has ended well.
    pub(super) fn free_slice(&self, table: &str, of: String) {
        let mut slices = self.slices.lock().unwrap_or_else(PoisonError::into_inner);
        slices.insert(table.to_owned(), of);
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

    /// Takes the job lock `name`, and waits while another session holds it.
    pub(crate) async fn lock(&self, name: &str) -> Result<(), Error> {
        self.pg
            .execute("SELECT pg_advisory_lock(hashtext($1)::bigint)", &[&name])
            .await
            .map(|_| ())
            .map_err(pg_failed(format!("wait for the job lock {name}")))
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

    /// Writes the checkpoint of `table` with the change `set`, and every column that it leaves alone as it was.
    pub async fn change(
        &self,
        job: Job<'_>,
        table: &str,
        set: impl FnOnce(&mut Derived),
    ) -> Result<(), Error> {
        self.change_with(job, table, &[], set).await
    }

    /// `change`, with the end of the job rows `done` (`derived::put_with`).
    pub(crate) async fn change_with(
        &self,
        job: Job<'_>,
        table: &str,
        done: &[i64],
        set: impl FnOnce(&mut Derived),
    ) -> Result<(), Error> {
        let row = derived::get(&self.pg, table).await?;
        let mut row = row.ok_or_else(|| Error::NoCheckpoint {
            table: table.to_owned(),
        })?;
        set(&mut row);
        row.updated = clock::now();
        self.write(job, &row, done).await
    }

    /// The position of the job `name`: the checkpoint of its newest job row. `None`: it has none yet.
    pub async fn position(&self, name: &str) -> Result<Option<Value>, Error> {
        let at = || format!("read the position of the job {name}");
        let row = self
            .pg
            .query_opt(
                "SELECT checkpoint::text FROM job WHERE name = $1 AND checkpoint IS NOT NULL ORDER BY id DESC LIMIT 1",
                &[&name],
            )
            .await
            .map_err(pg_failed(at()))?;
        row.map(|row| serde_json::from_str(&row.get::<_, String>(0)))
            .transpose()
            .map_err(Error::Json)
    }

    /// `set_position` on this session.
    pub async fn set_position(&self, name: &str, checkpoint: &Value) -> Result<(), Error> {
        set_position(&self.pg, name, checkpoint).await
    }

    /// Writes `row` as the checkpoint of its table (docs/spec/statistics.md#checkpoint): first to ClickHouse, then to
    /// PostgreSQL, the authority, so a committed `done_insert_day` never points past rows that were lost. It waits for no
    /// go-ahead: no pause falls between the mark of a `sum` table and its checkpoint
    /// (docs/spec/statistics.md#sum-once).
    pub(crate) async fn checkpoint(&self, job: Job<'_>, row: &Derived) -> Result<(), Error> {
        self.write(job, row, &[]).await
    }

    async fn write(&self, job: Job<'_>, row: &Derived, done: &[i64]) -> Result<(), Error> {
        const KIND: &str = "derived_state";
        let ms = unix_ms(row.updated);
        let params = [
            ("tbl", row.tbl.as_str().into()),
            ("done_insert_day", row.done_insert_day.into()),
            ("epoch", row.epoch.into()),
            ("map_version", row.map_version.into()),
            ("oldest_map_version", row.oldest_map_version.into()),
            ("kept_months", row.kept_months.clone().into()),
            ("moved_months", row.moved_months.clone().into()),
            ("state", row.state.as_str().into()),
            ("updated", ms.into()),
        ];
        let sql = "INSERT INTO derived_state \
                   (tbl, done_insert_day, epoch, map_version, oldest_map_version, kept_months, moved_months, state, updated) \
                   SELECT {tbl:String}, {done_insert_day:UInt16}, {epoch:UInt32}, {map_version:UInt32}, \
                          {oldest_map_version:Nullable(UInt32)}, {kept_months:Array(UInt32)}, \
                          {moved_months:Array(UInt32)}, {state:String}, \
                          fromUnixTimestamp64Milli({updated:Int64})";
        open(job.store, sql, &params, KIND)?
            .execute()
            .await
            .map_err(failed(KIND))?;
        Ok(derived::put_with(&self.pg, row, done).await?)
    }
}

/// Writes `checkpoint` as the position of the job `name`, in its newest row or a first one.
pub(crate) async fn set_position(
    pg: &impl GenericClient,
    name: &str,
    checkpoint: &Value,
) -> Result<(), Error> {
    pg.execute(
        "WITH up AS (UPDATE job SET state = 'done', started = $3, ended = $3, checkpoint = $2::text::jsonb \
           WHERE id = (SELECT max(id) FROM job WHERE name = $1) RETURNING id) \
         INSERT INTO job (name, state, started, ended, checkpoint) \
         SELECT $1, 'done', $3, $3, $2::text::jsonb WHERE NOT EXISTS (SELECT 1 FROM up)",
        &[&name, &checkpoint.to_string(), &clock::now()],
    )
    .await
    .map(|_| ())
    .map_err(pg_failed(format!("write the position of the job {name}")))
}

pub(crate) fn pg_failed(at: impl Into<String>) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let at = at.into();
    move |source| Error::Store(bigbrotr_store::Error::Postgres { at, source })
}
