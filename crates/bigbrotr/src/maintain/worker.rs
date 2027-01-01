//! The worker of maintain: one list of what can wait, one step at a time. After each step it begins again at the top, so what
//! is most urgent comes next by its place alone, and nothing runs beside it. What there is to do each line asks of the record
//! (`Worker::look`); of a line itself only its row is kept (`Line`), so a kill loses a step and repeats no night.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::KindRuns;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{
    HeavyMigration, RankOver, RankRun, RankStatus, RankSurface, SearchSurface, TextIndex,
};
use bigbrotr_core::keep::Keep;
use bigbrotr_core::sign::may_sign;
use bigbrotr_jobs::Error;
use bigbrotr_jobs::graph::{self, Due, Outcome, Standing, View};
use bigbrotr_jobs::nip85;
use bigbrotr_jobs::stats::run::{self as block, Session};
use bigbrotr_jobs::stats::{counts, day, health, rebuild as tables};
use bigbrotr_store::Store;
use bigbrotr_store::canon::{self, Daily};
use bigbrotr_store::door::{self, What};
use bigbrotr_store::governor::Full;
use bigbrotr_store::migrations::rewrite::{self, Ran as Rewritten};
use bigbrotr_store::migrations::{Files, SchemaLock};
use bigbrotr_store::ops::backup::verify::{self, Ended, Scope, Verify, Wait};
use bigbrotr_store::ops::backup::{BackupCmd, LOCK_WAIT};
use bigbrotr_store::ops::rebuild::{self, MonthDone, Rebuild};
use bigbrotr_store::ops::{
    Checked, Facts, OpsCmd, bulk, check_day, compact, prune, repair, text_index,
};
use bigbrotr_store::pg::rows::keep_rule::InForce;
use bigbrotr_store::save::{self, Target};
use bigbrotr_store::upkeep::floor::Falls;
use bigbrotr_store::upkeep::keep::{self, Sizes};
use bigbrotr_store::upkeep::room::{Machine, Writes};
use bigbrotr_store::upkeep::{Turn, Waits, fit, told};
use tokio::task::JoinHandle;

use super::line::{Line, When, night};
use super::search::Search;
use super::tick::Released;
use crate::config::QuietHour;
use crate::date::{Date, unix_ms};
use crate::rebuild::slice_rows;

const DAY_MS: i64 = 86_400_000;
/// The lock of the one worker: a second maintain waits for it.
const LOCK: &str = "maintain";
/// The wait after a pass down the list that found nothing to do (start value).
const PASS: Duration = Duration::from_secs(10);
/// A line whose look reads a few rows of PostgreSQL is asked at each pass: a person waits for it, or a hole in an answer.
const AT_ONCE: When = When::Every(0);
/// One whose look reads the record is asked every 5 min (start value).
const SOON: When = When::Every(5 * 60_000);
/// The counts of a new installation are made again each minute at first.
const EACH_MINUTE: When = When::Every(60_000);
/// The wait before the cancel of the bulk statements is sent again after an error, and how often it is sent: over the
/// 300 s that a `migrate` waits for the schema lock. With the lock no alert is evaluated.
const CANCEL_AGAIN: Duration = Duration::from_secs(10);
const CANCEL_TRIES: usize = 30;

/// A line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Act {
    /// The engine lost a part of the record: a hole that no answer knows of.
    Mend,
    /// What a person took out and is not whole out yet.
    Remove,
    /// The backup of the day, and its check: both go when the lines `Save` have a target.
    Backup,
    BackupVerify,
    /// Whether what came in meanwhile fits the rule and what was removed.
    Tray,
    /// The days that are over go to the target, and leave the tray.
    SaveDays,
    /// Which addresses are the same relay: the counts read it.
    RelayMap,
    /// The closed days of the tables by pubkey, and the health of the relays.
    Days,
    Counts,
    Rank,
    Sign,
    /// The read indexes that lack rows.
    Indexes,
    /// The tables of `Days` that have to be made again.
    Tables,
    /// The record comes to the rule of what is kept.
    Keep,
    /// The deleted rows leave the disk, and the old weeks of `by_arrival` and the old days of `check_day`.
    Free,
    SaveMonths,
    /// The small parts of a partition become one.
    Join,
    /// The index of the words.
    Words,
    /// A table in the form of a new version.
    Upgrade,
}

/// The list. What a person waits for or misses goes first, then what the night brings, then what only makes the record
/// smaller or faster. What can run for long stands at the end.
pub(crate) const LIST: [Act; 19] = [
    Act::Mend,
    Act::Remove,
    Act::Backup,
    Act::BackupVerify,
    Act::Tray,
    Act::SaveDays,
    Act::RelayMap,
    Act::Days,
    Act::Counts,
    Act::Rank,
    Act::Sign,
    Act::Indexes,
    Act::Tables,
    Act::Keep,
    Act::Free,
    Act::SaveMonths,
    Act::Join,
    Act::Words,
    Act::Upgrade,
];

impl Act {
    /// The name in the status row, in the log and, after `maintain:`, of its `job` row.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Act::Mend => "mend",
            Act::Remove => "remove",
            Act::Backup => "backup",
            Act::BackupVerify => "backup_verify",
            Act::Tray => "tray",
            Act::SaveDays => "save_days",
            Act::RelayMap => "relay_map",
            Act::Days => "days",
            Act::Counts => "counts",
            Act::Rank => "rank",
            Act::Sign => "sign",
            Act::Indexes => "indexes",
            Act::Tables => "tables",
            Act::Keep => "keep",
            Act::Free => "free",
            Act::SaveMonths => "save_months",
            Act::Join => "join",
            Act::Words => "words",
            Act::Upgrade => "upgrade",
        }
    }

    fn row(self) -> String {
        format!("maintain:{}", self.name())
    }

    fn when(self) -> When {
        match self {
            Act::Mend | Act::Remove | Act::Indexes | Act::Words | Act::Upgrade => AT_ONCE,
            Act::Counts => EACH_MINUTE,
            Act::Days | Act::Rank | Act::Sign | Act::Tables => SOON,
            Act::Backup
            | Act::BackupVerify
            | Act::Tray
            | Act::SaveDays
            | Act::RelayMap
            | Act::Keep
            | Act::Free
            | Act::SaveMonths
            | Act::Join => When::Night,
        }
    }
}

/// What `bigbrotr.toml` asks of the worker.
pub(crate) struct Settings {
    /// The rule that the file asks for.
    pub(crate) keep: Keep,
    /// Where the copies go; `None`: nowhere.
    pub(crate) target: Option<Target>,
    /// For the old backup.
    pub(crate) facts: Facts,
    /// The days of `by_arrival` that stay.
    pub(crate) arrivals: u32,
    pub(crate) quiet_hour: QuietHour,
    /// `None` with no `[rank] seeds`.
    pub(crate) rank: Option<View>,
    /// The kinds of the text index; `None` with `[search] enabled = false`.
    pub(crate) search: Option<KindRuns>,
}

/// What the worker and the tick tell each other.
#[derive(Default)]
struct Board {
    /// Each line, once this process holds the lock of the worker and has read the rows.
    lines: BTreeMap<Act, Line>,
    runs: Option<Act>,
    /// The lines whose failure or rest is over: what it came from has changed.
    again: Vec<Act>,
    /// The rule in force, as the last pass read it.
    rule: Option<InForce>,
    /// The end of the last old backup that is done, of any process.
    backed_up_ms: Option<i64>,
    /// What the last night measured for the rule, and by how much the record stays above its size.
    night: Option<(Sizes, u64)>,
    /// How far the clock of the host is off, as a census that runs measured it.
    clock_offset_s: Option<i64>,
    /// `maintain.migration` and `maintain.text_index` of `bigbrotr.status/1`; `None` before the first read.
    migration: Option<Option<HeavyMigration>>,
    index: Option<Option<TextIndex>>,
    rank: Option<RankStatus>,
    /// When the ranking was first found due; `None`: it is not.
    rank_due_ms: Option<i64>,
}

/// What the lines work with: a store of their own, so no statement of a tick waits behind one of theirs.
pub(super) struct Worker {
    store: Store,
    postgres_url: String,
    config: Checked,
    keep: Keep,
    target: Option<Target>,
    /// For the old backup, with `config` in it.
    facts: Facts,
    arrivals: u32,
    rank: Option<View>,
    search: Search,
    quiet_ms: i64,
    /// The migrations of this binary, or in a test those and a heavy file after them.
    pub(super) files: Files<'static>,
    board: Mutex<Board>,
}

impl Worker {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn job(&self, full: Full) -> block::Job<'_> {
        block::Job {
            store: &self.store,
            postgres_url: &self.postgres_url,
            disk_free_min: self.config.disk_free_min,
            full,
        }
    }

    pub(super) async fn session(&self) -> Result<Session, Error> {
        Session::open(self.job(Full::Ends)).await
    }

    /// K, the rows of one slice of a statistics job.
    fn k(&self) -> u64 {
        slice_rows(self.config.clickhouse_share)
    }

    /// Whether the installation has the line at all.
    fn has(&self, act: Act) -> bool {
        match act {
            Act::Mend | Act::SaveMonths => self.target.is_some(),
            Act::Backup => self.facts.backup_url.is_some(),
            Act::BackupVerify => {
                self.facts.backup_url.is_some() && self.board().backed_up_ms.is_some()
            }
            Act::Rank => self.rank.is_some(),
            Act::Sign => self
                .rank
                .as_ref()
                .is_some_and(|view| view.publish.is_some()),
            _ => true,
        }
    }

    /// Works down `list` for as long as the process runs. An error here is one of PostgreSQL: the rows are read again.
    async fn works(&self, list: &[Act]) {
        loop {
            if let Err(e) = Box::pin(self.passes(list)).await {
                tracing::warn!(error = %e, "the worker of maintain begins again");
            }
            tokio::time::sleep(PASS).await;
        }
    }

    async fn passes(&self, list: &[Act]) -> Result<(), Error> {
        let Some(session) = self.begins(list).await? else {
            tracing::debug!("another maintain works");
            return Ok(());
        };
        loop {
            if self.pass(&session, list, clock::now()).await?.is_none() {
                tokio::time::sleep(PASS).await;
            }
        }
    }

    /// The session that holds the lock of the worker, with the rows of `list` read; `None`: another maintain has it.
    pub(super) async fn begins(&self, list: &[Act]) -> Result<Option<Session>, Error> {
        let session = self.session().await?;
        if !session.try_lock(LOCK).await? {
            return Ok(None);
        }
        let mut lines = BTreeMap::new();
        for act in list {
            let row = session.position(&act.row()).await?.unwrap_or_default();
            lines.insert(*act, serde_json::from_value(row).unwrap_or_default());
        }
        crate::keep::take(&self.store, &self.keep).await?;
        let mut board = self.board();
        (board.lines, board.rule) = (lines, None);
        drop(board);
        Ok(Some(session))
    }

    /// One pass down `list` that begins at `now`, to the end of the first step that there is to do; `None`: there was none.
    pub(super) async fn pass(
        &self,
        session: &Session,
        list: &[Act],
        now: SystemTime,
    ) -> Result<Option<Act>, Error> {
        session.prove().await?;
        self.follows(keep::read(&self.store).await?);
        let began = Instant::now();
        let time = || now + began.elapsed();
        let mut machine = None;
        for &act in list {
            let (when, from_ms) = (act.when(), unix_ms(time()));
            let line = self.line(act);
            if line.due_ms(when, from_ms, self.quiet_ms) > from_ms {
                continue;
            }
            let ends =
                |line: &Line, how| line.ended(how, when, (from_ms, unix_ms(time())), self.quiet_ms);
            let held = match self.may_start(act, time(), &mut machine).await {
                Ok(held) => held,
                Err(e) => {
                    tracing::warn!(act = act.name(), error = %e, "what a line of the worker has to do was not read");
                    Some(Turn::Waits(Waits::Engine))
                }
            };
            if let Some(held) = held {
                self.put(session, act, &line, ends(&line, Ok(held))).await?;
                continue;
            }
            let begun = line.begun();
            self.put(session, act, &line, begun.clone()).await?;
            self.board().runs = Some(act);
            let how = match Box::pin(self.step(act, time())).await {
                // The next look says how much is missing.
                Err(Error::HistoryGuard) => Ok(Turn::Waits(Waits::Room(0))),
                how => how.map_err(|e| {
                    tracing::warn!(act = act.name(), error = %e, "a step of maintain failed; it is tried again in an hour");
                    e.to_string()
                }),
            };
            self.board().runs = None;
            self.put(session, act, &begun, ends(&begun, how)).await?;
            return Ok(Some(act));
        }
        Ok(None)
    }

    /// A rule that is another one than at the last pass is asked of the whole record, also by day: a person said yes to it, or
    /// this process does not know how far an earlier one came.
    fn follows(&self, rule: Option<InForce>) {
        let mut board = self.board();
        let of = |rule: &Option<InForce>| rule.as_ref().map(|r| (r.keep.clone(), r.floors));
        if of(&board.rule) != of(&rule) {
            board.again.push(Act::Keep);
        }
        board.rule = rule;
    }

    fn line(&self, act: Act) -> Line {
        let mut board = self.board();
        let again = board.again.iter().position(|a| *a == act);
        if let Some(at) = again {
            board.again.swap_remove(at);
            board.lines.entry(act).or_default().again();
        }
        board.lines.get(&act).cloned().unwrap_or_default()
    }

    /// `line` in the place of `old`, and in its row when that changes.
    async fn put(&self, session: &Session, act: Act, old: &Line, line: Line) -> Result<(), Error> {
        let row = line.differs(old).then(|| serde_json::to_value(&line));
        self.board().lines.insert(act, line);
        match row {
            Some(row) => {
                session
                    .set_position(&act.row(), &row.map_err(Error::Json)?)
                    .await
            }
            None => Ok(()),
        }
    }

    /// `None`: the step of `act` starts. Else there is nothing to do, or it waits.
    async fn may_start(
        &self,
        act: Act,
        now: SystemTime,
        machine: &mut Option<Machine>,
    ) -> Result<Option<Turn>, Error> {
        let Some(writes) = Box::pin(self.look(act, now)).await? else {
            return Ok(Some(Turn::Done));
        };
        let machine = match machine {
            Some(machine) => machine,
            None => machine.insert(Machine::read(&self.store, self.config.disk_free_min).await?),
        };
        Ok(machine.holds(writes).map(Turn::Waits))
    }

    /// Whether `act` has something to do at `now`, and what it does to the disk.
    async fn look(&self, act: Act, now: SystemTime) -> Result<Option<Writes>, Error> {
        if !self.has(act) {
            return Ok(None);
        }
        let (store, job) = (&self.store, self.job(Full::Ends));
        let writes = match act {
            Act::Mend => (!repair::lost_months(store).await?.is_empty()).then_some(Writes::Much(0)),
            Act::Remove => {
                let removals = door::removals(store).await?;
                let goes_on = removals.iter().any(|r| r.done_at.is_none());
                (goes_on || prune::stopped(store).await?).then_some(Writes::Frees)
            }
            Act::Backup => {
                let tonight = night(unix_ms(now), self.quiet_ms);
                let done = self.board().backed_up_ms.map(|ms| night(ms, self.quiet_ms));
                (done != Some(tonight)).then_some(Writes::Nothing)
            }
            Act::BackupVerify | Act::Tray | Act::SaveDays | Act::SaveMonths => {
                Some(Writes::Nothing)
            }
            Act::RelayMap => Some(Writes::Little(0)),
            Act::Days => {
                let is_due = day::due(job, now).await? || health::due(job, now).await?;
                match is_due {
                    true => Some(Writes::Little(day::need(job).await?)),
                    false => None,
                }
            }
            Act::Counts => counts::due(job, now).await?.then_some(Writes::Little(0)),
            Act::Rank => self.rank_due(now).await?.map(|_| Writes::Much(0)),
            Act::Sign => self.sign_due().await?.then_some(Writes::Little(0)),
            Act::Indexes => (!rebuild::lacking(store).await?.is_empty()).then_some(Writes::Much(0)),
            Act::Tables => tables::due(job, now).await?.then_some(Writes::Much(0)),
            Act::Keep | Act::Free => Some(Writes::Frees),
            Act::Join => Some(Writes::Much(0)),
            Act::Words => {
                let board = self.board();
                let index = board.index.as_ref().and_then(Option::as_ref);
                let builds = index.is_some_and(|i| i.state == SearchSurface::Building);
                builds.then_some(Writes::Much(0))
            }
            Act::Upgrade => {
                let open = rewrite::read(store, self.files, self.config.disk_free_min).await?;
                self.board().migration = Some(open.first);
                open.due.then_some(Writes::Much(0))
            }
        };
        Ok(writes)
    }

    /// One step of `act`.
    async fn step(&self, act: Act, now: SystemTime) -> Result<Turn, Error> {
        let store = &self.store;
        match act {
            Act::Mend => self.mend().await,
            Act::Remove => self.remove().await,
            Act::Backup => {
                let cmd = OpsCmd::Backup(BackupCmd::Run {
                    take_over: false,
                    // The expiry keeps one backup with a tag of the user at any age: a tag here would take its place.
                    tag: None,
                    facts: self.facts.clone(),
                });
                cmd.run(store).await?;
                self.board().backed_up_ms = Some(unix_ms(now));
                tracing::info!("the backup of the day is done");
                Ok(Turn::Done)
            }
            Act::BackupVerify => self.verify().await,
            Act::Tray => {
                let (rule, _) = door::rule(store).await?;
                let misfits = door::misfits(store, &rule).await?;
                if misfits.removals > 0 || misfits.rule {
                    tracing::info!(?misfits, "what was removed or is not kept came in again");
                }
                Ok(Turn::Done)
            }
            Act::SaveDays => self.save_days(now).await,
            Act::SaveMonths => self.save_month(now).await,
            Act::RelayMap => {
                match canon::daily(store, now).await? {
                    Daily::Equal => {}
                    Daily::Pending { changes, .. } => {
                        tracing::info!(changes, "the relay map is not reloaded yet");
                    }
                    Daily::Reloaded { version, changes } => {
                        tracing::info!(version, changes, "the relay map is reloaded");
                    }
                }
                Ok(Turn::Done)
            }
            Act::Days => self.days(now).await,
            Act::Counts => self.counts(now).await,
            Act::Rank => self.compute_rank(now).await,
            Act::Sign => self.sign(now).await,
            Act::Indexes => self.indexes().await,
            Act::Tables => self.tables(now).await,
            Act::Keep => self.keep(now).await,
            Act::Free => {
                let freed = fit::free(store, self.config.disk_free_min).await?;
                if freed != Turn::Done {
                    return Ok(freed);
                }
                let weeks = rebuild::trim_arrivals(store, self.arrivals, now).await?;
                if weeks > 0 {
                    tracing::info!(
                        weeks,
                        "the weeks of by_arrival before its window are removed"
                    );
                }
                check_day::trim(store, now).await?;
                Ok(Turn::Done)
            }
            Act::Join => self.join().await,
            Act::Words => {
                let turn = self.search.build(store).await?;
                if turn == Turn::Done {
                    // Else it stands as one that is built until the next tick reads it, and begins again.
                    let index = self.search.follow(store).await?;
                    self.board().index = Some(index);
                }
                Ok(turn)
            }
            Act::Upgrade => self.upgrade().await,
        }
    }

    /// The first month that lost a part, from its copy.
    async fn mend(&self) -> Result<Turn, Error> {
        let store = &self.store;
        let Some(&month) = repair::lost_months(store).await?.first() else {
            return Ok(Turn::Done);
        };
        let turn = save::mend(store, self.target.as_ref(), month).await?;
        if turn != Turn::Done {
            return Ok(turn);
        }
        repair::mended(store, month).await?;
        tracing::warn!(?month, "a month that lost a part is mended");
        Ok(Turn::More)
    }

    /// One step of the first removal that can go on. One import is undone at a time: the next one waits for its end.
    async fn remove(&self) -> Result<Turn, Error> {
        // One of `bigbrotr prune` that stopped in the middle; what has no room stays, and holds back no other.
        match prune::finish_running(&self.store).await {
            Ok(ended) if ended.is_empty() => {}
            Ok(ended) => {
                tracing::info!(?ended, "the removals that stopped in the middle ended");
                return Ok(Turn::More);
            }
            Err(bigbrotr_store::Error::PruneRunning { .. }) => {
                return Ok(Turn::Waits(Waits::Other));
            }
            Err(e) => return Err(e.into()),
        }
        let (mut waits, mut failed, mut undoes) = (None, None, false);
        for removal in door::removals(&self.store).await? {
            let is_import = matches!(removal.what, What::Import(_));
            if removal.done_at.is_some() || is_import && undoes {
                continue;
            }
            match door::remove(&self.store, &removal).await {
                Ok(Turn::More) => return Ok(Turn::More),
                Ok(Turn::Done) => {
                    tracing::info!(id = removal.id, "a removal is done");
                    return Ok(Turn::More);
                }
                Ok(Turn::Waits(why)) => waits = waits.or(Some(why)),
                Err(e) => failed = failed.or(Some(e)),
            }
            undoes |= is_import;
        }
        match failed {
            Some(e) => Err(e.into()),
            None => Ok(Turn::Waits(waits.unwrap_or(Waits::Engine))),
        }
    }

    async fn verify(&self) -> Result<Turn, Error> {
        let v = Verify {
            disk_free_min: self.config.disk_free_min,
            lock_wait: LOCK_WAIT,
            sample: verify::SAMPLE,
            time: verify::TIME,
            daily: self.facts.daily,
        };
        let target = self.facts.target()?;
        match verify::run(&self.store, &target, None, Scope::Next, &v).await? {
            Ended::Done(doc) if doc.ok => {
                let (proven, no_room) = (doc.partitions.len(), doc.no_room.len());
                tracing::info!(
                    backup = doc.backup,
                    proven,
                    no_room,
                    "the verify step passed"
                );
                Ok(Turn::Done)
            }
            // A failed proof has its row, on which `BackupVerifyFailed` fires; a missing config file has none.
            Ended::Done(doc) => {
                tracing::error!(
                    backup = doc.backup,
                    config_missing = ?doc.config_missing,
                    "the verify step failed"
                );
                Ok(Turn::Done)
            }
            Ended::Waits { wait, .. } => {
                tracing::info!("verify waits: {wait}");
                Ok(Turn::Waits(match wait {
                    Wait::Governor(_) => Waits::Engine,
                    Wait::Room { .. } => Waits::Room(0),
                }))
            }
        }
    }

    /// The first day of the tray that is over goes to the target, if there is one, and leaves the tray; after the last one
    /// the small tables are saved. A day that something still needs stays, and is saved already on the next night.
    async fn save_days(&self, now: SystemTime) -> Result<Turn, Error> {
        let store = &self.store;
        for day in door::days(store).await? {
            if let Some(target) = &self.target {
                let turn = save::day(store, target, day).await?;
                if turn != Turn::Done {
                    return Ok(turn);
                }
            }
            if door::drop_day(store, day).await? {
                tracing::info!(%day, "a day left the tray");
                return Ok(Turn::More);
            }
        }
        match &self.target {
            Some(target) => Ok(save::state(store, target, today(now)).await?),
            None => Ok(Turn::Done),
        }
    }

    async fn save_month(&self, now: SystemTime) -> Result<Turn, Error> {
        let (store, Some(target)) = (&self.store, &self.target) else {
            return Ok(Turn::Done);
        };
        let Some(&month) = save::due(store, target, today(now)).await?.first() else {
            return Ok(Turn::Done);
        };
        let turn = save::month(store, target, month).await?;
        if turn != Turn::Done {
            return Ok(turn);
        }
        tracing::info!(?month, "a month is saved anew");
        Ok(Turn::More)
    }

    /// The ended days of the census that `relay_health_day` lacks, then one pass over the closed days that the tables by
    /// pubkey lack. What fails has a row of its own, and holds back no day of the others.
    async fn days(&self, now: SystemTime) -> Result<Turn, Error> {
        let job = self.job(Full::EndsLast);
        match Box::pin(health::run(job, now)).await {
            Ok(Some(days)) if !days.is_empty() => {
                tracing::info!(?days, "the health of the relays is written by day");
            }
            Ok(_) => {}
            Err(Error::HistoryGuard) => return Err(Error::HistoryGuard),
            Err(error) => tracing::warn!(%error, "the health of the relays by day was not written"),
        }
        let Some(report) = Box::pin(day::run(job, now, self.k())).await? else {
            return Ok(Turn::Waits(Waits::Other));
        };
        for f in &report.failed {
            tracing::warn!(table = f.table, day = f.day, error = %f.error, "the day of a statistics table failed");
        }
        let days: Vec<_> = report.days.iter().map(|d| d.days).collect();
        tracing::info!(?days, closed = ?report.closed, "the statistics tables have more insert days");
        Ok(match report.waits && report.failed.is_empty() {
            true => Turn::More,
            false => Turn::Done,
        })
    }

    /// The next day of the counts, or a month of them again from nothing.
    async fn counts(&self, now: SystemTime) -> Result<Turn, Error> {
        let run = counts::run(self.job(Full::EndsLast), now, self.k());
        let Some(done) = Box::pin(run).await? else {
            return Ok(Turn::Waits(Waits::Other));
        };
        tracing::info!(count = ?done.count, "the counts are made");
        for (table, rows) in &done.wrong {
            tracing::error!(count = ?done.count, table, rows, "a count from nothing gave other numbers, and mended them");
        }
        if !done.disagree.is_empty() {
            tracing::error!(months = ?done.disagree, "the counts of these months do not agree with each other");
        }
        Ok(Turn::More)
    }

    /// The run that the ranking lacks now: that of a day from the first quiet hour after it, and at once that of a view that
    /// has none yet or whose keys are gone. It tells the status row where the ranking stands.
    async fn rank_due(&self, now: SystemTime) -> Result<Option<Due>, Error> {
        let Some(view) = &self.rank else {
            return Ok(None);
        };
        let (job, session) = (self.job(Full::Ends), self.session().await?);
        let standing = graph::standing(job, &session).await?;
        let now_ms = unix_ms(now);
        let due = graph::due(job, &session, view).await?.filter(|due| {
            due.at_once || now_ms >= (i64::from(due.cut) + 1) * DAY_MS + self.quiet_ms
        });
        let mut board = self.board();
        // The run that failed is the one that is due: the time of the first look stands.
        board.rank_due_ms = due.as_ref().map(|_| board.rank_due_ms.unwrap_or(now_ms));
        board.rank = Some(ranking(&standing, board.rank_due_ms));
        Ok(due)
    }

    async fn compute_rank(&self, now: SystemTime) -> Result<Turn, Error> {
        let (Some(view), Some(Due { cut, .. })) = (&self.rank, self.rank_due(now).await?) else {
            return Ok(Turn::Done);
        };
        let (job, session) = (self.job(Full::Ends), self.session().await?);
        let day = Date::from_days(cut.into());
        match Box::pin(graph::run(job, &session, view, cut, self.k())).await? {
            None => return Ok(Turn::Waits(Waits::Other)),
            Some(Outcome::Converged(run)) => tracing::info!(run, %day, "the ranking is computed"),
            Some(Outcome::NotConverged(run)) => {
                tracing::warn!(run, %day, "a run of the ranking did not converge: the one before stays in force");
            }
            Some(Outcome::OverBound(need)) => tracing::warn!(
                %day,
                nodes = need.nodes,
                edges = need.edges,
                need = need.need,
                bound = need.bound,
                "the graph of the ranking needs more memory than its bound: nothing is computed"
            ),
        }
        self.rank_due(now).await?;
        Ok(Turn::Done)
    }

    /// Whether a run waits for its assertions, and the clock of the host may date them.
    async fn sign_due(&self) -> Result<bool, Error> {
        let Some(view) = &self.rank else {
            return Ok(false);
        };
        let session = self.session().await?;
        let waits = nip85::due(self.job(Full::Ends), &session, view)
            .await?
            .is_some();
        let offset_s = self.board().clock_offset_s;
        if waits && !may_sign(offset_s) {
            tracing::warn!(
                offset_s,
                "the clock of this host is wrong: no assertion is signed"
            );
        }
        Ok(waits && may_sign(offset_s))
    }

    /// The assertions of the newest run.
    async fn sign(&self, now: SystemTime) -> Result<Turn, Error> {
        let Some(view) = &self.rank else {
            return Ok(Turn::Done);
        };
        let (job, mut session) = (self.job(Full::EndsLast), self.session().await?);
        let Some(s) = nip85::sign(job, &mut session, view, now).await? else {
            return Ok(Turn::Waits(Waits::Other));
        };
        tracing::info!(
            run = s.run,
            assertions = s.assertions,
            deletions = s.deletions,
            ended_views = s.ended,
            "the assertions of the ranking are signed"
        );
        Ok(Turn::Done)
    }

    /// The whole rebuild of the first index that lacks rows and does not fail: one that fails each time holds back no other.
    async fn indexes(&self) -> Result<Turn, Error> {
        let mut failed = None;
        for tbl in rebuild::lacking(&self.store).await? {
            let index = tbl.as_str();
            tracing::info!(index, "an index is made again");
            let mut progress = |m: &MonthDone| {
                tracing::debug!(
                    index,
                    month = m.month,
                    ms = m.ms,
                    "a month of an index is made again"
                );
            };
            let min = self.config.disk_free_min;
            let ran = rebuild::run_by_worker(&self.store, tbl, min, &mut progress);
            match Box::pin(ran).await {
                Ok(Rebuild::Done(doc)) => {
                    tracing::info!(index, months = doc.months.len(), "the index is whole again");
                    return Ok(Turn::More);
                }
                // The next one would only be emptied.
                Ok(Rebuild::HistoryGuard) => return Err(Error::HistoryGuard),
                Ok(Rebuild::Busy) => return Ok(Turn::Waits(Waits::Other)),
                Err(e) => {
                    tracing::warn!(index, error = %e, "an index was not made again");
                    failed = failed.or(Some(e));
                }
            }
        }
        failed.map_or(Ok(Turn::Done), |e| Err(e.into()))
    }

    /// The tables of the days that have to be made again.
    async fn tables(&self, now: SystemTime) -> Result<Turn, Error> {
        let run = tables::trigger(self.job(Full::Ends), now, self.k());
        let Some(report) = Box::pin(run).await? else {
            return Ok(Turn::Waits(Waits::Other));
        };
        for error in &report.beside {
            tracing::warn!(%error, "a day of the other statistics tables failed beside the tables that are made again");
        }
        for table in &report.ended {
            tracing::info!(table, day = report.day, "a table of the days is made again");
        }
        let mut failed = None;
        for f in report.failed {
            tracing::warn!(table = f.table, error = %f.error, "a table of the days was not made again");
            failed = failed.or(Some(f.error));
        }
        failed.map_or(Ok(Turn::Done), Err)
    }

    /// The floors of the rule rise, then one step of what it does not keep leaves the record. What the counts do not hold yet
    /// waits for them, but not on a disk that is almost full.
    async fn keep(&self, now: SystemTime) -> Result<Turn, Error> {
        let (store, min) = (&self.store, self.config.disk_free_min);
        let sizes = Sizes::read(store).await?;
        let falls = keep::night(store, &sizes, now).await?;
        let above = match falls {
            Some(Falls::Stays(above)) => above,
            _ => 0,
        };
        if let Some(Falls::Now(month)) = falls {
            tracing::info!(
                month = month.value(),
                "every month up to this one goes for the size of the record"
            );
        }
        self.board().night = Some((sizes, above));
        let machine = Machine::read(store, min).await?;
        let is_behind = || {
            [Act::Days, Act::Counts]
                .iter()
                .any(|act| self.line(*act).is_behind())
        };
        let lacks = match machine.free > machine.history {
            false => u16::MAX,
            true if is_behind() => 0,
            true => counts::lacks(self.job(Full::Ends)).await?,
        };
        let (rule, _) = door::rule(store).await?;
        let turn = fit::step(store, &rule, lacks, min, now).await?;
        if turn == Turn::More {
            tracing::info!("the record comes to the rule of what is kept");
        }
        Ok(turn)
    }

    async fn join(&self) -> Result<Turn, Error> {
        let r = compact::run(&self.store, self.config.disk_free_min).await?;
        if r.replaced.is_some() {
            return Ok(Turn::Waits(Waits::Engine));
        }
        let joined = r.done.as_ref().map(|t| &t.partition);
        tracing::info!(
            busy = r.busy,
            table = joined.map(|p| p.table.as_str()),
            partition = joined.map(|p| p.part),
            waiting = r.waiting.len(),
            no_room = r.no_room.len(),
            held = r.held.len(),
            "the small parts of a partition are joined"
        );
        Ok(if r.goes_on() {
            Turn::More
        } else if r.busy {
            Turn::Waits(Waits::Other)
        } else if r.stopped.is_some() || !r.waiting.is_empty() {
            Turn::Waits(Waits::Engine)
        } else {
            Turn::Done
        })
    }

    async fn upgrade(&self) -> Result<Turn, Error> {
        let ran = rewrite::run(&self.store, self.files, self.config.disk_free_min);
        Ok(match Box::pin(ran).await? {
            Rewritten::Nothing => Turn::Done,
            Rewritten::Partition { name, partition } => {
                tracing::info!(migration = name, partition, "a partition is rewritten");
                Turn::More
            }
            Rewritten::Done { name } => {
                tracing::info!(migration = name, "the rewrite of a heavy migration is done");
                Turn::Done
            }
            Rewritten::NoRoom { name, missing } => {
                tracing::warn!(
                    migration = name,
                    missing,
                    "no room for the next partition of a heavy migration"
                );
                Turn::Waits(Waits::Room(missing))
            }
            Rewritten::Waits | Rewritten::Held => Turn::Waits(Waits::Engine),
            Rewritten::Failed { name, error } => {
                tracing::error!(
                    %error,
                    "the rewrite of a heavy migration failed; bigbrotr migrate --confirm={name} goes on with it"
                );
                Turn::Done
            }
        })
    }

    /// The row of `act`, whose step this process stopped, as if it had not begun: a stop is no kill.
    async fn stopped(&self, act: Act) {
        let line = self.line(act).stopped();
        let written = async {
            let session = self.session().await?;
            let row = serde_json::to_value(&line).map_err(Error::Json)?;
            session.set_position(&act.row(), &row).await
        };
        if let Err(e) = written.await {
            tracing::warn!(error = %e, "a stopped step was not written down: it counts as one that was killed");
        }
    }

    /// Ends the statements of the worker in the engine, those of a killed one too, and the rewrite of a heavy migration and
    /// the build of the text index, which go on after the cancel of their statement.
    async fn cancel(&self) -> Result<(), bigbrotr_store::Error> {
        bulk::cancel(&self.store).await?;
        rewrite::end(&self.store, self.files).await?;
        text_index::TextIndex::of(&self.store).await?.end().await
    }
}

/// The worker as the tick has it.
pub(crate) struct Work {
    list: &'static [Act],
    pub(super) worker: Arc<Worker>,
    task: Option<JoinHandle<()>>,
    /// The cancel that `give_way` or `stop` started: until it ends the engine can work for a stopped step.
    cancel: Option<JoinHandle<()>>,
}

impl Work {
    /// `store` is not the one of the ticks; `postgres_url` is its URL.
    pub(crate) fn new(
        list: &'static [Act],
        store: Store,
        postgres_url: String,
        config: Checked,
        settings: Settings,
    ) -> Work {
        let facts = Facts {
            config: Some(Box::new(config.clone())),
            daily: true,
            ..settings.facts
        };
        let worker = Worker {
            store,
            postgres_url,
            config,
            keep: settings.keep,
            target: settings.target,
            facts,
            arrivals: settings.arrivals,
            rank: settings.rank,
            search: Search::new(settings.search),
            quiet_ms: settings.quiet_hour.utc_ms(),
            files: Files::BINARY,
            board: Mutex::default(),
        };
        Work {
            list,
            worker: Arc::new(worker),
            task: None,
            cancel: None,
        }
    }

    fn board(&self) -> MutexGuard<'_, Board> {
        self.worker.board()
    }

    /// Lets the worker go, under the schema lock, and takes the text index to the key, which needs no time; `store` is the
    /// one of the tick.
    pub(crate) async fn goes(&mut self, store: &Store) {
        // Not before the last row is read, which can hold a stop.
        if self.board().index.is_some() {
            match self.worker.search.follow(store).await {
                Ok(index) => self.board().index = Some(index),
                Err(e) => {
                    tracing::warn!(error = %e, "the text index was not switched or read; the next tick does it");
                }
            }
        }
        if self.task.as_ref().is_none_or(JoinHandle::is_finished) {
            let (list, worker) = (self.list, Arc::clone(&self.worker));
            self.task = Some(tokio::spawn(async move { worker.works(list).await }));
        }
    }

    /// Stops the worker, and says which act was in the middle of a step.
    async fn halt(&mut self) -> Option<Act> {
        let task = self.task.take()?;
        task.abort();
        let _ = task.await;
        let mut board = self.board();
        board.lines.values_mut().for_each(|line| line.waits = None);
        board.runs.take()
    }

    /// A `migrate` waits for `lock` (`announced`), or its session may be lost: the worker stops, and a task ends its
    /// statements in the engine, those of a killed one too, and then lets go of the lock. A lost lock with no step that ran
    /// has nothing to end, so it holds back no alert while ClickHouse is down. A cancel can take minutes, so this waits for
    /// it at most `wait`: the tick goes on writing the status row.
    pub(crate) async fn give_way(&mut self, lock: SchemaLock, announced: bool, wait: Duration) {
        let ran = self.halt().await;
        let worker = Arc::clone(&self.worker);
        let tries = if announced || ran.is_some() {
            CANCEL_TRIES
        } else {
            0
        };
        let mut cancel = tokio::spawn(async move {
            if let Some(act) = ran {
                worker.stopped(act).await;
            }
            for _ in 0..tries {
                let Err(e) = worker.cancel().await else {
                    break;
                };
                tracing::warn!(error = %e, "the statements of the worker were not ended");
                tokio::time::sleep(CANCEL_AGAIN).await;
            }
            if let Err(e) = lock.release().await {
                tracing::warn!(error = %e, "the schema lock ended with its connection");
            }
        });
        if tokio::time::timeout(wait, &mut cancel).await.is_err() {
            self.cancel = Some(cancel);
        }
    }

    /// Whether the cancel of `give_way` still runs, with the schema lock.
    pub(crate) fn gives_way(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| !c.is_finished())
    }

    /// The clean stop, before the last status row: no step runs after it.
    pub(crate) async fn stop(&mut self) {
        let Some(act) = self.halt().await else {
            return;
        };
        let worker = Arc::clone(&self.worker);
        self.cancel = Some(tokio::spawn(async move {
            worker.stopped(act).await;
            if let Err(e) = worker.cancel().await {
                tracing::warn!(error = %e, "the statements of the worker were not ended");
            }
        }));
    }

    /// Waits until the engine has ended the statements of the step that `stop` or `give_way` stopped.
    pub(crate) async fn cancelled(&mut self) {
        if let Some(cancel) = self.cancel.take()
            && let Err(e) = cancel.await
        {
            tracing::warn!(error = %e, "the cancel of the statements ended early");
        }
    }

    /// `Store::free_stopped_writers` at `now`, on the store of the worker.
    pub(crate) fn release(
        &self,
        now: SystemTime,
    ) -> JoinHandle<Result<Released, bigbrotr_store::Error>> {
        let worker = Arc::clone(&self.worker);
        tokio::spawn(async move { worker.store.free_stopped_writers(now).await })
    }

    // What the tick read.

    /// The offset of the clock of the host.
    pub(crate) fn clock(&self, offset_s: Option<i64>) {
        self.board().clock_offset_s = offset_s;
    }

    /// The end of the last backup that is done: one that a person made tonight is the one of tonight.
    pub(crate) fn backed_up(&self, at: Option<SystemTime>) {
        let mut board = self.board();
        board.backed_up_ms = board.backed_up_ms.max(at.map(unix_ms));
    }

    /// A damaged part is out of its table: an index that failed on it is made again at once.
    pub(crate) fn part_is_out(&self) {
        self.board().again.push(Act::Indexes);
    }

    /// The keys of a run of the ranking are gone: nothing that was said of it stands.
    pub(crate) fn lost_a_run(&self) {
        let mut board = self.board();
        (board.rank, board.rank_due_ms) = (None, None);
        board.again.push(Act::Rank);
    }

    /// Takes what the last row of maintain said, which stands until ClickHouse answers: a restart stops no search, starts no
    /// stopped index, and does not move the time from which the ranking is due.
    pub(crate) fn restore(
        &self,
        migration: Option<HeavyMigration>,
        index: Option<TextIndex>,
        rank: Option<RankStatus>,
    ) {
        self.worker.search.restore(index.as_ref());
        let mut board = self.board();
        (board.migration, board.index) = (Some(migration), Some(index));
        board.rank_due_ms = rank.as_ref().and_then(|rank| rank.due_ms);
        board.rank = rank;
    }

    pub(crate) fn is_restored(&self) -> bool {
        self.board().migration.is_some()
    }

    // What the status row says.

    pub(crate) fn runs(&self) -> bool {
        self.board().runs.is_some()
    }

    /// The worker at `now_ms`, for the status row.
    pub(crate) fn told(&self, now_ms: i64) -> told::Told {
        let acts = self.list.iter().filter(|act| self.worker.has(**act));
        let acts: Vec<Act> = acts.copied().collect();
        let board = self.board();
        let lines = acts.into_iter().filter_map(|act| {
            let line = board.lines.get(&act)?;
            let is_planned = act.when() != AT_ONCE || line.is_behind();
            Some(told::Line {
                name: act.name().to_owned(),
                runs: board.runs == Some(act),
                due_ms: is_planned.then(|| match line.waits {
                    Some(_) => now_ms,
                    None => line.due_ms(act.when(), now_ms, self.worker.quiet_ms),
                }),
                waits: line.waits.clone(),
                failed: line.failed.clone(),
                cut: line
                    .starts
                    .saturating_sub(u32::from(board.runs == Some(act))),
            })
        });
        told::Told {
            lines: lines.collect(),
            kept: (board.rule.as_ref()).map(|rule| told::Kept::of(rule, board.night.as_ref())),
        }
    }

    /// Whether the file has `[rank] seeds`.
    pub(crate) fn ranks(&self) -> bool {
        self.worker.rank.is_some()
    }

    /// `maintain.rank` of `bigbrotr.status/1`; `None` with no seeds, and while no maintain has read the runs.
    pub(crate) fn ranking(&self) -> Option<RankStatus> {
        self.worker.rank.as_ref()?;
        self.board().rank.clone()
    }

    pub(crate) fn migration(&self) -> Option<HeavyMigration> {
        self.board().migration.clone().flatten()
    }

    pub(crate) fn text_index(&self) -> Option<TextIndex> {
        self.board().index.clone().flatten()
    }
}

/// The day of `now`.
fn today(now: SystemTime) -> Date {
    Date::from_days(unix_ms(now).div_euclid(DAY_MS))
}

/// The words of `standing` in the status document. A run in force stays so while a later graph is over the bound.
/// `due_ms`: when the run that waits was first found due.
fn ranking(standing: &Standing, due_ms: Option<i64>) -> RankStatus {
    let day = |cut: u16| Date::from_days(cut.into()).to_string();
    let state = match standing {
        Standing {
            in_force: Some(_), ..
        } => RankSurface::Ready,
        Standing { over: Some(_), .. } => RankSurface::OverTheMemoryBound,
        Standing {
            last: Some(last), ..
        } if last.converged == 1 => RankSurface::ComputedAnew,
        Standing { .. } => RankSurface::NoConvergedRun,
    };
    RankStatus {
        state,
        in_force: standing.in_force.as_ref().map(|run| run.run),
        last: standing.last.as_ref().map(|run| RankRun {
            run: run.run,
            as_of: day(run.as_of),
            passes: run.passes,
            converged: run.converged == 1,
        }),
        over: standing.over.as_ref().map(|over| RankOver {
            as_of: day(over.cut),
            nodes: over.need.nodes,
            edges: over.need.edges,
            need_bytes: over.need.need,
            bound_bytes: over.need.bound,
        }),
        due_ms: due_ms.filter(|_| state == RankSurface::ComputedAnew),
    }
}

#[cfg(test)]
pub(in crate::maintain) mod tests;
