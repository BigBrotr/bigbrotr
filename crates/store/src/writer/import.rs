//! The writer of one import run (docs/spec/data.md#import): the one door by which the bodies and the sightings of
//! another source enter the record, beside a running collect. Each block is an epoch of the writer `import:<run>`: its
//! number, its `by_arrival` rows, its bodies, then its sightings and the rows of the other locators, and one PostgreSQL
//! transaction. Every sighting has `src` = the run, so a run is counted apart and removed again.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroU16;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Event, EventId, Kind, Level, Method, RelayId};
use serde_json::{Map, Value};
use tokio::sync::{Mutex, RwLock, RwLockReadGuard};
use tokio_postgres::{Client, GenericClient};

use super::doubt::{Blocks, Sender};
use super::{
    COMMIT_CEILING, Epoch, EventRow, Found, ImportIds, SightingRow, by_arrival_rows,
    by_author_rows, by_time_rows, content_len, copied_ids, id_index_rows, insert_client,
    level_value, registry_rows, row_bytes, send, sighting_method, tag_rows,
};
use crate::chain::{Clock, RETRY_FIRST, Wall, again};
use crate::dedupe::fallback::{self, Key, Stored};
use crate::disk_sync::{DiskSync, Since};
use crate::ops::prune::Poorer;
use crate::pg::lock::{self, JobLock};
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::{batch, level_raise, repeats};
use crate::{Error, Store, ch_error, count, pg_error};

/// The longest wait for the job lock of a run. `maintain` holds it for milliseconds at a tick
/// (`Store::free_stopped_writers`); a process that writes the run holds it to its end.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// The longest wait of a run that goes on for the inserts of its earlier process: the bound of a prune for the same
/// wait (docs/spec/collect.md#prune-pause, step 3).
const STOP_WAIT: Duration = Duration::from_secs(300);
/// The time between two reads of a wait.
const POLL: Duration = Duration::from_millis(200);

/// The rows of one block of an import, at most 1,000,000 (docs/spec/flow.md#epoch, "Disk stall"). The caller gives a
/// sighting only with the body of its id, or after it: no sighting comes before its body
/// (docs/spec/data.md#write-chain).
pub struct Block(Epoch);

impl Default for Block {
    fn default() -> Block {
        Block(Epoch::new(0, Provenance::All))
    }
}

/// A sighting that a source states: `relay` is the registry id of the address that the source names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportSighting {
    pub id: EventId,
    pub created_at: u64,
    pub kind: Kind,
    pub relay: RelayId,
    pub method: Method,
    pub access: Access,
    pub first_seen_ms: i64,
}

impl Block {
    /// A verified body, at its level.
    pub fn push_body(&mut self, a: &Admitted) {
        let e = a.event();
        self.0.body(e, a.level(), content_len(e), None, false);
    }

    /// A body that the source holds at `level`: without its content nobody can verify it, so it enters as the source
    /// states it. `content_len` is the length of the content that the source received.
    pub fn push_stated(&mut self, e: &Event, level: Poorer, content_len: u32) {
        self.0.body(e, level.level(), content_len, None, false);
    }

    pub fn push_sighting(&mut self, s: ImportSighting) {
        self.0.sighting(SightingRow {
            created_at: s.created_at,
            id: s.id.0,
            relay: s.relay.0,
            method: sighting_method(s.method, s.access),
            src: 0,
            first_seen: s.first_seen_ms,
            ins: 0,
            kind: s.kind.0,
        });
    }
}

/// What an acknowledged block wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockAck {
    /// The number of its `batch` row.
    pub epoch: u64,
    /// The bodies of ids that the record did not hold.
    pub new: u64,
    /// Those of `new` at the level `lean`, and at the level `meta`.
    pub new_lean: u64,
    pub new_meta: u64,
    /// The bodies that replace a poorer row of a stored id.
    pub richer: u64,
    /// The bodies that the record held at their level or a richer one: not written again.
    pub known: u64,
    pub sightings: u64,
}

/// The progress of a run, as its caller names it. A block sets its keys and leaves the others, so blocks that run beside
/// each other, each with a key of its own, never take back each other's progress.
pub type Checkpoint = Map<String, Value>;

/// The writer of the import run `run`, from `Store::import` to `finish`. Its blocks can run beside each other. The first
/// error ends the run: the writer lets go of its session, so the job lock is free and no later insert goes out
/// (docs/spec/data.md#writer-stopped); the job row stays `running`, and `Store::import` of the same run goes on from the
/// last checkpoint.
pub struct ImportWriter {
    run: NonZeroU16,
    job: i64,
    checkpoint: Checkpoint,
    ch: crate::client::Client,
    disk: DiskSync,
    clock: Arc<dyn Clock>,
    ids: ImportIds,
    /// The session of the job lock: every PostgreSQL request of the run goes on it. `None` once the run has ended.
    session: Mutex<Option<JobLock>>,
    /// A turn holds it shared; the pause for a prune holds it alone, so it starts after those blocks.
    gate: RwLock<()>,
    /// The relays and hosts with a copy in ClickHouse. A block holds it while it writes copies, so a block beside it
    /// cites a relay only once its copy is there.
    copied: Mutex<Copied>,
    /// Since when a block waits for the disk; its first call counts, also when it failed and the block went out again.
    waits_for_disk: std::sync::Mutex<Option<SystemTime>>,
    /// The kinds that this process knows to be in `imports.meta_kinds` (`name_meta_kinds`). A block holds it while it
    /// adds some, so a block beside it writes a body at `meta` only once its kind is there.
    meta_kinds: Mutex<HashSet<u16>>,
}

/// The turn of one block of an import (`ImportWriter::turn`).
pub struct Turn<'a> {
    writer: &'a ImportWriter,
    _gate: RwLockReadGuard<'a, ()>,
}

struct Copied {
    relays: HashSet<u32>,
    hosts: HashSet<u32>,
    /// Those that the source names (`ImportWriter::brings`).
    of_source: HashSet<u32>,
}

impl Store {
    /// The writer of the import run `run` (`imports.id`, taken from the sequence `import_id`). It takes the job lock
    /// `import:<run>`, writes the `running` row of the job or takes over the row of an earlier process, waits until no
    /// insert of that process runs, and releases the epoch numbers that it left open once no prune holds `prune_pause`
    /// (docs/spec/flow.md#epoch-number, rule 3). A run that does not go on starts at the checkpoint `first`: a new one, one
    /// that is `done` and is written again, and one that a `prune --import` of another run set `failed`. The statement that
    /// sets the row `running` writes it, so a stop at any moment leaves a row that names its source. An error while another
    /// process holds the lock: nothing is written. An error too when an earlier insert outlasts the wait:
    /// nothing is written to the record, and the job row is `running` by then. The caller writes the `imports` row
    /// before the first block: a block with a body at `meta` puts its kind there.
    pub async fn import(&self, run: NonZeroU16, first: &Checkpoint) -> Result<ImportWriter, Error> {
        let ended = |reason| Error::Import { run, reason };
        let lock = JobLock::take_within(self, lock::Key::import(run), LOCK_WAIT)
            .await?
            .ok_or_else(|| ended("another process writes it"))?;
        let (job, checkpoint) = start_job(&lock.pg, run, first).await?;
        let ch = insert_client(self.clickhouse().clone());
        let ids = ImportIds::read(&ch, &lock.pg, run).await?;
        let called = tokio::time::Instant::now();
        while ids.running(&ch).await? > 0 {
            if called.elapsed() >= STOP_WAIT {
                return Err(ended("an insert of its earlier process still runs"));
            }
            tokio::time::sleep(POLL).await;
        }
        let (relays, hosts) = copied_ids(&ch).await?;
        let writer = ImportWriter {
            run,
            job,
            checkpoint,
            copied: Mutex::new(Copied {
                relays,
                hosts,
                of_source: HashSet::new(),
            }),
            waits_for_disk: std::sync::Mutex::default(),
            meta_kinds: Mutex::new(HashSet::new()),
            ch,
            disk: self.disk.clone(),
            clock: Arc::new(Wall),
            ids,
            session: Mutex::new(Some(lock)),
            gate: RwLock::new(()),
        };
        writer.free_earlier().await?;
        Ok(writer)
    }
}

/// The `job` row of the run, `running`, and its checkpoint: a new row, the row that an earlier process left, or the row
/// of a run that is `done` (`import --again`, docs/spec/cli.md#import) or `failed` (`job::start_over`), at `first` again:
/// its caller reads the source from the start.
async fn start_job(
    pg: &Client,
    run: NonZeroU16,
    first: &Checkpoint,
) -> Result<(i64, Checkpoint), Error> {
    let at = format!("start the job row of import {run}");
    let name = BodyWriter::Import(run).to_string();
    // An object of JSON values always serializes.
    let first = serde_json::to_string(first).unwrap_or_default();
    let row = pg
        .query_one(
            "WITH old AS (UPDATE job SET state = 'running', ended = NULL, \
                 checkpoint = coalesce(CASE WHEN state = 'running' THEN checkpoint END, $2::text::jsonb) \
               WHERE name = $1 RETURNING id, checkpoint), \
             new AS (INSERT INTO job (name, state, started, checkpoint) SELECT $1, 'running', now(), $2::text::jsonb \
               WHERE NOT EXISTS (SELECT 1 FROM job WHERE name = $1) RETURNING id, checkpoint) \
             SELECT id, checkpoint::text FROM old UNION ALL SELECT id, checkpoint::text FROM new",
            &[&name, &first],
        )
        .await
        .map_err(pg_error(at))?;
    // This function and `set_checkpoint` alone write the checkpoint: an object.
    let checkpoint = serde_json::from_str(row.get(1)).unwrap_or_default();
    Ok((row.get(0), checkpoint))
}

impl Epoch {
    /// Keeps the bodies of ids that are not in `stored`, and those that are richer than the stored row, which keep its
    /// insert day. Returns how many are new and how many richer.
    fn keep_richer(&mut self, stored: Vec<Stored>) -> (u64, u64) {
        let stored: HashMap<[u8; 32], Stored> = stored.into_iter().map(|s| (s.id, s)).collect();
        let mut richer = 0;
        self.bodies.retain_mut(|b| match stored.get(&b.row.id) {
            None => true,
            Some(s) => {
                b.stored = s.raised_by_value(b.row.level);
                richer += u64::from(b.stored.is_some());
                b.stored.is_some()
            }
        });
        let at = |(i, b): (usize, &super::Body)| (b.row.id, i);
        self.body_at = self.bodies.iter().enumerate().map(at).collect();
        self.body_bytes = self.bodies.iter().map(|b| row_bytes(&b.row)).sum();
        (count(self.bodies.len()) - richer, richer)
    }

    /// The bodies of new ids at `level`, once `keep_richer` has run.
    fn new_at(&self, level: Level) -> u64 {
        let level = level_value(level);
        let new = |b: &&super::Body| b.stored.is_none() && Some(b.row.level) == level;
        count(self.bodies.iter().filter(new).count())
    }

    /// The public keys of the bodies, each once, one after the other.
    fn authors(&self) -> Vec<u8> {
        let authors: BTreeSet<[u8; 32]> = self.bodies.iter().map(|b| b.row.pubkey).collect();
        authors.into_iter().flatten().collect()
    }
}

/// The transaction of a block: its `batch` row, the rows that repeat a stored key (docs/spec/data.md#compaction), the
/// richer rows that a rebuilt table has not read (docs/spec/statistics.md#level-raise), the delete of its open number,
/// and the checkpoint of the run in its job row.
async fn acknowledge(
    pg: &mut Client,
    writer: BodyWriter,
    epoch: &Epoch,
    chain_ms: u64,
    job: i64,
    checkpoint: &str,
) -> Result<(), Error> {
    let at = "acknowledge a block of an import";
    let tx = pg.transaction().await.map_err(pg_error(at))?;
    batch::add(
        &tx,
        writer,
        epoch.number,
        epoch.w_ms,
        epoch.ins,
        epoch.rows(&Found::new()),
        chain_ms,
    )
    .await?;
    for (part, rows) in epoch.stored_bodies(&Found::new()) {
        let part = i32::try_from(part).unwrap_or(i32::MAX);
        repeats::add(&tx, repeats::Table::Events, part, rows).await?;
    }
    level_raise::add_late(&tx, &epoch.richer_kinds(&Found::new())).await?;
    open_epoch::acknowledged(&tx, epoch.number).await?;
    set_checkpoint(&tx, job, checkpoint).await?;
    tx.commit().await.map_err(pg_error(at))
}

/// Sets the keys of `checkpoint`, a JSON object, in the checkpoint of the job row `job`; its other keys stay.
async fn set_checkpoint(c: &impl GenericClient, job: i64, checkpoint: &str) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET checkpoint = coalesce(checkpoint, '{}') || $1::text::jsonb WHERE id = $2",
        &[&checkpoint, &job],
    )
    .await
    .map_err(pg_error("write the checkpoint of an import"))?;
    Ok(())
}

impl Turn<'_> {
    /// Writes one block and acknowledges it. `checkpoint` gives the keys that the block sets in the checkpoint of the run
    /// from what the block wrote, so the counts of a run are as exact as its progress: one transaction holds both. A body
    /// goes in when the record does not hold its id, or holds it at a poorer level: then with the stored insert day
    /// (docs/spec/data.md#events, "`ins` of a stored id"). An error ends the run.
    pub async fn block(
        self,
        block: Block,
        checkpoint: impl FnOnce(&BlockAck) -> Checkpoint,
    ) -> Result<BlockAck, Error> {
        let written = self.writer.write(block.0, checkpoint).await;
        if written.is_err() {
            // Before the gate opens: a pause for a prune keeps the session to itself.
            self.writer.session.lock().await.take();
        }
        written
    }
}

impl ImportWriter {
    /// Since when a block waits for the disk; `None`: none does. A disk that hangs or refuses has no bound here, so the
    /// caller tells the person.
    pub fn waits_for_disk(&self) -> Option<SystemTime> {
        *self
            .waits_for_disk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The writer with `clock` for the seal time of its blocks; without it the wall clock.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> ImportWriter {
        self.clock = clock;
        self
    }

    /// The id of the `job` row, for `imports.job`.
    pub fn job(&self) -> i64 {
        self.job
    }

    /// What the acknowledged blocks of an earlier process set: the run goes on after it. The `first` of `Store::import`
    /// for a run that starts there.
    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }

    /// The relays that the source names, once they are in the registry: the first block that cites one of them copies them
    /// all, so a source of many blocks writes `hosts` and `relays` once (docs/spec/data.md#import, "Addresses").
    pub async fn brings(&self, relays: impl IntoIterator<Item = RelayId>) {
        let relays = relays.into_iter().map(|r| r.0);
        self.copied.lock().await.of_source.extend(relays);
    }

    /// Writes the blocks that the earlier process left open again, and frees their numbers once the disk has them. It
    /// waits for a prune as a block does: what it copies would come back after the prune took it.
    async fn free_earlier(&self) -> Result<(), Error> {
        let _gate = self.pass_the_gate().await?;
        let since = self.disk.since();
        let written = {
            let session = self.session.lock().await;
            let lock = session.as_ref().ok_or_else(|| self.ended())?;
            let mut blocks = Blocks::of(&lock.pg, self.run).await?;
            let by = Sender::Import(lock, &self.ids);
            while !blocks.is_done() {
                let authors = |number| open_epoch::authors(&lock.pg, number);
                blocks.next(&self.ch, &by, authors).await?;
            }
            blocks.numbers
        };
        if !written.is_empty() {
            self.disk.sync(since).await?;
        }
        let of = BodyWriter::Import(self.run);
        let at = "release the numbers of the earlier process";
        let freed = self
            .on_session(at, async |pg| open_epoch::release(pg, of).await)
            .await?;
        if freed > 0 {
            tracing::info!(
                run = self.run,
                freed,
                "open epoch numbers of the earlier process released"
            );
        }
        Ok(())
    }

    /// The turn of one block. While a prune holds `prune_pause` it waits, with the job lock free
    /// (docs/spec/collect.md#prune-pause, step 3), so a run that waits for something else, as for the go-ahead of the
    /// governor, takes turns in that wait too, or it holds up each prune. No prune removes a row while the turn lasts: what
    /// a block takes from the record is read within its turn. An error ends the run, also when a `prune --import` ended
    /// it: the job row is then no longer `running` (docs/spec/data.md#prune-import).
    pub async fn turn(&self) -> Result<Turn<'_>, Error> {
        let gate = self.pass_the_gate().await?;
        let runs: bool = self
            .on_session("read the state of the run", async |pg| {
                let state = "SELECT EXISTS (SELECT 1 FROM job WHERE id = $1 AND state = 'running')";
                let row = pg.query_one(state, &[&self.job]).await;
                row.map(|r| r.get(0))
                    .map_err(pg_error("read the state of a run"))
            })
            .await?;
        if !runs {
            self.session.lock().await.take();
            return Err(self.error(
                "a prune --import took events that it counts on: it reads its source again from the start",
            ));
        }
        Ok(Turn {
            writer: self,
            _gate: gate,
        })
    }

    /// The turn and the write of a block that takes nothing from the record.
    pub async fn block(
        &self,
        block: Block,
        checkpoint: impl FnOnce(&BlockAck) -> Checkpoint,
    ) -> Result<BlockAck, Error> {
        self.turn().await?.block(block, checkpoint).await
    }

    /// Sets `keys` in the checkpoint of the run with no block, as the report of a run after its last block.
    pub async fn note(&self, keys: &Checkpoint) -> Result<(), Error> {
        // An object of JSON values always serializes.
        let keys = serde_json::to_string(keys).unwrap_or_default();
        self.on_session("write the checkpoint of a run", async |pg| {
            set_checkpoint(pg, self.job, &keys).await
        })
        .await
    }

    /// Sets the job row `done` and frees the job lock. Every block is on the disk by then: each one waited for that.
    pub async fn finish(self) -> Result<(), Error> {
        let (job, key) = (self.job, lock::Key::import(self.run));
        self.on_session("end the job row", async |pg| {
            pg.batch_execute(&format!(
                "UPDATE job SET state = 'done', ended = now() WHERE id = {job}; SELECT pg_advisory_unlock({})",
                key.sql()
            ))
            .await
            .map_err(pg_error("end the job row"))
        })
        .await
    }

    async fn write(
        &self,
        mut epoch: Epoch,
        checkpoint: impl FnOnce(&BlockAck) -> Checkpoint,
    ) -> Result<BlockAck, Error> {
        let mut since = self.disk.since();
        // Before the number is taken: while it is open, the walk by arrival ends below it.
        self.copy_registry(&epoch).await?;
        let keys: Vec<Key> = epoch.bodies.iter().map(|b| b.row.key()).collect();
        let (new, richer) = epoch.keep_richer(fallback::stored(&self.ch, &keys).await?);
        self.name_meta_kinds(&epoch).await?;

        let start = Instant::now();
        let writer = BodyWriter::Import(self.run);
        let authors = epoch.authors();
        // The clock is read on the session, so the numbers of blocks beside each other rise in the order of their seals:
        // the day closure rests on it (docs/spec/statistics.md#day-job).
        let (sealed, number) = self
            .on_session("take an epoch number", async |pg| {
                let sealed = self.clock.now_ms();
                let number = open_epoch::take(pg, writer, sealed, &authors).await?;
                Ok((sealed, number))
            })
            .await?;
        epoch.number = number;
        epoch.seal(sealed, sealed);
        for s in epoch.sightings.values_mut() {
            s.src = self.run.get();
        }
        let epoch = &epoch;
        let mut wait = RETRY_FIRST;
        // ClickHouse still shows the rows that a failed call lost, so a next run would find these bodies stored: the block
        // goes out again here, whole and under its number, until a call ends well.
        while let Err(e) = self.send(epoch, since).await {
            match e {
                Error::DiskSync { .. } => again(e, epoch.number, &mut wait).await?,
                e => return Err(e),
            }
            since = self.disk.since();
            {
                // Not `of_source`: a block beside this one can count on a relay that this one copied and does not cite.
                let mut copied = self.copied.lock().await;
                copied.relays.clear();
                copied.hosts.clear();
            }
            self.copy_registry(epoch).await?;
        }
        // No body of it came `Unsure`: the import read its keys.
        let found = &Found::new();
        let rows = epoch.rows(found);
        let ack = BlockAck {
            epoch: epoch.number,
            new,
            new_lean: epoch.new_at(Level::Lean),
            new_meta: epoch.new_at(Level::Meta),
            richer,
            known: count(keys.len()) - new - richer,
            sightings: count(epoch.sightings.len()),
        };
        // An object of JSON values always serializes.
        let checkpoint = serde_json::to_string(&checkpoint(&ack)).unwrap_or_default();
        let chain_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.on_session("acknowledge a block", async |pg| {
            acknowledge(pg, writer, epoch, chain_ms, self.job, &checkpoint).await
        })
        .await?;
        tracing::debug!(
            run = self.run,
            epoch = epoch.number,
            rows,
            chain_ms,
            "import block acknowledged"
        );
        Ok(ack)
    }

    /// The rows of `epoch` in the order of the chain. The bodies, and what was written since `since`, go onto the disk before
    /// a sighting speaks for them, as in an epoch of history: else a cut leaves an id that is known and has no body.
    async fn send(&self, epoch: &Epoch, since: Since) -> Result<(), Error> {
        let found = &Found::new();
        self.insert("by_arrival", &by_arrival_rows(epoch, found))
            .await?;
        let bodies: Vec<&EventRow> = epoch.bodies.iter().map(|b| &b.row).collect();
        self.insert_refs("events", &bodies).await?;
        self.wait_for_disk(since).await?;
        let sightings: Vec<&SightingRow> = epoch.sightings.values().collect();
        let (id_index, tags) = (id_index_rows(epoch, found), tag_rows(epoch, found));
        let (by_time, by_author) = (by_time_rows(epoch, found), by_author_rows(epoch, found));
        tokio::try_join!(
            self.insert_refs("sightings", &sightings),
            self.insert("id_index", &id_index),
            self.insert("tags", &tags),
            self.insert("by_time", &by_time),
            self.insert("by_author", &by_author),
        )?;
        self.wait_for_disk(since).await
    }

    /// A call for the rows since `since`; blocks beside each other that wait together share one. `waits_for_disk` says since
    /// when no call has ended well.
    async fn wait_for_disk(&self, since: Since) -> Result<(), Error> {
        let waits = || {
            self.waits_for_disk
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        waits().get_or_insert_with(SystemTime::now);
        self.disk.sync(since).await?;
        *waits() = None;
        Ok(())
    }

    /// Passes when no session holds `prune_pause`, and keeps the pause of a later block out until the guard goes.
    async fn pass_the_gate(&self) -> Result<RwLockReadGuard<'_, ()>, Error> {
        let open = self.gate.read().await;
        if !self.prune_pause().await? {
            return Ok(open);
        }
        drop(open);
        // Alone once the blocks in flight have ended.
        let alone = self.gate.write().await;
        while self.prune_pause().await? {
            tracing::info!(
                run = self.run,
                "the import waits: a prune holds prune_pause"
            );
            self.wait_unlocked().await?;
        }
        Ok(alone.downgrade())
    }

    /// Waits until no session holds `prune_pause`, with the job lock free, and takes the lock again. The session is back
    /// in its place only with the lock: an error, or a caller that drops the call, ends the run.
    async fn wait_unlocked(&self) -> Result<(), Error> {
        let mut session = self.session.lock().await;
        let lock = session.take().ok_or_else(|| self.ended())?;
        self.answer(
            "free the job lock",
            lock.unlock("free the job lock for a prune"),
        )
        .await?;
        let pause = lock::Key::PRUNE_PAUSE;
        while self
            .answer("read prune_pause", lock::held(&lock.pg, &pause))
            .await?
        {
            tokio::time::sleep(POLL).await;
        }
        let taken = self.answer("take the job lock", lock.lock_within(LOCK_WAIT));
        if !taken.await? {
            return Err(self.error("another process took it during the pause of a prune"));
        }
        *session = Some(lock);
        Ok(())
    }

    /// Whether a session holds `prune_pause`, read on the session of the job lock.
    async fn prune_pause(&self) -> Result<bool, Error> {
        self.on_session("read prune_pause", async |pg| {
            lock::held(pg, &lock::Key::PRUNE_PAUSE).await
        })
        .await
    }

    /// The copies of the relays that the sightings cite, and of their hosts, before the first row that cites them.
    async fn copy_registry(&self, epoch: &Epoch) -> Result<(), Error> {
        let mut copied = self.copied.lock().await;
        let mut relays = epoch.relays();
        if relays.is_subset(&copied.relays) {
            return Ok(());
        }
        relays.extend(&copied.of_source);
        let known = (&copied.relays, &copied.hosts);
        let (hosts, relays) = self
            .on_session("read the registry rows", async |pg| {
                registry_rows(pg, &relays, HashMap::new(), known).await
            })
            .await?;
        self.insert("hosts", &hosts).await?;
        copied.hosts.extend(hosts.iter().map(|h| h.id));
        self.insert("relays", &relays).await?;
        copied.relays.extend(relays.iter().map(|r| r.id));
        Ok(())
    }

    /// Puts the kinds of the bodies at `meta` that `keep_richer` left into the `imports` row of the run, before the
    /// first of these bodies is written: they have no tags, so from there no answer counts the tags of these kinds as
    /// whole (docs/spec/data.md#import-meta-kinds).
    async fn name_meta_kinds(&self, epoch: &Epoch) -> Result<(), Error> {
        let meta = level_value(Level::Meta);
        let kinds = epoch.bodies.iter().filter(|b| Some(b.row.level) == meta);
        let kinds: BTreeSet<u16> = kinds.map(|b| b.row.kind).collect();
        let mut named = self.meta_kinds.lock().await;
        if kinds.iter().all(|kind| named.contains(kind)) {
            return Ok(());
        }
        let row: Option<Vec<Option<u16>>> = self
            .ch
            .query("SELECT meta_kinds FROM imports FINAL WHERE id = ?")
            .bind(self.run.get())
            .fetch_optional()
            .await
            .map_err(ch_error("read the imports row"))?;
        let row = row.ok_or_else(|| self.error("it has no row in imports"))?;
        named.extend(row.into_iter().flatten());
        let new: Vec<u16> = kinds
            .into_iter()
            .filter(|kind| !named.contains(kind))
            .collect();
        if !new.is_empty() {
            self.prove().await?;
            // The row keeps its version, `ended`: of two rows with one version the later insert wins.
            self.ch
                .query(
                    "INSERT INTO imports SELECT * REPLACE (arrayConcat(meta_kinds, ?) AS meta_kinds) \
                     FROM imports FINAL WHERE id = ?",
                )
                .with_setting("query_id", self.ids.next())
                .bind(&new)
                .bind(self.run.get())
                .execute()
                .await
                .map_err(|e| {
                    self.ids
                        .error(&format!("name the meta kinds of import {}", self.run), e)
                })?;
            named.extend(new);
        }
        Ok(())
    }

    async fn insert<T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        table: &'static str,
        rows: &[T],
    ) -> Result<(), Error> {
        self.insert_refs(table, &rows.iter().collect::<Vec<_>>())
            .await
    }

    /// One INSERT of `rows` into `table` with an import id of its own, with no deadline; none when there is no row. It
    /// goes out only after an answer on the session of the job lock: an import that lost that session sends nothing more
    /// (docs/spec/data.md#writer-stopped).
    async fn insert_refs<T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        table: &'static str,
        rows: &[&T],
    ) -> Result<(), Error> {
        if rows.is_empty() {
            return Ok(());
        }
        self.prove().await?;
        send(&self.ch, table, rows, self.ids.next())
            .await
            .map_err(|e| {
                self.ids
                    .error(&format!("insert {table} of import {}", self.run), e)
            })
    }

    /// An answer on the session of the job lock.
    async fn prove(&self) -> Result<(), Error> {
        self.on_lock("prove the job lock", async |lock| {
            lock.prove("prove the job lock of the import").await
        })
        .await
    }

    /// `on_lock` with the client of the session.
    async fn on_session<T>(
        &self,
        at: &str,
        call: impl AsyncFnOnce(&mut Client) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.on_lock(at, async |lock| call(&mut lock.pg).await)
            .await
    }

    /// Runs `call` on the session of the job lock, one call at a time. An error, no answer in `COMMIT_CEILING`, or a
    /// caller that drops the call, ends the run: what the session holds is not known then, so nothing more goes out
    /// after it.
    async fn on_lock<T>(
        &self,
        at: &str,
        call: impl AsyncFnOnce(&mut JobLock) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut session = self.session.lock().await;
        let mut lock = session.take().ok_or_else(|| self.ended())?;
        let answer = self.answer(at, call(&mut lock)).await?;
        *session = Some(lock);
        Ok(answer)
    }

    /// The answer of `request`; an error with none in `COMMIT_CEILING`.
    async fn answer<T>(
        &self,
        at: &str,
        request: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        tokio::time::timeout(COMMIT_CEILING, request)
            .await
            .unwrap_or_else(|_| {
                Err(Error::Timeout {
                    at: format!("{at} of import {}", self.run),
                    after_s: COMMIT_CEILING.as_secs(),
                })
            })
    }

    fn ended(&self) -> Error {
        self.error("it has ended: a request or a block failed")
    }

    fn error(&self, reason: &'static str) -> Error {
        Error::Import {
            run: self.run,
            reason,
        }
    }
}
