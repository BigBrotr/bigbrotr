//! The job per insert day (docs/spec/statistics.md#day-job): for the closed insert days that a statistics table lacks,
//! the oldest first, it fills the working tables once and runs the step of each table, each followed by its checkpoint.
//! A run makes one pass, for as many days as fit, so another heavy job can go between two, and at its end writes the
//! headline values of the last day of the pass.

pub(super) mod coverage;
mod lists;
pub(super) mod pass;
pub(super) mod step;
mod urls;

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::questions::COUNTS;
use bigbrotr_store::Store;
use bigbrotr_store::disk;
use bigbrotr_store::ops::doctor::{self, Day};
use bigbrotr_store::pg::rows::batch;
use bigbrotr_store::pg::rows::derived::{self, State};
use bigbrotr_store::pg::rows::job;
use serde_json::json;

use crate::stats::counts;
use crate::stats::deletion_log;
use crate::stats::failed::{self, Piece};
use crate::stats::headline::{self, Mark};
use crate::stats::rebuild::{is_pruned, loaded, moved};
use crate::stats::run::{self, Cell, Job, Limits, Session, pg_failed};
use crate::{Error, NoRoom};
use step::{Place, STEPS, Step, census_days};

pub use pass::pass;

/// The job lock of the working tables, which a rebuild takes too.
pub(crate) const LOCK: &str = "day_pass";
/// Held while days are counted, by the day job before `LOCK` and by a rebuild that has `LOCK`: a removal past the history
/// guard waits for it, and holds it beside a rebuild, so no day starts there (`prune::statistics::beside`).
pub(super) const JOB: &str = "day_job";

/// The tables that the job fills by insert days: each but those that have the days of the census.
pub fn tables_of_insert_days() -> Vec<&'static str> {
    (STEPS.iter())
        .filter(|step| !step.of_census())
        .map(|step| step.table)
        .chain(COUNTS.iter().map(|count| count.table))
        .collect()
}

/// What one run of the job did.
#[derive(Debug, Default)]
pub struct Report {
    /// The last closed insert day; `None`: no day is closed.
    pub closed: Option<Day>,
    /// The days that the run worked on: those of each pass, then the last closed one for the whole tables, which are
    /// made once no day waits.
    pub days: Vec<Done>,
    pub failed: Vec<Failure>,
    /// More days wait: the next run takes them.
    pub waits: bool,
}

/// The insert days of one pass, or of the whole tables.
#[derive(Debug)]
pub struct Done {
    /// The first and the last one.
    pub days: (Day, Day),
    /// The time of the day pass; `None`: no table was due that reads the working tables, or they still held the pass of an
    /// earlier run.
    pub pass: Option<Duration>,
    /// Each step that ended, in the order they ran, with its time.
    pub steps: Vec<(&'static str, Duration)>,
}

/// A step that failed. The next run tries it again, but for a `sum` table in state `failed`, which is rebuilt.
#[derive(Debug)]
pub struct Failure {
    pub table: &'static str,
    /// The first insert day that the table lacks.
    pub day: Day,
    pub error: Error,
}

/// The closed insert days at `now` whose invariant checks are not stored yet, by the one rule of the store.
pub async fn closed_days(store: &Store, now: SystemTime) -> Result<Vec<Day>, Error> {
    let days = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400);
    let today = Day::try_from(days).unwrap_or(Day::MAX);
    Ok(doctor::closed_days(store, today).await?)
}

/// The last closed insert day at `now`. A day with a stored check was closed, and closed days have no gap, so with no
/// day left to check it is the newest checked one.
pub(super) async fn last_closed(
    store: &Store,
    session: &Session,
    now: SystemTime,
) -> Result<Option<Day>, Error> {
    if let Some(&day) = closed_days(store, now).await?.last() {
        return Ok(Some(day));
    }
    let row = session
        .pg
        .query_one("SELECT max(ins) FROM invariant_day", &[])
        .await
        .map_err(pg_failed("read the last checked insert day"))?;
    Ok(row.get(0))
}

/// The space that the next run misses above the collection guard (`disk::missing_for_days`); `None`: there is room. The
/// last run is the measure: its working tables and the `<table>_next` of its steps stay until the next one, which
/// writes as much beside them, and once more in its merges. A whole table is written anew. A run that takes more than
/// that ends its block at the collection guard, as all bulk work does.
pub async fn no_room(job: Job<'_>) -> Result<Option<NoRoom>, Error> {
    let (whole, of_day): (Vec<&Step>, Vec<&Step>) =
        STEPS.iter().partition(|step| step.place == Place::Whole);
    let twice: Vec<String> = (of_day.iter().map(|step| format!("{}_next", step.table)))
        .chain(pass::TABLES.map(str::to_owned))
        .collect();
    let once: Vec<&str> = whole.iter().map(|step| step.table).collect();
    let sql = "SELECT 2 * sumIf(bytes_on_disk, table IN {twice:Array(String)}) \
               + sumIf(bytes_on_disk, table IN {once:Array(String)}) FROM system.parts \
               WHERE database = currentDatabase() AND active";
    let params = [("twice", twice.into()), ("once", once.into())];
    let need: Vec<u64> = run::read(job, sql, &params, "day_room").await?;
    let need = need.into_iter().sum();
    let missing = disk::missing_for_days(job.store, job.disk_free_min, need).await?;
    Ok(missing.map(|missing| NoRoom {
        table: "statistics",
        need,
        missing,
    }))
}

/// Whether a table or the checks lack a day at `now` that `run` can bring, a closed insert day or one that ended for
/// the census, or a day lacks its rows in a log of the record. As a run does, it queues the rebuild of a failed `sum`
/// table, which gets its days no other way.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    let tables = tables(job, &session, now, &[]).await?;
    let waits = tables.next_day().is_some() || !tables.whole().is_empty();
    if let Some(closed) = tables.closed
        && counts::due(job, &session, closed).await?
    {
        return Ok(true);
    }
    let mark = Mark::read(&session).await?;
    Ok(waits || mark.is_due(job, &session).await? || deletion_log::due(&session).await?)
}

/// Whether a next run brings one of the tables `names` a day at `now`. Not one whose last run failed, which can fail each
/// time, nor one that reads it.
pub async fn brings(job: Job<'_>, now: SystemTime, names: &[&str]) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    let mut tables = tables(job, &session, now, &[]).await?;
    for (table, at) in &mut tables.at {
        at.runs &= !failed::is_failed(&session, table).await?;
    }
    let comes = |(step, at): (&Step, At)| {
        let day = at.next().filter(|_| names.contains(&step.table));
        day.is_some_and(|day| tables.reaches(step.table, day))
    };
    Ok(tables.by_day().any(comes))
}

/// A rebuild that brought its tables to the closed insert day `day` ends, under the job lock of the working tables: gives
/// the day its headlines when no job of a day had opened it, as on the first closed day of an installation. The next runs
/// of the day job write each one when its tables are done. Not while a pass can bring a table to the day: it opens it.
pub(super) async fn open_log(
    job: Job<'_>,
    session: &Session,
    now: SystemTime,
    day: Day,
) -> Result<(), Error> {
    let next = tables(job, session, now, &[]).await?.next_day();
    if next.is_none_or(|next| next > day) {
        Mark::read(session).await?.begin(session, day).await?;
    }
    Ok(())
}

/// Brings the statistics tables and the checks forward by one pass, up to the last closed insert day at `now`, within
/// `limits`, and by one more after a pass that left a table out; `Report::waits`: another run goes on. `None`: another
/// run or a rebuild holds the working tables, and nothing changed. A step that fails is in the report, and the tables
/// that do not wait for it go on; an error of the job itself, as a failed pass, is the error of the call, with every
/// ended step kept.
pub async fn run(
    job: Job<'_>,
    now: SystemTime,
    limits: impl Into<Limits>,
) -> Result<Option<Report>, Error> {
    let limits = limits.into();
    let session = Session::open(job).await?;
    if !session.try_lock(JOB).await? || !session.try_lock(LOCK).await? {
        return Ok(None);
    }
    moved::sweep(job, &session).await?;
    let mut report = days(job, &session, now, limits, &[]).await?;
    // The end of the session frees the lock too, but some moments after the return: a run right after this one would
    // still meet it.
    session.unlock(LOCK).await?;
    session.unlock(JOB).await?;
    counts::run(job, &session, &mut report).await?;
    Ok(Some(report))
}

/// Where each table and the checks stand at `now`; the run works on none of the tables `held`.
async fn tables(
    job: Job<'_>,
    session: &Session,
    now: SystemTime,
    held: &[&str],
) -> Result<Tables, Error> {
    let closed = last_closed(job.store, session, now).await?;
    let mut unchecked = closed_days(job.store, now).await?;
    // A stored check is never read again, so it waits for the sightings of a folder that an import has not read whole.
    if let Some((_, day)) = doctor::unread_folder(job.store).await? {
        unchecked.retain(|closed| *closed < day);
    }
    let census = census_days(job).await?.map(|days| days.1.into());
    let mut tables = Tables::read(job, session, closed, census).await?;
    for (table, at) in &mut tables.at {
        at.runs &= !held.contains(table);
    }
    // Between the steps of a prune the checks can count what it removes in part: no day is checked meanwhile.
    if let Some(first) = unchecked.first() {
        tables.removal = doctor::last_removal(job.store).await?;
        tables.checks = tables.removal.map(|_| At {
            done: first - 1,
            last: unchecked.last().copied(),
            runs: true,
        });
    }
    Ok(tables)
}

/// The work of `run`, under the job lock of the working tables. A rebuild holds that lock for hours, so it calls this
/// between two of its months with the tables `held` that it writes or reads: the other ones get one pass. None of them goes
/// past a day of which a headline still waits for one of `held`, because a headline reads tables that stand at its day.
pub(super) async fn days(
    job: Job<'_>,
    session: &Session,
    now: SystemTime,
    limits: Limits,
    held: &[&str],
) -> Result<Report, Error> {
    let mut tables = tables(job, session, now, held).await?;
    let mut log = Mark::read(session).await?;
    if log.waits_for(held) {
        tables.end_at(log.day());
    }
    let mut report = Report {
        closed: tables.closed,
        ..Report::default()
    };
    // What a run that stopped left, and the headlines of a table that another job made since, while they stand at the day.
    show(job, session, &mut log, &mut report).await;
    report
        .failed
        .extend(deletion_log::write(job, session).await.err());
    while let Some(first) = tables.next_day() {
        let last = within(session, (first, tables.last_with(first)), limits.pass).await?;
        let days = (insert_day(first)?, insert_day(last)?);
        // A day of the census alone can be one that is not closed yet, which has its turn later.
        if tables.starts_insert_day(first) {
            log.begin(session, last).await?;
        }
        let checks = tables.checks.and_then(At::next) == Some(first);
        let mut done = Done {
            days: (first, last),
            pass: None,
            steps: Vec::new(),
        };
        let mut cells = Vec::new();
        let mut wanted = tables.wanted(first);
        if checks {
            wanted.push(pass::FAULTS);
        }
        if !wanted.is_empty() {
            let start = Instant::now();
            let mut is_new = false;
            let ran = async {
                let cells = match pass::kept(job, session, &wanted, days, limits.k).await? {
                    Some(kept) => kept,
                    None => {
                        is_new = true;
                        pass(job, session, &wanted, days, limits.k).await?
                    }
                };
                if checks {
                    let found = pass::faults(job, days, &cells, limits.k).await?;
                    // With a prune that began since the start of the run, also one that has ended: left to the next run.
                    let holds = doctor::last_removal(job.store).await? == tables.removal;
                    if holds {
                        session.prove().await?;
                        let took = start.elapsed();
                        doctor::put_checks(job.store, first..=last, &found, now, took).await?;
                    }
                    tables.checks = tables.checks.map(|at| At {
                        done: last,
                        runs: holds,
                        ..at
                    });
                }
                Ok(cells)
            }
            .await;
            cells = match ran {
                Ok(cells) => cells,
                // The run ends here, so none of these tables gets its day.
                Err(error) => {
                    for table in tables.stopped() {
                        failed::note(session, table, Piece::Day, &error).await;
                    }
                    return Err(error);
                }
            };
            done.pass = is_new.then(|| start.elapsed());
        }
        let mut left_out = false;
        for step in STEPS.iter().filter(|step| step.place != Place::Whole) {
            if tables.is_due(step, (first, last)) {
                let ran = one(job, session, step, days, &cells, limits).await?;
                left_out |= !matches!(ran, Some(Ok(_)));
                tables.took(step, last, ran, &mut done, &mut report);
                show(job, session, &mut log, &mut report).await;
            }
        }
        report.days.push(done);
        report
            .failed
            .extend(deletion_log::write(job, session).await.err());
        if !held.is_empty() {
            break;
        }
        // One pass, but for a table that is left out: it is the oldest one in the next run again, so the other tables
        // get their next days in this one.
        if !left_out {
            break;
        }
    }
    let whole = tables.whole();
    if let Some(closed) = tables.closed.filter(|_| !whole.is_empty()) {
        let mut done = Done {
            days: (closed, closed),
            pass: None,
            steps: Vec::new(),
        };
        for step in whole {
            let day = insert_day(closed)?;
            let ran = one(job, session, step, (day, day), &[], limits).await?;
            tables.took(step, closed, ran, &mut done, &mut report);
        }
        report.days.push(done);
    }
    report.waits = tables.next_day().is_some();
    Ok(report)
}

/// Writes the headlines whose tables are done. An error is in the report as that of any other step, and the next run
/// tries them again.
async fn show(job: Job<'_>, session: &Session, log: &mut Mark, report: &mut Report) {
    let has_failed = |failure: &Failure| failure.table == headline::TABLE;
    if report.failed.iter().any(has_failed) {
        return;
    }
    if let Err(error) = log.write(job, session).await {
        report.failed.push(Failure {
            table: headline::TABLE,
            day: log.day(),
            error,
        });
    }
}

/// The step of one table with its checkpoint, and its time. `None`: another session holds the lock of the table, as the
/// roll-up does.
async fn one(
    job: Job<'_>,
    session: &Session,
    step: &Step,
    days: (u16, u16),
    cells: &[Cell],
    limits: Limits,
) -> Result<Option<Result<Duration, Error>>, Error> {
    let lock = format!("day:{}", step.table);
    if !session.try_lock(&lock).await? {
        return Ok(None);
    }
    let start = Instant::now();
    let ran = step::run(job, session, step, days, cells, limits).await;
    session.unlock(&lock).await?;
    Ok(Some(ran.map(|()| start.elapsed())))
}

/// The last of the insert days `first` to `last` up to which they have at most `most` rows together; at least `first`.
async fn within(session: &Session, (first, last): (Day, Day), most: u64) -> Result<Day, Error> {
    if first == last {
        return Ok(first);
    }
    let mut sum = 0_u64;
    for (day, rows) in batch::rows_of_days(&session.pg, first, last).await? {
        sum = sum.saturating_add(rows);
        if sum > most {
            return Ok(first.max(day - 1));
        }
    }
    Ok(last)
}

fn insert_day(day: Day) -> Result<u16, Error> {
    u16::try_from(day).map_err(|_| Error::NoInsertDay { day })
}

/// Where a table stands in this run.
#[derive(Clone, Copy, Debug)]
struct At {
    done: Day,
    /// The last day that the table can get; `None`: none yet.
    last: Option<Day>,
    /// The run works on the table.
    runs: bool,
}

impl At {
    /// The next day of the table, when this run can bring it.
    fn next(self) -> Option<Day> {
        let day = self.done + 1;
        (self.runs && Some(day) <= self.last).then_some(day)
    }
}

/// The tables with a checkpoint, by name. A table with none is new, and a rebuild makes it.
#[derive(Debug)]
struct Tables {
    at: BTreeMap<&'static str, At>,
    /// The checks of the invariants; `None`: no day waits for them, or a prune runs.
    checks: Option<At>,
    /// The last prune action before the run; `None`: no day waits for the checks, or one runs.
    removal: Option<u64>,
    /// The last closed insert day.
    closed: Option<Day>,
}

impl Tables {
    /// Reads the checkpoints. The run leaves out a table in state `rebuilding` until its rebuild ends, a `failed` `sum`
    /// table, which can hold its next day already: its rebuild is queued, a table of lists of which a prune took some,
    /// whose rebuild is due, and one that counts by another relay map than the loaded one, until it counts by that one
    /// (docs/spec/statistics.md#moved). `closed` is the last closed insert day, and `census` the last day that has ended
    /// for the census, which needs no insert day.
    async fn read(
        job: Job<'_>,
        session: &Session,
        closed: Option<Day>,
        census: Option<Day>,
    ) -> Result<Tables, Error> {
        let mut tables = BTreeMap::new();
        let canon = loaded(job).await?;
        for step in STEPS {
            let Some(row) = derived::get(&session.pg, step.table).await? else {
                continue;
            };
            let rebuild = step.place == Place::Once && row.state == State::Failed;
            if rebuild {
                let name = format!("rebuild:{}", step.table);
                let cause = json!({ "cause": "a step of the day job stopped" });
                job::queue(&session.pg, &[name], &cause).await?;
            }
            let last = if step.of_census() {
                step::last_census_day(session, step, census).await?
            } else {
                closed
            };
            // A table that has its last day gets none in either case, so no prune is read for it.
            let is_pruned = Some(row.done_ins) < last && is_pruned(job, session, step).await?;
            let at = At {
                done: row.done_ins,
                last,
                runs: !rebuild
                    && row.state != State::Rebuilding
                    && !is_pruned
                    && !(step.relays && row.canon != canon),
            };
            tables.insert(step.table, at);
        }
        Ok(Tables {
            at: tables,
            checks: None,
            removal: None,
            closed,
        })
    }

    /// No table and no check goes past `day` in this run.
    fn end_at(&mut self, day: Day) {
        for at in self.at.values_mut().chain(&mut self.checks) {
            at.last = at.last.min(Some(day));
        }
        self.closed = self.closed.min(Some(day));
    }

    /// The tables that a pass brings forward, with where they stand.
    fn by_day(&self) -> impl Iterator<Item = (&'static Step, At)> {
        STEPS
            .iter()
            .filter(|step| step.place != Place::Whole)
            .filter_map(|step| Some((step, *self.at.get(step.table)?)))
    }

    /// Whether `table` holds `day`, or this run can bring it there.
    fn reaches(&self, table: &str, day: Day) -> bool {
        self.at.get(table).is_some_and(|at| {
            at.done >= day || (at.runs && after(table).all(|before| self.reaches(before, day)))
        })
    }

    /// The oldest day that a table or the checks lack and can get in this run. A whole table waits for the others.
    fn next_day(&self) -> Option<Day> {
        self.by_day()
            .filter_map(|(step, at)| at.next().filter(|&day| self.reaches(step.table, day)))
            .chain(self.checks.and_then(At::next))
            .min()
    }

    /// The last day that one pass from the day `first` on can take: up to there the same tables lack every day. One that
    /// this run does not work on counts too: a table that reads it gets no day after its last one.
    fn last_with(&self, first: Day) -> Day {
        let of = |at: At| match at.next() {
            Some(day) if day == first => at.last,
            _ => Some(at.done).filter(|&done| done >= first),
        };
        self.by_day()
            .map(|(_, at)| at)
            .chain(self.checks)
            .filter_map(of)
            .min()
            .unwrap_or(first)
    }

    /// Whether a table of insert days gets the day `first` in this run.
    fn starts_insert_day(&self, first: Day) -> bool {
        self.by_day().any(|(step, at)| {
            !step.of_census() && at.next() == Some(first) && self.reaches(step.table, first)
        })
    }

    /// What the steps of the days from `first` on read in the working tables: after a run that stopped, only what the
    /// tables that lack these days need.
    fn wanted(&self, first: Day) -> Vec<&'static str> {
        self.by_day()
            .filter(|(step, at)| at.next() == Some(first) && self.reaches(step.table, first))
            .flat_map(|(step, _)| step.pass.iter().copied())
            .collect()
    }

    /// The tables that get no day in this run when its pass fails: also one that waits for a later day than the pass has,
    /// as each does after a rebuild, when the checks alone lack the first one.
    fn stopped(&self) -> Vec<&'static str> {
        self.by_day()
            .filter(|(step, at)| at.next().is_some_and(|day| self.reaches(step.table, day)))
            .map(|(step, _)| step.table)
            .collect()
    }

    /// Whether `step` runs now for the days `first` to `last`: each table that it reads holds them.
    fn is_due(&self, step: &Step, (first, last): (Day, Day)) -> bool {
        let next = self.at.get(step.table).and_then(|at| at.next());
        next == Some(first) && step.after.iter().all(|t| self.holds(t) >= Some(last))
    }

    /// The whole tables that are made now: once no day waits, those whose input tables hold the last closed day.
    fn whole(&self) -> Vec<&'static Step> {
        if self.closed.is_none() || self.next_day().is_some() {
            return Vec::new();
        }
        let lacks = |step: &&Step| {
            let next = self.at.get(step.table).and_then(|at| at.next());
            next.is_some() && step.after.iter().all(|t| self.holds(t) >= self.closed)
        };
        STEPS
            .iter()
            .filter(|step| step.place == Place::Whole)
            .filter(lacks)
            .collect()
    }

    fn holds(&self, table: &str) -> Option<Day> {
        self.at.get(table).map(|at| at.done)
    }

    /// Writes how the step `ran` for the days up to `last` into the report. A table that failed, or whose lock another
    /// session holds, is left out of the rest of the run.
    fn took(
        &mut self,
        step: &Step,
        last: Day,
        ran: Option<Result<Duration, Error>>,
        done: &mut Done,
        report: &mut Report,
    ) {
        let Some(at) = self.at.get_mut(step.table) else {
            return;
        };
        match ran {
            Some(Ok(took)) => {
                at.done = last;
                done.steps.push((step.table, took));
            }
            Some(Err(error)) => {
                at.runs = false;
                report.failed.push(Failure {
                    table: step.table,
                    day: at.done + 1,
                    error,
                });
            }
            None => at.runs = false,
        }
    }
}

/// The tables that the step of `table` reads.
fn after(table: &str) -> impl Iterator<Item = &'static str> {
    STEPS
        .iter()
        .filter(move |step| step.table == table)
        .flat_map(|step| step.after.iter().copied())
}
