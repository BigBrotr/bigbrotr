//! The rule that a writer of bodies has stopped (docs/spec/data.md#writer-stopped), and what it allows: the release of
//! the epoch numbers that a stopped writer left open (docs/spec/flow.md#epoch-number, rule 3).

use std::num::NonZeroU16;
use std::time::{Duration, SystemTime};

use tokio_postgres::GenericClient;

use super::{ChainIds, Form, ImportIds, Lane, left};
use crate::ops::bulk;
use crate::pg::Again;
use crate::pg::lock::{self, JobLock, Key};
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::{collect_fence, job};
use crate::{Error, Store, pg_error};

/// The age of the heartbeat of collect from which `free_stopped_writers` may take its lock: a live collect has no lock
/// session for up to 5 s after a failed transaction, and it keeps the number that it holds.
const COLLECT_SILENT: Duration = Duration::from_secs(600);
/// The longest read of the inserts that run, while the transaction of a release holds the lock of the writer: a start
/// of that writer waits behind it or fails.
const RUNNING_WAIT: Duration = Duration::from_secs(2);

/// What still runs of a writer of bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Runs {
    /// It has stopped.
    Nothing,
    /// A session holds its lock.
    Lock,
    /// Its lock is free, and so many inserts with its ids still run in ClickHouse.
    Inserts(u64),
}

impl Store {
    /// Whether the writer of the import run `run` has stopped: no session holds its job lock and no insert with an import
    /// id of the run runs.
    pub async fn import_stopped(&self, run: NonZeroU16) -> Result<bool, Error> {
        self.writer_stopped(BodyWriter::Import(run)).await
    }

    /// Whether `writer` has stopped, by the same rule.
    pub(crate) async fn writer_stopped(&self, writer: BodyWriter) -> Result<bool, Error> {
        Ok(self.what_runs(writer).await? == Runs::Nothing)
    }

    /// What still runs of `writer`; for a lane of collect of both lanes, as one process has them, one lock and the
    /// chain ids. The lock first: a process that takes it after this read reads the rules before it
    /// writes, and waits for the inserts that run.
    pub(crate) async fn what_runs(&self, writer: BodyWriter) -> Result<Runs, Error> {
        let key = &match writer {
            BodyWriter::Collect(_) => Key::COLLECT,
            BodyWriter::Import(run) => Key::import(run),
        };
        let held = |pg| async move { lock::held(pg, key).await };
        if self.postgres_run(Again::Always, held).await? {
            return Ok(Runs::Lock);
        }
        self.inserts_of(writer).await
    }

    /// What still runs of `writer` when no process of it holds its lock: the inserts of one that went before its end.
    pub(crate) async fn inserts_of(&self, writer: BodyWriter) -> Result<Runs, Error> {
        let inserts = match writer {
            BodyWriter::Collect(_) => self.chain_inserts_running().await?,
            BodyWriter::Import(run) => {
                let ids = self
                    .postgres_run(Again::Always, |pg| {
                        ImportIds::read(self.clickhouse(), pg, run)
                    })
                    .await?;
                ids.running(self.clickhouse()).await?
            }
        };
        Ok(match inserts {
            0 => Runs::Nothing,
            n => Runs::Inserts(n),
        })
    }

    /// The import runs with a `running` job row that can still write a body, in the order of their ids: a session holds
    /// the job lock of the run, or an epoch number of it is open, whose insert can land after its process died. It asks
    /// PostgreSQL alone: `census` and the readers may not read `system.processes`. The locks
    /// before the numbers: a process that went between the two reads left its number open.
    pub(crate) async fn writing_imports(&self) -> Result<Vec<NonZeroU16>, Error> {
        self.postgres_run(Again::Always, |pg| async move {
            let mut runs = job::running_imports(pg).await?;
            let mut held = Vec::new();
            for &run in &runs {
                if lock::held(pg, &Key::import(run)).await? {
                    held.push(run);
                }
            }
            let open = open_epoch::writers(pg).await?;
            runs.retain(|&r| held.contains(&r) || open.contains(&BodyWriter::Import(r)));
            Ok(runs)
        })
        .await
    }

    /// Releases the open epoch numbers of every writer that has stopped, so that a killed import, or a collect that
    /// nobody starts again, does not hold the walk by arrival. For `collect` one transaction, which takes its lock with no
    /// wait, so no process of it starts between the check and the delete; only when its heartbeat at `now` is absent or older
    /// than 10 min, and with a new token of the collect fence, so a writer that comes back ends at its next take of the lock.
    /// The blocks of an import are finished from the tray first. Returns each freed writer with how many numbers it held, and
    /// each one whose check or release failed with its error: the others are freed all the same.
    pub async fn free_stopped_writers(
        &self,
        now: SystemTime,
    ) -> Result<Vec<(BodyWriter, Result<u64, Error>)>, Error> {
        let writers = self
            .postgres_run(Again::Always, open_epoch::writers)
            .await?;
        let mut freed = Vec::new();
        for writer in writers {
            let numbers = match writer {
                BodyWriter::Collect(_) => self.free(writer, now).await,
                BodyWriter::Import(run) => self.finish_import(run).await,
            };
            if !matches!(numbers, Ok(0)) {
                freed.push((writer, numbers));
            }
        }
        Ok(freed)
    }

    /// 0 while the import `run` runs, or an insert of it.
    async fn finish_import(&self, run: NonZeroU16) -> Result<u64, Error> {
        let Some(mut lock) = JobLock::try_take(self, Key::import(run)).await? else {
            return Ok(0);
        };
        let closed = self.finish_blocks(run, &mut lock).await?;
        lock.release("let go of an import that stopped").await?;
        Ok(closed.unwrap_or(0))
    }

    /// Finishes what the import `run`, whose lock the caller has, left open, and returns how many blocks it was. `None`: an
    /// insert of it still runs.
    pub(crate) async fn finish_blocks(
        &self,
        run: NonZeroU16,
        lock: &mut JobLock,
    ) -> Result<Option<u64>, Error> {
        let ch = bulk::limited(self.clickhouse());
        let ids = ImportIds::read(&ch, &lock.pg, run).await?;
        if ids.running(&ch).await? > 0 {
            return Ok(None);
        }
        let closed = left::finish(&ch, &ids, &mut lock.pg, &self.disk).await?;
        Ok(Some(closed))
    }

    /// The transaction of `free_stopped_writers` for `writer`, a lane of collect; 0 when it has not stopped.
    async fn free(&self, writer: BodyWriter, now: SystemTime) -> Result<u64, Error> {
        let at = "release the numbers of a stopped writer";
        let (mut slot, seen) = self.pg_tx.lock().await;
        // A first run that committed left no row: the second one releases none.
        slot.run(Again::Always, seen, |mut c| async move {
            let freed = async {
                let tx = c.transaction().await.map_err(pg_error(at))?;
                if !collect_silent(&tx, now).await?
                    || !lock::try_in_transaction(&tx, &Key::COLLECT).await?
                    || self.inserts_run(&tx, writer).await?
                {
                    return Ok(0);
                }
                collect_fence::replace(&tx).await?;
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
                BodyWriter::Collect(_) => {
                    let ids = ChainIds::read(ch, tx.client(), Form::Collect(Lane::Live)).await?;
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
