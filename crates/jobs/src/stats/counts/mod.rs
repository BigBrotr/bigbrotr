//! The counts: the numbers that the statistics show. One act makes them all. It reads each event whose relays changed
//! once, with its relays before and now (`counts_touched.sql`, `counts_changed.sql`), and every result takes the old
//! part of the event away and adds the new one. A night does that for one insert day, and takes out what a removal took
//! meanwhile. Once a week it does it for a whole month with nothing before, after it took away all that the results say of
//! that month: what is then not zero was wrong, and is mended.
//!
//! The rows of a count have a number of their own, and count from the moment when `counted` names it. So a count that
//! stops at any place leaves rows that nobody reads, and the next run starts it again under another number.
//!
//! A new result is a table in `0001_record.sql`, a file of its name in `sql/` and a line in `RESULTS`.

#[cfg(test)]
mod tests;

use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::time::Partition;
use bigbrotr_store::ops::doctor;
use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use super::day::last_closed;
use super::run::{Job, Session, read, removed, statement};
use super::sql;
use crate::Error;

/// Each result with its sums: every other column is its key.
pub const RESULTS: &[(&str, &[&str])] = &[("copies_per_event", &["events"])];

const LOCK: &str = "counts";
/// `touched` last: `forget_stopped` finds a count by its rows.
const WORKING: [&str; 2] = ["changed", "touched"];
/// What removes a month whole, or the copies of it: its numbers stay as they are, for nobody can count them again.
const CLOSES: &[&str] = &["months", "keep", "provenance"];
/// Every so many days a month is counted from nothing.
const MONTH_EVERY: u16 = 7;
/// The rows of `touched` that one slice takes at most: about 1 GB of memory.
const SLICE: u64 = 2_000_000;
const HOUR: u64 = 3_600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// What changed on this insert day.
    Night(u16),
    /// This month of `created_at`, a partition value, from nothing.
    Month(u32),
}

/// What a count did.
#[derive(Debug)]
pub struct Done {
    pub count: Count,
    /// Of a month: each result with the number of its rows that were wrong, and are mended now.
    pub wrong: Vec<(&'static str, u64)>,
}

/// The newest row of `counted`, and what is known of the ones before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Row, Deserialize)]
struct Last {
    number: u32,
    day: u16,
    map: u32,
    removal: u64,
    first_day: u16,
    /// Of the last month that was counted from nothing.
    month_day: Option<u16>,
    month: Option<u32>,
}

/// What the next count starts from.
#[derive(Clone, Debug, Default)]
struct Standing {
    /// `None`: nothing is counted yet.
    last: Option<Last>,
    /// The first insert day of the record.
    first: Option<u16>,
    /// The last closed insert day.
    closed: Option<u16>,
    /// The last removal; `None`: one is at work, and a read could find half of it.
    removal: Option<u64>,
    /// The months that the results hold and that can be counted again, in order.
    months: Vec<u32>,
    closed_months: Vec<u32>,
}

/// The count that is due: the next closed day, one at a time, because what was true on a day is not what is true some
/// days later. With none, and a week after the last month, the month after that one; not while a removal waits for the
/// next night, which would take its copies out of the month a second time.
fn due_count(s: &Standing) -> Option<Count> {
    let (closed, removal) = (s.closed?, s.removal?);
    let next = match s.last {
        Some(last) => last.day + 1,
        None => s.first?,
    };
    if next <= closed {
        return Some(Count::Night(next));
    }
    let last = s.last?;
    let since = last.month_day.unwrap_or(last.first_day);
    if last.day < since + MONTH_EVERY || last.removal != removal {
        return None;
    }
    let after = s.months.iter().find(|m| Some(**m) > last.month);
    after.or(s.months.first()).copied().map(Count::Month)
}

/// A part of the touched events: those of a time, and of them one of `parts` equal parts by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slice {
    a: u64,
    b: u64,
    part: u64,
    parts: u64,
}

/// The slices of `hours`, each hour with its rows, in order: as many hours as have `most` rows together, and an hour that
/// has more in parts.
fn slices(hours: &[(u64, u64)], most: u64) -> Vec<Slice> {
    let mut slices: Vec<Slice> = Vec::new();
    let mut room = 0;
    for &(a, n) in hours {
        let b = a.saturating_add(HOUR - 1);
        match slices.last_mut() {
            Some(last) if n <= room => {
                last.b = b;
                room -= n;
            }
            _ => {
                let parts = n.div_ceil(most).max(1);
                slices.extend((0..parts).map(|part| Slice { a, b, part, parts }));
                room = if parts == 1 { most - n } else { 0 };
            }
        }
    }
    slices
}

/// Whether `run` has work at `now`.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    Ok(due_count(&standing(job, &session, now).await?).is_some())
}

/// Makes the count that is due at `now`, in slices of at most `most` rows. `None`: there is none, another process counts,
/// or a removal went between, and the next run begins again.
pub async fn run(job: Job<'_>, now: SystemTime, most: u64) -> Result<Option<Done>, Error> {
    let session = Session::open(job).await?;
    if !session.try_lock(LOCK).await? {
        return Ok(None);
    }
    let standing = standing(job, &session, now).await?;
    let done = match due_count(&standing) {
        Some(count) => one(job, &session, &standing, count, now, most.min(SLICE)).await?,
        None => None,
    };
    session.unlock(LOCK).await?;
    Ok(done)
}

async fn standing(job: Job<'_>, session: &Session, now: SystemTime) -> Result<Standing, Error> {
    const LAST: &str = "counts_last";
    let last: Option<Last> = read(job, sql::load(LAST)?, &[], LAST).await?.pop();
    let first = match last {
        Some(_) => None,
        None => {
            let sql = "SELECT minOrNull(insert_day) FROM copy_changes";
            read::<Option<u16>>(job, sql, &[], "counts_first")
                .await?
                .pop()
                .flatten()
        }
    };
    let closed_months: Vec<u32> = removed(job, CLOSES)
        .await?
        .into_iter()
        .map(|(m, _)| m)
        .collect();
    let sql = "SELECT DISTINCT month FROM copies_per_event WHERE month NOT IN {closed:Array(UInt32)} ORDER BY month";
    let months = read(
        job,
        sql,
        &[("closed", closed_months.clone().into())],
        "counts_months",
    )
    .await?;
    Ok(Standing {
        last,
        first,
        closed: last_closed(job.store, session, now)
            .await?
            .and_then(|day| u16::try_from(day).ok()),
        removal: doctor::last_removal(job.store).await?,
        months,
        closed_months,
    })
}

async fn one(
    job: Job<'_>,
    session: &Session,
    standing: &Standing,
    count: Count,
    now: SystemTime,
    most: u64,
) -> Result<Option<Done>, Error> {
    // Before the first count the results hold nothing, so no removal up to now has anything to take out of them.
    let last = standing.last.unwrap_or_else(|| Last {
        removal: standing.removal.unwrap_or_default(),
        ..Last::default()
    });
    let map = read::<u32>(
        job,
        "SELECT max(version) FROM relay_of_url",
        &[],
        "counts_map",
    )
    .await?;
    let map = map.into_iter().sum::<u32>();
    let seconds = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let number = u32::try_from(seconds).unwrap_or(0).max(last.number + 1);
    // From nothing: no insert day lies before `from`.
    let (day, from, map, month, time) = match count {
        Count::Night(day) => (day, day, map, None, 0..=u64::MAX),
        Count::Month(m) => {
            let month = Partition::new(m).ok_or(Error::NoMonth { month: m })?;
            (last.day, 0, last.map, Some(m), month.seconds())
        }
    };
    let removal = standing.removal.unwrap_or(last.removal);
    let params: Vec<(&str, Value)> = vec![
        ("number", number.into()),
        ("day", day.into()),
        ("from", from.into()),
        ("map_before", last.map.into()),
        ("map", map.into()),
        ("removal_before", last.removal.into()),
        ("removal", removal.into()),
        ("closed", standing.closed_months.clone().into()),
        ("month", month.into()),
        ("a", (*time.start()).into()),
        ("b", (*time.end()).into()),
    ];
    let run = async |file: &str, more: &[(&str, Value)]| {
        let of_all = params
            .iter()
            .filter(|(name, _)| more.iter().all(|(own, _)| own != name));
        let params: Vec<_> = more.iter().chain(of_all).cloned().collect();
        statement(job, session, sql::load(file)?, &params, file).await
    };

    forget_stopped(job, session).await?;
    // First of all: `forget_stopped` finds a count by these rows.
    run("counts_touched", &[]).await?;
    if month.is_some() {
        for (table, sums) in RESULTS {
            statement(job, session, &minus(table, sums), &params, "counts_minus").await?;
        }
    }
    const HOURS: &str = "counts_hours";
    let hours: Vec<(u64, u64)> = read(job, sql::load(HOURS)?, &params, HOURS).await?;
    for Slice { a, b, part, parts } in slices(&hours, most) {
        empty(job, session, "changed", number).await?;
        let slice = [
            ("a", a.into()),
            ("b", b.into()),
            ("part", part.into()),
            ("parts", parts.into()),
        ];
        run("counts_changed", &slice).await?;
        for (table, _) in RESULTS {
            run(table, &[]).await?;
        }
    }
    let mut wrong = Vec::new();
    if month.is_some() {
        for (table, sums) in RESULTS {
            let rows: Vec<u64> = read(job, &left(table, sums), &params, "counts_wrong").await?;
            wrong.extend(rows.into_iter().filter(|n| *n > 0).map(|n| (*table, n)));
        }
    }
    // What a removal took while the statements read the record can be in one part of them and not in the other.
    if doctor::last_removal(job.store).await? != standing.removal {
        return Ok(None);
    }
    let rows: u64 = wrong.iter().map(|(_, n)| n).sum();
    run("counts_end", &[("wrong", rows.into())]).await?;
    statement(
        job,
        session,
        "DELETE FROM removed_copies WHERE removal <= {removal:UInt64}",
        &params,
        "counts_removed",
    )
    .await?;
    for table in WORKING {
        empty(job, session, table, number).await?;
    }
    Ok(Some(Done { count, wrong }))
}

/// Deletes what a count that stopped left: `touched` still names it.
async fn forget_stopped(job: Job<'_>, session: &Session) -> Result<(), Error> {
    let sql = "SELECT number, toUInt8(number IN (SELECT number FROM counted_now)) AS counts FROM touched GROUP BY number";
    for (number, counts) in read::<(u32, u8)>(job, sql, &[], "counts_stopped").await? {
        let results = RESULTS.iter().filter(|_| counts == 0);
        for (table, _) in results {
            let delete = format!("DELETE FROM {table} WHERE number = {number}");
            statement(job, session, &delete, &[], "counts_forget").await?;
        }
        for table in WORKING {
            empty(job, session, table, number).await?;
        }
    }
    Ok(())
}

/// Takes the rows of a count out of a working table, and never those of another count: a statement whose sender is gone
/// can still run late.
async fn empty(job: Job<'_>, session: &Session, table: &str, number: u32) -> Result<(), Error> {
    let drop = format!("ALTER TABLE {table} DROP PARTITION {number}");
    statement(job, session, &drop, &[], "counts_empty").await
}

/// Takes away all that a result says of the month.
fn minus(table: &str, sums: &[&str]) -> String {
    let sums: Vec<String> = sums
        .iter()
        .map(|sum| format!("-t.{sum} AS {sum}"))
        .collect();
    format!(
        "INSERT INTO {table} SELECT * REPLACE ({{number:UInt32}} AS number, {}) FROM {table} AS t \
         WHERE t.month = {{month:UInt32}} AND t.number IN (SELECT number FROM counted_now)",
        sums.join(", ")
    )
}

/// The rows of a result that the count changed.
fn left(table: &str, sums: &[&str]) -> String {
    let sums: Vec<String> = sums.iter().map(|sum| format!("{sum} != 0")).collect();
    format!(
        "SELECT count() FROM {table} FINAL WHERE number = {{number:UInt32}} AND ({})",
        sums.join(" OR ")
    )
}
