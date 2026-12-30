//! The jobs of maintain (docs/spec/code.md#maintain-jobs): a fixed table, each row with its name, the rule that says
//! when it is due, and whether it needs the go-ahead of the governor. A tick starts at most one due job, in a task of
//! its own, so it never waits for one; one heavy job runs at a time (docs/spec/flow.md#give-up-order, step 3). A job
//! that fails is tried again an hour later, and the others run meanwhile. The last run of each job is in its `job` row
//! `maintain:<name>`, so a restart repeats no job of the day.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::KindRuns;
use bigbrotr_core::doc::{
    HeavyMigration, JobWait, NextJob, RankOver, RankRun, RankStatus, RankSurface, Refetches,
    SearchSurface, SpaceWait, TextIndex,
};
use bigbrotr_core::sign::may_sign;
use bigbrotr_jobs::graph::{self, Due, Outcome, Standing, View};
use bigbrotr_jobs::io::keep::{self, Keep};
use bigbrotr_jobs::io::refetch::{self, Step};
use bigbrotr_jobs::nip85;
use bigbrotr_jobs::stats::monthly::{self, whole};
use bigbrotr_jobs::stats::run::{self as block, InTurns, Session};
use bigbrotr_jobs::stats::{day, health, rebuild as tables};
use bigbrotr_jobs::{Error, NoRoom};
use bigbrotr_store::Store;
use bigbrotr_store::canon::{self, Daily};
use bigbrotr_store::governor::{self, Bulk, Turns};
use bigbrotr_store::migrations::rewrite::{self, Ran as Rewritten};
use bigbrotr_store::migrations::{Files, SchemaLock};
use bigbrotr_store::ops::backup::verify::{self, Ended, Scope, Verify, Wait};
use bigbrotr_store::ops::backup::{BackupCmd, LOCK_WAIT};
use bigbrotr_store::ops::rebuild::{self, Lacking, MonthDone, Rebuild};
use bigbrotr_store::ops::{
    Checked, Facts, Hooks, OpsCmd, bulk, compact, prune, repair, scrub, text_index, view_tables,
};
use bigbrotr_store::pg::rows::job::STARTS;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::search::{Built, Search};
use crate::config::QuietHour;
use crate::date::{Date, unix_ms};
use crate::rebuild::slice_rows;

const DAY_MS: i64 = 86_400_000;
const MINUTE_MS: i64 = 60_000;
/// The checks of the closed insert days: from 00:15 UTC, then every 5 min (docs/spec/statistics.md#day-job).
const CHECKS_FROM_MS: i64 = 15 * MINUTE_MS;
const CHECKS_EVERY_MS: i64 = 5 * MINUTE_MS;
/// A job with more to do is due again after this tick and not in it: another heavy job that is due goes between.
const AFTER_THIS_TICK_MS: i64 = 1;
/// The wait after a run that failed, or that the disk or the governor cut short (start value).
const AGAIN_MS: i64 = 60 * MINUTE_MS;
/// The rows of the weekly scrub (start value, docs/spec/code.md#roles).
const SAMPLE: NonZeroU64 = match NonZeroU64::new(100_000) {
    Some(n) => n,
    None => NonZeroU64::MIN,
};
/// The wait after a run that found its lock taken: a job of another maintain, or a `bigbrotr rebuild`, runs.
const TAKEN_MS: i64 = MINUTE_MS;
/// The wait after a run of `marked_days` (start value). Under load the chain marks the day of now again and again, and
/// with no wait the heavy jobs after it in the table would never start.
const MARKED_EVERY_MS: i64 = MINUTE_MS;
/// How long after its hour a due backup waits for the end of a long job at most (start value).
const BACKUP_WAITS_MS: i64 = 60 * MINUTE_MS;
/// What a job waits for that gives way to live, in `waiting` of the status row.
const LIVE: &str = "live";
/// The wait before the cancel of the bulk statements is sent again after an error, and how often it is sent: over the
/// 300 s that a `migrate` waits for the schema lock (docs/spec/deploy.md#upgrade). With the lock no alert is evaluated.
const CANCEL_AGAIN: Duration = Duration::from_secs(10);
const CANCEL_TRIES: usize = 30;

/// One row of the table.
#[derive(Debug)]
pub(crate) struct Job {
    /// The name in `next` of the status row and in the log.
    name: &'static str,
    work: Work,
    every: Every,
    /// One heavy job runs at a time. A light one runs beside it: it never waits behind a heavy job that the history
    /// guard or a pause holds.
    heavy: bool,
    /// The job starts only with `bulk = may_start`, `statistics` also with `days`, and a backup under a disk guard too.
    /// Compaction asks by itself before each rewrite, because it writes the daily part snapshot also in a pause.
    go_ahead: bool,
    /// The job can run for hours, or waits in a run for the go-ahead, and it takes a turn (`With::turns`) for each of its
    /// steps: a due backup that waited for its end as long as it can (`backup_waits`) starts beside it and goes
    /// between two of them, and so do the marked days. At the history guard its run ends, but that of `statistics`.
    turns: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    RelayMap,
    Prune,
    Keep,
    Statistics,
    Rank,
    Nip85,
    Backup,
    BackupVerify,
    Locators,
    MarkedDays,
    Rebuilds,
    Monthly,
    Compaction,
    Scrub,
    Migration,
    TextIndex,
    Refetch,
}

/// When a job is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Every {
    /// Every so many days at `[resources] quiet_hour`; a run that maintain missed is due at once.
    Days(i64),
    /// From 00:15 UTC, then every 5 min. The two jobs of the statistics tables, the ranking and its publication start
    /// then only when they have work (`Jobs::wanted`), and the ranking of a day not before the quiet hour.
    Checks,
    /// At once, while there is work for it (`Jobs::exists`).
    Needed,
}

const fn daily(name: &'static str, work: Work) -> Job {
    Job {
        name,
        work,
        every: Every::Days(1),
        heavy: true,
        go_ahead: true,
        turns: false,
    }
}

impl Job {
    /// The name of its `job` row. The commands that a job runs have rows of their own (`backup`, `compact`).
    fn row(&self) -> String {
        format!("maintain:{}", self.name)
    }

    /// The job lock of a run: one for all heavy jobs, so a second maintain starts none beside the one of the first.
    fn slot(&self) -> &'static str {
        if self.heavy {
            "maintain:heavy"
        } else {
            "maintain:light"
        }
    }
}

/// The jobs, the first one first when several are due. The days of the statistics tables are first, so they stay a day
/// behind at most, one pass at a time, with the job that is due after them between two; then the ranking at the quiet
/// hour, minutes at most, which reads the last of these days, and the seconds in which its assertions are signed; then
/// the backup, before the jobs that can run for hours, and its verify after it. A backup that is due while a job with
/// `turns` runs waits for its end, so that one heavy job works on the disk; an hour after its own, and beside a job that
/// stands still, it goes between two steps of the job. A `prune` that stopped in the middle ends at once: until then an
/// answer can hold what a person took out of the record. The marked days, seconds each, go between two steps of such a job
/// at once, for it can wait for live, and no search has a whole answer until then. `keep` waits for the go-ahead itself,
/// but not under a disk guard, which only a removal ends: so it never waits behind a heavy job that the guard holds. The
/// compaction, the rewrite of a heavy migration and the build of the text index each run one partition at a time, for
/// hours or days, and each job before them that is due goes before the next one. `refetch` is last, as it is due
/// again at the tick after each step: before the others it would take the start of every tick from them.
pub(crate) const TABLE: [Job; 17] = [
    Job {
        heavy: false,
        go_ahead: false,
        ..daily("relay_map", Work::RelayMap)
    },
    Job {
        every: Every::Needed,
        heavy: false,
        go_ahead: false,
        ..daily("prune", Work::Prune)
    },
    Job {
        heavy: false,
        go_ahead: false,
        ..daily("keep", Work::Keep)
    },
    Job {
        every: Every::Checks,
        turns: true,
        ..daily("statistics", Work::Statistics)
    },
    Job {
        every: Every::Checks,
        turns: true,
        ..daily("rank", Work::Rank)
    },
    Job {
        every: Every::Checks,
        turns: true,
        ..daily("nip85", Work::Nip85)
    },
    daily("backup", Work::Backup),
    daily("backup_verify", Work::BackupVerify),
    Job {
        every: Every::Needed,
        ..daily("marked_days", Work::MarkedDays)
    },
    Job {
        every: Every::Needed,
        turns: true,
        ..daily("locators", Work::Locators)
    },
    Job {
        every: Every::Checks,
        turns: true,
        ..daily("rebuilds", Work::Rebuilds)
    },
    Job {
        turns: true,
        ..daily("monthly", Work::Monthly)
    },
    Job {
        go_ahead: false,
        ..daily("compaction", Work::Compaction)
    },
    // ClickHouse checks its own checksums at each read and merge: a scrub adds only what our writer stored wrong.
    Job {
        every: Every::Days(7),
        ..daily("scrub", Work::Scrub)
    },
    Job {
        every: Every::Needed,
        ..daily("migration", Work::Migration)
    },
    // It asks for the go-ahead itself, before each partition.
    Job {
        every: Every::Needed,
        go_ahead: false,
        ..daily("text_index", Work::TextIndex)
    },
    Job {
        every: Every::Needed,
        heavy: false,
        go_ahead: false,
        ..daily("refetch", Work::Refetch)
    },
];

/// The last run of a job, by the clock of the ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Last {
    started_ms: i64,
    /// The run is not done: the job is due again from this time.
    again_at_ms: Option<i64>,
    /// The wrong rows that a scrub found.
    bad: Option<u64>,
    /// What did not start for want of space.
    no_room: Option<NoRoom>,
}

impl Last {
    /// The run of a `job` row (`Ran::row`). One that is not done says nothing: a restart tries the job again at once.
    fn of_row(row: &Value) -> Option<Last> {
        (row["done"] == true).then_some(Last {
            started_ms: row["started_ms"].as_i64()?,
            again_at_ms: None,
            bad: row["bad"].as_u64(),
            no_room: None,
        })
    }
}

/// The time from which a job is due, Unix ms. A last run more than `AGAIN_MS` later than `now_ms`, or one to try again
/// later than that, comes from a clock that was ahead: it counts as none, else the job would wait until that date. A
/// smaller step of the clock moves a run by no more than itself, and repeats none. `quiet_ms`: the quiet hour, after
/// midnight UTC.
fn due(every: Every, last: Option<Last>, now_ms: i64, quiet_ms: i64) -> i64 {
    let last = last.filter(|l| l.again_at_ms.unwrap_or(l.started_ms) <= now_ms + AGAIN_MS);
    if let Some(at_ms) = last.and_then(|l| l.again_at_ms) {
        return at_ms;
    }
    let midnight = now_ms - now_ms.rem_euclid(DAY_MS);
    match every {
        Every::Days(days) => {
            // The newest quiet hour at `ms`.
            let hour = |ms: i64| ms - (ms - quiet_ms).rem_euclid(DAY_MS);
            let newest = hour(now_ms);
            last.map_or(newest, |l| newest.max(hour(l.started_ms) + days * DAY_MS))
        }
        Every::Checks => {
            let first = midnight + CHECKS_FROM_MS;
            last.map_or(first, |l| first.max(l.started_ms + CHECKS_EVERY_MS))
        }
        Every::Needed => now_ms,
    }
}

/// Whether a due backup still waits for the end of the job that runs: `BACKUP_WAITS_MS` from its own hour, never from the
/// last backup, whose late start would make each next one later. The first backup, one that failed, and one after a run
/// of a clock that was ahead (`due`), wait for nothing.
fn backup_waits(last: Option<Last>, now_ms: i64, quiet_ms: i64) -> bool {
    last.is_some_and(|last| {
        last.again_at_ms.is_none()
            && last.started_ms <= now_ms + AGAIN_MS
            && now_ms < due(Every::Days(1), Some(last), now_ms, quiet_ms) + BACKUP_WAITS_MS
    })
}

/// When a run that a pause of the governor ended is due again. The wait for live has an end soon, and the 5 min after it
/// are short: a try each hour would miss them for days, as 60 min are four whole waits (docs/spec/flow.md#jobs-wait).
async fn after_pause(store: &Store) -> End {
    match governor::gives_way(store).await {
        true => End::Again(MINUTE_MS),
        false => End::Again(AGAIN_MS),
    }
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ran {
    started_ms: i64,
    end: End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Done,
    /// The scrub, with the number of its wrong rows.
    Scrubbed(u64),
    /// Work is left: the job is due again after this many ms.
    Again(i64),
    /// The disk has no room for a run of the job: it is due again in an hour.
    NoRoom(NoRoom),
}

impl Ran {
    /// The checkpoint of the `job` row.
    fn row(self) -> Value {
        let bad = match self.end {
            End::Scrubbed(bad) => Some(bad),
            End::Done | End::Again(_) | End::NoRoom(_) => None,
        };
        json!({
            "started_ms": self.started_ms,
            "done": !matches!(self.end, End::Again(_) | End::NoRoom(_)),
            "bad": bad,
        })
    }
}

/// What the jobs work with: a store of their own, so no statement of a tick waits behind one of a job.
struct With {
    store: Store,
    postgres_url: String,
    config: Checked,
    /// For the backup, with `config` in it.
    facts: Facts,
    keep: Keep,
    /// The days of `by_arrival` that stay.
    arrivals: u32,
    /// `None` with no `[rank] seeds`.
    rank: Option<View>,
    search: Search,
    quiet_ms: i64,
    /// The migrations of this binary, or in a test those and a heavy file after them.
    files: Files<'static>,
    /// Of a job with `turns` and the backup beside it.
    turns: Turns,
}

impl With {
    /// What a job of the crate `jobs` works with, its reads and statements on `store`.
    fn job<'a>(&'a self, store: &'a Store) -> block::Job<'a> {
        block::Job {
            store,
            postgres_url: &self.postgres_url,
            disk_free_min: self.config.disk_free_min,
            turns: None,
        }
    }

    /// `job` of a job with `turns`; `days`: of `statistics`.
    fn in_turns(&self, days: bool) -> block::Job<'_> {
        block::Job {
            turns: Some(InTurns {
                of: &self.turns,
                days,
            }),
            ..self.job(&self.store)
        }
    }

    async fn session(&self) -> Result<Session, Error> {
        Session::open(self.job(&self.store)).await
    }

    /// The starts of the `job` rows `rows` count no more (`begin`): this maintain ended the runs itself, or nothing is
    /// left of their work.
    async fn uncount(&self, rows: &[String]) {
        let written = async {
            let session = self.session().await?;
            for name in rows {
                if let Some(Value::Object(mut row)) = session.position(name).await?
                    && row.remove(STARTS).is_some()
                {
                    session.set_position(name, &row.into()).await?;
                }
            }
            Ok::<_, Error>(())
        };
        if let Err(e) = written.await {
            tracing::warn!(error = %e, "the starts of the jobs were not taken back: their runs count as cut ones");
        }
    }

    /// Where the ranking stands, read on `store`.
    async fn standing(&self, store: &Store) -> Result<Standing, Error> {
        let job = self.job(store);
        graph::standing(job, &Session::open(job).await?).await
    }

    /// K, the rows of one slice of a statistics job.
    fn k(&self) -> u64 {
        slice_rows(self.config.clickhouse_share)
    }

    /// Cancels the bulk statements of maintain in the engine, those of a killed run too, and ends the rewrite of a heavy
    /// migration and the build of the text index, which go on after the cancel of their statement
    /// (docs/spec/cli.md#migrate).
    async fn cancel(&self) -> Result<(), bigbrotr_store::Error> {
        bulk::cancel(&self.store).await?;
        rewrite::end(&self.store, self.files).await?;
        text_index::TextIndex::of(&self.store).await?.end().await
    }
}

struct Running {
    job: &'static Job,
    task: JoinHandle<Ran>,
}

/// What `bigbrotr.toml` asks of the jobs.
#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) keep: Keep,
    /// The days of `by_arrival` that stay.
    pub(crate) arrivals: u32,
    pub(crate) quiet_hour: QuietHour,
    /// `None` with no `[rank] seeds`.
    pub(crate) rank: Option<View>,
    /// The kinds of the text index; `None` with `[search] enabled = false`.
    pub(crate) search: Option<KindRuns>,
}

pub(crate) struct Jobs {
    table: &'static [Job],
    with: Arc<With>,
    /// `last` holds the runs of the `job` rows. Before it does, no job starts.
    loaded: bool,
    last: BTreeMap<&'static str, Last>,
    running: Vec<Running>,
    /// A backup is done, so there is one to verify.
    backed_up: bool,
    /// What the locators lacked at the last `start`.
    lacking: Lacking,
    /// Up to when the log said which steps of the jobs wrote to the disk.
    spills_told: SystemTime,
    /// A job ended since that look.
    spills_due: bool,
    /// When the last damaged part went out of its table; `None`: none did since this process began.
    part_out_ms: Option<i64>,
    /// The heavy migrations whose rewrite has not ended, at the last `start` that read them; `None` before the first.
    rewrites: Option<rewrite::Open>,
    /// The refetches at the last `start` that read them.
    refetch: Option<Refetches>,
    /// A removal, of a person or of `keep`, had stopped in the middle at the last `start`.
    stopped_prune: bool,
    /// Where the ranking stood at the last `start` that read it; `None`: the next one reads it.
    ranking: Option<Standing>,
    /// What the status row says of the ranking until a `start` has read it: what it said before.
    said_ranking: Option<RankStatus>,
    /// When the last look of the job `rank` found a run due; `None`: it found none.
    rank_due_ms: Option<i64>,
    /// How far the clock of the host is off, as a census that runs measured it.
    clock_offset_s: Option<i64>,
    /// The heavy jobs that gave way at the last `start`.
    waiting: Vec<JobWait>,
    /// The text index at the last `start` that read it; `None` before the first.
    index: Option<Option<TextIndex>>,
    /// The cancel that `give_way` or `stop` started: until it ends the engine can work for a stopped job.
    cancel: Option<JoinHandle<()>>,
}

impl Jobs {
    /// `store` is not the one of the ticks; `postgres_url` is its URL. The backup target is that of `facts`.
    pub(crate) fn new(
        table: &'static [Job],
        store: Store,
        postgres_url: String,
        config: Checked,
        facts: Facts,
        settings: Settings,
    ) -> Jobs {
        let facts = Facts {
            config: Some(Box::new(config.clone())),
            daily: true,
            ..facts
        };
        Jobs {
            table,
            with: Arc::new(With {
                store,
                postgres_url,
                config,
                facts,
                keep: settings.keep,
                arrivals: settings.arrivals,
                rank: settings.rank,
                search: Search::new(settings.search),
                quiet_ms: settings.quiet_hour.utc_ms(),
                files: Files::BINARY,
                turns: Turns::default(),
            }),
            loaded: false,
            last: BTreeMap::new(),
            running: Vec::new(),
            backed_up: false,
            lacking: Lacking::default(),
            spills_told: SystemTime::now(),
            spills_due: false,
            part_out_ms: None,
            rewrites: None,
            refetch: None,
            stopped_prune: false,
            ranking: None,
            said_ranking: None,
            rank_due_ms: None,
            clock_offset_s: None,
            waiting: Vec::new(),
            index: None,
            cancel: None,
        }
    }

    /// The offset of the clock that the tick read.
    pub(crate) fn clock(&mut self, offset_s: Option<i64>) {
        self.clock_offset_s = offset_s;
    }

    /// Whether a job runs now.
    pub(crate) fn running(&self) -> bool {
        !self.running.is_empty()
    }

    /// The wrong rows of the last scrub; `None` before the first, and after one that failed.
    pub(crate) fn scrub_failed(&self) -> Option<u64> {
        self.table
            .iter()
            .filter(|j| j.work == Work::Scrub)
            .find_map(|j| self.last.get(j.name)?.bad)
    }

    /// The end of the last backup that is done, of any process: a `bigbrotr backup run` after the hour for heavy jobs
    /// is the backup of the day.
    pub(crate) fn backed_up(&mut self, at: Option<SystemTime>) {
        self.backed_up |= at.is_some();
        let Some(started_ms) = at.map(unix_ms) else {
            return;
        };
        for job in self.table.iter().filter(|j| j.work == Work::Backup) {
            let last = self.last.get(job.name);
            if last.is_none_or(|l| l.started_ms < started_ms) {
                let done = Last {
                    started_ms,
                    again_at_ms: None,
                    bad: None,
                    no_room: None,
                };
                self.last.insert(job.name, done);
            }
        }
    }

    /// `maintain.migration` of `bigbrotr.status/1` as `start` last read it; `None` before the first read.
    pub(crate) fn migration(&self) -> Option<Option<&HeavyMigration>> {
        self.rewrites.as_ref().map(|r| r.first.as_ref())
    }

    /// `maintain.refetch` of `bigbrotr.status/1`, as `start` last read it.
    pub(crate) fn refetches(&self) -> Option<&Refetches> {
        self.refetch.as_ref()
    }

    /// `maintain.waits_for_space` of `bigbrotr.status/1`. A restart forgets it, and tries the run again at once.
    pub(crate) fn waits_for_space(&self) -> Option<SpaceWait> {
        let runs = |name: &str| self.running.iter().any(|r| r.job.name == name);
        let no_room = |(name, last): (&&str, &Last)| last.no_room.filter(|_| !runs(name));
        self.last.iter().find_map(no_room).map(|n| SpaceWait {
            table: n.table.to_owned(),
            need_bytes: n.need,
            missing_free_bytes: n.missing,
        })
    }

    /// `maintain.waiting` of `bigbrotr.status/1`.
    pub(crate) fn waiting(&self) -> &[JobWait] {
        &self.waiting
    }

    /// Whether the file has `[rank] seeds`.
    pub(crate) fn ranks(&self) -> bool {
        self.with.rank.is_some()
    }

    /// `maintain.rank` of `bigbrotr.status/1`; `None` with no seeds, and while no maintain has read the runs.
    pub(crate) fn ranking(&self) -> Option<RankStatus> {
        self.with.rank.as_ref()?;
        let ranking = |standing| ranking(standing, self.rank_due_ms);
        let read = self.ranking.as_ref().map(ranking);
        read.or_else(|| self.said_ranking.clone())
    }

    /// Takes `rank` of the last row of maintain, which stands until ClickHouse answers. A restart does not move the time
    /// from which the ranking is due.
    pub(crate) fn restore_ranking(&mut self, last: Option<RankStatus>) {
        self.rank_due_ms = last.as_ref().and_then(|rank| rank.due_ms);
        self.said_ranking = last;
    }

    /// A damaged part is out of its table, so a rebuild that failed on it waits for nothing: it is due now, and so is one
    /// that began before `now_ms` and fails later. Without a part that goes, the next try would fail as the last one did.
    pub(crate) fn part_is_out(&mut self, now_ms: i64) {
        self.part_out_ms = Some(now_ms);
        for job in self.table.iter().filter(|j| reads_the_record(j)) {
            if let Some(last) = self.last.get_mut(job.name) {
                last.again_at_ms = None;
            }
        }
    }

    /// The keys of a run of the ranking are gone: nothing that was said of it stands, and the next `start` reads where it
    /// is.
    pub(crate) fn lost_a_run(&mut self) {
        (self.ranking, self.said_ranking, self.rank_due_ms) = (None, None, None);
    }

    /// Takes `migration` of the last row of maintain, which stands until ClickHouse answers.
    pub(crate) fn restore_migration(&mut self, first: Option<HeavyMigration>) {
        self.rewrites = Some(rewrite::Open { first, due: false });
    }

    /// `maintain.text_index` of `bigbrotr.status/1` as `start` last read it; `None` before the first read.
    pub(crate) fn text_index(&self) -> Option<Option<&TextIndex>> {
        self.index.as_ref().map(|i| i.as_ref())
    }

    /// Takes `text_index` of the last row of maintain, which stands until ClickHouse answers: a search does not stop
    /// for a restart of maintain, and a stopped index does not start by one.
    pub(crate) fn restore_text_index(&mut self, last: Option<TextIndex>) {
        self.with.search.restore(last.as_ref());
        self.index = Some(last);
    }

    /// Whether the job exists on this installation now: a backup only with a target, its verify only with a backup, the
    /// two of the locators only while these lack rows, `prune` only while a removal has stopped in the middle, the rewrite
    /// of a heavy migration only while one is queued, the build of the text index only while a partition lacks it,
    /// `refetch` only while a kind waits for it, and the ranking only with seeds.
    fn exists(&self, job: &Job) -> bool {
        let target = self.with.facts.backup_url.is_some();
        match job.work {
            Work::Backup => target,
            Work::BackupVerify => target && self.backed_up,
            Work::Locators => !self.lacking.whole.is_empty(),
            Work::MarkedDays => self.lacking.days,
            Work::Prune => self.stopped_prune,
            Work::Migration => self.rewrites.as_ref().is_some_and(|r| r.due),
            Work::TextIndex => {
                let index = self.index.as_ref().and_then(Option::as_ref);
                index.is_some_and(|i| i.state == SearchSurface::Building)
            }
            Work::Refetch => self.refetch.as_ref().is_some_and(|r| r.open.is_some()),
            Work::Rank => self.with.rank.is_some(),
            Work::Nip85 => self
                .with
                .rank
                .as_ref()
                .is_some_and(|view| view.publish.is_some()),
            _ => true,
        }
    }

    fn due(&self, job: &Job, now_ms: i64) -> i64 {
        let last = self.last.get(job.name).copied();
        due(job.every, last, now_ms, self.with.quiet_ms)
    }

    /// The jobs that do not run now, with the time from which each is due, the first one first.
    pub(crate) fn next(&self, now_ms: i64) -> Vec<NextJob> {
        let mut next: Vec<NextJob> = self
            .table
            .iter()
            .filter(|j| self.loaded && self.exists(j))
            .filter(|j| self.running.iter().all(|r| r.job.name != j.name))
            .map(|j| NextJob {
                job: j.name.to_owned(),
                at_ms: self.due(j, now_ms),
            })
            .collect();
        next.sort_by_key(|n| n.at_ms);
        next
    }

    /// The first step of a tick: takes the result of each job that has ended, and at the first one the runs of an
    /// earlier process.
    pub(crate) async fn reap(&mut self, now_ms: i64) {
        if !self.loaded {
            match self.load().await {
                Ok(()) => self.loaded = true,
                Err(e) => {
                    tracing::warn!(error = %e, "the last runs of the jobs were not read; the next tick reads them");
                }
            }
        }
        let (ended, running) = std::mem::take(&mut self.running)
            .into_iter()
            .partition(|r: &Running| r.task.is_finished());
        self.running = running;
        for r in ended {
            self.take(r, now_ms).await;
        }
    }

    async fn load(&mut self) -> Result<(), Error> {
        let session = self.with.session().await?;
        for job in self.table {
            if let Some(last) = last_run(&session, job, &self.with.keep).await? {
                self.last.insert(job.name, last);
            }
        }
        Ok(())
    }

    /// Waits for the task of `r` and keeps how it ended. A stopped one leaves its job due.
    async fn take(&mut self, r: Running, now_ms: i64) {
        let job = r.job.name;
        if r.job.work == Work::Rank {
            self.said_ranking = self.ranking();
            self.ranking = None;
        }
        let ran = match r.task.await {
            Ok(ran) => ran,
            Err(stopped) if stopped.is_cancelled() => {
                tracing::info!(job, "a job of maintain stopped; it runs again");
                return;
            }
            Err(e) => {
                tracing::error!(job, error = %e, "a job of maintain died; it runs again in an hour");
                Ran {
                    started_ms: now_ms,
                    end: End::Again(AGAIN_MS),
                }
            }
        };
        let is_free =
            reads_the_record(r.job) && self.part_out_ms.is_some_and(|out| ran.started_ms < out);
        let last = Last {
            started_ms: ran.started_ms,
            again_at_ms: match ran.end {
                End::Again(_) if is_free => None,
                End::Again(wait) => Some(now_ms.saturating_add(wait)),
                End::NoRoom(_) => Some(now_ms.saturating_add(AGAIN_MS)),
                End::Done | End::Scrubbed(_) => None,
            },
            bad: match ran.end {
                End::Scrubbed(bad) => Some(bad),
                End::Done | End::Again(_) | End::NoRoom(_) => None,
            },
            no_room: match ran.end {
                End::NoRoom(no_room) => Some(no_room),
                End::Done | End::Again(_) | End::Scrubbed(_) => None,
            },
        };
        self.backed_up |= r.job.work == Work::Backup && ran.end == End::Done;
        self.last.insert(job, last);
        self.spills_due = true;
    }

    /// One line for each step of the jobs with a statement that wrote to the disk what its memory did not hold, since the
    /// last look (docs/spec/statistics.md#spills), when a job ended since then. Not where the result of a job is taken: no
    /// step of a tick or of a stop waits there for an engine that does not answer.
    pub(crate) async fn tell_spills(&mut self, store: &Store) {
        // The engine logs a statement after its answer: one of the last second is for the next look.
        let to = SystemTime::now() - Duration::from_secs(1);
        if !self.spills_due || to <= self.spills_told {
            return;
        }
        let spills = store.spills(self.spills_told, to).await;
        self.spills_due = false;
        match spills {
            Ok(spills) => {
                self.spills_told = to;
                for s in spills {
                    let (step, statements, of, bytes) = (s.step, s.statements, s.of, s.bytes);
                    tracing::info!(
                        step,
                        statements,
                        of,
                        bytes,
                        "a step of a job wrote to the disk what its memory did not hold"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "the spills of the jobs were not read; the next job that ends reads them");
            }
        }
    }

    /// Starts the first due job that may run at `now`. What the locators lack, the heavy migrations, the refetches and
    /// the go-ahead are read on `store`, the one of the tick.
    pub(crate) async fn start(&mut self, store: &Store, now: SystemTime) {
        let now_ms = unix_ms(now);
        self.lacking = rebuild::lacking(store).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "what the locators lack was not read; the next tick reads it");
            Lacking::default()
        });
        match rewrite::read(store, self.with.files, self.with.config.disk_free_min).await {
            Ok(open) => self.rewrites = Some(open),
            Err(e) => {
                tracing::warn!(error = %e, "the heavy migrations were not read; the next tick reads them");
                if let Some(last) = &mut self.rewrites {
                    last.due = false;
                }
            }
        }
        self.stopped_prune = prune::stopped(store).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the actions of prune were not read; the next tick reads them");
            false
        });
        match refetch::standing(store).await {
            Ok(refetches) => self.refetch = refetches,
            Err(e) => {
                tracing::warn!(error = %e, "the refetches were not read; the next tick reads them");
            }
        }
        if self.with.rank.is_some() && self.ranking.is_none() {
            self.ranking = self.with.standing(store).await.map_or_else(
                |e| {
                    tracing::warn!(error = %e, "the runs of the ranking were not read; the next tick reads them");
                    None
                },
                Some,
            );
        }
        // Not before the last row is read, which can hold a stop.
        if self.index.is_some() {
            match self.with.search.follow(store).await {
                Ok(index) => self.index = Some(index),
                Err(e) => {
                    tracing::warn!(error = %e, "the text index was not switched or read; the next tick does it");
                }
            }
        }
        let for_live = governor::gives_way(store).await;
        let wait = |job: &Job, of: &str| JobWait {
            job: job.name.to_owned(),
            of: of.to_owned(),
        };
        // The one that runs is at its next step at the latest; two end there and are due again soon (`after_pause`).
        let steps = |job: &Job| job.turns || matches!(job.work, Work::Backup | Work::Keep);
        let comes_back = |job: &Job| {
            let again = self.last.get(job.name).and_then(|last| last.again_at_ms);
            matches!(job.work, Work::Compaction | Work::BackupVerify)
                && again.is_some_and(|at_ms| (now_ms + 1..=now_ms + MINUTE_MS).contains(&at_ms))
        };
        let running = self.running.iter().map(|r| r.job).filter(|j| steps(j));
        let running: Vec<JobWait> = running.map(|j| wait(j, LIVE)).collect();
        let one_runs = !running.is_empty();
        let back = self.table.iter().filter(|j| comes_back(j));
        let all = running.into_iter().chain(back.map(|j| wait(j, LIVE)));
        self.waiting = all.filter(|_| for_live).collect();
        let (mut bulk, mut named) = (None, false);
        for job in self.table {
            let mut same = self.running.iter().filter(|r| r.job.heavy == job.heavy);
            let between = matches!(job.work, Work::Backup | Work::MarkedDays);
            let beside = between && same.clone().any(|r| r.job.turns);
            let busy = same.any(|r| !(beside && r.job.turns));
            if !self.loaded || busy || !self.exists(job) || self.due(job, now_ms) > now_ms {
                continue;
            }
            let last = self.last.get(job.name).copied();
            let free_min = self.with.config.disk_free_min;
            // Beside a job that stands still, for live or for free space, it holds nothing up.
            if beside
                && job.work == Work::Backup
                && !for_live
                && backup_waits(last, now_ms, self.with.quiet_ms)
            {
                let may = match bulk {
                    Some(b) => b,
                    None => *bulk.insert(governor::go_ahead(store, free_min).await),
                };
                if may != Bulk::Stop {
                    let of = self.running.iter().find(|r| r.job.turns);
                    self.waiting.extend(of.map(|r| wait(job, r.job.name)));
                    continue;
                }
            }
            if job.go_ahead {
                // The marked days take seconds each, and until they are rebuilt no search has a whole answer. A backup
                // beside a job waits for live before each of its own steps.
                let beside_live = job.work == Work::MarkedDays || beside;
                let may = match bulk {
                    _ if beside_live => governor::go_ahead_beside_live(store, free_min).await,
                    Some(b) => b,
                    None => *bulk.insert(governor::go_ahead(store, free_min).await),
                };
                let starts = match (may, job.work) {
                    (Bulk::MayStart, _) | (Bulk::Days, Work::Statistics) => true,
                    (_, Work::Backup) => self.disk_guarded(store).await,
                    _ => false,
                };
                if !starts {
                    // The first one is that which starts when live is in time again.
                    let first = for_live && !beside_live && !one_runs && !named;
                    if first && self.wanted(job, store, now).await {
                        self.waiting.push(wait(job, LIVE));
                        named = true;
                    }
                    continue;
                }
            }
            if !self.wanted(job, store, now).await {
                continue;
            }
            let days = job.go_ahead && bulk == Some(Bulk::Days);
            if days && job.work == Work::Statistics && !self.fits(job, store, now).await {
                continue;
            }
            let with = Arc::clone(&self.with);
            let task = tokio::spawn(async move { once(job, &with, now, beside).await });
            self.running.push(Running { job, task });
            return;
        }
    }

    /// Whether a disk guard holds: then no go-ahead comes until space is free. The backup does not wait for that: it
    /// writes nothing on the disk of the record, and a full disk is when it is needed most.
    async fn disk_guarded(&self, store: &Store) -> bool {
        let guarded = governor::disk_guarded(store, self.with.config.disk_free_min).await;
        guarded.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the disk guard was not read; the next tick reads it");
            false
        })
    }

    /// Whether a job that is due has work: a job of the statistics tables runs only while a day, or a rebuild, waits for
    /// it, the ranking only from the quiet hour on while the last day has no run, and its publication only while a run is
    /// not signed and the clock is right. With none, and after a read that failed, it is asked again at its next check. The reads are on
    /// `store`, the one of the tick.
    async fn wanted(&mut self, job: &Job, store: &Store, now: SystemTime) -> bool {
        let of = self.with.job(store);
        let asked = match job.work {
            Work::Statistics => match day::due(of, now).await {
                Ok(false) => health::due(of, now).await,
                due => due,
            },
            Work::Rebuilds => tables::due(of, now).await,
            Work::Rank => ranking_due(of, &self.with, now).await,
            Work::Nip85 => signing_due(of, self.with.rank.as_ref(), self.clock_offset_s).await,
            _ => return true,
        };
        if job.work == Work::Rank {
            match asked {
                // the run that failed is the one that is due: the time of the first look stands
                Ok(true) => _ = self.rank_due_ms.get_or_insert(unix_ms(now)),
                Ok(false) => self.rank_due_ms = None,
                Err(_) => {}
            }
        }
        let wanted = match asked {
            Ok(true) => true,
            Ok(false) => {
                // A person can have done what the runs that were killed did not end.
                self.with.uncount(&[job.row()]).await;
                false
            }
            Err(e) => {
                tracing::warn!(job = job.name, error = %e, "the work of a job was not read; the next check reads it");
                false
            }
        };
        if !wanted {
            let checked = Last {
                started_ms: unix_ms(now),
                again_at_ms: None,
                bad: None,
                no_room: None,
            };
            self.last.insert(job.name, checked);
        }
        wanted
    }

    /// Whether the daily statistics have room above the collection guard, where live stops. With none `status` says so,
    /// and they are due again in an hour, as every run that the disk has no room for.
    async fn fits(&mut self, job: &Job, store: &Store, now: SystemTime) -> bool {
        let no_room = match day::no_room(self.with.job(store)).await {
            Ok(None) => return true,
            Ok(Some(n)) => {
                tracing::warn!(
                    need = n.need,
                    missing = n.missing,
                    "the disk has no room for the daily statistics above the collection guard"
                );
                Some(n)
            }
            Err(e) => {
                tracing::warn!(error = %e, "the room for the daily statistics was not read; they try again in an hour");
                None
            }
        };
        let now_ms = unix_ms(now);
        let waits = Last {
            started_ms: now_ms,
            again_at_ms: Some(now_ms + AGAIN_MS),
            bad: None,
            no_room,
        };
        self.last.insert(job.name, waits);
        false
    }

    /// Stops the jobs that run; each is due again. Returns their `job` rows, for `With::stopped`, and whether one was
    /// heavy: the engine goes on with the statement of a task that stopped, until a cancel.
    async fn halt(&mut self, now_ms: i64) -> (Vec<String>, bool) {
        let running = std::mem::take(&mut self.running);
        self.waiting.clear();
        let rows = running.iter().map(|r| r.job.row()).collect();
        let heavy = running.iter().any(|r| r.job.heavy);
        for r in running {
            r.task.abort();
            self.take(r, now_ms).await;
        }
        (rows, heavy)
    }

    /// A `migrate` waits for `lock` (`announced`; docs/spec/deploy.md#upgrade, step 2), or its session may be lost: the
    /// jobs stop, and a task cancels the bulk statements of maintain, those of a killed run too, and then lets go of the
    /// lock. A lost lock with no heavy job has nothing to cancel, so it holds back no alert while ClickHouse is down. A
    /// cancel can take minutes, so this waits for it at most `wait`: the tick goes on writing the status row.
    pub(crate) async fn give_way(
        &mut self,
        lock: SchemaLock,
        announced: bool,
        now_ms: i64,
        wait: Duration,
    ) {
        let (halted, heavy) = self.halt(now_ms).await;
        let with = Arc::clone(&self.with);
        let tries = if announced || heavy { CANCEL_TRIES } else { 0 };
        let mut cancel = tokio::spawn(async move {
            if !halted.is_empty() {
                with.uncount(&halted).await;
            }
            for _ in 0..tries {
                let Err(e) = with.cancel().await else {
                    break;
                };
                tracing::warn!(error = %e, "the bulk statements were not cancelled");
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

    /// The clean stop, before the last status row: no job runs after it.
    pub(crate) async fn stop(&mut self, now_ms: i64) {
        let (halted, heavy) = self.halt(now_ms).await;
        if !halted.is_empty() {
            let with = Arc::clone(&self.with);
            self.cancel = Some(tokio::spawn(async move {
                with.uncount(&halted).await;
                if heavy && let Err(e) = with.cancel().await {
                    tracing::warn!(error = %e, "the bulk statements were not cancelled");
                }
            }));
        }
    }

    /// Waits until the engine has ended the statements of the jobs that `stop` or `give_way` stopped.
    pub(crate) async fn cancelled(&mut self) {
        if let Some(cancel) = self.cancel.take()
            && let Err(e) = cancel.await
        {
            tracing::warn!(error = %e, "the cancel of the bulk statements ended early");
        }
    }
}

/// The run in the `job` row of `job`. That of `keep` counts only while the key is the one of the announcement: after a
/// change the round is due at once, and takes the announcement back or gives it the new value. Else `status` would name
/// a removal that does not come, until the round of the next day.
async fn last_run(session: &Session, job: &Job, keep: &Keep) -> Result<Option<Last>, Error> {
    if job.work == Work::Keep {
        let announced = keep::announcement(session).await?;
        if announced.is_some_and(|a| a.keep != keep.written) {
            return Ok(None);
        }
    }
    let row = session.position(&job.row()).await?;
    Ok(row.as_ref().and_then(Last::of_row))
}

/// One run of `job` at `now`, `beside` a job with `turns` or not. A failure is logged here: it ends no tick and no other
/// job.
async fn once(job: &'static Job, with: &With, now: SystemTime, beside: bool) -> Ran {
    locked(job, with, now, beside)
        .await
        .unwrap_or_else(|e| failed(job, now, &e))
}

/// Whether the job builds locators from `events`, so that a damaged part of it ends each run.
fn reads_the_record(job: &Job) -> bool {
    matches!(job.work, Work::Locators | Work::MarkedDays)
}

fn failed(job: &Job, now: SystemTime, e: &Error) -> Ran {
    if matches!(e, Error::HistoryGuard) {
        tracing::info!(
            job = job.name,
            "a job of maintain ended at the history guard; it starts again once the disk has more free space"
        );
    } else {
        tracing::warn!(job = job.name, error = %e, "a job of maintain failed; it runs again in an hour");
    }
    Ran {
        started_ms: unix_ms(now),
        end: End::Again(AGAIN_MS),
    }
}

/// `once` under the lock of its slot, with its end in the `job` row. The lock ends with its session, so a maintain that
/// was killed leaves none. A run `beside` another one waits for its turn first; the lock of the slot is the one of that
/// other run, which keeps it until this one has ended.
async fn locked(
    job: &'static Job,
    with: &With,
    now: SystemTime,
    beside: bool,
) -> Result<Ran, Error> {
    let started_ms = unix_ms(now);
    let _turn = match beside {
        true => Some(with.turns.take().await),
        false => None,
    };
    let session = with.session().await?;
    let slot = session.try_lock(job.slot()).await?;
    if !slot && !beside {
        return Ok(Ran {
            started_ms,
            end: End::Again(TAKEN_MS),
        });
    }
    let ran = match last_run(&session, job, &with.keep).await? {
        Some(last) if due(job.every, Some(last), started_ms, with.quiet_ms) > started_ms => {
            tracing::debug!(job = job.name, "another maintain ran the job");
            Ran {
                started_ms: last.started_ms,
                end: last.bad.map_or(End::Done, End::Scrubbed),
            }
        }
        _ => {
            begin(&session, job).await?;
            let ran = match run(job.work, with, now).await {
                Ok(end) => Ran { started_ms, end },
                Err(e) => failed(job, now, &e),
            };
            if let Err(e) = session.set_position(&job.row(), &ran.row()).await {
                tracing::warn!(job = job.name, error = %e, "the run of a job was not written: a restart runs it again");
            }
            ran
        }
    };
    // A backup beside this job has ended once this one has the turn, and one that waits then takes the slot itself.
    let _last = match job.turns {
        true => Some(with.turns.take().await),
        false => None,
    };
    // The end of the session frees the lock too, but some moments after the return.
    if slot && let Err(e) = session.unlock(job.slot()).await {
        tracing::warn!(job = job.name, error = %e, "the lock of a job ended with its session");
    }
    Ok(ran)
}

/// Counts a start of `job` in its `job` row, beside the last run that ended: maintain was killed in the middle of each
/// start but this one. The row of an end has no count (`Ran::row`, `With::uncount`).
async fn begin(session: &Session, job: &Job) -> Result<(), Error> {
    let name = job.row();
    let mut row = session.position(&name).await?.unwrap_or_default();
    let starts = row[STARTS].as_i64().unwrap_or(0) + 1;
    row[STARTS] = starts.into();
    session.set_position(&name, &row).await
}

/// One run of `work` at `now`.
async fn run(work: Work, with: &With, now: SystemTime) -> Result<End, Error> {
    let (store, config) = (&with.store, &with.config);
    match work {
        Work::RelayMap => {
            match canon::daily(store, now).await? {
                Daily::Equal => {}
                Daily::Pending { changes, .. } => {
                    tracing::info!(changes, "the relay map is not reloaded yet");
                }
                Daily::Reloaded { version, changes } => {
                    tracing::info!(version, changes, "the relay map is reloaded");
                }
            }
            Ok(End::Done)
        }
        Work::Keep => {
            let weeks = rebuild::trim_arrivals(store, with.arrivals, now).await?;
            if weeks > 0 {
                tracing::info!(
                    weeks,
                    "the weeks of by_arrival before its window are removed"
                );
            }
            view_tables::trim_check_days(store, now).await?;
            removal(with, now).await
        }
        Work::Statistics => statistics(with, now).await,
        Work::Rank => rank(with).await,
        Work::Nip85 => assertions(with, now).await,
        Work::Rebuilds => rebuilds(with, now).await,
        Work::Monthly => months(with).await,
        Work::Backup => {
            let cmd = OpsCmd::Backup(BackupCmd::Run {
                take_over: false,
                // The expiry keeps one backup with a tag of the user at any age: a tag here would take its place.
                tag: None,
                facts: with.facts.clone(),
            });
            Box::pin(cmd.run(store)).await?;
            tracing::info!("the daily backup is done");
            Ok(End::Done)
        }
        Work::BackupVerify => {
            let v = Verify {
                disk_free_min: config.disk_free_min,
                lock_wait: LOCK_WAIT,
                sample: verify::SAMPLE,
                time: verify::TIME,
                daily: with.facts.daily,
            };
            let target = with.facts.target()?;
            match Box::pin(verify::run(store, &target, None, Scope::Next, &v)).await? {
                Ended::Done(doc) if doc.ok => {
                    let (proven, no_room) = (doc.partitions.len(), doc.no_room.len());
                    tracing::info!(
                        backup = doc.backup,
                        proven,
                        no_room,
                        "the verify step passed"
                    );
                    Ok(End::Done)
                }
                // A failed proof has its row, on which `BackupVerifyFailed` fires; a missing config file has none.
                Ended::Done(doc) => {
                    tracing::error!(
                        backup = doc.backup,
                        config_missing = ?doc.config_missing,
                        "the verify step failed"
                    );
                    Ok(End::Done)
                }
                Ended::Waits { wait, .. } => {
                    tracing::info!("verify waits: {wait}");
                    Ok(match wait {
                        Wait::Governor(_) => after_pause(store).await,
                        Wait::Room { .. } => End::Again(AGAIN_MS),
                    })
                }
            }
        }
        Work::Locators => {
            let mut failed = None;
            // Read again under the lock of the heavy jobs: another process can have ended a rebuild since the tick.
            for tbl in rebuild::lacking(store).await?.whole {
                let locator = tbl.as_str();
                tracing::info!(locator, "the whole rebuild of a locator starts");
                let mut progress = |m: &MonthDone| {
                    tracing::debug!(locator, month = m.month, ms = m.ms, "a month is rebuilt");
                };
                let (min, turns) = (config.disk_free_min, &with.turns);
                let ran = rebuild::run_in_turns(store, tbl, min, turns, &mut progress);
                match Box::pin(ran).await {
                    Ok(Rebuild::Done(doc)) => {
                        let months = doc.months.len();
                        tracing::info!(locator, months, "the locator is whole again");
                        break;
                    }
                    // The next one would only be emptied.
                    Ok(Rebuild::HistoryGuard) => return Err(Error::HistoryGuard),
                    Ok(Rebuild::Busy) => {
                        tracing::info!(locator, "another process rebuilds the locator");
                        return failed
                            .map_or(Ok(End::Again(TAKEN_MS)), |e: bigbrotr_store::Error| {
                                Err(e.into())
                            });
                    }
                    // The next one has its turn in this run: a locator that fails each time would hold it back for ever.
                    Err(e) => {
                        tracing::warn!(locator, error = %e, "the rebuild of a locator failed");
                        failed = failed.or(Some(e));
                    }
                }
            }
            failed.map_or(Ok(End::Done), |e| Err(e.into()))
        }
        Work::MarkedDays => {
            let min = Some(config.disk_free_min);
            let days = repair::rebuild_marked_with(store, min, Hooks::default()).await?;
            tracing::info!(
                days = days.len(),
                "marked insert days of the locators are rebuilt"
            );
            Ok(End::Again(MARKED_EVERY_MS))
        }
        Work::TextIndex => Ok(
            match Box::pin(with.search.build(store, config.disk_free_min)).await? {
                Built::Whole => {
                    tracing::info!("the text index is built");
                    End::Done
                }
                Built::Part => End::Again(0),
                Built::Held => End::Again(MINUTE_MS),
                Built::NoRoom => End::Again(AGAIN_MS),
            },
        ),
        // One that waits for room, or whose lock another process took since the look, comes back.
        Work::Prune => match prune::finish_running(store).await {
            Ok(ended) if ended.is_empty() => Ok(End::Again(AGAIN_MS)),
            Ok(ended) => {
                tracing::info!(
                    ?ended,
                    "the actions of prune that stopped in the middle ended"
                );
                Ok(End::Done)
            }
            Err(bigbrotr_store::Error::PruneRunning { .. }) => Ok(End::Again(TAKEN_MS)),
            Err(e) => Err(e.into()),
        },
        Work::Refetch => loop {
            match refetch::step(with.job(store), now).await? {
                Step::Idle => return Ok(End::Done),
                // At the next tick: collect asks the rows of the step meanwhile.
                Step::Runs(_) => return Ok(End::Again(0)),
                Step::Ended {
                    kind,
                    events,
                    no_holder,
                    end,
                } => tracing::info!(
                    kind,
                    events,
                    no_holder,
                    raised = end.raised,
                    not_served = end.not_served,
                    "a refetch ended"
                ),
            }
        },
        Work::Compaction => {
            let r = compact::run(store, config.disk_free_min).await?;
            // The replaced parts of a rewrite are on disk for about 10 minutes, and the other jobs go meanwhile.
            if r.replaced.is_some() {
                return Ok(End::Again(MINUTE_MS));
            }
            let rewritten = r.done.as_ref().map(|t| &t.partition);
            tracing::info!(
                busy = r.busy,
                table = rewritten.map(|p| p.table.as_str()),
                partition = rewritten.map(|p| p.part),
                waiting = r.waiting.len(),
                no_room = r.no_room.len(),
                held = r.held.len(),
                "a run of the compaction ended"
            );
            Ok(if r.goes_on() {
                End::Again(0)
            } else if r.stopped.is_some() {
                after_pause(store).await
            } else if r.busy || !r.waiting.is_empty() {
                End::Again(AGAIN_MS)
            } else {
                End::Done
            })
        }
        Work::Scrub => {
            let doc = scrub::sample(store, SAMPLE).await?;
            if doc.bad > 0 {
                tracing::error!(
                    bad = doc.bad,
                    checked = doc.checked,
                    "the scrub found wrong rows"
                );
            }
            Ok(End::Scrubbed(doc.bad))
        }
        Work::Migration => {
            let ran = rewrite::run(store, with.files, config.disk_free_min);
            Ok(match Box::pin(ran).await? {
                Rewritten::Nothing => End::Done,
                Rewritten::Partition { name, partition } => {
                    tracing::info!(migration = name, partition, "a partition is rewritten");
                    End::Done
                }
                Rewritten::Done { name } => {
                    tracing::info!(migration = name, "the rewrite of a heavy migration is done");
                    End::Done
                }
                Rewritten::Waits => End::Again(MINUTE_MS),
                Rewritten::NoRoom { name, missing } => {
                    tracing::warn!(
                        migration = name,
                        missing,
                        "no room for the next partition of a heavy migration"
                    );
                    End::Again(AGAIN_MS)
                }
                Rewritten::Held => End::Again(AGAIN_MS),
                Rewritten::Failed { name, error } => {
                    tracing::error!(
                        %error,
                        "the rewrite of a heavy migration failed; bigbrotr migrate --confirm={name} goes on with it"
                    );
                    End::Done
                }
            })
        }
    }
}

/// The round of `keep` (docs/spec/config.md#keep). It gets the time at which it was due, not the one of a tick some
/// seconds later: the round of the next day then finds the 24 h of the announcement over, whichever tick starts it.
async fn removal(with: &With, now: SystemTime) -> Result<End, Error> {
    let now_ms = unix_ms(now);
    let late_ms = (now_ms - with.quiet_ms).rem_euclid(DAY_MS);
    let late = u64::try_from(late_ms).ok().filter(|_| late_ms < AGAIN_MS);
    let at = now - Duration::from_millis(late.unwrap_or(0));
    let Some(round) = keep::round(with.job(&with.store), &with.keep, at).await? else {
        return Ok(End::Again(TAKEN_MS));
    };
    if let Some(tables) = round.waits {
        tracing::info!(
            ?tables,
            "the removal of a month waits: the statistics do not hold all of it yet"
        );
        return Ok(End::Again(TAKEN_MS));
    }
    if let Some((month, _)) = round.removed {
        tracing::info!(%month, keep = with.keep.written, "the oldest month is removed");
        if !round.not_counted_by.is_empty() {
            tracing::warn!(
                %month,
                tables = ?round.not_counted_by,
                "the disk is too full to wait for the statistics: these tables were not built, and never count the month"
            );
        }
    }
    if let Some(next) = round.plan.next.filter(|_| round.plan.asked) {
        tracing::info!(month = %next.month, at_ms = next.at_ms, "the removal of a month is announced");
    }
    Ok(End::Done)
}

/// The ended days of the census that `relay_health_day` lacks, then the closed days that the statistics tables lack
/// (docs/spec/statistics.md#day-job), of which `relay_census_day` reads the first. An error of the first holds back no day of
/// the others. Both go on past the history guard.
async fn statistics(with: &With, now: SystemTime) -> Result<End, Error> {
    let job = with.in_turns(true);
    let health = Box::pin(health::run(job, now)).await;
    if let Ok(Some(days)) = &health
        && !days.is_empty()
    {
        tracing::info!(?days, "the health of the relays is written by day");
    }
    let Some(report) = Box::pin(day::run(job, now, with.k())).await? else {
        return Ok(End::Again(TAKEN_MS));
    };
    for f in &report.failed {
        tracing::warn!(table = f.table, day = f.day, error = %f.error, "the day of a statistics table failed");
    }
    let days: Vec<_> = report.days.iter().map(|d| d.days).collect();
    tracing::info!(?days, closed = ?report.closed, "the statistics tables have more insert days");
    if report.waits && report.failed.is_empty() {
        if let Err(error) = &health {
            tracing::warn!(%error, "the health of the relays by day was not written");
        }
        return Ok(End::Again(AFTER_THIS_TICK_MS));
    }
    if health?.is_none() {
        return Ok(End::Again(TAKEN_MS));
    }
    Ok(if report.failed.is_empty() {
        End::Done
    } else {
        End::Again(CHECKS_EVERY_MS)
    })
}

/// Whether the ranking has a run to make at `now`: that of a day from the first quiet hour after the day, and at once
/// that of a view that has none yet or whose keys are gone.
async fn ranking_due(job: block::Job<'_>, with: &With, now: SystemTime) -> Result<bool, Error> {
    let Some(view) = &with.rank else {
        return Ok(false);
    };
    let session = Session::open(job).await?;
    let due = graph::due(job, &session, view).await?;
    Ok(due.is_some_and(|due| {
        due.at_once || unix_ms(now) >= (i64::from(due.cut) + 1) * DAY_MS + with.quiet_ms
    }))
}

/// The ranking of the last insert day that its tables hold (docs/spec/statistics.md#rank, "The job").
async fn rank(with: &With) -> Result<End, Error> {
    let Some(view) = &with.rank else {
        return Ok(End::Done);
    };
    let (job, session) = (with.in_turns(false), with.session().await?);
    let Some(Due { cut, .. }) = graph::due(job, &session, view).await? else {
        return Ok(End::Done);
    };
    let day = Date::from_days(cut.into());
    match Box::pin(graph::run(job, &session, view, cut, with.k())).await? {
        None => return Ok(End::Again(TAKEN_MS)),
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
    Ok(End::Done)
}

/// Whether a run waits for its assertions, and the clock of the host, off by `offset_s`, may date them.
async fn signing_due(
    job: block::Job<'_>,
    view: Option<&View>,
    offset_s: Option<i64>,
) -> Result<bool, Error> {
    let Some(view) = view else {
        return Ok(false);
    };
    let session = Session::open(job).await?;
    let waits = nip85::due(job, &session, view).await?.is_some();
    if waits && !may_sign(offset_s) {
        tracing::warn!(
            offset_s,
            "the clock of this host is wrong: no assertion is signed"
        );
    }
    Ok(waits && may_sign(offset_s))
}

/// The assertions of the newest run (docs/spec/nip85.md#signing).
async fn assertions(with: &With, now: SystemTime) -> Result<End, Error> {
    let Some(view) = &with.rank else {
        return Ok(End::Done);
    };
    let (job, mut session) = (with.in_turns(false), with.session().await?);
    let Some(s) = nip85::sign(job, &mut session, view, now).await? else {
        return Ok(End::Again(TAKEN_MS));
    };
    tracing::info!(
        run = s.run,
        assertions = s.assertions,
        deletions = s.deletions,
        ended_views = s.ended,
        "the assertions of the ranking are signed"
    );
    Ok(End::Done)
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

/// The rebuilds of the statistics tables that wait (docs/spec/statistics.md#rebuild).
async fn rebuilds(with: &With, now: SystemTime) -> Result<End, Error> {
    let run = tables::trigger(with.in_turns(false), now, with.k());
    let Some(report) = Box::pin(run).await? else {
        return Ok(End::Again(TAKEN_MS));
    };
    for error in &report.beside {
        tracing::warn!(%error, "a day of the other statistics tables failed during the rebuild");
    }
    for t in &report.ended {
        tracing::info!(
            table = t.table,
            day = t.day,
            "a statistics table is made again"
        );
    }
    let mut no_room = None;
    for f in &report.failed {
        match f.error {
            Error::HistoryGuard => return Err(Error::HistoryGuard),
            Error::NoRoom(n) => no_room = Some(n),
            _ => {}
        }
        tracing::warn!(table = f.table, error = %f.error, "the rebuild of a statistics table failed");
    }
    Ok(match no_room {
        Some(no_room) => End::NoRoom(no_room),
        None if report.failed.is_empty() => End::Done,
        None => End::Again(AGAIN_MS),
    })
}

/// One due month, for every monthly table that lacks it, then the whole tables of the month end
/// (docs/spec/statistics.md#monthly). The next due month goes in another run, so a due backup goes between two. A month
/// that fails holds back no other one: the next one has its turn in this run.
async fn months(with: &With) -> Result<End, Error> {
    let (job, k) = (with.in_turns(false), with.k());
    let session = with.session().await?;
    let (mut more, mut busy, mut no_room, mut failed) = (false, false, None, None);
    let mut fail = |table: &str, e: Error| {
        tracing::warn!(table, error = %e, "a monthly run of a statistics table failed");
        failed.get_or_insert(e);
    };
    let waiting = monthly::waiting(job, &session).await?;
    for (i, (month, tables)) in waiting.iter().enumerate() {
        match Box::pin(monthly::run(job, &session, tables, *month, k)).await {
            Ok(ran) => {
                for (table, done) in &ran.done {
                    tracing::info!(table, month, ?done, "a month is computed");
                }
                busy |= !ran.busy.is_empty();
                let is_done = !ran.done.is_empty();
                for (table, e) in ran.failed {
                    // The next month would only ask again.
                    if matches!(e, Error::HistoryGuard) {
                        return Err(e);
                    }
                    fail(table, e);
                }
                if is_done {
                    more = i + 1 < waiting.len();
                    break;
                }
            }
            Err(e @ Error::HistoryGuard) => return Err(e),
            Err(e) => fail("month_events", e),
        }
    }
    for table in whole::TABLES {
        if !whole::due(&session, table).await? {
            continue;
        }
        match Box::pin(whole::run(job, &session, table, &[], k)).await {
            Ok(Some(as_of)) => {
                tracing::info!(
                    table = table.name,
                    as_of,
                    "a table of the month end is computed"
                );
            }
            Ok(None) => busy = true,
            Err(Error::NoRoom(n)) => {
                tracing::warn!("{}", Error::NoRoom(n));
                no_room = Some(n);
            }
            Err(e @ Error::HistoryGuard) => return Err(e),
            Err(e) => fail(table.name, e),
        }
    }
    match (failed, no_room) {
        // A month that failed has the last turn, so it holds back none of the others.
        _ if more => Ok(End::Again(AFTER_THIS_TICK_MS)),
        // Both come again in an hour, and `status` names the wait.
        (Some(_), Some(no_room)) => Ok(End::NoRoom(no_room)),
        (Some(e), None) => Err(e),
        (None, Some(no_room)) => Ok(End::NoRoom(no_room)),
        (None, None) if busy => Ok(End::Again(TAKEN_MS)),
        (None, None) => Ok(End::Done),
    }
}

#[cfg(test)]
mod tests;
