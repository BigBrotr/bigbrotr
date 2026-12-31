//! The 10 s tick of maintain (docs/spec/code.md#roles): the schema lock and a `migrate` that announces itself, the
//! repair check after an unclean stop (docs/spec/data.md#unclean-stop, steps 1 and 2), the release of the epoch numbers
//! of the writers that have stopped (docs/spec/flow.md#epoch-number, rule 3), the alert rules and where they go
//! (docs/spec/flow.md#alerts), the engine refusal of `disk_free_min` (docs/spec/flow.md#disk), how far the jobs
//! are behind (`lag`), the start of a due job (`jobs`), and the status row of maintain. Each step that fails is logged
//! and tried again at the next tick: one failed read never stops the others. The clock is the caller's, so a test
//! drives the tick over any span of time.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use bigbrotr_core::RelayId;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{FailedTable, NextJob, RankStatus, RankSurface, VerdictState};
use bigbrotr_core::num::whole;
use bigbrotr_core::url::canonical;
use bigbrotr_jobs::graph;
use bigbrotr_jobs::io::keep;
use bigbrotr_jobs::stats::failed::{self, Standing};
use bigbrotr_query::search::TEXT_INDEX;
use bigbrotr_store::applied::{ENGINES, LOADED};
use bigbrotr_store::canon;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::{self, DiskFreeMin, Guards};
use bigbrotr_store::engines::LastLook;
use bigbrotr_store::governor;
use bigbrotr_store::lookup;
use bigbrotr_store::migrations::{self, SchemaLock};
use bigbrotr_store::ops::backup::verify;
use bigbrotr_store::ops::doctor;
use bigbrotr_store::ops::repair::{self, Blocks};
use bigbrotr_store::pg::rows::alert_state::Alert;
use bigbrotr_store::pg::rows::open_epoch::BodyWriter;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::pg::rows::status_hour::{Hour, Samples, hour_of};
use bigbrotr_store::{Error, Store};
use tokio::task::JoinHandle;

use crate::alerts::notify::{Courier, Sent};
use crate::alerts::{
    self, BACKUP_LATE_MS, BACKUP_STANDS_MS, Backup, Behind, Beside, Busy, Change, Evaluation,
    Inputs, Previous, RelayDown,
};
use crate::config::FromKeys;
use crate::date::unix_ms;
use crate::heartbeat::silent;
use crate::maintain::jobs::Jobs;
use crate::maintain::lag::Lag;
use crate::status::{
    self, BACKUP_TARGET, COUNTING, EVALUATED, FAILED, KEEP, MIGRATION, PENDING, RANK, REFETCH,
    SETUP, STALE_MS, WAITING, WAITS, WAITS_FOR_SPACE, setup_gaps,
};

/// The name of maintain on the connection of its schema lock.
const ROLE: &str = "maintain";
/// The longest wait for the schema lock in a tick: a `migrate` that applies holds it, and the tick never waits for it.
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(1);
/// Before the ledgers of the migrations are read under the schema lock.
pub(crate) const NOT_READ: &str = "it has not read the schema under its lock yet";

/// What `Store::free_stopped_writers` gives.
pub(crate) type Released = Vec<(BodyWriter, Result<u64, Error>)>;

/// What maintain keeps from one tick to the next.
pub(crate) struct Maintain<'a> {
    pub(crate) store: &'a Store,
    pub(crate) coordination: Coordination,
    pub(crate) keys: FromKeys,
    /// The canonical URLs of an explicit `[collect] relays` list; `None` without one.
    pub(crate) listed: Option<BTreeSet<String>>,
    /// The kind of the backup target (`Address::kind`; `unknown` for a value that names none); `None` with no target:
    /// the backup rules do not exist.
    pub(crate) target: Option<&'static str>,
    pub(crate) disk_free_min: DiskFreeMin,
    /// The free-space thresholds of the last evaluation; `None` before one that had the row of a governor.
    pub(crate) guards: Option<Guards>,
    /// The boot id of the host; `None` when this host gives none, so the repair check does not run.
    pub(crate) boot_id: Option<String>,
    /// The sync that runs beside the ticks.
    pub(crate) sync: Option<JoinHandle<Result<Blocks, Error>>>,
    /// The release of the stopped writers that runs beside the ticks.
    pub(crate) release: Option<JoinHandle<Result<Released, Error>>>,
    /// Why this maintain ends after the tick: `migrate` turned the synced inserts off beside it and it makes no call, so
    /// the rows of its jobs would not be safe. Its next start proves the disk again.
    pub(crate) ends: Option<Error>,
    pub(crate) since: SystemTime,
    /// The hash of what this maintain runs (`config::Start`).
    pub(crate) config: String,
    /// The hash of what ClickHouse started with, at the last tick that it answered.
    pub(crate) clickhouse: Option<String>,
    /// The state of the rules after the last evaluation, and the targets of their posts.
    pub(crate) previous: Previous,
    pub(crate) courier: Courier,
    /// `previous` holds what `alert_state` held at the start. Before a tick read it no rule is evaluated, so no blank
    /// state is ever written over it.
    pub(crate) loaded: bool,
    /// The rows of `alert_state` as this process last read or wrote them.
    pub(crate) stored: Vec<Alert>,
    /// The changes of an earlier process that no post delivered: they go out with the first evaluation.
    pub(crate) undelivered: Vec<Change>,
    /// The UTC hour, in hours since 1970, whose row is written, and the samples that this process gave it
    /// (docs/spec/flow.md#hours).
    pub(crate) hour: Option<(i32, Samples)>,
    /// The shared schema lock; `None` while a `migrate` is announced, or before the first tick took it.
    pub(crate) lock: Option<SchemaLock>,
    /// PostgreSQL did not give the lock at this tick, with no `migrate` that is announced.
    pub(crate) waits: bool,
    /// The tick that took `lock`, Unix ms.
    pub(crate) locked_ms: i64,
    /// The longest wait for the lock in one tick (`LOCK_WAIT`), and for the cancel of a job before the lock goes.
    pub(crate) lock_wait: Duration,
    /// `heartbeat::ANSWER_WAIT`.
    pub(crate) answer_wait: Duration,
    /// The first of the last ticks that ClickHouse did not answer, Unix ms; `None` after one that it answered. Counted
    /// over ticks, so the time that maintain itself was held is no silence of the engine.
    pub(crate) silent_ms: Option<i64>,
    /// The aliases whose chain has no end, by the last look at them.
    pub(crate) chains: canon::Chains,
    /// The last tick that evaluated the rules, Unix ms: `status` says `ok` only beside a new one.
    pub(crate) evaluated_ms: Option<i64>,
    pub(crate) lag: Lag,
    /// The last look at the engines, which `/readyz` gives.
    pub(crate) engines: LastLook,
    /// Why the schema is not known to be that of this binary: read at each tick of a hold of `lock` until it is.
    pub(crate) unproven: Option<String>,
    /// What `lag` read at the tick before; `None` when it read nothing.
    pub(crate) behind: Option<Behind>,
    pub(crate) jobs: Jobs,
}

/// ClickHouse for one tick. A step may be slow for as long as the engine answers `SELECT 1` beside it and takes the
/// statement of the step; once it has not, the step is dropped and no later one of the tick asks. So a held engine costs a
/// tick two waits, never the tick, and `EngineDown` or `ClickHouseBusy` counts it (docs/spec/flow.md#who-watches). Every
/// step that is dropped is done again at a later tick.
struct Engine<'a> {
    store: &'a Store,
    wait: Duration,
    held: Option<EngineHeld>,
}

/// Why a tick asks ClickHouse nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineHeld {
    /// It gave no answer.
    Silent,
    /// It answers, and refuses the statements of the tick: it runs as many as it takes.
    Busy,
}

impl Engine<'_> {
    /// `None`: the engine does not answer, or takes no statement.
    async fn of<T>(&mut self, step: impl Future<Output = T>) -> Option<T> {
        if self.held.is_some() {
            return None;
        }
        let (store, wait) = (self.store, self.wait);
        let waited_ms = i64::try_from(wait.as_millis()).unwrap_or(i64::MAX);
        // An error is an answer: the step on such an engine ends by itself.
        let holds = async move {
            loop {
                tokio::time::sleep(wait).await;
                let since = store.refused_since_ms();
                if since.is_some_and(|ms| clock::now_ms() - ms >= waited_ms) {
                    return EngineHeld::Busy;
                }
                if tokio::time::timeout(wait, store.clickhouse_answers())
                    .await
                    .is_err()
                {
                    return EngineHeld::Silent;
                }
            }
        };
        let held = tokio::select! {
            biased;
            done = step => return Some(done),
            held = holds => held,
        };
        self.held = Some(held);
        let why = match held {
            EngineHeld::Silent => "ClickHouse does not answer",
            EngineHeld::Busy => "ClickHouse runs as many statements as it takes",
        };
        tracing::warn!(waited = ?wait, "{why}: this tick asks it nothing more");
        None
    }

    /// What ClickHouse says at the end of the tick; `None` when it is silent. One that is busy answers.
    async fn answers(&self) -> Option<Result<(), Error>> {
        match self.held {
            Some(EngineHeld::Silent) => None,
            _ => tokio::time::timeout(self.wait, self.store.clickhouse_answers())
                .await
                .ok(),
        }
    }
}

impl Maintain<'_> {
    /// The tick at `now`, and its end in the status row when both engines answer then.
    pub(crate) async fn tick(&mut self, now: SystemTime) {
        let mut engine = Engine {
            store: self.store,
            wait: self.answer_wait,
            held: None,
        };
        // On the heap: each step waits beside the watch of the engine, which makes the future of a tick large.
        Box::pin(self.steps(now, &mut engine)).await;
        let answered = match engine.answers().await {
            Some(Ok(())) => {
                let hash = engine.of(self.store.clickhouse_loaded()).await;
                self.clickhouse = hash.and_then(Result::ok).flatten();
                self.silent_ms = None;
                self.status(now, self.state()).await
            }
            no => {
                self.clickhouse = None;
                self.silent_ms.get_or_insert(unix_ms(now));
                match no {
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "ClickHouse did not answer at the end of the tick");
                        Err(e.line())
                    }
                    _ => Err(silent("ClickHouse", self.answer_wait)),
                }
            }
        };
        self.engines.looked(answered.and(self.proven()));
        let verdict = self.verdict(now).await;
        self.courier.metrics.verdict.set(verdict);
    }

    /// What the last sync put on the disk (`repair::synced`), at the first tick after its end, which starts the next one.
    /// On a slow disk one goes on over many ticks, and none waits for it.
    async fn synced(&mut self) -> Option<Blocks> {
        if self.sync.as_ref().is_some_and(|runs| !runs.is_finished()) {
            return None;
        }
        let next = tokio::spawn(repair::synced(self.store));
        match self.sync.replace(next)?.await.ok()? {
            Ok(blocks) => Some(blocks),
            Err(e @ Error::NotSynced { .. }) => {
                self.ends = Some(e);
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "the disk did not take what ClickHouse merged; the next sync runs now");
                None
            }
        }
    }

    /// Logs what the last release of stopped writers did, at the first tick after its end, and starts the next one. One
    /// writes a few slices of the block of a stopped import, and on a slow disk that takes minutes.
    async fn released(&mut self, now: SystemTime) {
        if self.releases() {
            return;
        }
        let next = self.jobs.release(now);
        let Some(last) = self.release.replace(next) else {
            return;
        };
        match last.await {
            Ok(Ok(writers)) => {
                for (writer, freed) in writers {
                    match freed {
                        Ok(numbers) => {
                            tracing::info!(%writer, numbers, "open epoch numbers of a stopped writer released");
                        }
                        Err(e) => {
                            tracing::warn!(%writer, error = %e, "the open epoch numbers of a writer were not released; the next release tries again");
                        }
                    }
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "the writers of the open epoch numbers were not read; the next release reads them")
            }
            Err(e) => tracing::warn!(error = %e, "the release of the stopped writers ended early"),
        }
    }

    fn releases(&self) -> bool {
        let release = self.release.as_ref();
        release.is_some_and(|runs| !runs.is_finished())
    }

    fn proven(&self) -> Result<(), String> {
        self.unproven.clone().map_or(Ok(()), Err)
    }

    /// Reads whether the schema is that of this binary, in the ledgers of both engines. This is also the first look of a
    /// run at them, so `/readyz` does not wait for the end of a long tick.
    async fn ledgers(&mut self, engine: &mut Engine<'_>) {
        let Some(lock) = &self.lock else { return };
        self.unproven = match engine.of(lock.pending(self.store)).await {
            Some(Ok(pending)) if pending.is_empty() => None,
            Some(Ok(_)) => Some(migrations::OTHER_SCHEMA.to_owned()),
            Some(Err(e)) => Some(e.line()),
            None => Some(silent("ClickHouse", self.answer_wait)),
        };
        self.engines.looked(self.proven());
    }

    fn state(&self) -> State {
        if self.jobs.running() {
            State::Running
        } else {
            State::Idle
        }
    }

    /// The steps of the tick at `now`. The status row of maintain goes first: the rules then read its heartbeat of this
    /// tick, never the row of a run before a restart. Without the schema lock a `migrate` waits or applies, and only the
    /// status row is written (docs/spec/deploy.md#upgrade, step 2): a change that a tick posts and does not store is
    /// unknown to the maintain that Compose starts next, which would post no end of it, or its start again.
    async fn steps(&mut self, now: SystemTime, engine: &mut Engine<'_>) {
        let now_ms = unix_ms(now);
        // First: the engines on a full disk can be slow or gone, and each other step asks one.
        self.full_disk(now_ms);
        self.jobs.reap(now_ms).await;
        self.last_row().await;
        let _ = self.status(now, self.state()).await;
        self.schema(now_ms).await;
        self.answers();
        if self.lock.is_none() {
            return;
        }
        if self.unproven.is_some() {
            self.ledgers(engine).await;
        }
        let on_disk = match engine.held {
            None => self.synced().await,
            Some(_) => None,
        };
        if let Some(boot_id) = &self.boot_id {
            match engine
                .of(repair::run(self.store, boot_id, on_disk, now))
                .await
            {
                Some(Ok(c)) => {
                    if !c.cut.is_empty() {
                        tracing::info!(parts = ?c.cut, "parts that a stop of the host cut are removed: nothing in them was acknowledged");
                    }
                    if !c.took.is_empty() {
                        tracing::warn!(parts = ?c.took, "ClickHouse can no longer read these parts, which no sync is known to cover: they are out of their tables, in the folder `detached`, and rows can be missing; a rebuild that failed on one goes on now");
                        self.jobs.part_is_out(now_ms);
                    }
                    if !c.queued.is_empty() {
                        tracing::warn!(queued = ?c.queued, "ClickHouse set aside a damaged part of these tables: they are built again");
                    }
                    if !c.runs.is_empty() {
                        tracing::warn!(runs = ?c.runs, "a part of a run of the ranking was broken: the run is dropped whole");
                        self.jobs.lost_a_run();
                    }
                }
                None => {}
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "the repair check did not run; the next tick runs it")
                }
            }
        }
        self.released(now).await;
        if let Some(Err(e)) = engine.of(self.governor(now)).await {
            tracing::warn!(error = %e, "the governor row was not written; the next tick writes it");
        }
        let evaluation = match self.evaluate(now, engine).await {
            Ok(e) => e,
            Err(why) => {
                tracing::warn!(error = %why, "the alert rules were not evaluated; the next tick evaluates them");
                None
            }
        };
        if let Some(e) = &evaluation {
            self.keep(e);
            self.evaluated_ms = Some(now_ms);
        }
        let verdict = evaluation.as_ref().map(|e| &e.verdict);
        let beat = self.courier.beats(verdict, now_ms);
        // The state goes first: a process that dies between the two sends its posts again after the start, and sends no
        // second heartbeat. A state that PostgreSQL does not take holds back no post: the alert may be about it.
        self.write_alerts().await;
        if evaluation.is_some() {
            let _ = self.status(now, self.state()).await;
        }
        let mut changes = Vec::new();
        if let Some(e) = &evaluation {
            changes.append(&mut self.undelivered);
            changes.extend(e.changes.iter().cloned());
        }
        self.courier
            .send(verdict.map(|v| (&changes[..], v)), beat, now_ms);
        let refusal = disk::apply_engine_setting(self.store, self.disk_free_min);
        match engine.of(refusal).await {
            Some(Ok(tables)) if !tables.is_empty() => {
                tracing::info!(?tables, "engine refusal of disk_free_min written")
            }
            Some(Ok(_)) | None => {}
            Some(Err(e)) => {
                tracing::warn!(error = %e, "the engine refusal was not written; the next tick writes it")
            }
        }
        let lag = self
            .lag
            .read(self.store, &self.coordination, self.target.is_some(), now);
        self.behind = engine.of(lag).await.and_then(|read| {
            read.map_err(|e| {
                tracing::warn!(error = %e, "how far the jobs are was not read; the next tick reads it");
            })
            .ok()
        });
        // Before the jobs, which read it.
        match engine.of(canon::load_again(self.store)).await {
            Some(Ok(true)) => tracing::info!("the relay map is loaded again"),
            Some(Ok(false)) | None => {}
            Some(Err(e)) => {
                tracing::warn!(error = %e, "the relay map is not loaded; the next tick loads it again")
            }
        }
        engine.of(self.jobs.start(self.store, now)).await;
        engine.of(self.jobs.tell_spills(self.store)).await;
    }

    /// The state of the rules after `e`, and a line of the log for each change.
    fn keep(&mut self, e: &Evaluation) {
        for c in &e.changes {
            let state = if c.row.resolved_at.is_some() {
                "resolved"
            } else {
                "firing"
            };
            tracing::warn!(
                alert = c.rule.name,
                state,
                value = alerts::by_id(c.row.value.as_deref().unwrap_or_default()),
                "alert"
            );
        }
        self.previous = e.next.clone();
        self.courier.metrics.firing.set(&self.previous.firing());
    }

    /// The alert of a disk below the collection guard, from the file system alone: a tick that no engine answers posts
    /// it too, and keeps it here until PostgreSQL takes a write (docs/spec/flow.md#disk). Only under the schema lock,
    /// as every evaluation.
    fn full_disk(&mut self, now_ms: i64) {
        let Some(guards) = self.guards.filter(|_| self.loaded && self.lock.is_some()) else {
            return;
        };
        let Some(volume) = (self.keys.limits().disk)() else {
            return;
        };
        let inputs = Inputs::of_disk(self.keys.collects, volume.free, guards);
        let e = alerts::evaluate(&inputs, &self.previous, now_ms);
        if !e.changes.is_empty() {
            self.keep(&e);
            self.courier
                .send(Some((&e.changes[..], &e.verdict)), false, now_ms);
        }
    }

    /// The verdict that `status` gives now, from the rows that this tick wrote; `unknown` when they give none.
    async fn verdict(&mut self, now: SystemTime) -> VerdictState {
        let rows = status::read(&mut self.coordination, now).await;
        rows.ok()
            .and_then(|rows| status::build(&rows, &self.keys.limits(), unix_ms(now)).ok())
            .map_or(VerdictState::Unknown, |view| view.doc.verdict.state)
    }

    /// Holds the shared schema lock while no `migrate` is announced: on an announcement the jobs stop, and it lets go
    /// once no bulk statement of maintain runs. It takes the lock again only once the row is gone
    /// (docs/spec/deploy.md#upgrade).
    async fn schema(&mut self, now_ms: i64) {
        self.waits = false;
        if self.jobs.gives_way() {
            return;
        }
        if let Some(lock) = &self.lock {
            let announced = match lock.announced().await {
                Ok(None) => return,
                // Its inserts end under the lock. It is one run, as this look goes before the start of the next one.
                Ok(Some(_)) if self.releases() => return,
                Ok(Some(_)) => {
                    tracing::info!(
                        "a migrate is announced: maintain stops its jobs and lets go of the schema lock, and evaluates \
                         no alert rule and sends no post and no heartbeat until it is done"
                    );
                    true
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the schema lock may be lost; the next tick takes it");
                    false
                }
            };
            if let Some(lock) = self.lock.take() {
                let wait = self.lock_wait;
                self.jobs.give_way(lock, announced, now_ms, wait).await;
            }
            return;
        }
        match migrations::announcement(self.store).await {
            Ok(None) => {}
            Ok(Some(_)) => return,
            Err(e) => {
                tracing::warn!(error = %e, "the announcement of migrate was not read");
                return;
            }
        }
        match tokio::time::timeout(self.lock_wait, SchemaLock::shared(self.store, ROLE)).await {
            Ok(Ok(lock)) => {
                (self.lock, self.locked_ms) = (lock, now_ms);
                self.unproven = Some(NOT_READ.to_owned());
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "the schema lock was not taken; the next tick takes it")
            }
            Err(_) => {
                self.waits = true;
                tracing::warn!(
                    waited = ?self.lock_wait,
                    "PostgreSQL did not give the schema lock in time: no alert rule is evaluated; the next tick takes it"
                );
            }
        }
    }

    /// The clean stop at `now`: the jobs stop, the answers of the targets that came back go into the alert state, but
    /// not while a `migrate` waits or applies, and the status row says `stopped`. A post whose answer is not stored goes
    /// again after the next start, and so does a job that stopped. The engine can take minutes to end a statement, so
    /// the wait for it is last.
    pub(crate) async fn stop(&mut self, now: SystemTime) {
        self.jobs.stop(unix_ms(now)).await;
        self.answers();
        if self.lock.is_some() {
            self.write_alerts().await;
        }
        let _ = self.status(now, State::Stopped).await;
        self.jobs.cancelled().await;
        // Under the schema lock, as beside a `migrate`.
        if let Some(release) = self.release.take() {
            let _ = release.await;
        }
    }

    /// Keeps the answer of each post that came back in the row of its rule.
    fn answers(&mut self) {
        for a in self.courier.answers() {
            if let Sent::Notify { doc, change_ms, .. } = a.sent {
                self.previous
                    .delivered(&doc.alert, change_ms, a.at_ms, a.error);
            }
        }
    }

    /// Writes what changed of the state of the rules and of the last heartbeat request into `alert_state`. A write that
    /// fails is made at the next tick. That the rules were evaluated is in the status row (`evaluated_ms`), not here.
    async fn write_alerts(&mut self) {
        if !self.loaded {
            return;
        }
        let rows: Vec<Alert> = self
            .previous
            .rows()
            .into_iter()
            .cloned()
            .chain(self.courier.heartbeat_row())
            .filter(|row| !self.stored.contains(row))
            .collect();
        if rows.is_empty() {
            return;
        }
        match self.coordination.put_alerts(&rows).await {
            Ok(()) => {
                self.stored
                    .retain(|old| rows.iter().all(|row| row.alert != old.alert));
                self.stored.extend(rows);
            }
            Err(e) => {
                tracing::warn!(error = %e, "the alert state was not written; the next tick writes it")
            }
        }
    }

    /// Takes the state that an earlier process left in `alert_state`, once.
    async fn load(&mut self) -> Result<(), Error> {
        if !self.loaded {
            let stored = self.coordination.alerts().await?;
            self.courier.restore(&stored);
            self.stored.clone_from(&stored);
            self.previous = Previous::restore(stored);
            // The first evaluation can wait: until then the series say what `status` reads.
            self.courier.metrics.firing.set(&self.previous.firing());
            self.undelivered = self.previous.undelivered();
            self.loaded = true;
        }
        Ok(())
    }

    /// The facts of the backup rules at `now`; `None` without a target.
    async fn backup(&mut self, now: SystemTime) -> Result<Option<Backup>, Error> {
        if self.target.is_none() {
            return Ok(None);
        }
        if let Err(e) = self.coordination.backup_target_seen(now).await {
            tracing::warn!(error = %e, "the first sight of the backup target was not written; the next tick writes it");
        }
        let facts = self.coordination.backup_facts(now).await?;
        self.jobs.backed_up(facts.done_at);
        if let Some(done_at) = facts.done_at {
            let seconds = unix_ms(done_at).div_euclid(1_000);
            self.courier.metrics.last_backup.set(seconds);
        }
        let from_ms = facts.done_at.or(facts.target_at).map(unix_ms);
        // A run that began after the alert was due is a new try: it says nothing of the end of the fault.
        let in_time = from_ms
            .zip(facts.began_ms)
            .is_some_and(|(from_ms, began_ms)| began_ms.saturating_sub(from_ms) <= BACKUP_LATE_MS);
        Ok(Some(Backup {
            age_ms: from_ms.map(|from_ms| unix_ms(now).saturating_sub(from_ms)),
            none_done: facts.done_at.is_none(),
            moves: in_time
                && facts.moved_ms.is_some_and(|at_ms| {
                    unix_ms(now).abs_diff(at_ms) <= BACKUP_STANDS_MS.unsigned_abs()
                }),
            chain_bad: Some(facts.bad_chains),
            record_bad: facts.record_bad,
            late_proof: facts
                .cycle
                .and_then(|cycle| verify::late(&cycle, unix_ms(now))),
        }))
    }

    /// The growth of the last 7 days at `now`, after the first tick of a UTC hour wrote its row, or a later one gave it a
    /// sample that it did not have or a higher delay.
    async fn growth(
        &mut self,
        now: SystemTime,
        engine: &mut Engine<'_>,
        rows: &status::Rows,
    ) -> Result<Option<u64>, Error> {
        let hour = hour_of(now);
        let given = self.hour.filter(|(of, _)| *of == hour);
        let written = if let Some((_, given)) = given {
            let row = of_hour(now, rows, 0);
            let both = given.with(&row);
            if both == given {
                Ok(both)
            } else {
                self.coordination.fill_hour(&row).await.map(|()| both)
            }
        } else {
            match engine.of(disk::partitions(self.store)).await {
                None => return self.coordination.growth_per_day(now).await,
                Some(Ok(parts)) => {
                    let row = of_hour(now, rows, disk::table_bytes(&parts));
                    let put = self.coordination.put_hour(&row).await;
                    // a row from before a restart: which samples it has is not known
                    put.map(|is_new| match is_new {
                        true => Samples::default().with(&row),
                        false => Samples::default(),
                    })
                }
                Some(Err(e)) => Err(e),
            }
        };
        match written {
            Ok(samples) => self.hour = Some((hour, samples)),
            Err(e) => {
                tracing::warn!(error = %e, "the row of the hour was not written; the next tick writes it")
            }
        }
        self.coordination.growth_per_day(now).await
    }

    /// The `governor` row at `now` where the file runs no collect: no other process writes it, and `status` and the
    /// rules of the disk and of the engine read it (docs/spec/flow.md#governor). A collect that an earlier file started
    /// still writes its own.
    async fn governor(&self, now: SystemTime) -> Result<(), Error> {
        if !self.keys.collects && !self.store.collect_locked().await? {
            governor::tick_alone(self.store, self.disk_free_min, now).await?;
        }
        Ok(())
    }

    /// The rules on the rows at `now`; `None` in the 30 s after maintain took the schema lock while the row of a role is
    /// old enough for `RoleDown`: it can be from before a `migrate` or a stop of the host, and the role starts beside
    /// maintain (docs/spec/flow.md#alerts).
    async fn evaluate(
        &mut self,
        now: SystemTime,
        engine: &mut Engine<'_>,
    ) -> Result<Option<Evaluation>, String> {
        self.load().await.map_err(|e| e.to_string())?;
        let now_ms = unix_ms(now);
        let rows = status::read(&mut self.coordination, now)
            .await
            .map_err(|e| e.to_string())?;
        // A row that is gone or that another hand changed is written again.
        self.stored.clone_from(&rows.alerts);
        let relays = self
            .coordination
            .relay_statuses_of_rules(now)
            .await
            .map_err(|e| e.to_string())?;
        let host = |url: &str| Some(canonical(url).ok()?.host().to_owned());
        let mut hosts: BTreeMap<u32, String> = relays
            .iter()
            .filter_map(|l| Some((u32::try_from(l.row.tick.relay).ok()?, host(&l.url)?)))
            .collect();
        let urls: Option<Vec<&str>> = self
            .listed
            .as_ref()
            .map(|urls| urls.iter().map(String::as_str).collect());
        let asked = self.coordination.active_relays(urls.as_deref()).await;
        let asked = asked.map_err(|e| e.to_string())?;
        let mut listed = Vec::new();
        if urls.is_some() {
            let silent = lookup::silent(self.store, &asked).await;
            let silent = silent.map_err(|e| e.to_string())?.into_iter();
            let word = lookup::silent_word;
            listed = silent
                .map(|(relay, health)| RelayDown {
                    relay: relay.0,
                    word: word(health),
                })
                .collect();
        }
        // of those that a value names, one that collect has written no row of yet
        for down in listed.iter().take(alerts::RELAYS_NAMED) {
            if !hosts.contains_key(&down.relay) {
                let url = self.coordination.relay_url(RelayId(down.relay)).await;
                let url = url.map_err(|e| e.to_string())?;
                hosts.extend(url.map(|url| (down.relay, url.host().to_owned())));
            }
        }
        let collected = asked
            .iter()
            .filter_map(|r| i32::try_from(r.0).ok())
            .collect();
        let waits = self.coordination.statement_waits(now).await;
        let waits = waits.map_err(|e| e.to_string())?;
        let busy = Busy {
            runs: match waits.is_empty() {
                true => None,
                false => self.runs().await,
            },
            waits: waits
                .into_iter()
                .map(|(role, since)| (role, now_ms.saturating_sub(unix_ms(since))))
                .collect(),
        };
        // An engine that does not give its start is no error of the tick: the rules of the others go on.
        let postgres_started_ms = self.coordination.postgres_started_ms().await;
        let clickhouse_started_ms = engine.of(self.store.clickhouse_started_ms()).await;
        let broken = self.chains.broken(self.store).await;
        let broken = broken.map_err(|e| e.to_string())?;
        hosts.extend(
            broken
                .iter()
                .filter_map(|(relay, url)| Some((*relay, host(url)?))),
        );
        let map_broken = broken.iter().map(|(relay, _)| *relay).collect();
        let beside = Beside {
            engine_silent_ms: self.silent_ms.map_or(0, |since| now_ms - since),
            postgres_started_ms: postgres_started_ms.ok().flatten(),
            clickhouse_started_ms: clickhouse_started_ms.and_then(Result::ok),
            busy,
            backup: self.backup(now).await.map_err(|e| e.to_string())?,
            listed,
            collected,
            map_broken,
            hosts,
            // ClickHouse alone gives the parts: with it down the rules of the PostgreSQL rows still fire.
            record_parts_broken: match engine.of(doctor::broken_parts(self.store)).await {
                Some(Ok(n)) => Some(n),
                Some(Err(e)) => {
                    tracing::warn!(error = %e, "the broken parts were not read; the next tick reads them");
                    None
                }
                None => None,
            },
            unsynced: {
                let unsynced = self.coordination.unsynced().await;
                let unsynced = unsynced.map_err(|e| e.to_string())?;
                let age = unsynced.oldest.map_or(0, |ms| now_ms.saturating_sub(ms));
                (age, unsynced.bytes)
            },
            scrub_failed: self.jobs.scrub_failed(),
            behind: self.behind.clone(),
            growth_per_day: self
                .growth(now, engine, &rows)
                .await
                .map_err(|e| e.to_string())?,
        };
        let inputs = alerts::inputs(&rows, &relays, &self.keys, &beside, now_ms)
            .map_err(|u| format!("{u:?}"))?;
        self.jobs.clock(inputs.clock_offset_s);
        self.guards = inputs.guards.or(self.guards);
        let held_ms = now_ms - self.locked_ms;
        if (0..STALE_MS).contains(&held_ms) && inputs.silent() {
            return Ok(None);
        }
        Ok(Some(alerts::evaluate(&inputs, &self.previous, now_ms)))
    }

    /// The statements that ClickHouse runs now, by user: it says so also when it takes no other statement, so this is no
    /// step of `Engine`.
    async fn runs(&self) -> Option<(u64, Vec<(String, u64)>)> {
        let runs = self.store.clickhouse_statements();
        let runs = tokio::time::timeout(self.answer_wait, runs).await.ok()?;
        runs.inspect_err(|e| tracing::warn!(error = %e, "the statements that run were not read"))
            .ok()
    }

    /// The `migration`, the `text_index` and the `rank` of the last status row, once: until ClickHouse answers, the row of
    /// this maintain keeps them (docs/spec/cli.md#migrate).
    async fn last_row(&mut self) {
        if self.jobs.migration().is_some() {
            return;
        }
        match self.coordination.role_statuses().await {
            Ok(rows) => {
                let last = rows.iter().find(|r| r.role == Role::Maintain);
                let migration = last.and_then(|r| status::field(r, MIGRATION));
                self.jobs.restore_migration(migration);
                let index = last.and_then(|r| status::field(r, TEXT_INDEX));
                self.jobs.restore_text_index(index);
                let rank = last.and_then(|r| status::field(r, RANK));
                self.jobs.restore_ranking(rank);
            }
            Err(e) => {
                tracing::warn!(error = %e, "the last status row of maintain was not read; the next tick reads it");
            }
        }
    }

    /// The status row of maintain at `now`: its heartbeat, its next jobs, the removal that `keep` has announced, the
    /// heavy migration that is not done, a run that waits for space, the tables that failed, the refetches, the last runs of the ranking and
    /// the text index. A write that fails is written at the next tick.
    pub(crate) async fn status(&self, now: SystemTime, state: State) -> Result<(), String> {
        self.write_status(now, state).await.map_err(|e| {
            tracing::warn!(error = %e, "the status row of maintain was not written; the next tick writes it");
            e.line()
        })
    }

    async fn write_status(&self, now: SystemTime, state: State) -> Result<(), Error> {
        let mut fields = serde_json::Map::new();
        let next = self.jobs.next(unix_ms(now));
        fields.insert("next".into(), serde_json::json!(next));
        let (notify, heartbeat) = self.courier.on();
        let gaps = setup_gaps(self.target.is_some(), notify, heartbeat, self.jobs.ranks());
        fields.insert(SETUP.into(), serde_json::json!(gaps));
        fields.insert(BACKUP_TARGET.into(), serde_json::json!(self.target));
        let migration = self.jobs.migration().flatten();
        fields.insert(MIGRATION.into(), serde_json::json!(migration));
        fields.insert(WAITING.into(), serde_json::json!(self.jobs.waiting()));
        let space = self.jobs.waits_for_space();
        fields.insert(WAITS_FOR_SPACE.into(), serde_json::json!(space));
        fields.insert(COUNTING.into(), serde_json::json!(self.jobs.counting()));
        let mut rank = self.jobs.ranking();
        match failed::standing(&self.coordination, now).await {
            Ok(failed) => {
                let mut failed: Vec<FailedTable> =
                    failed.into_iter().map(|f| tried_at(f, &next)).collect();
                // with no seeds no run is wanted, whatever the last one was
                failed.retain(|f| f.table != graph::RANK || self.jobs.ranks());
                rank = rank.map(|rank| ranked(rank, &failed));
                fields.insert(FAILED.into(), serde_json::json!(failed));
            }
            Err(e) => {
                tracing::warn!(error = %e, "the failed tables were not read; the next tick reads them")
            }
        }
        fields.insert(REFETCH.into(), serde_json::json!(self.jobs.refetches()));
        fields.insert(RANK.into(), serde_json::json!(rank));
        let keep = self.coordination.queued_args(keep::JOB).await?;
        fields.insert(KEEP.into(), serde_json::json!(keep));
        let index = self.jobs.text_index().flatten();
        fields.insert(TEXT_INDEX.into(), serde_json::json!(index));
        fields.insert(EVALUATED.into(), serde_json::json!(self.evaluated_ms));
        fields.insert(WAITS.into(), serde_json::json!(self.waits));
        fields.insert(PENDING.into(), serde_json::json!(self.previous.pending()));
        fields.insert(LOADED.into(), serde_json::json!(self.config));
        let postgres = self.coordination.postgres_loaded().await?;
        let engines = serde_json::json!({ "clickhouse": self.clickhouse, "postgres": postgres });
        fields.insert(ENGINES.into(), engines);
        let row = RoleStatus {
            role: Role::Maintain,
            at: now,
            state,
            since: self.since,
            fields,
        };
        self.coordination.upsert_role_status(&row).await
    }
}

/// The failure with its next try, at the time from which the job that makes the table is due; none while that job runs.
/// A job of another role says its own.
fn tried_at(failed: Standing, next: &[NextJob]) -> FailedTable {
    let next = next.iter().find(|next| next.job == failed.job);
    FailedTable {
        next_ms: next.map(|next| next.at_ms).or(failed.table.next_ms),
        ..failed.table
    }
}

/// `rank` as the surfaces have it: with no run that has its keys, a run that failed is why.
fn ranked(rank: RankStatus, failed: &[FailedTable]) -> RankStatus {
    let is_failed = failed.iter().any(|f| f.table == graph::RANK);
    if !is_failed || rank.state == RankSurface::Ready {
        return rank;
    }
    RankStatus {
        state: RankSurface::Failed,
        ..rank
    }
}

/// From this age on, a collect speaks for its hour (start value): before, its memory is that of a program that has not
/// begun to work, and a minute with no live event says nothing.
const SPEAKS_MS: i64 = 600_000;

/// The row of the hour of `now`: what the status rows say, and the size of the tables. An old row of the governor or an
/// old tick of collect says nothing of now, and a young collect nothing of the hour.
fn of_hour(now: SystemTime, rows: &status::Rows, tables: u64) -> Hour {
    let is_new = |at_ms: i64| unix_ms(now) - at_ms < STALE_MS;
    let governor = rows.governor.as_ref().filter(|g| is_new(unix_ms(g.at)));
    // a part that this build cannot read is the business of the rules, which say it
    let collect = governor
        .and_then(|g| status::collect_part(g).ok().flatten())
        .filter(|part| is_new(part.at_ms))
        .filter(|part| part.at_ms - part.since_ms >= SPEAKS_MS);
    let delay_s = collect.as_ref().and_then(|part| part.measured().live_p95_s);
    Hour {
        at: now,
        tables,
        disk_free: governor.and_then(|g| u64::try_from(g.disk_free).ok()),
        memory: collect.map(|part| part.memory.used_bytes),
        events: rows
            .seen
            .as_ref()
            .and_then(|seen| u64::try_from(seen.events).ok()),
        delay_ms: delay_s.map(|s| whole((s * 1_000.0).round())),
    }
}

#[cfg(test)]
pub(super) mod tests;
