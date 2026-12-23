//! The job per insert day (docs/spec/statistics.md#day-job): for each closed insert day that a statistics table lacks,
//! the oldest first, it fills the working tables once and runs the step of each table, each followed by its
//! checkpoint, and at its end writes the headline values of the day.

pub(super) mod pass;
pub(super) mod step;

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_store::Store;
use bigbrotr_store::ops::doctor::{self, Day};
use bigbrotr_store::pg::rows::derived::{self, State};

use crate::Error;
use crate::stats::headline::{self, Mark};
use crate::stats::level_raise;
use crate::stats::run::{Job, Limits, Session, pg_failed};
use step::{Place, STEPS, Step, census_days};

pub use pass::pass;

/// The job lock of the working tables, which a rebuild takes too.
pub(super) const LOCK: &str = "day_pass";

/// The tables that the job fills by insert days: each but `relay_reach`, which has the days of the census.
pub fn tables_of_insert_days() -> Vec<&'static str> {
    (STEPS.iter())
        .filter(|step| !step.of_census())
        .map(|step| step.table)
        .collect()
}

/// What one run of the job did.
#[derive(Debug, Default)]
pub struct Report {
    /// The last closed insert day; `None`: no day is closed.
    pub closed: Option<Day>,
    /// The days that the run worked on, the oldest first.
    pub days: Vec<Done>,
    pub failed: Vec<Failure>,
}

/// One insert day of a run.
#[derive(Debug)]
pub struct Done {
    pub day: Day,
    /// The time of the day pass; `None`: no table was due that reads the working tables.
    pub pass: Option<Duration>,
    /// Each step that ended, in the order they ran, with its time.
    pub steps: Vec<(&'static str, Duration)>,
}

/// A step that failed. The next run tries it again, but for a `sum` table in state `failed`, which is rebuilt.
#[derive(Debug)]
pub struct Failure {
    pub table: &'static str,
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

/// Whether a table lacks a day at `now` that `run` can bring it, a closed insert day or one that ended for the census, or
/// a day lacks its rows in `headline_log` because its job stopped before them. As a run does, it queues the rebuild of a
/// failed `sum` table, which gets its days no other way.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    let (_, tables) = tables(job, &session, now).await?;
    Ok(tables.next_day().is_some() || Mark::read(&session).await?.open)
}

/// Brings each statistics table to the last closed insert day at `now`, within `limits`. `None`:
/// another run or a rebuild holds the working tables, and nothing changed. A step that fails is in the report, and the
/// tables that do not wait for it go on; an error of the job itself, as a failed pass, is the error of the call, with
/// every ended step kept.
pub async fn run(
    job: Job<'_>,
    now: SystemTime,
    limits: impl Into<Limits>,
) -> Result<Option<Report>, Error> {
    let limits = limits.into();
    let session = Session::open(job).await?;
    if !session.try_lock(LOCK).await? {
        return Ok(None);
    }
    let report = days(job, &session, now, limits).await?;
    // The end of the session frees the lock too, but some moments after the return: a run right after this one would
    // still meet it.
    session.unlock(LOCK).await?;
    Ok(Some(report))
}

/// The last closed insert day at `now`, and where each table stands.
async fn tables(
    job: Job<'_>,
    session: &Session,
    now: SystemTime,
) -> Result<(Option<Day>, Tables), Error> {
    let closed = last_closed(job.store, session, now).await?;
    let census = census_days(job).await?.map(|days| days.1.into());
    Ok((closed, Tables::read(session, closed, census).await?))
}

/// The work of `run`, under the job lock of the working tables.
async fn days(
    job: Job<'_>,
    session: &Session,
    now: SystemTime,
    limits: Limits,
) -> Result<Report, Error> {
    level_raise::mark(job, session).await?;
    let (closed, mut tables) = tables(job, session, now).await?;
    let mut report = Report {
        closed,
        ..Report::default()
    };
    let mut log = Mark::read(session).await?;
    loop {
        let next = tables.next_day();
        // The last step of the job of a day, before any table starts the next one: also after a run that stopped here.
        if log.open && next.is_none_or(|next| next > log.day) {
            let day = log.day;
            if let Err(error) = log.end(job, session).await {
                report.failed.push(Failure {
                    table: headline::TABLE,
                    day,
                    error,
                });
            }
        }
        let Some(day) = next else {
            return Ok(report);
        };
        // A day of `relay_reach` alone can be one that is not closed yet, which has its turn later.
        if tables.starts_insert_day(day) {
            log.begin(session, day).await?;
        }
        let ins = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
        let mut done = Done {
            day,
            pass: None,
            steps: Vec::new(),
        };
        let mut slices = Vec::new();
        if tables.needs_pass(day) {
            let start = Instant::now();
            slices = pass(job, session, (ins, ins), limits.k).await?;
            done.pass = Some(start.elapsed());
        }
        for step in STEPS {
            if !tables.is_due(step, day) {
                continue;
            }
            // The roll-up of a table takes the same lock.
            let lock = format!("day:{}", step.table);
            if !session.try_lock(&lock).await? {
                tables.leave_out(step.table);
                continue;
            }
            let start = Instant::now();
            let holds = tables.holds_after(step, day);
            match step::run(job, session, step, (ins, holds), &slices, limits).await {
                Ok(()) => {
                    done.steps.push((step.table, start.elapsed()));
                    tables.done(step.table, holds);
                }
                Err(error) => {
                    tables.leave_out(step.table);
                    report.failed.push(Failure {
                        table: step.table,
                        day,
                        error,
                    });
                }
            }
            session.unlock(&lock).await?;
        }
        report.days.push(done);
    }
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

/// The tables with a checkpoint, by name. A table with none is new, and a rebuild makes it.
#[derive(Debug)]
struct Tables(BTreeMap<&'static str, At>);

impl Tables {
    /// Reads the checkpoints. The run leaves out a table in state `rebuilding` until its rebuild ends, and a `failed`
    /// `sum` table, which can hold its next day already: its rebuild is queued. `closed` is the last closed insert
    /// day, and `census` the last day that has ended for the census, which needs no insert day.
    async fn read(
        session: &Session,
        closed: Option<Day>,
        census: Option<Day>,
    ) -> Result<Tables, Error> {
        let mut tables = BTreeMap::new();
        for step in STEPS {
            let Some(row) = derived::get(&session.pg, step.table).await? else {
                continue;
            };
            let rebuild = step.place == Place::Once && row.state == State::Failed;
            if rebuild {
                session.queue(&format!("rebuild:{}", step.table)).await?;
            }
            let at = At {
                done: row.done_ins,
                last: if step.of_census() { census } else { closed },
                runs: !rebuild && row.state != State::Rebuilding,
            };
            tables.insert(step.table, at);
        }
        Ok(Tables(tables))
    }

    /// Whether `table` holds `day`, or this run can bring it there.
    fn reaches(&self, table: &str, day: Day) -> bool {
        self.0.get(table).is_some_and(|at| {
            at.done >= day || (at.runs && after(table).all(|before| self.reaches(before, day)))
        })
    }

    /// The oldest day that a table lacks and can get in this run.
    fn next_day(&self) -> Option<Day> {
        STEPS
            .iter()
            .filter_map(|step| {
                let at = self.0.get(step.table)?;
                let day = at.done + 1;
                (Some(day) <= at.last && at.runs && self.reaches(step.table, day)).then_some(day)
            })
            .min()
    }

    /// Whether `day` is the next one of the table of `step`, which this run works on.
    fn is_next(&self, step: &Step, day: Day) -> bool {
        self.0
            .get(step.table)
            .is_some_and(|at| at.runs && at.done + 1 == day && Some(day) <= at.last)
    }

    /// Whether a table of insert days gets `day` in this run.
    fn starts_insert_day(&self, day: Day) -> bool {
        STEPS.iter().any(|step| {
            !step.of_census() && self.is_next(step, day) && self.reaches(step.table, day)
        })
    }

    /// Whether a step of `day` reads the working tables.
    fn needs_pass(&self, day: Day) -> bool {
        STEPS.iter().any(|step| {
            step.reads_pass() && self.is_next(step, day) && self.reaches(step.table, day)
        })
    }

    /// Whether `step` runs now for `day`: each table that it reads holds the day.
    fn is_due(&self, step: &Step, day: Day) -> bool {
        self.is_next(step, day) && step.after.iter().all(|t| self.holds(t) >= Some(day))
    }

    fn holds(&self, table: &str) -> Option<Day> {
        self.0.get(table).map(|at| at.done)
    }

    /// The last insert day that the table of `step` holds after its step of `day`: for a table made whole, the last day
    /// of the tables that it reads.
    fn holds_after(&self, step: &Step, day: Day) -> Day {
        if step.place != Place::Whole {
            return day;
        }
        let read = step.after.iter().filter_map(|t| self.holds(t)).min();
        read.map_or(day, |read| read.max(day))
    }

    fn done(&mut self, table: &str, day: Day) {
        if let Some(at) = self.0.get_mut(table) {
            at.done = day;
        }
    }

    fn leave_out(&mut self, table: &str) {
        if let Some(at) = self.0.get_mut(table) {
            at.runs = false;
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
