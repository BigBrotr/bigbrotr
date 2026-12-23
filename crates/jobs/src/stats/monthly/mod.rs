//! The monthly runner (docs/spec/statistics.md#monthly): a table that needs every relay of each event of a month, or
//! every event of each author, is computed one month at a time, after the month ends and again when enough of it is new,
//! and each run replaces the month whole (#month-replace). A month whose source was removed keeps the rows that it has
//! (#month-kept). `whole` has the tables that need every month of each author.

mod author_volume;
pub mod whole;

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::ops::prune::Month;
use bigbrotr_store::pg::rows::derived::{self, State};
use clickhouse::Row;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::stats::run::place::{self, Next, Target};
use crate::stats::run::{
    self, FROM_EVENTS, FROM_SIGHTINGS, Job, Session, Sliced, count, removed, sliced, slices,
};
use crate::stats::sql;

/// A month runs again at the earliest this many days after its last run (start value).
const AGAIN_DAYS: Day = 30;
/// And only with this many new pairs, or events, for each 100 that it had at its last run (start value).
const AGAIN_PERCENT: u128 = 1;

/// The monthly tables.
pub fn tables() -> Result<[Table; 1], Error> {
    const VOLUME: &str = "author_volume_month";
    Ok([Table {
        name: VOLUME,
        sql: sql::load(VOLUME)?,
        input: Input::Events,
    }])
}

/// One monthly table: a `MergeTree` with `PARTITION BY month`.
#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub name: &'static str,
    /// The statement of the month `{m}`: every row that it writes has that month, and `as_of` = `{d}`.
    pub sql: &'static str,
    pub input: Input,
}

/// What the rows of a month are counted from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The (event, relay) pairs. The statement is the `INSERT INTO <name>_slice … SELECT` of one slice (`Sliced::sql`),
    /// which reads only record rows with `ins <= {d}`: the rows of one key from two slices stay apart, and the read sums
    /// them. `month` is the partition value of `created_at`.
    Pairs,
    /// The events of each author, so the table is kept with provenance `off` too. The statement is the `INSERT INTO
    /// <name>_next … SELECT` over the working table that `author_volume` fills. `month` is the first day of the month, and
    /// the time before 2020 and that from 2040 are no month.
    Events,
}

impl Input {
    /// The table of the day job that says how much a month got, and up to which insert day.
    fn grows_in(self) -> &'static str {
        match self {
            Input::Pairs => "relay_day",
            Input::Events => "kind_day",
        }
    }

    /// The file that reads it (`Growth`).
    fn growth(self) -> &'static str {
        match self {
            Input::Pairs => "month_pairs",
            Input::Events => "month_events",
        }
    }

    /// The prune actions that remove a month whole from what a run reads.
    fn removals(self) -> &'static [&'static str] {
        match self {
            Input::Pairs => FROM_SIGHTINGS,
            Input::Events => FROM_EVENTS,
        }
    }

    /// The id of the partition of `month` (`place::replace_partition`).
    fn partition(self, month: u32) -> u32 {
        match self {
            Input::Pairs => month,
            Input::Events => month * 100 + 1,
        }
    }
}

/// What a run did with its month.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// The rows of the month are those of this run, up to this insert day.
    Done { as_of: Day },
    /// The month keeps its rows: the prune action with this id removed its source.
    Kept { prune: u64 },
}

/// The last run of each month: its `as_of`, the checkpoint of the job row `monthly:<table>`. A month that wrote no row
/// is in it too.
type Runs = BTreeMap<u32, u16>;

/// `Growth::names` of each month at its last run, the checkpoint of the job row `names:<table>`.
type Names = BTreeMap<u32, u64>;

/// One month of `Input::growth`.
#[derive(Row, Deserialize)]
struct Growth {
    month: u32,
    /// The pairs, or the events, up to the last insert day.
    now: u64,
    /// Those that it had at its last run; 0 with no run.
    at_run: u64,
    /// A number over the NIP and the family of each kind that the month had at its last run; 0 where the rows of a table
    /// name none.
    names: u64,
}

/// The months of `table` that are due, the oldest run first and before it the months that never ran: a month that has
/// ended runs, and runs again 30 days after its last run when it got 1% more pairs or events since, and at once when a
/// release moved one of its kinds to another NIP or family. A month that is kept is never due, nor is any while the table
/// is rebuilt or has no `derived` row, which a rebuild makes.
pub async fn due(job: Job<'_>, session: &Session, table: Table) -> Result<Vec<u32>, Error> {
    let Some(row) = derived::get(&session.pg, table.name).await? else {
        return Ok(Vec::new());
    };
    let Some(day) = as_of(session, table).await? else {
        return Ok(Vec::new());
    };
    if row.state == State::Rebuilding {
        return Ok(Vec::new());
    }
    let runs = last_runs(session, table).await?;
    let names: Names = position(session, &names_of(table)).await?;
    let mut due = Vec::new();
    for got in growth(job, table, &runs, day).await? {
        let month = got.month;
        let kept = i32::try_from(month).is_ok_and(|m| row.kept_months.contains(&m));
        if kept || !ended(month, day)? {
            continue;
        }
        let last = runs.get(&month).copied();
        let moved = names.get(&month).copied().unwrap_or(0) != got.names;
        if last.is_none_or(|last| moved || again(day - Day::from(last), got.now, got.at_run)) {
            due.push((last, month));
        }
    }
    due.sort_unstable();
    Ok(due.into_iter().map(|(_, month)| month).collect())
}

/// Computes `month` of `table` from the record rows up to the last insert day that `Input::grows_in` holds, one part of
/// at most `k` events at a time, and puts it in place of the month before. `None`: a rebuild or another run holds the
/// table, and nothing changed.
pub async fn run(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    k: u64,
) -> Result<Option<Run>, Error> {
    let lock = format!("rebuild:{}", table.name);
    if !session.try_lock(&lock).await? {
        return Ok(None);
    }
    let ran = locked(job, session, table, month, k).await;
    if ran.is_err() {
        // With an engine or the session gone this write fails too, and the first error says what happened.
        let _ = session
            .change(job, table.name, |row| row.state = State::Failed)
            .await;
    }
    session.unlock(&lock).await?;
    ran.map(Some)
}

/// Every month of `table` that has ended, the oldest first: the rebuild of a monthly table
/// (docs/spec/statistics.md#rebuild). A month that ran before and has nothing any more becomes empty. The caller holds
/// the lock of the rebuild on `session`.
pub async fn all(
    job: Job<'_>,
    session: &Session,
    table: Table,
    k: u64,
) -> Result<Vec<(u32, Run)>, Error> {
    let Some(day) = as_of(session, table).await? else {
        return Ok(Vec::new());
    };
    let runs = last_runs(session, table).await?;
    let growth = growth(job, table, &runs, day).await?;
    let mut months: Vec<u32> = growth.iter().map(|got| got.month).collect();
    months.extend(runs.keys());
    months.sort_unstable();
    months.dedup();
    let mut done = Vec::new();
    for month in months {
        if ended(month, day)?
            && let Some(ran) = run(job, session, table, month, k).await?
        {
            done.push((month, ran));
        }
    }
    Ok(done)
}

async fn locked(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    k: u64,
) -> Result<Run, Error> {
    if let Some(prune) = source_removed(job, table, month).await? {
        return keep(job, session, table, month, prune).await;
    }
    let day = as_of(session, table)
        .await?
        .ok_or_else(|| Error::NoCheckpoint {
            table: table.input.grows_in().to_owned(),
        })?;
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    let next = place::next(job.store, table.name).await?;
    let mut names = 0;
    match table.input {
        Input::Pairs => in_slices(job, session, table, &next, (month, d), k).await?,
        Input::Events => {
            // Read before the kinds of the statement: a release that moves one between the two makes the month due.
            let growth = growth(job, table, &Runs::from([(month, d)]), day).await?;
            names = growth
                .iter()
                .find(|got| got.month == month)
                .map_or(0, |got| got.names);
            author_volume::fill(job, session, table, (month, d), k).await?;
        }
    }
    // A prune writes its row before it removes the first one. So with no row here, no statement missed a removed row.
    if let Some(prune) = source_removed(job, table, month).await? {
        return keep(job, session, table, month, prune).await;
    }
    // The rows go in place only while the lock is held: a rebuild could fill the same `<table>_next`.
    session.prove().await?;
    place::replace_partition(job.store, next, table.input.partition(month)).await?;
    session
        .change(job, table.name, |row| {
            row.done_ins = row.done_ins.max(day);
            // A rebuild ends its state itself, after its last month.
            if row.state == State::Failed {
                row.state = State::Ok;
            }
        })
        .await?;
    if table.input == Input::Events {
        put(session, &names_of(table), month, names).await?;
    }
    put(session, &runs_of(table), month, d).await?;
    Ok(Run::Done { as_of: day })
}

/// Fills `next` with the month, one slice of `created_at` of at most `k` events at a time.
async fn in_slices(
    job: Job<'_>,
    session: &Session,
    table: Table,
    next: &Next,
    (month, d): (u32, u16),
    k: u64,
) -> Result<(), Error> {
    let fill = Sliced {
        target: Target::Next(next),
        sql: table.sql,
        params: &[("m", month.into()), ("d", d.into())],
        tables: &["events"],
        days: (0, d),
    };
    let counts = count(job, fill.tables, fill.days, seconds(month)?, k).await?;
    for slice in slices(&counts, k) {
        sliced(job, session, fill, slice).await?;
    }
    Ok(())
}

/// Leaves the rows of `month` as they are and names it in `kept_months`.
async fn keep(
    job: Job<'_>,
    session: &Session,
    table: Table,
    month: u32,
    prune: u64,
) -> Result<Run, Error> {
    let kept = i32::try_from(month).map_err(|_| Error::NoMonth { month })?;
    session
        .change(job, table.name, |row| {
            if !row.kept_months.contains(&kept) {
                row.kept_months.push(kept);
                row.kept_months.sort_unstable();
            }
        })
        .await?;
    Ok(Run::Kept { prune })
}

/// The last insert day of a run: the last one that `Input::grows_in` holds. A run compares what a month has with what it
/// had at its last run in that table, so both read the same days. `None`: that table is not built yet.
async fn as_of(session: &Session, table: Table) -> Result<Option<Day>, Error> {
    let row = derived::get(&session.pg, table.input.grows_in()).await?;
    Ok(row.map(|row| row.done_ins))
}

fn runs_of(table: Table) -> String {
    format!("monthly:{}", table.name)
}

fn names_of(table: Table) -> String {
    format!("names:{}", table.name)
}

async fn last_runs(session: &Session, table: Table) -> Result<Runs, Error> {
    position(session, &runs_of(table)).await
}

/// The position of the job `name`, by month; none yet: no month.
async fn position<T: DeserializeOwned>(
    session: &Session,
    name: &str,
) -> Result<BTreeMap<u32, T>, Error> {
    match session.position(name).await? {
        Some(months) => serde_json::from_value(months).map_err(Error::Json),
        None => Ok(BTreeMap::new()),
    }
}

/// Sets `month` in the position of the job `name` to `value`.
async fn put<T: DeserializeOwned + Serialize>(
    session: &Session,
    name: &str,
    month: u32,
    value: T,
) -> Result<(), Error> {
    let mut months: BTreeMap<u32, T> = position(session, name).await?;
    months.insert(month, value);
    let months = serde_json::to_value(&months).map_err(Error::Json)?;
    session.set_position(name, &months).await
}

/// What each month got up to `day`, and up to its last run.
async fn growth(job: Job<'_>, table: Table, runs: &Runs, day: Day) -> Result<Vec<Growth>, Error> {
    let file = table.input.growth();
    let months: Vec<u32> = runs.keys().copied().collect();
    let days: Vec<u16> = runs.values().copied().collect();
    let params = [
        ("d", day.into()),
        ("months", months.into()),
        ("runs", days.into()),
    ];
    run::rows(job, sql::load(file)?, &params, file).await
}

/// The first prune action that removed `month` whole from a table that a run of `table` reads. A `running` one counts: it
/// removes rows already.
async fn source_removed(job: Job<'_>, table: Table, month: u32) -> Result<Option<u64>, Error> {
    let removed = removed(job, table.input.removals()).await?;
    Ok(removed
        .iter()
        .find(|(m, _)| *m == month)
        .map(|&(_, prune)| prune))
}

/// Whether a month runs again `days` after its last run, with `now` pairs or events and `at_run` then.
fn again(days: Day, now: u64, at_run: u64) -> bool {
    let new = u128::from(now.saturating_sub(at_run));
    days >= AGAIN_DAYS && new > 0 && new * 100 >= u128::from(at_run) * AGAIN_PERCENT
}

/// Whether `month` ended before the insert day `day` began. The months from 2040 are one partition with no end.
fn ended(month: u32, day: Day) -> Result<bool, Error> {
    let day = u64::try_from(day).unwrap_or(0);
    Ok(*seconds(month)?.end() < day.saturating_mul(86_400))
}

/// The seconds of `created_at` in the partition `month`: `YYYYMM`, 0 for the time before 2020 and 1 for that from 2040
/// (docs/spec/data.md#conventions).
fn seconds(month: u32) -> Result<RangeInclusive<u64>, Error> {
    let start = |year: u32, m: u32| {
        Month::parse(&format!("{year:04}-{m:02}"))
            .map(Month::start_s)
            .map_err(|_| Error::NoMonth { month })
    };
    let (year, m) = (month / 100, month % 100);
    Ok(match month {
        0 => 0..=start(2020, 1)? - 1,
        1 => start(2040, 1)?..=u64::MAX,
        _ if m == 12 => start(year, 12)?..=start(year + 1, 1)? - 1,
        _ => start(year, m)?..=start(year, m + 1)? - 1,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{again, ended, seconds};

    // Property: a month holds each of its seconds and no other, over a year end and a leap February; the two overflow
    // months meet the months beside them and hold the first and the last `created_at`; a number that is no month is an
    // error. It has ended on the first day after it, never on its last one, and the months from 2040 never. Source of
    // truth: the Unix times of `date -u`, and docs/spec/data.md#conventions.
    #[test]
    fn seconds_of_a_month() {
        assert_eq!(seconds(0).unwrap(), 0..=1_577_836_799);
        assert_eq!(seconds(202_001).unwrap(), 1_577_836_800..=1_580_515_199);
        assert_eq!(seconds(202_402).unwrap(), 1_706_745_600..=1_709_251_199);
        assert_eq!(seconds(202_612).unwrap(), 1_796_083_200..=1_798_761_599);
        assert_eq!(seconds(203_912).unwrap(), 2_206_310_400..=2_208_988_799);
        assert_eq!(seconds(1).unwrap(), 2_208_988_800..=u64::MAX);
        for no_month in [2, 202_600, 202_613, 9_999_912] {
            assert!(seconds(no_month).is_err(), "{no_month}");
        }
        // 2026-12-31 and 2027-01-01.
        assert!(!ended(202_612, 20_818).unwrap());
        assert!(ended(202_612, 20_819).unwrap());
        assert!(ended(0, 20_819).unwrap());
        assert!(!ended(1, 65_535).unwrap());
    }

    // Property: a month runs again at 30 days and 1% more pairs, both at their limit, and not below one of them; with
    // no pair at its last run the first pair is enough, and with no new pair it never runs. Source of truth:
    // docs/spec/statistics.md#monthly-hold.
    #[test]
    fn again_at_both_limits() {
        assert!(again(30, 1_010, 1_000));
        assert!(!again(29, 1_010, 1_000));
        assert!(!again(30, 1_009, 1_000));
        assert!(again(400, 1, 0));
        assert!(!again(400, 0, 0));
        assert!(!again(400, 990, 1_000));
        assert!(again(30, u64::MAX, u64::MAX / 2));
    }
}
