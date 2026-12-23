//! A rebuild (docs/spec/statistics.md#rebuild): a statistics table written again from the record. `run` fills a table of
//! the working tables with the files of the day job, one month of `created_at` at a time, makes a table that reads other
//! tables or the sessions by its own step, and runs each month of a monthly table and a whole table of the month end
//! again. `trigger` finds the tables that need it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::job;

use crate::Error;
use crate::stats::day::step::{self, Place, Rows, STEPS, Step};
use crate::stats::day::{Failure, LOCK, last_closed, pass};
use crate::stats::level_raise;
use crate::stats::monthly::{self, whole};
use crate::stats::run::place::{self, Next};
use crate::stats::run::{self, FROM_EVENTS, FROM_SIGHTINGS, Job, Session, removed};

/// What a rebuild does with the rows of a month that a prune action removed whole: the record cannot give them again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    /// They stay as they are.
    Keep,
    /// They go, and the table counts the record as it is (`rebuild --drop-removed`).
    Drop,
}

/// What a rebuild did.
#[derive(Debug)]
pub struct Report {
    /// The last closed insert day at the start: each table that did not fail holds every row up to it, or up to the last
    /// day of the tables that it reads.
    pub day: Day,
    /// The months of the record, as partition values, that were read through the working tables, each with its time.
    pub months: Vec<(u32, Duration)>,
    /// The tables that failed. Each one stays `rebuilding`, so the next `trigger` starts it again.
    pub failed: Vec<Failure>,
}

impl Report {
    fn fail(&mut self, table: &'static str, error: Error) {
        self.failed.push(Failure {
            table,
            day: self.day,
            error,
        });
    }

    fn has_failed(&self, table: &str) -> bool {
        self.failed.iter().any(|f| f.table == table)
    }
}

/// A statistics table, by the job that writes it.
#[derive(Clone, Copy)]
enum Table {
    Day(&'static Step),
    Month(monthly::Table),
    Whole(whole::Table),
}

/// Every table that a rebuild can write, each one below the tables that it reads.
fn tables() -> Result<Vec<Table>, Error> {
    let monthly = monthly::tables()?.map(Table::Month);
    let whole = whole::TABLES.map(Table::Whole);
    Ok(STEPS
        .iter()
        .map(Table::Day)
        .chain(monthly)
        .chain(whole)
        .collect())
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Day(step) => step.table,
            Table::Month(table) => table.name,
            Table::Whole(table) => table.name,
        }
    }

    /// Whether another relay map gives other rows.
    fn relays(self) -> bool {
        match self {
            Table::Day(step) => step.relays,
            Table::Month(table) => table.relays(),
            Table::Whole(table) => table.relays,
        }
    }

    /// The day job never runs the step of such a table in state `failed` (docs/spec/statistics.md#sum-once).
    fn is_sum(self) -> bool {
        matches!(self, Table::Day(step) if step.place == Place::Once)
    }

    /// The tables whose rows this one reads.
    fn after(self) -> &'static [&'static str] {
        match self {
            Table::Day(step) => step.after,
            Table::Month(table) => table.after(),
            Table::Whole(table) => table.reads,
        }
    }
}

fn lock_of(table: &str) -> String {
    format!("rebuild:{table}")
}

/// Writes the tables `names` again from the record rows up to the last closed insert day at `now`, with slices of at most
/// `k` rows, and ends the waiting job rows `rebuild:<table>` of each. Tables that read the working tables share one fill
/// per month. `None`: another process rebuilds one of them, and nothing changed. It waits while a day of the day job runs.
pub async fn run(
    job: Job<'_>,
    names: &[&str],
    removed: Removed,
    now: SystemTime,
    k: u64,
) -> Result<Option<Report>, Error> {
    let mut wanted = tables()?;
    if let Some(name) = names
        .iter()
        .find(|&&name| !wanted.iter().any(|t| t.name() == name))
    {
        return Err(Error::NoTable {
            name: (*name).to_owned(),
        });
    }
    wanted.retain(|table| names.contains(&table.name()));
    let session = Session::open(job).await?;
    for table in &wanted {
        if !session.try_lock(&lock_of(table.name())).await? {
            return Ok(None);
        }
    }
    session.lock(LOCK).await?;
    let day = last_closed(job.store, &session, now)
        .await?
        .ok_or(Error::NoClosedDay)?;
    let mut rows = Vec::new();
    for table in &wanted {
        let taken = job::take(&session.pg, &lock_of(table.name()), SystemTime::now()).await?;
        rows.push((table.name(), taken));
    }
    let report = Rebuild {
        job,
        session: &session,
        removed,
        last: insert_day(day)?,
        canon: loaded(&session).await?,
        k,
    }
    .tables(&wanted)
    .await;
    for (table, ids) in &rows {
        let done = report.as_ref().is_ok_and(|r| !r.has_failed(table));
        let ended = job::end(&session.pg, ids, done, SystemTime::now()).await;
        // With the session gone this write fails too, and the first error says what happened.
        if report.is_ok() {
            ended?;
        }
    }
    let report = report?;
    // The end of the session frees the locks too, but some moments after the return.
    session.unlock(LOCK).await?;
    for table in &wanted {
        session.unlock(&lock_of(table.name())).await?;
    }
    Ok(Some(report))
}

/// Rebuilds in one run every table that needs it at `now` (docs/spec/statistics.md#rebuild, "When a table is rebuilt"):
/// one with no `derived` row, one whose rebuild stopped, a `sum` table whose step stopped, one whose rows count canonical
/// relays by another relay map than the loaded one, one with a level raise after its wait, and one with a queued job row
/// `rebuild:<table>`. `None`: no table needs it, no insert day is closed, or another process rebuilds one of them.
pub async fn trigger(job: Job<'_>, now: SystemTime, k: u64) -> Result<Option<Report>, Error> {
    let session = Session::open(job).await?;
    let pg = &session.pg;
    let tables = tables()?;
    let names = tables.iter().map(|t| t.name()).chain(pass::TABLES);
    // A `running` row whose process is dead is as good as a queued one, and that of a live one has its lock.
    let asked: Vec<String> = job::states(pg, &names.map(lock_of).collect::<Vec<_>>())
        .await?
        .into_iter()
        .filter(|(_, state)| matches!(state, job::State::Queued | job::State::Running))
        .map(|(name, _)| name)
        .collect();
    // A broken part of a working table asks for nothing: each pass makes these tables new.
    for name in pass::TABLES.map(lock_of) {
        if asked.contains(&name) {
            let rows = job::take(pg, &name, SystemTime::now()).await?;
            job::end(pg, &rows, true, SystemTime::now()).await?;
        }
    }
    if last_closed(job.store, &session, now).await?.is_none() {
        return Ok(None);
    }
    let canon = loaded(&session).await?;
    let mut due = Vec::new();
    let mut raises = Vec::new();
    for table in tables {
        let name = table.name();
        let stands = derived::get(pg, name).await?.is_some_and(|row| {
            row.state != State::Rebuilding
                && !(table.is_sum() && row.state == State::Failed)
                && !(table.relays() && row.canon != canon)
        });
        let marks = level_raise::due(&session, name, now).await?;
        if !stands || asked.contains(&lock_of(name)) || !marks.is_empty() {
            due.push(name);
        }
        raises.push((name, marks));
    }
    if due.is_empty() {
        return Ok(None);
    }
    let Some(report) = run(job, &due, Removed::Keep, now, k).await? else {
        return Ok(None);
    };
    for (table, marks) in raises {
        if !report.has_failed(table) {
            level_raise::end(&session, table, &marks, now).await?;
        }
    }
    Ok(Some(report))
}

/// The version of the relay map that the dictionary holds: the reload writes it in the job row `canon` after it
/// (docs/spec/data.md#canonical). No row: the map is the identity, version 0.
async fn loaded(session: &Session) -> Result<i32, Error> {
    let position = session.position("canon").await?;
    let version = position.and_then(|p| i32::try_from(p.get("version")?.as_i64()?).ok());
    Ok(version.unwrap_or(0))
}

/// The months, as partition values, that a prune action removed whole from `events` and from `sightings`.
#[derive(PartialEq)]
struct Gone {
    events: Vec<u32>,
    sightings: Vec<u32>,
}

/// A table that is filled month by month.
struct Filled {
    step: &'static Step,
    next: Next,
    /// The last insert day that it held before the rebuild.
    done: Day,
    /// The last insert day that it gets, and the oldest relay map that it counts by.
    from: (u16, i32),
    /// The removed months whose rows are copied.
    copied: Vec<u32>,
    canon_removed: Option<i32>,
}

/// One run, under the job locks of its tables and of the working tables.
struct Rebuild<'a> {
    job: Job<'a>,
    session: &'a Session,
    removed: Removed,
    /// The last closed insert day.
    last: u16,
    /// The version of the loaded relay map at the start: a reload during the run leaves another one, and the tables are
    /// due again.
    canon: i32,
    k: u64,
}

impl Rebuild<'_> {
    async fn tables(&self, wanted: &[Table]) -> Result<Report, Error> {
        let mut report = Report {
            day: self.last.into(),
            months: Vec::new(),
            failed: Vec::new(),
        };
        let mut old = BTreeMap::new();
        for table in wanted {
            old.insert(table.name(), self.begin(table.name()).await?);
        }
        let by_month: Vec<&'static Step> = wanted
            .iter()
            .filter_map(|table| match table {
                Table::Day(step) if step.by_month() => Some(*step),
                _ => None,
            })
            .collect();
        // A table that one of the months reads comes before them, so one fill of a month is enough for every table. That
        // is `write_relay_span`, whose step reads the record alone: it does not wait for `current`, which the months make.
        let read_by_month = |name| by_month.iter().any(|step| step.after.contains(&name));
        for table in wanted {
            if let Table::Day(step) = table
                && read_by_month(step.table)
            {
                let after: Vec<&str> = (step.after.iter().copied())
                    .filter(|name| !wanted.iter().any(|table| table.name() == *name))
                    .collect();
                if let Err(error) = self.by_step(step, &after).await {
                    report.fail(step.table, error);
                }
            }
        }
        if !by_month.is_empty() {
            self.by_month(&by_month, &old, &mut report).await?;
        }
        for &table in wanted {
            let name = table.name();
            let failed = table.after().iter().find(|t| report.has_failed(t));
            let ran = match (table, failed) {
                (Table::Day(step), _) if step.by_month() || read_by_month(name) => continue,
                (_, Some(&failed)) => Err(not_built(failed)),
                (Table::Day(step), None) => self.by_step(step, step.after).await,
                (Table::Month(table), None) => self.monthly(table, &old[name]).await,
                (Table::Whole(table), None) => self.whole(table).await,
            };
            if let Err(error) = ran {
                report.fail(name, error);
            }
        }
        Ok(report)
    }

    /// Step 1: the table is `rebuilding`. Returns its checkpoint before that; a table with none holds no row.
    async fn begin(&self, table: &str) -> Result<Derived, Error> {
        let updated = SystemTime::now();
        let old = derived::get(&self.session.pg, table).await?;
        let old = old.unwrap_or_else(|| Derived {
            tbl: table.to_owned(),
            done_ins: 0,
            epoch: 0,
            canon: 0,
            canon_removed: None,
            kept_months: Vec::new(),
            rolled: 0,
            state: State::Rebuilding,
            updated,
        });
        let row = Derived {
            epoch: old.epoch + 1,
            state: State::Rebuilding,
            updated,
            ..old.clone()
        };
        self.session.checkpoint(self.job, &row).await?;
        Ok(old)
    }

    async fn gone(&self) -> Result<Gone, Error> {
        let months = async |what| -> Result<Vec<u32>, Error> {
            let removed = removed(self.job, what).await?;
            Ok(removed.iter().map(|r| r.0).collect())
        };
        Ok(Gone {
            events: months(FROM_EVENTS).await?,
            sightings: months(FROM_SIGHTINGS).await?,
        })
    }

    /// Fills the tables of `steps` month by month, then puts each one in place.
    async fn by_month(
        &self,
        steps: &[&'static Step],
        old: &BTreeMap<&'static str, Derived>,
        report: &mut Report,
    ) -> Result<(), Error> {
        let failed = report.failed.len();
        let filled = loop {
            let gone = self.gone().await?;
            let filled = self.fill(steps, old, &gone, report).await?;
            // A prune action writes its row before it removes the first one. So with no new row here, every month that
            // was not copied was read whole.
            if self.gone().await? == gone {
                break filled;
            }
            report.months.clear();
            report.failed.truncate(failed);
        };
        for table in filled {
            let name = table.step.table;
            if !report.has_failed(name)
                && let Err(error) = self.put(table).await
            {
                report.fail(name, error);
            }
        }
        Ok(())
    }

    /// Steps 2, 4 and 5 for the tables of `steps`. A table whose statement fails is in the report, and the others go on.
    async fn fill(
        &self,
        steps: &[&'static Step],
        old: &BTreeMap<&'static str, Derived>,
        gone: &Gone,
        report: &mut Report,
    ) -> Result<Vec<Filled>, Error> {
        let mut filled = Vec::new();
        for &step in steps {
            let new = match step.after.iter().find(|t| report.has_failed(t)) {
                Some(failed) => Err(not_built(failed)),
                None => self.new_table(step, &old[step.table], gone).await,
            };
            match new {
                Ok(table) => filled.push(table),
                Err(error) => report.fail(step.table, error),
            }
        }
        for month in self.months().await? {
            let start = Instant::now();
            // The copied rows of a month hold every insert day up to the last one of the table: only the days after it are
            // read.
            let mut from: BTreeMap<u16, Vec<&Filled>> = BTreeMap::new();
            for table in &filled {
                let first = if table.copied.contains(&month) {
                    insert_day(table.done + 1)?
                } else {
                    0
                };
                if first <= table.from.0 {
                    from.entry(first).or_default().push(table);
                }
            }
            for (first, tables) in from {
                let days = (first, self.last);
                let working: Vec<&str> = tables.iter().flat_map(|t| t.step.pass).copied().collect();
                let seconds = monthly::seconds(month)?;
                let slices =
                    pass::fill(self.job, self.session, &working, days, seconds, self.k).await?;
                for table in tables {
                    let name = table.step.table;
                    let part = if table.step.part().is_some() {
                        "part"
                    } else {
                        "next"
                    };
                    let rows = Rows {
                        days: (first, table.from.0),
                        into: &format!("{name}_{part}"),
                        without: &[],
                        slices: &slices,
                    };
                    if !report.has_failed(name)
                        && let Err(error) =
                            step::fill(self.job, self.session, table.step, rows).await
                    {
                        report.fail(name, error);
                    }
                }
            }
            report.months.push((month, start.elapsed()));
        }
        Ok(filled)
    }

    /// The partition values of the months that have rows in the record, the oldest first.
    async fn months(&self) -> Result<Vec<u32>, Error> {
        let sql = "SELECT DISTINCT toUInt32(partition_id) AS month FROM system.parts \
                   WHERE database = currentDatabase() AND table IN ('events', 'sightings') AND active AND rows > 0 \
                   ORDER BY if(month = 1, 999999, month)";
        run::rows(self.job, sql, &[], "record_months").await
    }

    /// A new `<table>_next` with the rows of the removed months.
    async fn new_table(
        &self,
        step: &'static Step,
        old: &Derived,
        gone: &Gone,
    ) -> Result<Filled, Error> {
        let name = step.table;
        let (last, canon) = self.holds(step.after).await?;
        let next = place::next(self.job.store, name).await?;
        if let Some(form) = step.part() {
            place::part(self.job.store, name, form).await?;
        }
        let mut filled = Filled {
            step,
            next,
            done: old.done_ins,
            from: (insert_day(last)?, canon),
            copied: Vec::new(),
            canon_removed: None,
        };
        let gone = if step.pass == [pass::NEW] {
            &gone.events
        } else {
            &gone.sightings
        };
        if let Some(month) = step.month
            && self.removed == Removed::Keep
            && !gone.is_empty()
        {
            filled.canon_removed = self.canon_removed(old, name, month, gone).await?;
            filled.copied.clone_from(gone);
            let copy = format!(
                "INSERT INTO {name}_next SELECT * FROM {name} WHERE {month} IN {{months:Array(UInt32)}}"
            );
            let params = [("months", gone.clone().into())];
            let kind = format!("{name}.copy");
            run::statement(self.job, self.session, &copy, &params, &kind).await?;
        }
        Ok(filled)
    }

    /// The oldest map version of the rows of `table` in the months `kept`, which a build before this one wrote; `None`
    /// with no such row. `month`: the month of a row. Versions only rise, so the one that the last rebuild named is the
    /// oldest.
    async fn canon_removed(
        &self,
        old: &Derived,
        table: &str,
        month: &str,
        kept: &[u32],
    ) -> Result<Option<i32>, Error> {
        let sql =
            format!("SELECT 1 FROM {table} WHERE {month} IN {{months:Array(UInt32)}} LIMIT 1");
        let params = [("months", kept.into())];
        let rows: Vec<u8> = run::rows(self.job, &sql, &params, &format!("{table}.kept")).await?;
        Ok((!rows.is_empty()).then(|| old.canon_removed.unwrap_or(old.canon)))
    }

    /// Steps 6 and 7.
    async fn put(&self, filled: Filled) -> Result<(), Error> {
        let name = filled.step.table;
        let in_parts = filled.step.part().is_some();
        if in_parts {
            step::sum(self.job, self.session, filled.step).await?;
        }
        self.session.prove().await?;
        place::exchange(self.job.store, filled.next).await?;
        if in_parts {
            place::drop_part(self.job.store, name).await?;
        }
        let fold = format!("OPTIMIZE TABLE {name} FINAL");
        let kind = format!("{name}.optimize");
        run::statement(self.job, self.session, &fold, &[], &kind).await?;
        let (last, canon) = filled.from;
        self.end(name, (last.into(), canon), filled.canon_removed)
            .await
    }

    /// Makes the table of `step` whole by the step itself: from every row of the tables that it reads, or from every
    /// session. `after`: the tables whose last insert day it cannot pass.
    async fn by_step(&self, step: &'static Step, after: &[&str]) -> Result<(), Error> {
        let from = self.holds(after).await?;
        let without = self.without().await?;
        let rows = Rows {
            days: (0, insert_day(from.0)?),
            into: &format!("{}_next", step.table),
            without: &without,
            slices: &[],
        };
        let next = place::next(self.job.store, step.table).await?;
        step::fill(self.job, self.session, step, rows).await?;
        self.session.prove().await?;
        place::exchange(self.job.store, next).await?;
        self.end(step.table, from, None).await
    }

    /// The removed months whose rows a table that is made from other ones leaves out.
    async fn without(&self) -> Result<Vec<u32>, Error> {
        Ok(match self.removed {
            Removed::Keep => Vec::new(),
            Removed::Drop => self.gone().await?.events,
        })
    }

    /// Runs every month of `table` again, but the removed ones.
    async fn monthly(&self, table: monthly::Table, old: &Derived) -> Result<(), Error> {
        let from = self.holds(table.after()).await?;
        if self.removed == Removed::Drop {
            for (month, _) in removed(self.job, table.removals()).await? {
                let Some(partition) = table.partition(month) else {
                    continue;
                };
                let none = place::next(self.job.store, table.name).await?;
                self.session.prove().await?;
                place::replace_partition(self.job.store, none, partition).await?;
            }
        }
        let ran = match monthly::all(self.job, self.session, table, self.k).await {
            Ok(ran) => ran,
            Err(error) => {
                // The months after the one that failed did not run.
                self.not_ended(table.name).await;
                return Err(error);
            }
        };
        let kept: Vec<u32> = ran
            .iter()
            .filter(|(_, run)| matches!(run, monthly::Run::Kept { .. }))
            .map(|(month, _)| *month)
            .collect();
        let canon_removed = self
            .canon_removed(old, table.name, table.month(), &kept)
            .await?;
        self.end(table.name, from, canon_removed).await
    }

    /// Runs `table` again.
    async fn whole(&self, table: whole::Table) -> Result<(), Error> {
        let (_, canon) = self.holds(table.reads).await?;
        let without = self.without().await?;
        match whole::run(self.job, self.session, table, &without, self.k).await {
            Ok(Some(done)) => self.end(table.name, (done, canon), None).await,
            Ok(None) => Err(Error::Waits {
                table: table.name.to_owned(),
            }),
            Err(error) => {
                self.not_ended(table.name).await;
                Err(error)
            }
        }
    }

    /// A run that fails leaves `failed`, as in its own job. In a rebuild its table stays `rebuilding`: the next `trigger`
    /// starts it again. With the session gone this write fails too, and the first error says what happened.
    async fn not_ended(&self, table: &str) {
        let _ = self
            .session
            .change(self.job, table, |row| row.state = State::Rebuilding)
            .await;
    }

    /// What the tables of `after` hold, so what a table made from them can hold: the last insert day, and the oldest relay
    /// map that one was built with. Rebuilt alone after a reload, a table thus stays due beside those that it reads. The
    /// day 0: the first rebuild of the table did not end.
    async fn holds(&self, after: &[&str]) -> Result<(Day, i32), Error> {
        let of_relays = tables()?.into_iter().filter(|table| table.relays());
        let of_relays: Vec<&str> = of_relays.map(Table::name).collect();
        let (mut done, mut canon) = (Day::from(self.last), self.canon);
        for &table in after {
            let row = derived::get(&self.session.pg, table).await?;
            let row = row.filter(|row| row.done_ins > 0);
            let row = row.ok_or_else(|| not_built(table))?;
            done = done.min(row.done_ins);
            if of_relays.contains(&table) {
                canon = canon.min(row.canon);
            }
        }
        Ok((done, canon))
    }

    async fn end(
        &self,
        table: &str,
        (done, canon): (Day, i32),
        canon_removed: Option<i32>,
    ) -> Result<(), Error> {
        self.session
            .change(self.job, table, |row| {
                row.done_ins = done;
                row.canon = canon;
                row.canon_removed = canon_removed;
                row.state = State::Ok;
            })
            .await
    }
}

fn not_built(table: &str) -> Error {
    Error::NotBuilt {
        table: table.to_owned(),
    }
}

fn insert_day(day: Day) -> Result<u16, Error> {
    u16::try_from(day).map_err(|_| Error::NoInsertDay { day })
}
