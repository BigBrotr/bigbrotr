//! The rule that a writer of bodies has stopped (docs/spec/data.md#writer-stopped), and what it allows: the release of
//! the epoch numbers that a stopped writer left open (docs/spec/flow.md#epoch-number, rule 3).

use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use tokio_postgres::GenericClient;

use super::doubt::{Blocks, Sender};
use super::{ChainIds, Form, ImportIds, Lane};
use crate::disk_sync::{Ended, Rows, Since};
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

/// The first and the longest wait between two writes of the bodies of a stopped import: each one adds a copy, and a disk
/// that refuses them can refuse for days.
const AGAIN_FIRST: Duration = Duration::from_secs(10);
const AGAIN_MOST: Duration = Duration::from_secs(3_600);

/// The slices of the blocks of a stopped import (`doubt::Blocks`) that one release writes (start value): a `migrate` and
/// the stop of `maintain` wait for its end.
const SLICES: usize = 5;

/// By import, how far the release of its numbers is.
#[derive(Default)]
pub(crate) struct Leaving {
    left: tokio::sync::Mutex<HashMap<BodyWriter, Left>>,
    /// Whether the last release waited for a prune: the log says so once for a wait of many ticks.
    waits: AtomicBool,
}

struct Left {
    blocks: Blocks,
    /// Before the first write.
    since: Since,
    /// Once every slice is written: the end of the writes, and when all goes again if the call fails.
    ended: Option<(Ended, SystemTime)>,
    /// The wait up to then.
    wait: Duration,
}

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

    /// What still runs of collect, of either lane.
    pub(crate) async fn collect_writer_runs(&self) -> Result<Runs, Error> {
        self.what_runs(BodyWriter::Collect(Lane::Live)).await
    }

    /// What still runs of `writer`; for a lane of collect of both lanes, as one process has them, one lock and the
    /// chain ids. The lock first: a process that takes it after this read reads `prune_pause` before it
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
    async fn inserts_of(&self, writer: BodyWriter) -> Result<Runs, Error> {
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
    /// PostgreSQL alone: `census` and the readers may not read `system.processes`, as `live_imports` does. The locks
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

    /// The import runs that have not stopped, each with what still runs of it, in the order of their ids: those with a
    /// `running` job row, and those with an open number, whose block maintain writes again also when a prune of another
    /// run has ended the job. It reads `system.processes`, as `admin`, only for a run whose process went before its end. The
    /// caller holds the job lock of the run `held`, so no process of that one does.
    pub(crate) async fn live_imports(
        &self,
        held: Option<NonZeroU16>,
    ) -> Result<Vec<(NonZeroU16, Runs)>, Error> {
        let mut live = Vec::new();
        let runs = self
            .postgres_run(Again::Always, |pg| async move {
                let mut runs = BTreeSet::from_iter(job::running_imports(pg).await?);
                for writer in open_epoch::writers(pg).await? {
                    if let BodyWriter::Import(run) = writer {
                        runs.insert(run);
                    }
                }
                Ok(runs)
            })
            .await?;
        for run in runs {
            let writer = BodyWriter::Import(run);
            let runs = if held == Some(run) {
                self.inserts_of(writer).await?
            } else {
                self.what_runs(writer).await?
            };
            if runs != Runs::Nothing {
                live.push((run, runs));
            }
        }
        Ok(live)
    }

    /// Releases the open epoch numbers of every writer that has stopped, so that a killed import, or a collect that
    /// nobody starts again, does not hold the walk by arrival. One transaction for each writer: it takes the lock of
    /// the writer with no wait, so no process of that writer starts between the check and the delete. For `collect` it
    /// runs only when the heartbeat of collect at `now` is absent or older than 10 min, and it replaces the token of
    /// the collect fence, so a writer that comes back ends at its next take of the lock. Returns each freed writer with
    /// how many numbers it held, and each writer whose check or release failed with its error: the others are freed all
    /// the same.
    ///
    /// The bodies of an import go onto the disk before its numbers go (`doubt::Blocks`), and nobody waits here for a disk
    /// that is slow: the numbers of an import can take more calls of this, for its slices and for the disk.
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
                BodyWriter::Collect(_) => self.free(writer, now, None).await,
                BodyWriter::Import(run) => self.free_import(run, now).await,
            };
            if !matches!(numbers, Ok(0)) {
                freed.push((writer, numbers));
            }
        }
        Ok(freed)
    }

    /// The slices of one release, then the numbers go once a call covers them all. It asks for no go-ahead of the
    /// governor: every walk by arrival ends below the number of the block until this is done, so it goes on in small
    /// steps, under the limits of a job, also while bulk work waits.
    async fn free_import(&self, run: NonZeroU16, now: SystemTime) -> Result<u64, Error> {
        let writer = BodyWriter::Import(run);
        let mut leaving = self.leaving.left.lock().await;
        let mut wait = AGAIN_FIRST;
        if let Some(left) = leaving.get(&writer)
            && let Some((ended, next)) = left.ended
        {
            match self.disk.rows(ended) {
                Rows::Waiting => return Ok(0),
                Rows::OnDisk => {
                    let freed = self.free(writer, now, Some(&left.blocks.numbers)).await?;
                    leaving.remove(&writer);
                    return Ok(freed);
                }
                Rows::Lost if now < next => return Ok(0),
                Rows::Lost => wait = AGAIN_MOST.min(left.wait * 2),
            }
        }
        if !self.writer_stopped(writer).await? {
            return Ok(0);
        }
        let Some(lock) = self.release_lock(run).await? else {
            return Ok(0);
        };
        let blocks = Blocks::of(&lock.pg, run).await?;
        let mut left = match leaving.remove(&writer) {
            // Not those of a run that went on since the last tick and has stopped again.
            Some(left) if left.ended.is_none() && left.blocks.numbers == blocks.numbers => left,
            _ => Left {
                blocks,
                since: self.disk.since(),
                ended: None,
                wait,
            },
        };
        let ch = bulk::limited(self.clickhouse());
        let ids = ImportIds::read(&ch, &lock.pg, run).await?.of_release();
        let by = Sender::Import(&lock, &ids);
        let mut written = Ok(());
        for _ in 0..SLICES {
            if written.is_ok() && !left.blocks.is_done() {
                let authors = |number| open_epoch::authors(&lock.pg, number);
                written = left.blocks.next(&ch, &by, authors).await;
            }
        }
        lock.release("free the lock of the release").await?;
        if left.blocks.is_done() {
            let ended = self.disk.ended(left.since);
            if self.disk.rows(ended) == Rows::OnDisk {
                return self.free(writer, now, Some(&left.blocks.numbers)).await;
            }
            left.ended = Some((ended, now + left.wait));
        }
        leaving.insert(writer, left);
        written.map(|()| 0)
    }

    /// The lock under which the blocks of the stopped run `run` are written again; `None` while a prune holds
    /// `prune_pause`, or another process the lock. The lock first: a prune takes its pause and then reads this lock, so
    /// one of the two sees the other.
    async fn release_lock(&self, run: NonZeroU16) -> Result<Option<JobLock>, Error> {
        let Some(lock) = JobLock::try_take(self, Key::RELEASE).await? else {
            return Ok(None);
        };
        let waits = lock::held(&lock.pg, &Key::PRUNE_PAUSE).await?;
        if waits && !self.leaving.waits.load(Ordering::Relaxed) {
            tracing::info!(
                run,
                "the release of a stopped import waits: a prune holds prune_pause"
            );
        }
        self.leaving.waits.store(waits, Ordering::Relaxed);
        Ok((!waits).then_some(lock))
    }

    /// Whether a process writes the blocks of a stopped import again.
    pub(crate) async fn release_runs(&self) -> Result<bool, Error> {
        self.postgres_run(Again::Always, |pg| async move {
            lock::held(pg, &Key::RELEASE).await
        })
        .await
    }

    /// The transaction of `free_stopped_writers` for `writer`; 0 when it has not stopped, or when it has other numbers than
    /// `blocks`.
    async fn free(
        &self,
        writer: BodyWriter,
        now: SystemTime,
        blocks: Option<&[i64]>,
    ) -> Result<u64, Error> {
        let at = "release the numbers of a stopped writer";
        let (mut slot, seen) = self.pg_tx.lock().await;
        // A first run that committed left no row: the second one releases none.
        slot.run(Again::Always, seen, |mut c| async move {
            let freed = async {
                let tx = c.transaction().await.map_err(pg_error(at))?;
                let of_collect = matches!(writer, BodyWriter::Collect(_));
                if of_collect && !collect_silent(&tx, now).await? {
                    return Ok(0);
                }
                let key = match writer {
                    BodyWriter::Collect(_) => Key::COLLECT,
                    BodyWriter::Import(run) => Key::import(run),
                };
                if !lock::try_in_transaction(&tx, &key).await?
                    || self.inserts_run(&tx, writer).await?
                {
                    return Ok(0);
                }
                if let Some(blocks) = blocks {
                    let open = open_epoch::of_writer(&tx, writer).await?;
                    if open != blocks {
                        return Ok(0);
                    }
                }
                if of_collect {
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
