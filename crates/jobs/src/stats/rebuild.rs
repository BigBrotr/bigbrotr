//! A rebuild (docs/spec/statistics.md#rebuild): a table of the day job written again from the record. The tables of the
//! working tables are filled with the files of the day job, one month of `created_at` at a time, and those of the lists by
//! their own step. `trigger` finds the tables that need it.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Instant, SystemTime};

use bigbrotr_core::clock;
use bigbrotr_core::time::Partition;
use bigbrotr_store::governor::Turns;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::ops::prune::statistics;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::pg::rows::richer::{self as richer_rows, Richer};

use crate::Error;
use crate::stats::day::pass::Wanted;
use crate::stats::day::step::{self, Place, Rows, STEPS, Step, WRITE_RELAYS};
use crate::stats::day::{self, Failure, LOCK, last_closed, pass};
use crate::stats::failed::{self, Piece};
use crate::stats::run::place::{self, Next};
use crate::stats::run::{self, FROM_EVENTS, InTurns, Job, Limits, Session, removed};
use crate::stats::{health, richer, sql};

/// What a rebuild did.
#[derive(Debug, Default)]
pub struct Report {
    /// The last closed insert day at the start: each table that ended holds every row up to it.
    pub day: Day,
    /// The tables that ended.
    pub ended: Vec<&'static str>,
    /// The tables that failed. Each one stays `rebuilding`, so the next `trigger` starts it again.
    pub failed: Vec<Failure>,
    /// What failed in the days that the run counted for the other tables. The next run of their jobs tries it again.
    pub beside: Vec<Error>,
}

impl Report {
    fn has_failed(&self, table: &str) -> bool {
        self.failed.iter().any(|f| f.table == table)
    }
}

fn lock_of(table: &str) -> String {
    format!("rebuild:{table}")
}

/// Whether `trigger` finds work at `now`; it changes nothing.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    let asked = queued(&session).await?;
    let working = pass::TABLES.iter().any(|t| asked.contains(&lock_of(t)));
    Ok(working || !needed(job, &session, &asked, now).await?.is_empty())
}

/// Rebuilds in one run every table that needs it at `now` (docs/spec/statistics.md#rebuild, "When a table is rebuilt"):
/// one with no `derived` row, one whose rebuild stopped, a `sum` table whose step stopped, one that lacks richer rows of
/// stored events, a table of lists after a prune of its kinds, and one with a queued job row `rebuild:<table>`. `None`: no
/// table needs it, no insert day is closed, or another process rebuilds one of them.
pub async fn trigger(
    job: Job<'_>,
    now: SystemTime,
    limits: impl Into<Limits>,
) -> Result<Option<Report>, Error> {
    let session = Session::open(job).await?;
    let asked = queued(&session).await?;
    // A broken part of a working table asks for nothing: each pass makes these tables new.
    for name in pass::TABLES.map(lock_of) {
        if asked.contains(&name) {
            let rows = job::take(&session.pg, &name, clock::now()).await?;
            job::end(&session.pg, &rows, true, clock::now()).await?;
        }
    }
    let needed = needed(job, &session, &asked, now).await?;
    if needed.is_empty() {
        return Ok(None);
    }
    run(job, &needed, now, limits).await
}

/// The job rows `rebuild:<table>` that ask for a rebuild. A `running` row whose process is dead is as good as a queued
/// one, and that of a live one has its lock.
async fn queued(session: &Session) -> Result<Vec<String>, Error> {
    let names = STEPS.iter().map(|step| step.table).chain(pass::TABLES);
    let states = job::states(&session.pg, &names.map(lock_of).collect::<Vec<_>>()).await?;
    Ok(states
        .into_iter()
        .filter(|(_, state)| matches!(state, job::State::Queued | job::State::Running))
        .map(|(name, _)| name)
        .collect())
}

/// The tables that need a rebuild at `now`, with `asked` of `queued`. Every one waits for the first closed insert day.
async fn needed(
    job: Job<'_>,
    session: &Session,
    asked: &[String],
    now: SystemTime,
) -> Result<Vec<&'static str>, Error> {
    let mut needed = Vec::new();
    if last_closed(job.store, session, now).await?.is_none() {
        return Ok(needed);
    }
    let richer = richer_rows::read(&session.pg).await?;
    for step in STEPS {
        let stands = derived::get(&session.pg, step.table)
            .await?
            .is_some_and(|row| {
                row.state != State::Rebuilding
                // The day job never runs the step of such a table again (docs/spec/statistics.md#sum-once).
                && !(step.place == Place::Once && row.state == State::Failed)
            });
        if !stands
            || asked.contains(&lock_of(step.table))
            || is_pruned(job, session, step).await?
            || richer::is_due(session, &richer, step, now).await?
        {
            needed.push(step.table);
        }
    }
    Ok(needed)
}

/// Whether a prune action took lists of `step` since its last rebuild: until the next one a day would count by them.
pub(super) async fn is_pruned(job: Job<'_>, session: &Session, step: &Step) -> Result<bool, Error> {
    Ok(match last_prune(job, step).await? {
        Some(last) => {
            let at_rebuild = session.position(&pruned_of(step.table)).await?;
            last > at_rebuild.and_then(|p| p.as_u64()).unwrap_or(0)
        }
        None => false,
    })
}

/// The last prune action that took events or copies of the lists of `step`: a day writes only the authors with a new
/// version, so the versions that a prune took stay in the table until its rebuild (docs/spec/statistics.md#lists). A
/// table that keeps the lists of a removed month needs none after such a removal. `None`: it is no table of lists.
async fn last_prune(job: Job<'_>, step: &Step) -> Result<Option<u64>, Error> {
    const FILE: &str = "last_prune";
    let Some(kinds) = step.lists() else {
        return Ok(None);
    };
    let keeps = step.table == WRITE_RELAYS;
    let params = [("kinds", kinds.into()), ("keeps", keeps.into())];
    let last: Vec<u64> = run::read(job, sql::load(FILE)?, &params, FILE).await?;
    Ok(Some(last.first().copied().unwrap_or(0)))
}

/// The `last_prune` at the last rebuild of `table`.
fn pruned_of(table: &str) -> String {
    format!("pruned:{table}")
}

/// Writes the tables `names` again from the record rows up to the last closed insert day at `now`, within `limits`, and
/// ends the waiting job rows `rebuild:<table>` of each. Tables that read the working tables share one fill per month.
/// `None`: another process rebuilds one of them, and nothing changed. It waits while a day of the day job runs.
pub async fn run(
    job: Job<'_>,
    names: &[&str],
    now: SystemTime,
    limits: impl Into<Limits>,
) -> Result<Option<Report>, Error> {
    let steps: Vec<&'static Step> = (STEPS.iter())
        .filter(|step| names.contains(&step.table))
        .collect();
    let session = Session::open(job).await?;
    for step in &steps {
        if !session.try_lock(&lock_of(step.table)).await? {
            return Ok(None);
        }
    }
    session.lock(LOCK).await?;
    let last = last_closed(job.store, &session, now).await?;
    let last = last.ok_or(Error::NoClosedDay)?;
    let mut rows = BTreeMap::new();
    for step in &steps {
        let taken = job::take(&session.pg, &lock_of(step.table), clock::now()).await?;
        rows.insert(step.table, taken);
    }
    let report = Rebuild {
        job,
        session: &session,
        held: steps.iter().map(|step| step.table).collect(),
        rows: &rows,
        richer: richer_rows::read(&session.pg).await?,
        now,
        start: Instant::now(),
        last: u16::try_from(last).map_err(|_| Error::NoInsertDay { day: last })?,
        limits: limits.into(),
    }
    .tables(&steps)
    .await;
    if let Err(error) = &report {
        // A read of the whole run failed: the tables that did not end are not made.
        for step in &steps {
            let row = derived::get(&session.pg, step.table).await;
            let is_open = |row: Derived| row.state == State::Rebuilding;
            if row.is_ok_and(|row| row.is_some_and(is_open)) {
                failed::note(&session, step.table, Piece::Rebuild, error).await;
            }
        }
    }
    // Those of the tables in place have ended (`Rebuild::end`).
    for ids in rows.values() {
        let ended = job::end(&session.pg, ids, false, clock::now()).await;
        // With the session gone this write fails too, and the first error says what happened.
        if report.is_ok() {
            ended?;
        }
    }
    let report = report?;
    // The end of the session frees the locks too, but some moments after the return.
    session.unlock(LOCK).await?;
    for step in &steps {
        session.unlock(&lock_of(step.table)).await?;
    }
    Ok(Some(report))
}

/// One run, under the job locks of its tables and of the working tables.
struct Rebuild<'a> {
    job: Job<'a>,
    session: &'a Session,
    /// The tables that the run writes.
    held: Vec<&'static str>,
    /// The job rows that the run answers, by table.
    rows: &'a BTreeMap<&'static str, Vec<i64>>,
    /// The richer rows from before the first table: one that comes later is counted again.
    richer: Richer,
    /// The time at the `start` of the run.
    now: SystemTime,
    start: Instant,
    /// The last closed insert day.
    last: u16,
    limits: Limits,
}

impl Rebuild<'_> {
    async fn tables(&self, steps: &[&'static Step]) -> Result<Report, Error> {
        let mut report = Report {
            day: self.last.into(),
            ..Report::default()
        };
        for step in steps {
            self.begin(step.table).await?;
        }
        let (of_lists, by_month): (Vec<_>, Vec<_>) =
            (steps.iter().copied()).partition(|step| step.lists().is_some());
        if !by_month.is_empty() {
            self.by_month(&by_month, &mut report).await?;
        }
        for step in of_lists {
            self.days_beside(&mut report).await;
            let ran = self.by_step(step).await;
            self.ended(&mut report, step.table, ran).await;
        }
        Ok(report)
    }

    /// `table` is made, or it stays `rebuilding`: then its failure is written now, not at the end of the run.
    async fn ended(&self, report: &mut Report, table: &'static str, ran: Result<(), Error>) {
        match ran {
            Ok(()) => report.ended.push(table),
            Err(error) => {
                failed::note(self.session, table, Piece::Rebuild, &error).await;
                report.failed.push(Failure {
                    table,
                    day: report.day,
                    error,
                });
            }
        }
    }

    /// Counts the days that have closed meanwhile for the tables that the run does not write: it holds the lock of the day
    /// job to its end. Not while a removal goes on beside the run, which has the other lock of the day job. A failure
    /// there ends no rebuild, nor does the history guard: the day ends there, for the removal that frees the space waits
    /// for its lock.
    async fn days_beside(&self, report: &mut Report) {
        match self.session.try_lock(day::JOB).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => return report.beside.push(error),
        }
        let alone = Turns::default();
        let of = self.job.turns.map_or(&alone, |turns| turns.of);
        let job = Job {
            turns: Some(InTurns { of, days: false }),
            ..self.job
        };
        let now = self.now + self.start.elapsed();
        let health = Box::pin(health::run(job, now)).await;
        let days = day::days(job, self.session, now, self.limits, &self.held);
        let days = match Box::pin(days).await {
            Ok(days) => days.failed.into_iter().map(|f| f.error).collect(),
            Err(error) => vec![error],
        };
        let freed = self.session.unlock(day::JOB).await;
        let failed = (health.err().into_iter()).chain(days).chain(freed.err());
        report
            .beside
            .extend(failed.filter(|e| !matches!(e, Error::HistoryGuard)));
    }

    /// Step 1: the table is `rebuilding`.
    async fn begin(&self, table: &str) -> Result<(), Error> {
        let updated = clock::now();
        let old = derived::get(&self.session.pg, table).await?;
        let old = old.unwrap_or_else(|| Derived::first(table, State::Rebuilding, updated));
        let row = Derived {
            epoch: old.epoch + 1,
            state: State::Rebuilding,
            updated,
            ..old
        };
        self.session.checkpoint(self.job, &row).await
    }

    /// The months, as partition values, that a prune action removed whole from the events.
    async fn gone(&self) -> Result<Vec<u32>, Error> {
        let gone = removed(self.job, FROM_EVENTS).await?;
        Ok(gone.iter().map(|gone| gone.0).collect())
    }

    /// Fills the tables of `steps` month by month, then puts each one in place.
    async fn by_month(&self, steps: &[&'static Step], report: &mut Report) -> Result<(), Error> {
        let failed = report.failed.len();
        let filled = loop {
            let gone = self.gone().await?;
            let filled = self.fill(steps, report).await?;
            // A prune action writes its row before it removes the first one, and a statement reads the partitions that it
            // opened to their end. So with no other month here, every month was read whole.
            if self.gone().await? == gone {
                break filled;
            }
            report.failed.truncate(failed);
        };
        for (step, next) in filled {
            if !report.has_failed(step.table) {
                let ran = async {
                    step::sum(self.job, self.session, step).await?;
                    self.put(step, next).await
                };
                let ran = ran.await;
                self.ended(report, step.table, ran).await;
            }
        }
        Ok(())
    }

    /// The new tables of `steps` with the rows of every month. A table whose statement fails is in the report, and the
    /// others go on.
    async fn fill(
        &self,
        steps: &[&'static Step],
        report: &mut Report,
    ) -> Result<Vec<(&'static Step, Next)>, Error> {
        let mut filled = Vec::new();
        for &step in steps {
            match step::new(self.job, step).await {
                Ok(next) => filled.push((step, next)),
                Err(error) => self.ended(report, step.table, Err(error)).await,
            }
        }
        let days = (0, self.last);
        for month in self.months().await? {
            self.days_beside(report).await;
            run::may_start(self.job).await?;
            let steps = || filled.iter().map(|(step, _)| *step);
            let working: Vec<&str> = steps().flat_map(|step| step.pass).copied().collect();
            let partition = Partition::new(month).ok_or(Error::NoMonth { month })?;
            let seconds = partition.seconds();
            let wanted = Wanted {
                tables: &working,
                kinds: &kinds(steps()),
            };
            let k = self.limits.k;
            let of = (seconds.clone(), k);
            let cells = pass::fill(self.job, self.session, wanted, days, of.0, of.1).await?;
            let rows = Rows {
                days,
                seconds: (*seconds.start(), *seconds.end()),
                k,
                cells: &cells,
            };
            for step in filled.iter().map(|(step, _)| *step) {
                if !report.has_failed(step.table)
                    && let Err(error) = step::fill(self.job, self.session, step, rows).await
                {
                    self.ended(report, step.table, Err(error)).await;
                }
            }
        }
        Ok(filled)
    }

    /// The partition values of the months that have events, the oldest first.
    async fn months(&self) -> Result<Vec<u32>, Error> {
        let sql = "SELECT DISTINCT toUInt32(partition_id) AS month FROM system.parts \
                   WHERE database = currentDatabase() AND table = 'events' AND active AND rows > 0 \
                   ORDER BY month = 1, month"; // the time from 2040 on has the partition 1
        run::read(self.job, sql, &[], "record_months").await
    }

    /// Makes a table of lists by its step, from every row of the record, and for `write_relay_span` with the lists of the
    /// removed months, which stand in their copies.
    async fn by_step(&self, step: &'static Step) -> Result<(), Error> {
        let last_prune = last_prune(self.job, step).await?;
        let rows = Rows {
            days: (0, self.last),
            seconds: (0, u64::MAX),
            k: self.limits.k,
            cells: &[],
        };
        let next = loop {
            let gone = self.gone().await?;
            let next = step::new(self.job, step).await?;
            if step.table == WRITE_RELAYS {
                self.back(step.table, &gone).await?;
            }
            step::fill(self.job, self.session, step, rows).await?;
            // As in `by_month`.
            if self.gone().await? == gone {
                break next;
            }
        };
        self.put(step, next).await?;
        if let Some(prune) = last_prune {
            let name = pruned_of(step.table);
            self.session.set_position(&name, &prune.into()).await?;
        }
        Ok(())
    }

    /// Puts the rows of the removed months `gone` of `table` into `<table>_next`, from their copies in the record. A month
    /// that went while the table was not built has none.
    async fn back(&self, table: &str, gone: &[u32]) -> Result<(), Error> {
        let mut copies = statistics::copies(self.job.store, table).await?;
        copies.retain(|copy| gone.contains(&copy.month));
        if copies.is_empty() {
            return Ok(());
        }
        let into = format!("{table}_next");
        let back = statistics::back(self.job.store, table, &into, &copies).await?;
        run::statement(self.job, self.session, &back, &[], &format!("{table}.copy")).await
    }

    /// The new table is in the place of the old one, and its checkpoint says so.
    async fn put(&self, step: &Step, next: Next) -> Result<(), Error> {
        let next = run::settled(self.job, self.session, next).await?;
        self.session.prove().await?;
        place::exchange(self.job.store, next, self.last.into()).await?;
        // Before the table: a run that stops between the two leaves it `rebuilding`, so it is made again.
        richer::keep(self.session, &self.richer, step, self.now).await?;
        failed::settle(self.session, step.table).await?;
        // The job row ends with the table and not with the run: one that still runs asks for its table again.
        let rows = self.rows.get(step.table).map_or(&[][..], Vec::as_slice);
        self.session
            .change_with(self.job, step.table, rows, |row| {
                row.done_insert_day = self.last.into();
                row.state = State::Ok;
            })
            .await
    }
}

/// The kinds of the events that the tables of one fill read in the working tables; none: every kind.
fn kinds(steps: impl Iterator<Item = &'static Step> + Clone) -> Vec<u16> {
    if steps.clone().any(|step| step.kinds().is_empty()) {
        return Vec::new();
    }
    let kinds: BTreeSet<u16> = steps.flat_map(Step::kinds).copied().collect();
    kinds.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::migrations::STATISTICS;

    use super::{STEPS, pass};

    // Property: the file of the tables makes each one that a rebuild writes, and each working table. Source of truth: the
    // steps.
    #[test]
    fn the_file_makes_each_table_of_a_rebuild() {
        for table in STEPS.iter().map(|step| step.table).chain(pass::TABLES) {
            let head = format!("CREATE TABLE IF NOT EXISTS {table} (");
            assert_eq!(STATISTICS.matches(&head).count(), 1, "{head}");
        }
    }
}
