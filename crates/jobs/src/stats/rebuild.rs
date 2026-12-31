//! A rebuild (docs/spec/statistics.md#rebuild): a statistics table written again from the record. `run` fills a table of
//! the working tables with the files of the day job, one month of `created_at` at a time, and `id_checks` one month of
//! `asked_at` at a time, makes a table that reads other tables or the sessions by its own step, and runs each month of a
//! monthly table and a whole table of the month end again. `trigger` finds the tables that need it; `asked` rebuilds the
//! one that a person names (docs/spec/cli.md#rebuild), and `leaving` says what `--drop-removed` takes out of it.

pub(super) mod moved;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_core::questions::COUNTS;
use bigbrotr_core::{clock, unix_ms};
use bigbrotr_store::canon;
use bigbrotr_store::governor::Turns;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::ops::prune::statistics::{self, Copied};
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::pg::rows::richer::{self as richer_rows, Richer};

use crate::Error;
use crate::stats::day::coverage;
use crate::stats::day::pass::{Source, Wanted};
use crate::stats::day::step::{self, Place, Rows, STEPS, Step, ZAPS, census_days};
use crate::stats::day::{self, Failure, LOCK, last_closed, pass};
use crate::stats::failed::{self, Piece};
use crate::stats::monthly::{self, whole};
use crate::stats::run::place::{self, Next};
use crate::stats::run::{
    self, FROM_EVENTS, FROM_SIGHTINGS, InTurns, Job, Limits, Session, removed,
};
use crate::stats::{counts, health, richer, sql};

/// What a rebuild does with the rows of a month that a prune action removed whole: the record cannot give them again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed<'a> {
    /// They stay as they are.
    Keep,
    /// Those of these months go at the last step, and the table counts what the record holds of them (`rebuild
    /// --drop-removed`). The rows of a month that is not named stay: nobody agreed to lose them.
    Drop(&'a [u32]),
}

impl Removed<'_> {
    fn drops(self, month: u32) -> bool {
        matches!(self, Removed::Drop(months) if months.contains(&month))
    }
}

/// What a rebuild did.
#[derive(Debug)]
pub struct Report {
    /// The last closed insert day at the start: each table that did not fail holds every row up to it, or up to the last
    /// day of the tables that it reads.
    pub day: Day,
    /// The months of the record, as partition values, that were read through the working tables or from `samples`, each
    /// with its time.
    pub months: Vec<(u32, Duration)>,
    /// The tables that ended.
    pub ended: Vec<Ended>,
    /// The tables that failed. Each one stays `rebuilding`, so the next `trigger` starts it again.
    pub failed: Vec<Failure>,
    /// What failed in the days that the run counted for the other tables. The next run of their jobs tries it again.
    pub beside: Vec<Error>,
}

/// A table after its rebuild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub table: &'static str,
    pub epoch: i32,
    /// The last insert day that the table holds.
    pub day: Day,
    /// The removed months that the table counts no more, but for what came again: those that `Removed::Drop` named and
    /// those of `uncounted`.
    pub not_counted: Vec<u32>,
}

/// What a run says while it works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// A day of the day job runs, or another rebuild: this one waits for its end.
    Waits,
    /// `changes` of the relay map waited, and the reads apply them now, as this version.
    MapLoaded { version: u32, changes: u64 },
    /// A table is `rebuilding`, up to the insert day `day`. `months`: how many it reads one after the other; `None` for a
    /// table that one step makes from other tables or from the sessions.
    Begins {
        epoch: i32,
        day: Day,
        months: Option<usize>,
    },
    /// The rows of a month are made, in this time: for a removed month that the record has rows of again, those of the
    /// rows that came since the last run.
    Month { month: u32, took: Duration },
    /// The new table is in the place of the old one, or the rows of the removed months begin to leave a monthly table: a
    /// run that stops now does not leave the old rows.
    InPlace,
    /// The table is whole, and only its rows are counted.
    Ended,
    /// A prune action removed months while the run read the record: it reads every month again.
    Again,
    /// Another writer of the table wrote over the request: it is made again, and every month is read again.
    Crossed,
}

/// Who hears what a run says.
pub(super) type Tell<'a> = &'a (dyn Fn(Said) + Sync);

/// What a rebuild that drops every removed month takes away.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Leaving {
    /// The removed months that the table still counts: those to give to `Removed::Drop`. A month of which it has only
    /// what came again is none of them, because the record has that.
    pub months: Vec<u32>,
    /// The rows of these months. Beside them, a row of another month can count less: `active_authors` has weeks of two
    /// months, and `author_cohort` says what the authors of a month did before it.
    pub rows: u64,
    /// The tables that are made from this one, or in one step with it, and lose these months too when they are counted
    /// again, whoever starts that.
    pub tables: Vec<&'static str>,
    /// For a table whose rows have no month: the removed months, which no rebuild of it counts.
    pub uncounted: Vec<u32>,
    /// The tables that this one is made from and whose numbers it counts: with no month in its rows, what they hold now;
    /// else those that still hold every one of `months`, so nothing goes for good.
    pub made_from: Vec<&'static str>,
    /// `depends_on` of this table.
    pub depends_on: Option<&'static str>,
}

impl Report {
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

    /// The month of a row, as a partition value, and the condition on a row that counts an event of the months `{gone}`.
    /// `None`: the rows have no month, so they count what is in the record now.
    fn of_months(self) -> Option<(&'static str, String)> {
        let month = match self {
            Table::Day(step) => return step.of_months(),
            Table::Month(table) => table.month(),
            Table::Whole(table) => table.month()?,
        };
        Some((month, format!("{month} IN {{gone:Array(UInt32)}}")))
    }

    fn of_census(self) -> bool {
        matches!(self, Table::Day(step) if step.of_census())
    }

    /// The tables that one run writes with this one, itself included.
    fn step(self) -> Vec<&'static str> {
        match self {
            Table::Month(table) => table.step(),
            Table::Day(step) if ZAPS.contains(&step.table) => ZAPS.to_vec(),
            _ => vec![self.name()],
        }
    }

    /// The prune actions that remove a month whole from what the table counts.
    fn removals(self) -> &'static [&'static str] {
        match self {
            Table::Day(step) if step.by_month() && step.of_sightings() => FROM_SIGHTINGS,
            Table::Day(_) | Table::Whole(_) => FROM_EVENTS,
            Table::Month(table) => table.removals(),
        }
    }

    /// The months that a prune action removed whole from what the table counts.
    async fn gone(self, job: Job<'_>) -> Result<Vec<u32>, Error> {
        match self {
            Table::Day(step) if step.of_samples() => Ok(samples_gone(job).await?.0),
            _ => months_of(job, self.removals()).await,
        }
    }

    /// Whether a rebuild keeps the rows of a removed month. Another table counts what is in the record, or in the tables
    /// that it reads, now.
    fn keeps(self) -> bool {
        match self {
            Table::Day(step) => step.month.is_some() && (step.by_month() || step.lists().is_some()),
            Table::Month(_) => true,
            Table::Whole(_) => false,
        }
    }

    /// `Step::depends_on`, with the removed months `gone`.
    fn depends_on(self, gone: &[u32]) -> Option<&'static str> {
        match self {
            Table::Day(step) if !gone.is_empty() => step.depends_on(),
            _ => None,
        }
    }
}

fn find(name: &str) -> Result<Table, Error> {
    let table = tables()?.into_iter().find(|table| table.name() == name);
    table.ok_or_else(|| Error::NoTable {
        name: name.to_owned(),
    })
}

/// The tables that a rebuild can write.
pub fn names() -> Result<Vec<&'static str>, Error> {
    let of_counts = COUNTS.iter().map(|count| count.table);
    Ok(tables()?
        .into_iter()
        .map(Table::name)
        .chain(of_counts)
        .collect())
}

/// The tables that are made from others that a rebuild can write, each with those that it reads.
pub fn reads() -> Result<Vec<(&'static str, &'static [&'static str])>, Error> {
    let tables = tables()?.into_iter();
    let reads = tables.map(|table| (table.name(), table.after()));
    Ok(reads.filter(|(_, after)| !after.is_empty()).collect())
}

/// What a rebuild of the table `name` takes away when it drops every removed month that the table still counts. It takes
/// no lock, waits for no go-ahead and changes nothing.
pub async fn leaving(job: Job<'_>, name: &str) -> Result<Leaving, Error> {
    if let Some(count) = counts::of(name) {
        return counts::leaving(job, count).await;
    }
    let table = find(name)?;
    let gone = table.gone(job).await?;
    let (months, rows) = counted(job, table, &gone).await?;
    let mut leaving = Leaving {
        months,
        rows,
        depends_on: table.depends_on(&gone),
        ..Leaving::default()
    };
    if !leaving.months.is_empty() {
        leaving.tables = losing_with(table)?;
        if ZAPS.contains(&name) {
            // Without the invoices of these months a later receipt of one of them counts.
            leaving.depends_on = Some("the first receipt of its invoice");
        }
        for read in table.after().iter().filter(|_| !table.keeps()) {
            let (held, _) = counted(job, find(read)?, &gone).await?;
            if leaving.months.iter().all(|month| held.contains(month)) {
                leaving.made_from.push(read);
            }
        }
    } else if table.of_months().is_none() {
        leaving.uncounted = uncounted(job, name).await?;
        leaving.made_from = table.after().to_vec();
    }
    Ok(leaving)
}

/// The removed months that every rebuild of the table `name` stops to count, asked or not. The rows of a table with no
/// month are counted from the record as it is. A table with months that is made from another one loses those that the
/// other one lost, and the plan of that one named it (`Leaving::tables`).
pub async fn uncounted(job: Job<'_>, name: &str) -> Result<Vec<u32>, Error> {
    if counts::of(name).is_some() {
        return Ok(Vec::new());
    }
    let table = find(name)?;
    let gone = table.gone(job).await?;
    if gone.is_empty() || table.keeps() {
        return Ok(Vec::new());
    }
    if matches!(table, Table::Day(step) if step.by_month()) {
        return Ok(gone);
    }
    let (mut lost, _) = counted(job, table, &gone).await?;
    for read in table.after() {
        let (held, _) = counted(job, find(read)?, &gone).await?;
        lost.retain(|month| !held.contains(month));
    }
    Ok(lost)
}

/// What a row of the table `name` needs of the months that a prune removed, though its own month is in the record: every
/// rebuild counts such rows otherwise, or not at all. `None`: nothing, or no month was removed.
pub async fn depends_on(job: Job<'_>, name: &str) -> Result<Option<&'static str>, Error> {
    if counts::of(name).is_some() {
        return Ok(None);
    }
    let table = find(name)?;
    Ok(table.depends_on(&table.gone(job).await?))
}

/// The tables that lose a month when `table` loses it: those of its step, and those that are made from it, or from one of
/// them, and keep no removed month.
fn losing_with(table: Table) -> Result<Vec<&'static str>, Error> {
    let mut lose = table.step();
    lose.retain(|name| *name != table.name());
    for other in tables()? {
        let from = |read: &&str| *read == table.name() || lose.contains(read);
        if !other.keeps() && other.after().iter().any(from) {
            lose.push(other.name());
        }
    }
    Ok(lose)
}

/// The months of `gone` that `table` counts, and in how many rows. Those that it has not yet, because it waits for its
/// count, stand in their copies.
async fn counted(job: Job<'_>, table: Table, gone: &[u32]) -> Result<(Vec<u32>, u64), Error> {
    let (mut months, mut rows) = in_rows(job, table, gone).await?;
    let mut copies = statistics::copies(job.store, table.name()).await?;
    if matches!(table, Table::Day(step) if step.of_samples()) {
        let copied = copied_samples(job).await?;
        copies.retain(|copy| copied.contains(&copy.month));
    } else {
        copies.retain(|copy| gone.contains(&copy.month));
    }
    copies.retain(|copy| !months.contains(&copy.month));
    months.extend(copies.iter().map(|copy| copy.month));
    months.sort_unstable();
    rows += copies.iter().map(|copy| copy.rows).sum::<u64>();
    Ok((months, rows))
}

/// The months of `gone` that rows of `table` count, and how many rows do.
async fn in_rows(job: Job<'_>, table: Table, gone: &[u32]) -> Result<(Vec<u32>, u64), Error> {
    if matches!(table, Table::Day(step) if step.of_samples()) {
        return samples_gone(job).await;
    }
    let Some((month, counts)) = table.of_months().filter(|_| !gone.is_empty()) else {
        return Ok((Vec::new(), 0));
    };
    let name = table.name();
    // What came again counts in `readded` alone, and the record has it.
    const READDED: &str = "SELECT count() FROM system.columns \
                           WHERE database = currentDatabase() AND table = {table:String} AND name = 'readded'";
    let params = [("table", name.into())];
    let readded: Vec<u64> = run::read(job, READDED, &params, "readded_column").await?;
    let first = if readded == [0] { "" } else { "AND n != 0" };
    // Two rows of one key that are not merged yet are one row; `final` leaves out a table whose engine merges none.
    let sql = format!(
        "SELECT arraySort(groupUniqArrayIf(toUInt32({month}), {month} IN {{gone:Array(UInt32)}})), count() \
         FROM {name} WHERE {counts} {first} SETTINGS final = 1"
    );
    let found: Vec<(Vec<u32>, u64)> = run::read(
        job,
        &sql,
        &[("gone", gone.into())],
        &format!("{name}.counted"),
    )
    .await?;
    Ok(found.into_iter().next().unwrap_or_default())
}

/// The months that the prune actions `what` removed whole.
pub(super) async fn months_of(job: Job<'_>, what: &[&str]) -> Result<Vec<u32>, Error> {
    Ok(removed(job, what).await?.iter().map(|r| r.0).collect())
}

/// The `asked_at` months that a prune action removed from `samples`, as far as `id_checks` still counts them, and how many
/// rows do. What came again is none of these rows, because `samples` has it.
async fn samples_gone(job: Job<'_>) -> Result<(Vec<u32>, u64), Error> {
    const FILE: &str = "removed_samples";
    let lost: Vec<(u32, u64)> = run::read(job, sql::load(FILE)?, &[], FILE).await?;
    Ok((
        lost.iter().map(|l| l.0).collect(),
        lost.iter().map(|l| l.1).sum(),
    ))
}

/// The removed `asked_at` months whose rows `id_checks` takes from their copy.
async fn copied_samples(job: Job<'_>) -> Result<Vec<u32>, Error> {
    const FILE: &str = "copied_samples";
    run::read(job, sql::load(FILE)?, &[], FILE).await
}

fn lock_of(table: &str) -> String {
    format!("rebuild:{table}")
}

/// Writes the tables `names`, and those of one step with them, again from the record rows up to the last closed insert
/// day at `now`, within `limits`, and ends the waiting job rows `rebuild:<table>` of each. Tables that read the working
/// tables share one fill per month. `None`: another process rebuilds one of them, and nothing changed. It waits while a
/// day of the day job runs.
pub async fn run(
    job: Job<'_>,
    names: &[&str],
    removed: Removed<'_>,
    now: SystemTime,
    limits: impl Into<Limits>,
) -> Result<Option<Report>, Error> {
    told(job, names, removed, now, limits.into(), None).await
}

/// `run` for the one table `name`, as a person asks for it: the rows of the removed months `drop` go, and `tell` hears how
/// far it is. When the rows count canonical relays and changes of the relay map wait, it loads them first
/// (docs/spec/data.md#canonical, trigger 3): it holds the lock of the table by then, so the rebuild that the new map asks
/// for is this one, and `trigger` finds the other tables. Returns the rows of the table too.
pub async fn asked(
    job: Job<'_>,
    name: &str,
    drop: &[u32],
    now: SystemTime,
    k: u64,
    tell: Tell<'_>,
) -> Result<Option<(Ended, u64)>, Error> {
    if let Some(count) = counts::of(name) {
        bigbrotr_store::ops::unmigrated(job.store).await?;
        load_map(job, now, tell).await?;
        let session = Session::open(job).await?;
        let closed = last_closed(job.store, &session, now).await?;
        let closed = closed.ok_or(Error::NoClosedDay)?;
        return counts::asked(job, count, drop, closed, tell).await;
    }
    let ran = told(job, &[name], Removed::Drop(drop), now, k.into(), Some(tell)).await?;
    let Some(mut report) = ran else {
        return Ok(None);
    };
    // With another table of its step in the report too, the first failure is the cause of both.
    if let Some(failure) = report.failed.into_iter().next() {
        return Err(failure.error);
    }
    report.ended.retain(|ended| ended.table == name);
    tell(Said::Ended);
    // The table is in its place already, so its count waits for no go-ahead.
    let sql = format!("SELECT count() FROM {name} SETTINGS final = 1");
    let rows: Vec<u64> = run::read(job, &sql, &[], &format!("{name}.rows")).await?;
    Ok(report
        .ended
        .pop()
        .map(|ended| (ended, rows.into_iter().sum())))
}

/// The run of `run`, or with `asked` that of `asked`.
async fn told(
    job: Job<'_>,
    names: &[&str],
    removed: Removed<'_>,
    now: SystemTime,
    limits: Limits,
    asked: Option<Tell<'_>>,
) -> Result<Option<Report>, Error> {
    let tell = asked.unwrap_or(&|_| {});
    let mut wanted = tables()?;
    if let Some(name) = names
        .iter()
        .find(|&&name| !wanted.iter().any(|t| t.name() == name))
    {
        return Err(Error::NoTable {
            name: (*name).to_owned(),
        });
    }
    wanted.retain(|table| table.step().iter().any(|t| names.contains(t)));
    let session = Session::open(job).await?;
    for table in &wanted {
        if !session.try_lock(&lock_of(table.name())).await? {
            return Ok(None);
        }
    }
    if !session.try_lock(LOCK).await? {
        tell(Said::Waits);
        session.lock(LOCK).await?;
    }
    if asked.is_some() {
        bigbrotr_store::ops::unmigrated(job.store).await?;
    }
    let day = last_closed(job.store, &session, now).await?;
    if day.is_none() && wanted.iter().any(|table| !table.of_census()) {
        return Err(Error::NoClosedDay);
    }
    let census = census_days(job).await?.map(|days| days.1.into());
    if census.is_none() && wanted.iter().any(|table| table.of_census()) {
        return Err(Error::NoRound);
    }
    if asked.is_some() && wanted.iter().any(|table| table.relays()) {
        load_map(job, now, tell).await?;
    }
    let mut rows = BTreeMap::new();
    for table in &wanted {
        let taken = job::take(&session.pg, &lock_of(table.name()), clock::now()).await?;
        rows.insert(table.name(), taken);
    }
    let held = (wanted.iter())
        .flat_map(|table| table.after().iter().copied().chain([table.name()]))
        .collect();
    let report = Rebuild {
        job,
        session: &session,
        removed,
        held,
        rows: &rows,
        richer: richer_rows::read(&session.pg).await?,
        now,
        start: Instant::now(),
        last: insert_day(day.unwrap_or(0))?,
        census: census.unwrap_or(0),
        canon: loaded(job).await?,
        limits,
        tell,
    }
    .tables(&wanted)
    .await;
    if let Err(error) = &report {
        // One fill or one read of the whole run failed: the tables that did not end are not made.
        for table in &wanted {
            let row = derived::get(&session.pg, table.name()).await;
            let is_open = |row: Derived| row.state == State::Rebuilding;
            if row.is_ok_and(|row| row.is_some_and(is_open)) {
                failed::note(&session, table.name(), Piece::Rebuild, error).await;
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
    if let Some(day) = day {
        day::open_log(job, &session, now, day).await?;
    }
    // The end of the session frees the locks too, but some moments after the return.
    session.unlock(LOCK).await?;
    for table in &wanted {
        session.unlock(&lock_of(table.name())).await?;
    }
    Ok(Some(report))
}

/// Whether `trigger` finds work at `now`; it changes nothing.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    let asked = queued(&session).await?;
    let working = pass::TABLES.iter().any(|t| asked.contains(&lock_of(t)));
    let needed = needed(job, &session, &asked, now).await?;
    Ok(working || !needed.tables.is_empty() || !needed.moved.is_empty())
}

/// Rebuilds in one run every table that needs it at `now` (docs/spec/statistics.md#rebuild, "When a table is rebuilt"):
/// one with no `derived` row, one whose rebuild stopped, a `sum` table whose step stopped, one that lacks richer rows of
/// stored events, a table of lists after a prune of its kinds, and one with a queued job row `rebuild:<table>`. Before them
/// it brings each table whose rows count canonical relays by another relay map than the loaded one to that map, and
/// rebuilds those that need it for that (docs/spec/statistics.md#moved). `None`: no table needs it, no insert day is closed
/// (for a table of its days: no day has ended for the census), or another process rebuilds one of them.
pub async fn trigger(
    job: Job<'_>,
    now: SystemTime,
    limits: impl Into<Limits>,
) -> Result<Option<Report>, Error> {
    let limits = limits.into();
    let session = Session::open(job).await?;
    let pg = &session.pg;
    let asked = queued(&session).await?;
    // A broken part of a working table asks for nothing: each pass makes these tables new.
    for name in pass::TABLES.map(lock_of) {
        if asked.contains(&name) {
            let rows = job::take(pg, &name, clock::now()).await?;
            job::end(pg, &rows, true, clock::now()).await?;
        }
    }
    let mut needed = needed(job, &session, &asked, now).await?;
    let mut ended = Vec::new();
    if !needed.moved.is_empty() {
        let Some(done) = Box::pin(moved::run(job, &needed.moved, limits)).await? else {
            return Ok(None);
        };
        needed.tables.extend(done.left);
        ended = done.ended;
    }
    let mut report = Report {
        day: last_closed(job.store, &session, now).await?.unwrap_or(0),
        months: Vec::new(),
        ended: Vec::new(),
        failed: Vec::new(),
        beside: Vec::new(),
    };
    if !needed.tables.is_empty()
        && let Some(ran) = told(job, &needed.tables, Removed::Keep, now, limits, None).await?
    {
        report = ran;
    }
    report.ended.splice(0..0, ended);
    let did = !report.ended.is_empty() || !report.failed.is_empty();
    Ok(did.then_some(report))
}

/// The job rows `rebuild:<table>` that ask for a rebuild. A `running` row whose process is dead is as good as a queued
/// one, and that of a live one has its lock.
async fn queued(session: &Session) -> Result<Vec<String>, Error> {
    let tables = tables()?;
    let names = tables.iter().map(|t| t.name()).chain(pass::TABLES);
    let states = job::states(&session.pg, &names.map(lock_of).collect::<Vec<_>>()).await?;
    Ok(states
        .into_iter()
        .filter(|(_, state)| matches!(state, job::State::Queued | job::State::Running))
        .map(|(name, _)| name)
        .collect())
}

/// What `trigger` rebuilds.
#[derive(Default)]
struct Needed {
    tables: Vec<&'static str>,
    /// The other tables that count by another relay map than the loaded one.
    moved: Vec<&'static str>,
}

/// The tables that need a rebuild at `now`, with `asked` of `queued`. A table waits for its first closed insert day, one
/// of the days of the census for the first day that has ended for it, and `relay_census_day` for `relay_health_day` too.
async fn needed(
    job: Job<'_>,
    session: &Session,
    asked: &[String],
    now: SystemTime,
) -> Result<Needed, Error> {
    let mut needed = Needed::default();
    let closed = last_closed(job.store, session, now).await?.is_some();
    let census = census_days(job).await?.is_some();
    let health = derived::get(&session.pg, health::TABLE).await?;
    let health = health.is_some_and(|row| row.done_ins > 0);
    let ready = |table: &Table| match table {
        Table::Day(step) if step.reads_health() => census && health,
        _ if table.of_census() => census,
        _ => closed,
    };
    let canon = loaded(job).await?;
    let richer = richer_rows::read(&session.pg).await?;
    for table in tables()?.into_iter().filter(ready) {
        let name = table.name();
        let row = derived::get(&session.pg, name).await?;
        let stands = row.as_ref().is_some_and(|row| {
            row.state != State::Rebuilding && !(table.is_sum() && row.state == State::Failed)
        });
        let is_moved = table.relays() && row.is_some_and(|row| row.canon != canon);
        let lacks = match table {
            Table::Day(step) => {
                is_pruned(job, session, step).await?
                    || richer::is_due(session, &richer, step, now).await?
            }
            _ => false,
        };
        if !stands || lacks || asked.contains(&lock_of(name)) {
            needed.tables.push(name);
        } else if is_moved {
            needed.moved.push(name);
        }
    }
    Ok(needed)
}

/// Whether a prune action took lists of `step` since its last rebuild: until the next one a day would count by them.
pub(super) async fn is_pruned(
    job: Job<'_>,
    session: &Session,
    step: &'static Step,
) -> Result<bool, Error> {
    Ok(match last_prune(job, step).await? {
        Some(last) => last > pruned(session, step.table).await?,
        None => false,
    })
}

/// The last prune action that took events or sightings of the lists of `step`: a day writes only the authors with a new
/// version, so the versions that a prune took stay in the table until its rebuild (docs/spec/statistics.md#lists). A
/// table that keeps the lists of a removed month needs none after such a removal. `None`: it is no table of lists.
async fn last_prune(job: Job<'_>, step: &'static Step) -> Result<Option<u64>, Error> {
    const FILE: &str = "last_prune";
    let Some(kinds) = step.lists() else {
        return Ok(None);
    };
    let params = [
        ("kinds", kinds.into()),
        ("keeps", Table::Day(step).keeps().into()),
    ];
    let last: Vec<u64> = run::read(job, sql::load(FILE)?, &params, FILE).await?;
    Ok(Some(last.first().copied().unwrap_or(0)))
}

/// The `last_prune` at the last rebuild of `table`; 0: before every one.
async fn pruned(session: &Session, table: &str) -> Result<u64, Error> {
    let position = session.position(&pruned_of(table)).await?;
    Ok(position.and_then(|p| p.as_u64()).unwrap_or(0))
}

fn pruned_of(table: &str) -> String {
    format!("pruned:{table}")
}

/// The version of the relay map that the statements count by: the dictionary holds it beside the map, so it is the right
/// one also between a reload and the row that the reload writes after it (docs/spec/data.md#canonical). An empty map is
/// the identity, version 0.
pub(super) async fn loaded(job: Job<'_>) -> Result<i32, Error> {
    let sql = "SELECT toInt32(max(version)) FROM canon";
    let version = run::read(job, sql, &[], "loaded_map").await?;
    Ok(version.first().copied().unwrap_or(0))
}

/// Makes the changes of the relay map that wait its next version and loads it.
async fn load_map(job: Job<'_>, now: SystemTime, tell: Tell<'_>) -> Result<(), Error> {
    let store = job.store;
    let computed = canon::compute(&canon::registry(store).await?);
    let changes = canon::diff(&canon::loaded(store).await?, &computed);
    if changes.is_empty() {
        return Ok(());
    }
    // The load also gives the rows of a version that was written and never loaded. The new version undoes those that the
    // registry no longer has.
    const FILE: &str = "written_map";
    let written: Vec<(u32, u32)> = run::read(job, sql::load(FILE)?, &[], FILE).await?;
    let mut rows = canon::diff(&written.into_iter().collect(), &computed);
    rows.extend(&changes);
    rows.sort_unstable_by_key(|change| change.relay);
    rows.dedup_by_key(|change| change.relay);
    let version = canon::reload(store, &rows, "rebuild", unix_ms(now)).await?;
    tell(Said::MapLoaded {
        version,
        changes: u64::try_from(changes.len()).unwrap_or(u64::MAX),
    });
    Ok(())
}

/// The months, as partition values, that a prune action removed whole from `events`, `sightings` and `samples`.
#[derive(PartialEq)]
struct Gone {
    events: Vec<u32>,
    sightings: Vec<u32>,
    samples: Vec<u32>,
}

/// What the tables that a table is made from hold.
#[derive(Clone, Copy)]
struct Read {
    /// The last insert day that every one of them has: a table made from them holds no later one.
    done: Day,
    /// The oldest relay map that one of them counts by: a table made from it counts by no later one.
    canon: i32,
    /// `step::removals` from before the count.
    removals: i64,
}

/// A table that is filled month by month.
struct Filled {
    step: &'static Step,
    next: Next,
    /// What the tables that it is made from hold.
    read: Read,
    /// The removed months whose rows come from their copy in the record.
    copied: Vec<Copied>,
    /// The other removed months, which `Removed::Drop` named.
    dropped: Vec<u32>,
}

/// One run, under the job locks of its tables and of the working tables.
struct Rebuild<'a> {
    job: Job<'a>,
    session: &'a Session,
    removed: Removed<'a>,
    /// The tables that the run writes, and those that it reads: a part of its rows would have a day of a source that the
    /// other parts lack.
    held: Vec<&'static str>,
    /// The job rows that the run answers, by table.
    rows: &'a BTreeMap<&'static str, Vec<i64>>,
    /// The richer rows from before the first table: one that comes later is counted again.
    richer: Richer,
    /// The time at the `start` of the run.
    now: SystemTime,
    start: Instant,
    /// The last closed insert day; 0 when no table of the run needs one.
    last: u16,
    /// The last day that has ended for the census (`census_days`); 0 when no table of the run is of these days.
    census: i32,
    /// The version of the loaded relay map at the start. After a reload during the run the rows count by both maps, so the
    /// tables stay `rebuilding` and are due again.
    canon: i32,
    limits: Limits,
    tell: Tell<'a>,
}

impl Rebuild<'_> {
    async fn tables(&self, wanted: &[Table]) -> Result<Report, Error> {
        let mut report = Report {
            day: self.last.into(),
            months: Vec::new(),
            ended: Vec::new(),
            failed: Vec::new(),
            beside: Vec::new(),
        };
        let mut old = BTreeMap::new();
        for table in wanted {
            old.insert(table.name(), self.begin(table.name()).await?);
        }
        let together = |step: &Step| step.by_month() && !step.after_months();
        let (of_samples, by_month): (Vec<_>, Vec<_>) = wanted
            .iter()
            .filter_map(|table| match table {
                Table::Day(step) if together(step) => Some(*step),
                _ => None,
            })
            .partition(|step| step.of_samples());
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
                match self.by_step(step, &after, &old[step.table]).await {
                    Ok(ended) => report.ended.push(ended),
                    Err(error) => self.fail(&mut report, step.table, error).await,
                }
            }
        }
        for steps in [&by_month, &of_samples] {
            if !steps.is_empty() {
                self.by_month(steps, &old, &mut report).await?;
            }
        }
        // The monthly tables that read one set of events run together, one month at a time.
        let of_month: Vec<monthly::Table> = (wanted.iter())
            .filter_map(|table| match table {
                Table::Month(table) if table.relays() => Some(*table),
                _ => None,
            })
            .collect();
        let first_of_month = of_month.first().map(|table| table.name);
        // One walk of the months is enough for the tables that wait for others filled by months.
        let after_months: Vec<&'static Step> = (wanted.iter())
            .filter_map(|table| match table {
                Table::Day(step) if step.after_months() => Some(*step),
                _ => None,
            })
            .collect();
        let first_after = after_months.first().map(|step| step.table);
        for &table in wanted {
            let name = table.name();
            let before = table.after().iter().copied().chain(table.step());
            let failed = before.into_iter().find(|t| report.has_failed(t));
            let ran = match (table, failed) {
                (Table::Day(step), _) if together(step) || read_by_month(name) => continue,
                (Table::Month(table), _) if table.relays() => {
                    if first_of_month == Some(name) {
                        self.monthly(&of_month, &old, &mut report).await?;
                    }
                    continue;
                }
                (Table::Day(step), _) if step.after_months() => {
                    if first_after == Some(name) {
                        self.by_month(&after_months, &old, &mut report).await?;
                    }
                    continue;
                }
                (_, Some(failed)) => Err(not_built(failed)),
                (Table::Day(step), None) => {
                    self.days_beside(&mut report).await;
                    self.by_step(step, step.after, &old[name]).await
                }
                (Table::Month(table), None) => {
                    self.monthly(&[table], &old, &mut report).await?;
                    continue;
                }
                (Table::Whole(table), None) => {
                    self.days_beside(&mut report).await;
                    self.whole(table, &old[name]).await
                }
            };
            match ran {
                Ok(ended) => report.ended.push(ended),
                Err(error) => self.fail(&mut report, name, error).await,
            }
        }
        Ok(report)
    }

    /// Counts the days that have closed meanwhile for the tables that the run neither writes nor reads: it holds the lock
    /// of the day job to its end. Not while a removal goes on beside the run, which has the other lock of the day job. A
    /// failure there ends no rebuild, nor does the history guard: the day ends there, also in the rebuild of a person,
    /// for the removal that frees the space waits for its lock.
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
        let days = async {
            let mut report = day::days(job, self.session, now, self.limits, &self.held).await?;
            counts::run(job, self.session, &mut report).await?;
            Ok(report)
        };
        let days: Result<day::Report, Error> = Box::pin(days).await;
        let days = match days {
            Ok(days) => days.failed.into_iter().map(|f| f.error).collect(),
            Err(error) => vec![error],
        };
        let freed = self.session.unlock(day::JOB).await;
        let failed = (health.err().into_iter()).chain(days).chain(freed.err());
        report
            .beside
            .extend(failed.filter(|e| !matches!(e, Error::HistoryGuard)));
    }

    /// `table` is not made: it stays `rebuilding`, and its failure is written now, not at the end of the run.
    async fn fail(&self, report: &mut Report, table: &'static str, error: Error) {
        failed::note(self.session, table, Piece::Rebuild, &error).await;
        report.failed.push(Failure {
            table,
            day: report.day,
            error,
        });
    }

    /// Step 1: the table is `rebuilding`. Returns its checkpoint before that; a table with none holds no row.
    async fn begin(&self, table: &str) -> Result<Derived, Error> {
        let updated = clock::now();
        let old = derived::get(&self.session.pg, table).await?;
        let old = old.unwrap_or_else(|| Derived::first(table, State::Rebuilding, updated));
        let row = Derived {
            epoch: old.epoch + 1,
            state: State::Rebuilding,
            updated,
            ..old.clone()
        };
        self.session.checkpoint(self.job, &row).await?;
        Ok(old)
    }

    fn begins(&self, old: &Derived, day: Day, months: Option<usize>) {
        (self.tell)(Said::Begins {
            epoch: old.epoch + 1,
            day,
            months,
        });
    }

    /// What the tables of `steps` lost.
    async fn gone(&self, steps: &[&Step]) -> Result<Gone, Error> {
        let mut samples = Vec::new();
        if counts_samples(steps) {
            samples = copied_samples(self.job).await?;
        }
        Ok(Gone {
            events: months_of(self.job, FROM_EVENTS).await?,
            sightings: months_of(self.job, FROM_SIGHTINGS).await?,
            samples,
        })
    }

    /// Fills the tables of `steps` month by month, then puts each one in place. All of them count `samples`, or none.
    async fn by_month(
        &self,
        steps: &[&'static Step],
        old: &BTreeMap<&'static str, Derived>,
        report: &mut Report,
    ) -> Result<(), Error> {
        let (before, failed) = (report.months.clone(), report.failed.len());
        let months = self.months(steps).await?.len();
        for step in steps {
            // A table that is made from one that is not built fails in `fill`, and never begins.
            if let Ok(read) = self.read(step.after).await {
                self.begins(&old[step.table], read.done, Some(months));
            }
        }
        let filled = loop {
            let gone = self.gone(steps).await?;
            let filled = self.fill(steps, &gone, report).await?;
            // A prune action writes its row before it removes the first one, and a statement reads the partitions that it
            // opened to their end. So with no other month here, every month that was not copied was read whole.
            if self.gone(steps).await? == gone {
                break filled;
            }
            report.months.clone_from(&before);
            report.failed.truncate(failed);
            (self.tell)(Said::Again);
        };
        for table in filled {
            let name = table.step.table;
            if report.has_failed(name) {
                continue;
            }
            match self.put(table).await {
                Ok(ended) => report.ended.push(ended),
                Err(error) => self.fail(report, name, error).await,
            }
        }
        Ok(())
    }

    /// Steps 2, 4 and 5 for the tables of `steps`. A table whose statement fails is in the report, and the others go on.
    async fn fill(
        &self,
        steps: &[&'static Step],
        gone: &Gone,
        report: &mut Report,
    ) -> Result<Vec<Filled>, Error> {
        let mut filled = Vec::new();
        for &step in steps {
            let new = match step.after.iter().find(|t| report.has_failed(t)) {
                Some(failed) => Err(not_built(failed)),
                None => self.new_table(step, gone).await,
            };
            match new {
                Ok(table) => filled.push(table),
                Err(error) => self.fail(report, step.table, error).await,
            }
        }
        for month in self.months(steps).await? {
            self.days_beside(report).await;
            run::may_start(self.job).await?;
            let start = Instant::now();
            // A copy holds every insert day up to its last one: only the days after it are read.
            let mut from: BTreeMap<u16, Vec<&Filled>> = BTreeMap::new();
            for table in &filled {
                let copy = table.copied.iter().find(|copy| copy.month == month);
                let first = copy.map_or(0, |copy| copy.done + 1);
                if first <= insert_day(table.read.done)? {
                    from.entry(first).or_default().push(table);
                }
            }
            for (first, tables) in from {
                let days = (first, self.last);
                let working: Vec<&str> = tables.iter().flat_map(|t| t.step.pass).copied().collect();
                let seconds = monthly::seconds(month)?;
                let cells = if working.is_empty() {
                    Vec::new()
                } else {
                    let seconds = seconds.clone();
                    let wanted = Wanted {
                        tables: &working,
                        kinds: &kinds(&tables),
                        source: Source::RECORD,
                    };
                    let k = self.limits.k;
                    pass::fill(self.job, self.session, wanted, days, seconds, k).await?
                };
                for table in tables {
                    let name = table.step.table;
                    let rows = Rows {
                        days: (first, insert_day(table.read.done)?),
                        seconds: (*seconds.start(), *seconds.end()),
                        asked: (month, month),
                        without: &[],
                        limits: self.limits,
                        cells: &cells,
                        source: Source::RECORD,
                    };
                    if !report.has_failed(name)
                        && let Err(error) =
                            step::fill(self.job, self.session, table.step, rows).await
                    {
                        self.fail(report, name, error).await;
                    }
                }
            }
            let took = start.elapsed();
            // The tables that read a finished one take the months again after it, and a month of `asked_at` can be one of
            // `created_at` too.
            match report.months.iter_mut().find(|(done, _)| *done == month) {
                Some((_, sum)) => *sum += took,
                None => report.months.push((month, took)),
            }
            (self.tell)(Said::Month { month, took });
        }
        Ok(filled)
    }

    /// The partition values of the months that have rows in what the tables of `steps` count, and of those of which an
    /// audit alone speaks when one of them counts audits, the oldest first.
    async fn months(&self, steps: &[&Step]) -> Result<Vec<u32>, Error> {
        const AUDITED: &str = "audited_months";
        let sql = "SELECT DISTINCT toUInt32(partition_id) AS month FROM system.parts \
                   WHERE database = currentDatabase() AND table IN {of:Array(String)} AND active AND rows > 0";
        let of: &[&str] = if counts_samples(steps) {
            &["samples"]
        } else {
            &["events", "sightings"]
        };
        let mut months: Vec<u32> =
            run::read(self.job, sql, &[("of", of.into())], "record_months").await?;
        if steps.iter().any(|step| step.of_audits()) {
            // The sessions of a removed month stay. What they say up to the last day of its copy is in the copy, and `fill`
            // reads the days after it: the day job counts the audits of the day of the removal. A month with no copy is
            // counted by nobody.
            let gone = months_of(self.job, FROM_SIGHTINGS).await?;
            let mut copied = Vec::new();
            for step in steps.iter().filter(|step| step.of_audits()) {
                let copies = statistics::copies(self.job.store, step.table).await?;
                copied.extend(copies.iter().map(|copy| copy.month));
            }
            let audited: Vec<u32> = run::read(self.job, sql::load(AUDITED)?, &[], AUDITED).await?;
            months.extend(audited.iter().filter(|&month| {
                !gone.contains(month) || copied.contains(month) && !self.removed.drops(*month)
            }));
        }
        // The time from 2040 on has the partition 1.
        months.sort_unstable_by_key(|&month| (month == 1, month));
        months.dedup();
        Ok(months)
    }

    /// A new `<table>_next` with the rows of the removed months.
    async fn new_table(&self, step: &'static Step, gone: &Gone) -> Result<Filled, Error> {
        let name = step.table;
        let read = self.read(step.after).await?;
        let next = place::next(self.job.store, name).await?;
        if let Some(form) = step.part() {
            place::part(self.job.store, name, form).await?;
        }
        let mut filled = Filled {
            step,
            next,
            read,
            copied: Vec::new(),
            dropped: Vec::new(),
        };
        let gone = if step.of_samples() {
            &gone.samples
        } else if step.of_sightings() {
            &gone.sightings
        } else {
            &gone.events
        };
        let kept: Vec<u32>;
        (filled.dropped, kept) = (gone.iter()).partition(|&&month| self.removed.drops(month));
        if step.month.is_some() {
            let into = format!("{name}_next");
            filled.copied = self.back(name, &into, &kept).await?;
        }
        Ok(filled)
    }

    /// Puts the rows of the removed months `kept` of `table` into `into`, from their copies in the record. Returns the
    /// copies: a month that went while the table was not built has none.
    async fn back(&self, table: &str, into: &str, kept: &[u32]) -> Result<Vec<Copied>, Error> {
        let mut copies = statistics::copies(self.job.store, table).await?;
        copies.retain(|copy| kept.contains(&copy.month));
        if !copies.is_empty() {
            let back = statistics::back(self.job.store, table, into, &copies).await?;
            let kind = format!("{table}.copy");
            run::statement(self.job, self.session, &back, &[], &kind).await?;
        }
        Ok(copies)
    }

    /// Steps 6 and 7.
    async fn put(&self, filled: Filled) -> Result<Ended, Error> {
        let name = filled.step.table;
        let in_parts = filled.step.part().is_some();
        if in_parts {
            step::sum(self.job, self.session, filled.step, self.limits).await?;
        }
        let next = run::settled(self.job, self.session, filled.next).await?;
        self.session.prove().await?;
        if name == ZAPS[0] && !filled.dropped.is_empty() {
            self.forget(&filled.dropped).await?;
        }
        // Before the rows go: a run that stops here leaves them to the next one, which finds no copy of them.
        statistics::forget(self.job.store, name, &filled.dropped).await?;
        place::exchange(self.job.store, next, filled.read.done).await?;
        (self.tell)(Said::InPlace);
        if in_parts {
            place::drop_part(self.job.store, name).await?;
        }
        let mut lost = uncounted(self.job, name).await?;
        lost.extend(filled.dropped);
        let step = Table::Day(filled.step);
        self.end(step, filled.read, canon_removed(&filled.copied), lost)
            .await
    }

    /// Takes the months `dropped` out of the counts of zap receipts, before the invoices of these months go. Else a run
    /// that stops before it has made the counts again leaves them, and the next receipt of such an invoice counts beside
    /// them.
    async fn forget(&self, dropped: &[u32]) -> Result<(), Error> {
        let gone: Vec<String> = dropped.iter().map(u32::to_string).collect();
        for step in STEPS.iter().filter(|step| step.after.contains(&ZAPS[0])) {
            let Some(month) = step.month else { continue };
            let table = step.table;
            // The next rebuild takes a removed month from its copy.
            statistics::forget(self.job.store, table, dropped).await?;
            let sql = format!("DELETE FROM {table} WHERE {month} IN ({})", gone.join(", "));
            run::statement(
                self.job,
                self.session,
                &sql,
                &[],
                &format!("{table}.forget"),
            )
            .await?;
        }
        Ok(())
    }

    /// Makes the table of `step` whole by the step itself: from every row of the tables that it reads, or from every
    /// session. `after`: the tables whose last insert day it cannot pass.
    async fn by_step(
        &self,
        step: &'static Step,
        after: &[&str],
        old: &Derived,
    ) -> Result<Ended, Error> {
        let mut read = self.read(after).await?;
        if step.of_census() {
            let last = step::last_census_day(self.session, step, Some(self.census)).await?;
            read.done = last.ok_or_else(|| not_built(health::TABLE))?;
        }
        self.begins(old, read.done, None);
        let lost = uncounted(self.job, step.table).await?;
        let without = self.without().await?;
        let last_prune = last_prune(self.job, step).await?;
        read.removals = step::removals(self.job, step).await?;
        let rows = Rows {
            days: (0, insert_day(read.done)?),
            seconds: (0, u64::MAX),
            asked: (0, u32::MAX),
            without: &without,
            limits: self.limits,
            cells: &[],
            source: Source::RECORD,
        };
        let keeps = Table::Day(step).keeps();
        let next = loop {
            let next = place::next(self.job.store, step.table).await?;
            if !keeps {
                step::fill(self.job, self.session, step, rows).await?;
                break next;
            }
            let gone = months_of(self.job, FROM_EVENTS).await?;
            let kept = |month: &&u32| !self.removed.drops(**month);
            let kept: Vec<u32> = gone.iter().filter(kept).copied().collect();
            let into = format!("{}_next", step.table);
            self.back(step.table, &into, &kept).await?;
            step::fill(self.job, self.session, step, rows).await?;
            // As in `by_month`.
            if months_of(self.job, FROM_EVENTS).await? == gone {
                break next;
            }
            (self.tell)(Said::Again);
        };
        let next = run::settled(self.job, self.session, next).await?;
        self.session.prove().await?;
        if keeps {
            statistics::forget(self.job.store, step.table, &without).await?;
        }
        place::exchange(self.job.store, next, read.done).await?;
        (self.tell)(Said::InPlace);
        if let Some(prune) = last_prune {
            let name = pruned_of(step.table);
            self.session.set_position(&name, &prune.into()).await?;
        }
        self.end(Table::Day(step), read, None, lost).await
    }

    /// The removed months whose rows a table that is made from other ones leaves out.
    async fn without(&self) -> Result<Vec<u32>, Error> {
        let mut gone = months_of(self.job, FROM_EVENTS).await?;
        gone.retain(|&month| self.removed.drops(month));
        Ok(gone)
    }

    /// Runs every month of `tables` again, one month of all of them at a time, but the removed ones, which keep their
    /// rows or lose them after the last run. A table that fails is left out of the months after it.
    async fn monthly(
        &self,
        tables: &[monthly::Table],
        old: &BTreeMap<&str, Derived>,
        report: &mut Report,
    ) -> Result<(), Error> {
        let of_pass = tables.iter().any(|table| table.relays());
        if of_pass {
            // A run of maintain has one month in it.
            self.session.lock(monthly::LOCK).await?;
        }
        let mut left = Vec::new();
        for &table in tables {
            let before: Vec<&str> = (table.after().iter().copied())
                .filter(|name| !tables.iter().any(|table| table.name == *name))
                .collect();
            let read = match before.iter().find(|t| report.has_failed(t)) {
                Some(failed) => Err(not_built(failed)),
                None => self.read(&before).await,
            };
            match read {
                Ok(_) => left.push(table),
                Err(error) => self.fail(report, table.name, error).await,
            }
        }
        self.each_month(&mut left, old, report).await?;
        for table in left {
            match self.month_end(table).await {
                Ok(ended) => report.ended.push(ended),
                Err(error) => self.fail(report, table.name, error).await,
            }
        }
        if of_pass {
            self.session.unlock(monthly::LOCK).await?;
        }
        Ok(())
    }

    /// Runs the months of `tables`, and takes out of it each table that fails.
    async fn each_month(
        &self,
        tables: &mut Vec<monthly::Table>,
        old: &BTreeMap<&str, Derived>,
        report: &mut Report,
    ) -> Result<(), Error> {
        let Some(&first) = tables.first() else {
            return Ok(());
        };
        let mut months = BTreeSet::new();
        for &table in tables.iter() {
            months.extend(monthly::months(self.job, self.session, table).await?);
        }
        let gone = months_of(self.job, first.removals()).await?;
        let read = self.read(first.after()).await?;
        let count = months.iter().filter(|month| !gone.contains(month)).count();
        self.begins(&old[first.name], read.done, Some(count));
        for month in months {
            self.days_beside(report).await;
            run::may_start(self.job).await?;
            let start = Instant::now();
            let of_month: Vec<_> = (tables.iter().copied())
                .filter(|table| table.partition(month).is_some())
                .collect();
            let ran = monthly::run(self.job, self.session, &of_month, month, self.limits.k).await;
            let ran = match ran {
                Ok(ran) => ran,
                Err(error) => {
                    // The events of the month are not there for any table.
                    for table in tables.drain(..) {
                        self.not_ended(table.name).await;
                        if table.name != first.name {
                            self.fail(report, table.name, not_built(first.name)).await;
                        }
                    }
                    self.fail(report, first.name, error).await;
                    return Ok(());
                }
            };
            let is_new = |(_, run): &(_, monthly::Run)| matches!(run, monthly::Run::Done { .. });
            if ran.done.iter().any(is_new) {
                (self.tell)(Said::Month {
                    month,
                    took: start.elapsed(),
                });
            }
            for (name, error) in ran.failed {
                if report.has_failed(name) {
                    continue;
                }
                // Before its failure: a run that stops between the two leaves it for the next rebuild.
                self.not_ended(name).await;
                self.fail(report, name, error).await;
                // The other table of its step, and one that reads it, have no such month either.
                let (lost, others): (Vec<_>, Vec<_>) =
                    (tables.iter().copied()).partition(|table| {
                        table.step().contains(&name) || table.after().contains(&name)
                    });
                *tables = others;
                for table in lost {
                    self.not_ended(table.name).await;
                    if !report.has_failed(table.name) {
                        self.fail(report, table.name, not_built(name)).await;
                    }
                }
            }
        }
        for table in tables.iter() {
            for month in months_of(self.job, table.removals()).await? {
                let Some(partition) = table.partition(month) else {
                    continue;
                };
                let next = place::next(self.job.store, table.name).await?;
                if self.removed.drops(month) {
                    self.session.prove().await?;
                    statistics::forget(self.job.store, table.name, &[month]).await?;
                    (self.tell)(Said::InPlace);
                } else {
                    let into = format!("{}_next", table.name);
                    if self.back(table.name, &into, &[month]).await?.is_empty() {
                        continue;
                    }
                }
                let next = place::settle(self.job.store, next).await?;
                self.session.prove().await?;
                place::replace_partition(self.job.store, next, partition, self.last.into()).await?;
            }
        }
        Ok(())
    }

    /// The checkpoint of a monthly table after its months.
    async fn month_end(&self, table: monthly::Table) -> Result<Ended, Error> {
        let read = self.read(table.after()).await?;
        let gone = months_of(self.job, table.removals()).await?;
        let kept = kept_canon(self.job, table.name, &gone).await?;
        self.end(Table::Month(table), read, kept, Vec::new()).await
    }

    /// Runs `table` again.
    async fn whole(&self, table: whole::Table, old: &Derived) -> Result<Ended, Error> {
        let mut read = self.read(table.reads).await?;
        self.begins(old, read.done, None);
        let lost = uncounted(self.job, table.name).await?;
        let without = self.without().await?;
        match whole::run(self.job, self.session, table, &without, self.limits.k).await {
            Ok(Some(done)) => {
                (self.tell)(Said::InPlace);
                read.done = done;
                self.end(Table::Whole(table), read, None, lost).await
            }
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

    /// What the tables `after` hold. One with the day 0: its first rebuild did not end.
    async fn read(&self, after: &[&str]) -> Result<Read, Error> {
        let mut read = Read {
            done: self.last.into(),
            canon: self.canon,
            removals: 0,
        };
        for &table in after {
            let row = derived::get(&self.session.pg, table).await?;
            let row = row.filter(|row| row.done_ins > 0);
            let row = row.ok_or_else(|| not_built(table))?;
            read.done = read.done.min(row.done_ins);
            if find(table)?.relays() {
                read.canon = read.canon.min(row.canon);
            }
        }
        Ok(read)
    }

    /// Step 7. `lost`: `uncounted` of the table, and what it dropped. One that is made from another table gives it before its
    /// new rows are in place, because they no longer have these months.
    async fn end(
        &self,
        table: Table,
        read: Read,
        canon_removed: Option<i32>,
        lost: Vec<u32>,
    ) -> Result<Ended, Error> {
        let name = table.name();
        if table.relays() && loaded(self.job).await? != self.canon {
            return Err(Error::MapMoved {
                table: name.to_owned(),
            });
        }
        if let Table::Day(step) = table
            && step.rests_on_sources()
        {
            step::keep_sources(self.session, step, read.removals).await?;
        }
        // Before the table: a run that stops between the two leaves it `rebuilding`, so it is made again.
        if let Table::Day(step) = table {
            richer::keep(self.session, &self.richer, step, self.now).await?;
        }
        let mut epoch = 0;
        // The job row ends with the table and not with the run: one that still runs asks for its table again.
        let rows = self.rows.get(name).map_or(&[][..], Vec::as_slice);
        failed::settle_all(self.session, name).await?;
        if let Table::Day(step) = table
            && step.leaves_out()
        {
            coverage::settle(self.session, name).await?;
        }
        self.session
            .change_with(self.job, name, rows, |row| {
                row.done_ins = read.done;
                row.canon = read.canon;
                row.canon_removed = canon_removed;
                row.moved_months.clear();
                row.state = State::Ok;
                epoch = row.epoch;
            })
            .await?;
        let mut not_counted = lost;
        if table.of_months().is_some() {
            let gone = table.gone(self.job).await?.into_iter();
            not_counted.extend(gone.filter(|&month| self.removed.drops(month)));
        }
        not_counted.sort_unstable();
        not_counted.dedup();
        Ok(Ended {
            table: name,
            epoch,
            day: read.done,
            not_counted,
        })
    }
}

/// The oldest map version of the rows of `copies`; `None` with no row.
fn canon_removed(copies: &[Copied]) -> Option<i32> {
    let of_rows = copies.iter().filter(|copy| copy.rows > 0);
    (of_rows.map(|copy| copy.canon).min()).and_then(|canon| i32::try_from(canon).ok())
}

/// The oldest map version of the rows that `table` keeps of the removed months `gone`.
pub(super) async fn kept_canon(
    job: Job<'_>,
    table: &str,
    gone: &[u32],
) -> Result<Option<i32>, Error> {
    let mut copies = statistics::copies(job.store, table).await?;
    copies.retain(|copy| gone.contains(&copy.month));
    Ok(canon_removed(&copies))
}

/// Whether the months of `steps` are those of `samples`.
fn counts_samples(steps: &[&Step]) -> bool {
    steps.iter().any(|step| step.of_samples())
}

/// The kinds of the events that the tables of one fill read in the working tables; none: every kind.
fn kinds(tables: &[&Filled]) -> Vec<u16> {
    let of_pass = || tables.iter().filter(|table| !table.step.pass.is_empty());
    if of_pass().any(|table| table.step.kinds().is_empty()) {
        return Vec::new();
    }
    let kinds: BTreeSet<u16> = of_pass().flat_map(|t| t.step.kinds()).copied().collect();
    kinds.into_iter().collect()
}

fn not_built(table: &str) -> Error {
    Error::NotBuilt {
        table: table.to_owned(),
    }
}

fn insert_day(day: Day) -> Result<u16, Error> {
    u16::try_from(day).map_err(|_| Error::NoInsertDay { day })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_store::migrations::STATISTICS;
    use bigbrotr_store::ops::prune::statistics::{By, Of, TABLES};

    use super::{FROM_SIGHTINGS, Table, tables};

    // Property: a removal copies the rows of exactly those tables whose months a rebuild takes from the copies, by the same
    // month of a row, for the same removals and after the days of the same job. Source of truth: the steps and the monthly
    // tables.
    #[test]
    fn a_removal_copies_each_table_that_keeps_its_months() {
        let mut keep: Vec<_> = (tables().unwrap().into_iter())
            .filter(|table| table.keeps())
            .map(|table| {
                let of = match table {
                    Table::Day(step) if step.of_samples() => "samples",
                    _ if table.removals() == FROM_SIGHTINGS => "sightings",
                    _ => "events",
                };
                let is_monthly = !matches!(table, Table::Day(_));
                (table.name(), table.of_months().unwrap().0, of, is_monthly)
            })
            .collect();
        let mut copied: Vec<_> = (TABLES.iter())
            .filter(|table| table.by != By::Named)
            .map(|table| {
                let of = match table.of {
                    Of::Events => "events",
                    Of::Sightings => "sightings",
                    Of::Samples => "samples",
                };
                (table.table, table.month, of, table.by == By::Month)
            })
            .collect();
        keep.sort_unstable();
        copied.sort_unstable();
        assert_eq!(copied, keep);
    }

    // Property: the file of the statistics makes each table that a rebuild writes. Source of truth: the steps, the monthly
    // tables and those of the month end.
    #[test]
    fn the_file_makes_each_table_of_a_rebuild() {
        for table in tables().unwrap() {
            let head = format!("CREATE TABLE IF NOT EXISTS {} (", table.name());
            assert_eq!(STATISTICS.matches(&head).count(), 1, "{head}");
        }
    }
}
