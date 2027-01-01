//! The writer of one import run: the one door by which the events of another source, and what it says of their relays,
//! enter the record beside a running collect. Each block is an epoch of the writer `import:<run>`: its number, the rule in
//! force and what the record knows by then, the tray, then the tables as the chain writes them, and one PostgreSQL
//! transaction. Every copy has `import_id` = the run, so a run is counted apart and undone again. A block that was cut is
//! finished from the tray (`left`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroU16;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::keep::Rule;
use bigbrotr_core::relay_state::IMPORTED;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Method, RelayId, clock};
use serde_json::{Map, Value};
use tokio_postgres::{Client, GenericClient};

use super::{
    COMMIT_CEILING, ChangeRow, Epoch, EventRow, Found, ImportIds, PresenceChange, by_arrival_rows,
    copied_ids, ids_rows, insert_client, left, registry_rows, send, send_tray_events, tray_copies,
    tray_events,
};
use crate::chain::{Clock, RETRY_FIRST, Wall, again};
use crate::dedupe::fallback::{self, Key};
use crate::dedupe::known;
use crate::disk_sync::{DiskSync, Since};
use crate::door;
use crate::pg::lock::{self, JobLock};
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::{batch, job, registry, removal};
use crate::{Error, Store, count, pg_error};

/// The longest wait for the job lock of a run. `maintain` holds it for milliseconds at a tick
/// (`Store::free_stopped_writers`); a process that writes the run holds it to its end.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// The longest wait of a run that goes on for the inserts of its earlier process.
const STOP_WAIT: Duration = Duration::from_secs(300);
/// The time between two reads of a wait.
const POLL: Duration = Duration::from_millis(200);
/// Why an import that a person took out writes no more.
const UNDONE: &str =
    "it was undone with `bigbrotr remove`; `bigbrotr removed --allow` takes that back";
/// A block that waits for the disk says so to its caller this often.
const DISK_WAITS: Duration = Duration::from_secs(1);

/// The rows of one block of an import, at most 1,000,000 (docs/spec/flow.md#epoch, "Disk stall"). The caller gives a
/// change only with the body of its id, or after it.
pub struct Block(Epoch);

impl Default for Block {
    fn default() -> Block {
        Block(Epoch::new(0))
    }
}

impl Block {
    /// A verified event.
    pub fn push_body(&mut self, a: &Admitted) {
        self.0.body(a.event(), false);
    }

    /// What the source says of an event on the relay with the registry id of the address that it names. How the source
    /// came to know it is no word of ours: here it is an import.
    pub fn push_change(&mut self, c: PresenceChange, relay: RelayId, access: Access) {
        let change = PresenceChange {
            method: Method::Import,
            ..c
        };
        self.0.change(ChangeRow::new(change, relay, access));
    }
}

/// What an acknowledged block wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockAck {
    /// The number of its `batch` row.
    pub epoch: u64,
    /// The bodies of ids that the record did not hold.
    pub new: u64,
    /// The events that the rule in force does not keep, as those that a person removed.
    pub not_kept: u64,
    /// The rows that say on which relay an event was.
    pub copies: u64,
    /// The copies on relays that the source names.
    pub on_relays: u64,
}

/// The progress of a run, as its caller names it. A block sets its keys and leaves the others. `NAME` is the writer's own.
pub type Checkpoint = Map<String, Value>;

/// The key of a checkpoint that says what the run reads: `{"name": "jsonl:<name>"}`.
const NAME: &str = "source";

/// The network of the pseudo relay of an import, and the start of its URL.
const PSEUDO: &str = "import";

/// The import of a name, as an earlier process left it.
#[derive(Clone, Debug)]
pub struct Earlier {
    pub run: NonZeroU16,
    /// It read to its end all that it was given.
    pub is_done: bool,
    /// Empty when it has to read from the start again.
    pub checkpoint: Checkpoint,
}

/// What an import brought so far, for its row in `imports`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Brought {
    pub events: u64,
    pub copies: u64,
    pub rejected: u64,
}

/// The writer of the import run `run`, from `Store::import` to `finish`: one block after the other. The first error, or a
/// call that its caller drops, ends the run: the writer lets go of its session, so the job lock is free and no later
/// insert goes out (docs/spec/data.md#writer-stopped); the job row stays `running`, and `Store::import` of the same run
/// goes on from the last checkpoint.
pub struct ImportWriter {
    run: NonZeroU16,
    job: i64,
    checkpoint: Checkpoint,
    ch: crate::client::Client,
    disk: DiskSync,
    clock: Arc<dyn Clock>,
    ids: ImportIds,
    /// The session of the job lock: every PostgreSQL request of the run goes on it. A call takes it, and gives it back at
    /// its good end. `None` once the run has ended.
    session: Option<JobLock>,
    /// The relays and the hosts with a copy in ClickHouse.
    relays: HashSet<u32>,
    hosts: HashSet<u32>,
    /// The pseudo relay of a named import, `import:<name>`: each of its events has a copy there.
    own: RelayId,
    /// The relays that the source names, by their URL (`ImportWriter::relays`).
    named: HashMap<RelayUrl, RelayId>,
    /// The events of a cut block that were stored from the tray, and that no block of the caller has counted.
    finished: u64,
    /// The rule in force, and the `rules_version` that it is of.
    rule: (Rule, i64),
}

impl Store {
    /// The writer of the import run `run` (`imports.id`, taken from the sequence `import_id`). It takes the job lock
    /// `import:<run>`, writes the `running` row of the job or takes over the row of an earlier process, waits until no
    /// insert of that process runs, and finishes the blocks that it left open. A run that does not go on starts at the
    /// checkpoint `first`; the statement that sets the row `running` writes it, so a stop at any moment leaves a row that
    /// names its source. An error while another process holds the lock, and when the import was undone: nothing is written.
    /// An error too when an earlier insert outlasts the wait, and the job row is `running` by then.
    pub async fn import(&self, run: NonZeroU16, first: &Checkpoint) -> Result<ImportWriter, Error> {
        let ended = |reason| Error::Import { run, reason };
        let mut lock = JobLock::take_within(self, lock::Key::import(run), LOCK_WAIT)
            .await?
            .ok_or_else(|| ended("another process writes it"))?;
        if removal::is_undone(&lock.pg, run).await? {
            return Err(ended(UNDONE));
        }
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
        left::finish(&ch, &ids, &mut lock.pg, &self.disk).await?;
        let finished = job::finished_of(&lock.pg, job).await?;
        let rule = door::in_force(&lock.pg).await?;
        let (relays, hosts) = copied_ids(&ch).await?;
        Ok(ImportWriter {
            run,
            job,
            checkpoint,
            relays,
            hosts,
            own: RelayId(0),
            named: HashMap::new(),
            finished,
            rule,
            ch,
            disk: self.disk.clone(),
            clock: Arc::new(Wall),
            ids,
            session: Some(lock),
        })
    }
}

impl Store {
    /// The import that has read `name`; `None` for a name that no import has.
    pub async fn import_of(&self, name: &str) -> Result<Option<Earlier>, Error> {
        let lock = JobLock::open(&self.pg_config, lock::Key::IMPORT_NAME).await?;
        earlier(&lock.pg, &source(name)).await
    }

    /// The writer of the import `name`: the one that has the name already, whose checkpoint it goes on from, or a new one
    /// with the next number. `again`: from the start, when it is done. One name is one import, whatever number of files it
    /// reads: each event of it has a copy on the one pseudo relay `import:<name>`, and it is undone as one.
    pub async fn import_named(&self, name: &str, again: bool) -> Result<ImportWriter, Error> {
        let source = source(name);
        // Two processes that start one new name at once would give it two numbers.
        let held = JobLock::take_within(self, lock::Key::IMPORT_NAME, LOCK_WAIT).await?;
        let held = held.ok_or_else(|| Error::Timeout {
            at: "wait for another import that starts".to_owned(),
            after_s: LOCK_WAIT.as_secs(),
        })?;
        let earlier = earlier(&held.pg, &source).await?;
        let run = match &earlier {
            Some(earlier) => earlier.run,
            None => next_run(&held.pg).await?,
        };
        let mut first = earlier
            .filter(|earlier| !(again && earlier.is_done))
            .map(|earlier| earlier.checkpoint)
            .unwrap_or_default();
        first.insert(NAME.to_owned(), serde_json::json!({ "name": source }));
        let mut writer = self.import(run, &first).await?;
        held.release("let the next import start").await?;
        writer.begin(name, &source).await?;
        Ok(writer)
    }
}

/// `imports.source` of the import `name`.
fn source(name: &str) -> String {
    format!("jsonl:{name}")
}

async fn earlier(pg: &Client, source: &str) -> Result<Option<Earlier>, Error> {
    let at = "read the import of a name";
    let row = pg
        .query_opt(
            "SELECT substring(name FROM '^import:([0-9]+)$')::bigint, state, checkpoint::text FROM job \
             WHERE starts_with(name, 'import:') AND checkpoint -> 'source' ->> 'name' = $1 ORDER BY id DESC LIMIT 1",
            &[&source],
        )
        .await
        .map_err(pg_error(at))?;
    let of_row = |row: &tokio_postgres::Row| {
        let state: String = row.get(1);
        Some(Earlier {
            run: run_number(row.get::<_, Option<i64>>(0)?)?,
            is_done: state == "done",
            // A `failed` one counts on events that went when it was undone: it reads from the start.
            checkpoint: match state.as_str() {
                "failed" => Checkpoint::new(),
                _ => serde_json::from_str(row.get(2)).unwrap_or_default(),
            },
        })
    };
    Ok(row.as_ref().and_then(of_row))
}

async fn next_run(pg: &Client) -> Result<NonZeroU16, Error> {
    let at = "take the number of an import";
    let row = pg.query_one("SELECT nextval('import_id')", &[]).await;
    let next: i64 = row.map_err(pg_error(at))?.get(0);
    // The sequence gives 1 to 65,535, and an error after it.
    Ok(run_number(next).unwrap_or(NonZeroU16::MAX))
}

fn run_number(n: i64) -> Option<NonZeroU16> {
    u16::try_from(n).ok().and_then(NonZeroU16::new)
}

fn relay_id(id: i32) -> RelayId {
    RelayId(u32::try_from(id).unwrap_or(0))
}

/// The `job` row of the run, `running`, and its checkpoint: a new row, the row that an earlier process left, or the row
/// of a run that is `done` (`import --again`) or `failed` (`job::import_is_undone`), at `first` again:
/// its caller reads the source from the start. Two keys are the row's own: `started_ms`, when this reading of the source
/// began, and `new`, the events that the run brought in all its readings.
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
                 checkpoint = coalesce(CASE WHEN state = 'running' THEN checkpoint END, \
                   $2::text::jsonb || jsonb_build_object('started_ms', $4::bigint, 'new', coalesce(checkpoint -> 'new', '0'))) \
               WHERE name = $1 RETURNING id, checkpoint), \
             new AS (INSERT INTO job (name, state, started, checkpoint) SELECT $1, 'running', $3::timestamptz, \
                 $2::text::jsonb || jsonb_build_object('started_ms', $4::bigint, 'new', 0) \
               WHERE NOT EXISTS (SELECT 1 FROM job WHERE name = $1) RETURNING id, checkpoint) \
             SELECT id, checkpoint::text FROM old UNION ALL SELECT id, checkpoint::text FROM new",
            &[&name, &first, &clock::now(), &clock::now_ms()],
        )
        .await
        .map_err(pg_error(at))?;
    // This function and `set_checkpoint` alone write the checkpoint: an object.
    let checkpoint = serde_json::from_str(row.get(1)).unwrap_or_default();
    Ok((row.get(0), checkpoint))
}

impl Epoch {
    /// Keeps the bodies whose id is not in `stored`, and returns how many.
    fn keep_new(&mut self, stored: &HashSet<[u8; 32]>) -> u64 {
        self.bodies.retain(|b| !stored.contains(&b.row.id));
        self.index();
        count(self.bodies.len())
    }

    fn on_relays(&self, own: RelayId) -> u64 {
        let named = |c: &&ChangeRow| c.relay_url_id != own.0 && c.change_number == 0;
        count(self.changes.values().filter(named).count())
    }
}

/// The transaction of a block: its `batch` row, the delete of its open number, its `new` events and the checkpoint of the
/// run in its job row.
async fn acknowledge(
    pg: &mut Client,
    writer: BodyWriter,
    epoch: &Epoch,
    chain_ms: u64,
    (job, new, checkpoint): (i64, u64, &str),
) -> Result<(), Error> {
    let at = "acknowledge a block of an import";
    let tx = pg.transaction().await.map_err(pg_error(at))?;
    batch::add(
        &tx,
        writer,
        epoch.number,
        epoch.w_ms,
        epoch.insert_day,
        epoch.rows(&Found::new()),
        chain_ms,
    )
    .await?;
    open_epoch::acknowledged(&tx, epoch.number).await?;
    set_checkpoint(&tx, job, new, checkpoint).await?;
    tx.commit().await.map_err(pg_error(at))
}

/// Sets the keys of `checkpoint`, a JSON object, in the checkpoint of the job row `job`, and counts `new` more events; the
/// other keys stay, but for what `job::finished` left there: this run has taken it up.
async fn set_checkpoint(
    c: &impl GenericClient,
    job: i64,
    new: u64,
    checkpoint: &str,
) -> Result<(), Error> {
    c.execute(
        "UPDATE job SET checkpoint = (checkpoint - 'finished') || $1::text::jsonb \
           || jsonb_build_object('new', (checkpoint ->> 'new')::bigint + $3::bigint) WHERE id = $2",
        &[&checkpoint, &job, &i64::try_from(new).unwrap_or(i64::MAX)],
    )
    .await
    .map_err(pg_error("write the checkpoint of an import"))?;
    Ok(())
}

impl ImportWriter {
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

    /// The number of the import.
    pub fn run(&self) -> NonZeroU16 {
        self.run
    }

    /// The pseudo relay of a named import: its events were found in this import, at the time of the import.
    pub fn own(&self) -> RelayId {
        self.own
    }

    /// The registry ids of the relays that the source names. One that the registry does not hold enters it `dormant`, found
    /// by this import: what its maker knows of its state is no check of ours.
    pub async fn relays(
        &mut self,
        urls: impl Iterator<Item = &RelayUrl>,
    ) -> Result<&HashMap<RelayUrl, RelayId>, Error> {
        /// The new ones of one transaction: about a second of work, so no other writer of one of these URLs waits longer.
        const GROUP: usize = 500;
        let new: BTreeSet<&RelayUrl> = urls.filter(|url| !self.named.contains_key(url)).collect();
        let new: Vec<RelayUrl> = new.into_iter().cloned().collect();
        if !new.is_empty() {
            let mut lock = self.take()?;
            let source = format!("{IMPORTED}{}", self.run);
            for group in new.chunks(GROUP) {
                let entered = registry::bring(&mut lock.pg, group, clock::now(), &source);
                let ids = self.answer("enter the relays of a source", entered).await?;
                let ids = group.iter().cloned().zip(ids.into_iter().map(relay_id));
                self.named.extend(ids);
            }
            self.session = Some(lock);
        }
        Ok(&self.named)
    }

    /// Enters the pseudo relay of the import `name` and its row in `imports`, which names what a copy of it came from. It
    /// has no host and is `dormant` for good: no role connects to it.
    async fn begin(&mut self, name: &str, source: &str) -> Result<(), Error> {
        let lock = self.take()?;
        let url = format!("{PSEUDO}:{name}");
        let of_run = format!("{IMPORTED}{}", self.run);
        let now = clock::now();
        let entered = async {
            lock.pg
                .execute(
                    "INSERT INTO relay_url (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
                     VALUES ($1, 1, $2, 'dormant', $3, $3, $4) ON CONFLICT (url) DO NOTHING",
                    &[&url, &PSEUDO, &now, &of_run],
                )
                .await?;
            let id = "SELECT id FROM relay_url WHERE url = $1";
            lock.pg.query_one(id, &[&url]).await.map(|r| r.get(0))
        };
        let entered = async { entered.await.map_err(pg_error("enter the pseudo relay")) };
        self.own = relay_id(self.answer("enter the pseudo relay", entered).await?);
        self.prove(&lock).await?;
        let at = format!("write the imports row of import {}", self.run);
        self.ch
            .query(
                "INSERT INTO imports (id, job, source, relay_url_id, started) \
                 SELECT ?, ?, ?, ?, fromUnixTimestamp64Milli(?) \
                 WHERE (SELECT count() FROM imports WHERE id = ?) = 0",
            )
            .with_setting("query_id", self.ids.next())
            .bind(self.run.get())
            .bind(self.job)
            .bind(source)
            .bind(self.own.0)
            .bind(clock::now_ms())
            .bind(self.run.get())
            .execute()
            .await
            .map_err(|e| self.ids.error(&at, e))?;
        self.session = Some(lock);
        Ok(())
    }

    /// Writes into the `imports` row what the import brought, and that it has ended.
    pub async fn brought(&mut self, all: Brought) -> Result<(), Error> {
        let lock = self.take()?;
        self.prove(&lock).await?;
        let at = format!("end the imports row of import {}", self.run);
        self.ch
            .query(
                "INSERT INTO imports SELECT * REPLACE (fromUnixTimestamp64Milli(?) AS ended, ? AS events, \
                 ? AS copies, ? AS rejected) FROM imports FINAL WHERE id = ?",
            )
            .with_setting("query_id", self.ids.next())
            .bind(clock::now_ms())
            .bind(all.events)
            .bind(all.copies)
            .bind(all.rejected)
            .bind(self.run.get())
            .execute()
            .await
            .map_err(|e| self.ids.error(&at, e))?;
        self.session = Some(lock);
        Ok(())
    }

    /// Writes one block and acknowledges it. `checkpoint` gives the keys that the block sets in the checkpoint of the run
    /// from what the block wrote, so the counts of a run are as exact as its progress: one transaction holds both. While the
    /// block waits for the disk, `waits` hears since when: a disk that hangs or refuses has no bound here, so the caller
    /// tells the person. An error ends the run, as when a person undid it.
    pub async fn block(
        &mut self,
        block: Block,
        checkpoint: impl FnOnce(&BlockAck) -> Checkpoint,
        waits: impl FnMut(SystemTime),
    ) -> Result<BlockAck, Error> {
        let mut lock = self.take()?;
        let ack = self.write(&mut lock, block.0, checkpoint, waits).await?;
        self.session = Some(lock);
        Ok(ack)
    }

    /// Sets `keys` in the checkpoint of the run with no block, as the report of a run after its last block.
    pub async fn note(&mut self, keys: &Checkpoint) -> Result<(), Error> {
        // An object of JSON values always serializes.
        let keys = serde_json::to_string(keys).unwrap_or_default();
        let lock = self.take()?;
        let set = set_checkpoint(&lock.pg, self.job, 0, &keys);
        self.answer("write the checkpoint", set).await?;
        self.session = Some(lock);
        Ok(())
    }

    /// Sets the job row `done` and frees the job lock. Every block is on the disk by then: each one waited for that.
    pub async fn finish(mut self) -> Result<(), Error> {
        let (job, key) = (self.job, lock::Key::import(self.run));
        let lock = self.take()?;
        let sql = format!(
            "UPDATE job SET state = 'done', ended = to_timestamp({} / 1000.0) WHERE id = {job}; \
             SELECT pg_advisory_unlock({})",
            clock::now_ms(),
            key.sql()
        );
        let done = async {
            let done = lock.pg.batch_execute(&sql).await;
            done.map_err(pg_error("end the job row"))
        };
        self.answer("end the job row", done).await
    }

    /// The session of the job lock, for one call. The call that has an error, or that is dropped, does not give it back:
    /// what the session holds is not known then, so nothing more goes out after it.
    fn take(&mut self) -> Result<JobLock, Error> {
        let ended = self.error("it has ended: a request or a block failed");
        self.session.take().ok_or(ended)
    }

    async fn write(
        &mut self,
        lock: &mut JobLock,
        mut epoch: Epoch,
        checkpoint: impl FnOnce(&BlockAck) -> Checkpoint,
        mut waits: impl FnMut(SystemTime),
    ) -> Result<BlockAck, Error> {
        let mut since = self.disk.since();
        // Before the number is taken: while it is open, the walk by arrival ends below it.
        self.copy_registry(lock, &epoch).await?;
        let start = Instant::now();
        let writer = BodyWriter::Import(self.run);
        let sealed = self.clock.now_ms();
        let number = open_epoch::take(&lock.pg, writer, sealed);
        epoch.number = self.answer("take an epoch number", number).await?;
        epoch.seal(sealed, sealed);
        for c in epoch.changes.values_mut() {
            c.import_id = self.run.get();
        }
        let of_source = count(epoch.bodies.len());
        // Under the number, what is removed and what is known: who removes something later finds the number, and waits.
        self.look_at_the_rule(lock).await?;
        epoch.obey(&self.rule.0);
        let keys: Vec<Key> = epoch.bodies.iter().map(|b| b.row.key()).collect();
        // A copy says that an event is known, never its body alone: that can be one that a removal takes now.
        let known = known::with_copies(&self.ch, &keys).await?;
        let new = epoch.keep_new(&fallback::stored(&self.ch, &known).await?);
        let epoch = &epoch;
        let mut wait = RETRY_FIRST;
        // Its first call counts, also when it failed and the block went out again.
        let mut waited = None;
        // ClickHouse still shows the rows that a failed call lost, so a next run would find these bodies stored: the block
        // goes out again here, whole and under its number, until a call ends well.
        while let Err(e) = self.send(lock, epoch, since, &mut waited, &mut waits).await {
            match e {
                Error::DiskSync { .. } => again(e, epoch.number, &mut wait).await?,
                e => return Err(e),
            }
            since = self.disk.since();
            // The call can have lost the copies too.
            self.relays.clear();
            self.hosts.clear();
            self.copy_registry(lock, epoch).await?;
        }
        // No body of it came `Unsure`: the import read its keys.
        let found = &Found::new();
        let rows = epoch.rows(found);
        // The run reads a cut block again: what came in from the tray is known by now, and was new then.
        let finished = self.finished.min(count(keys.len()) - new);
        let ack = BlockAck {
            epoch: epoch.number,
            new: new + finished,
            not_kept: of_source - count(keys.len()),
            copies: count(epoch.changes.len()),
            on_relays: epoch.on_relays(self.own),
        };
        // An object of JSON values always serializes.
        let checkpoint = serde_json::to_string(&checkpoint(&ack)).unwrap_or_default();
        let chain_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let of_run = (self.job, new, &*checkpoint);
        let written = acknowledge(&mut lock.pg, writer, epoch, chain_ms, of_run);
        self.answer("acknowledge a block", written).await?;
        self.finished = 0;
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
    /// a row says where they are, as in an epoch of history: else a cut leaves an id that is known and has no body.
    async fn send(
        &self,
        lock: &JobLock,
        epoch: &Epoch,
        since: Since,
        waited: &mut Option<SystemTime>,
        waits: &mut impl FnMut(SystemTime),
    ) -> Result<(), Error> {
        let found = &Found::new();
        // The tray first and on the disk: after a power cut too it names all that a table can hold of the block.
        let copies = tray_copies(epoch.changes.values(), epoch.number);
        self.insert(lock, "tray_copy_changes", &copies).await?;
        let events = tray_events(epoch.bodies.iter(), epoch.number, Some(self.run));
        if !events.is_empty() {
            self.prove(lock).await?;
            send_tray_events(&self.ch, &events, self.ids.next())
                .await
                .map_err(|e| self.failed("tray_events", e))?;
        }
        drop((copies, events));
        self.wait_for_disk(since, waited, waits).await?;
        self.insert(lock, "by_arrival", &by_arrival_rows(epoch, found))
            .await?;
        let bodies: Vec<&EventRow> = epoch.bodies.iter().map(|b| &b.row).collect();
        self.insert_refs(lock, "events", &bodies).await?;
        self.wait_for_disk(since, waited, waits).await?;
        let changes: Vec<&ChangeRow> = epoch.changes.values().collect();
        let ids = ids_rows(epoch, found);
        tokio::try_join!(
            self.insert_refs(lock, "copy_changes", &changes),
            self.insert(lock, "ids", &ids),
        )?;
        self.wait_for_disk(since, waited, waits).await
    }

    /// A call for the rows since `since`. `waited`: since when no call has ended well, which `waits` hears.
    async fn wait_for_disk(
        &self,
        since: Since,
        waited: &mut Option<SystemTime>,
        waits: &mut impl FnMut(SystemTime),
    ) -> Result<(), Error> {
        let began = *waited.get_or_insert_with(clock::now);
        let mut synced = pin!(self.disk.sync(since));
        loop {
            waits(began);
            if let Ok(synced) = tokio::time::timeout(DISK_WAITS, &mut synced).await {
                synced?;
                *waited = None;
                return Ok(());
            }
        }
    }

    /// The copies of the relays that the rows cite, and of their hosts, before the first row that cites them.
    async fn copy_registry(&mut self, lock: &JobLock, epoch: &Epoch) -> Result<(), Error> {
        let relays = epoch.relays();
        if relays.is_subset(&self.relays) {
            return Ok(());
        }
        let known = (&self.relays, &self.hosts);
        let rows = registry_rows(&lock.pg, &relays, HashMap::new(), known);
        let (hosts, relays) = self.answer("read the registry rows", rows).await?;
        self.insert(lock, "hosts", &hosts).await?;
        self.hosts.extend(hosts.iter().map(|h| h.id));
        self.insert(lock, "relay_urls", &relays).await?;
        self.relays.extend(relays.iter().map(|r| r.id));
        Ok(())
    }

    /// Reads the rule again when it changed; an error once the import is undone.
    async fn look_at_the_rule(&mut self, lock: &JobLock) -> Result<(), Error> {
        let version = self
            .answer("read the rule", removal::version(&lock.pg))
            .await?;
        if version == self.rule.1 {
            return Ok(());
        }
        let undone = removal::is_undone(&lock.pg, self.run);
        if self.answer("read the rule", undone).await? {
            return Err(self.error(UNDONE));
        }
        self.rule = self
            .answer("read the rule", door::in_force(&lock.pg))
            .await?;
        Ok(())
    }

    async fn insert<T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        lock: &JobLock,
        table: &'static str,
        rows: &[T],
    ) -> Result<(), Error> {
        self.insert_refs(lock, table, &rows.iter().collect::<Vec<_>>())
            .await
    }

    /// One INSERT of `rows` into `table` with an import id of its own, with no deadline; none when there is no row. It
    /// goes out only after an answer on the session of the job lock: an import that lost that session sends nothing more
    /// (docs/spec/data.md#writer-stopped).
    async fn insert_refs<T: clickhouse::RowOwned + clickhouse::RowWrite>(
        &self,
        lock: &JobLock,
        table: &'static str,
        rows: &[&T],
    ) -> Result<(), Error> {
        if rows.is_empty() {
            return Ok(());
        }
        self.prove(lock).await?;
        send(&self.ch, table, rows, self.ids.next())
            .await
            .map_err(|e| self.failed(table, e))
    }

    fn failed(&self, table: &str, e: clickhouse::error::Error) -> Error {
        self.ids
            .error(&format!("insert {table} of import {}", self.run), e)
    }

    /// An answer on the session of the job lock.
    async fn prove(&self, lock: &JobLock) -> Result<(), Error> {
        let proof = lock.prove("prove the job lock of the import");
        self.answer("prove the job lock", proof).await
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

    fn error(&self, reason: &'static str) -> Error {
        Error::Import {
            run: self.run,
            reason,
        }
    }
}
