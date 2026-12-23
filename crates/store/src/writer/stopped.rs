//! The rule that a writer of bodies has stopped (docs/spec/data.md#writer-stopped), and what it allows: the release of
//! the epoch numbers that a stopped writer left open (docs/spec/flow.md#epoch-number, rule 3).

use std::num::NonZeroU16;
use std::time::{Duration, SystemTime};

use tokio_postgres::GenericClient;

use super::{ChainIds, Form, ImportIds};
use crate::pg::Again;
use crate::pg::lock::{self, Key};
use crate::pg::rows::collect_fence;
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::{Error, Store, pg_error};

/// The age of the heartbeat of collect from which `free_stopped_writers` may take its lock: a live collect has no lock
/// session for up to 5 s after a failed transaction, and it keeps the number that it holds.
const COLLECT_SILENT: Duration = Duration::from_secs(600);
/// The longest read of the inserts that run, while the transaction of a release holds the lock of the writer: a start
/// of that writer waits behind it or fails.
const RUNNING_WAIT: Duration = Duration::from_secs(2);

impl Store {
    /// Whether the writer of the import run `run` has stopped: no session holds its job lock and no insert with an import
    /// id of the run runs. The lock first: a process that takes it after this read waits for the inserts itself.
    pub async fn import_stopped(&self, run: NonZeroU16) -> Result<bool, Error> {
        let key = &Key::import(run);
        let held = |pg| async move { lock::held(pg, key).await };
        if self.postgres_run(Again::Always, held).await? {
            return Ok(false);
        }
        let ids = self
            .postgres_run(Again::Always, |pg| {
                ImportIds::read(self.clickhouse(), pg, run)
            })
            .await?;
        Ok(ids.running(self.clickhouse()).await? == 0)
    }

    /// Whether `writer` has stopped, by the same rule.
    pub(crate) async fn writer_stopped(&self, writer: BodyWriter) -> Result<bool, Error> {
        match writer {
            BodyWriter::Collect => {
                Ok(!self.collect_locked().await? && self.chain_inserts_running().await? == 0)
            }
            BodyWriter::Import(run) => self.import_stopped(run).await,
        }
    }

    /// Releases the open epoch numbers of every writer that has stopped, so that a killed import, or a collect that
    /// nobody starts again, does not hold the walk by arrival. One transaction for each writer: it takes the lock of
    /// the writer with no wait, so no process of that writer starts between the check and the delete. For `collect` it
    /// runs only when the heartbeat of collect at `now` is absent or older than 10 min, and it replaces the token of
    /// the collect fence, so a writer that comes back ends at its next take of the lock. Returns each freed writer with
    /// how many numbers it held, and each writer whose check or release failed with its error: the others are freed all
    /// the same.
    pub async fn free_stopped_writers(
        &self,
        now: SystemTime,
    ) -> Result<Vec<(BodyWriter, Result<u64, Error>)>, Error> {
        let writers = self
            .postgres_run(Again::Always, open_epoch::writers)
            .await?;
        let mut freed = Vec::new();
        for writer in writers {
            let numbers = self.free(writer, now).await;
            if !matches!(numbers, Ok(0)) {
                freed.push((writer, numbers));
            }
        }
        Ok(freed)
    }

    /// The transaction of `free_stopped_writers` for `writer`; 0 when it has not stopped.
    async fn free(&self, writer: BodyWriter, now: SystemTime) -> Result<u64, Error> {
        let at = "release the numbers of a stopped writer";
        let (mut slot, seen) = self.pg_tx.lock().await;
        // A first run that committed left no row: the second one releases none.
        slot.run(Again::Always, seen, |mut c| async move {
            let freed = async {
                let tx = c.transaction().await.map_err(pg_error(at))?;
                if writer == BodyWriter::Collect && !collect_silent(&tx, now).await? {
                    return Ok(0);
                }
                let key = match writer {
                    BodyWriter::Collect => Key::COLLECT,
                    BodyWriter::Import(run) => Key::import(run),
                };
                if !lock::try_in_transaction(&tx, &key).await?
                    || self.inserts_run(&tx, writer).await?
                {
                    return Ok(0);
                }
                if writer == BodyWriter::Collect {
                    collect_fence::replace(&tx).await?;
                }
                let numbers = open_epoch::release(&tx, writer).await?;
                tx.commit().await.map_err(pg_error(at))?;
                Ok(numbers)
            }
            .await;
            (c, freed)
        })
        .await
    }

    /// Whether an insert with an id of `writer` runs. No answer in `RUNNING_WAIT` is an error, so nothing is released.
    async fn inserts_run(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        writer: BodyWriter,
    ) -> Result<bool, Error> {
        let ch = self.clickhouse();
        let running = async {
            match writer {
                BodyWriter::Collect => {
                    let ids = ChainIds::read(ch, tx.client(), Form::Collect).await?;
                    ids.running(ch).await
                }
                BodyWriter::Import(run) => {
                    let ids = ImportIds::read(ch, tx.client(), run).await?;
                    ids.running(ch).await
                }
            }
        };
        let running = tokio::time::timeout(RUNNING_WAIT, running).await;
        running
            .unwrap_or_else(|_| {
                Err(Error::Timeout {
                    at: format!("read the inserts of {writer} that run"),
                    after_s: RUNNING_WAIT.as_secs(),
                })
            })
            .map(|n| n > 0)
    }
}

/// Whether the heartbeat of collect is absent or older than `COLLECT_SILENT` at `now`. It is `at_ms` of the part of
/// collect in the `governor` row, never the time of the row, which the tick of a job makes new
/// (docs/spec/flow.md#status).
async fn collect_silent(c: &impl GenericClient, now: SystemTime) -> Result<bool, Error> {
    let silent = i64::try_from(COLLECT_SILENT.as_millis()).unwrap_or(i64::MAX);
    c.query_one(
        "SELECT coalesce((extract(epoch FROM $1::timestamptz) * 1000)::bigint \
           - (SELECT (stages->'collect'->>'at_ms')::bigint FROM governor) > $2, true)",
        &[&now, &silent],
    )
    .await
    .map(|r| r.get(0))
    .map_err(pg_error("read the heartbeat of collect"))
}
