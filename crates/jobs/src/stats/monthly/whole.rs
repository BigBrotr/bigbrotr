//! The whole tables of the month end (docs/spec/statistics.md#monthly-whole): a table that needs every month, or the whole
//! record, of each author is computed in chunks of the authors, on the first closed day after a month ends, and one
//! exchange puts it in place. A run that stops starts again from its first chunk.

use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, State};

use super::ended;
use crate::Error;
use crate::stats::run::{self, Job, Session, place};
use crate::stats::sql;

/// One whole table.
#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub name: &'static str,
    /// The tables of the day job that its chunks read.
    pub reads: &'static [&'static str],
    chunks: Chunks,
}

/// How the authors are cut in chunks. A name is a file of `crates/jobs/sql/`, which writes into `<table>_next`.
#[derive(Clone, Copy, Debug)]
enum Chunks {
    /// By a hash of the author: `{c}` of `{chunks}`.
    Hash(&'static str),
    /// By the first byte `{c}` of the key, the order of the tables that the files read. A byte with no key has no chunk.
    Byte(&'static [&'static str]),
}

pub const TABLES: [Table; 2] = [
    Table {
        name: "author_cohort",
        reads: &["author_day"],
        chunks: Chunks::Hash("author_cohort"),
    },
    Table {
        name: "author_dist",
        reads: &["author_kind", "author_relay"],
        chunks: Chunks::Byte(&["author_dist", "author_dist_relays"]),
    },
];

/// Whether a month ended since the last run of `table`, or it never ran. Never while the table is rebuilt or has no
/// `derived` row, which a rebuild makes, nor while a table that it reads is not whole.
pub async fn due(session: &Session, table: Table) -> Result<bool, Error> {
    let row = derived::get(&session.pg, table.name).await?;
    if row.is_none_or(|row| row.state == State::Rebuilding) {
        return Ok(false);
    }
    let Some(day) = as_of(session, table).await? else {
        return Ok(false);
    };
    let served = session.position(&position_of(table)).await?;
    let served: Option<u32> = served
        .map(serde_json::from_value)
        .transpose()
        .map_err(Error::Json)?;
    Ok(served < Some(last_ended(day)?))
}

/// Computes `table` whole, as of the last insert day that the tables it reads hold, and puts it in place. `k`: the rows
/// that the memory of a job holds (docs/spec/statistics.md#slices). `None`: a rebuild, another run or the day job holds
/// one of the tables, or one that it reads is not whole, and nothing changed.
pub async fn run(
    job: Job<'_>,
    session: &Session,
    table: Table,
    k: u64,
) -> Result<Option<Day>, Error> {
    // The day job leaves out a table whose lock is held: no day goes in between two chunks.
    let mut locks = vec![format!("rebuild:{}", table.name)];
    locks.extend(table.reads.iter().map(|read| format!("day:{read}")));
    let mut held = Vec::new();
    for lock in &locks {
        if !session.try_lock(lock).await? {
            break;
        }
        held.push(lock);
    }
    let ran = if held.len() == locks.len() {
        locked(job, session, table, k).await
    } else {
        Ok(None)
    };
    if ran.is_err() {
        // With an engine or the session gone this write fails too, and the first error says what happened.
        let _ = session
            .change(job, table.name, |row| row.state = State::Failed)
            .await;
    }
    for lock in held {
        session.unlock(lock).await?;
    }
    ran
}

async fn locked(
    job: Job<'_>,
    session: &Session,
    table: Table,
    k: u64,
) -> Result<Option<Day>, Error> {
    let Some(day) = as_of(session, table).await? else {
        return Ok(None);
    };
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    let next = place::next(job.store, table.name).await?;
    match table.chunks {
        Chunks::Hash(file) => {
            const ROWS: &str = "author_day_rows";
            let rows: Vec<u64> = run::rows(job, sql::load(ROWS)?, &[], ROWS).await?;
            let chunks = chunks(rows.iter().sum(), k);
            for c in 0..chunks {
                let params = [("chunks", chunks.into()), ("c", c.into()), ("d", d.into())];
                run::statement(job, session, sql::load(file)?, &params, file).await?;
            }
        }
        Chunks::Byte(files) => {
            const BYTES: &str = "author_bytes";
            let bytes: Vec<u8> = run::rows(job, sql::load(BYTES)?, &[], BYTES).await?;
            for file in files {
                for &c in &bytes {
                    let params = [("c", c.into()), ("d", d.into())];
                    run::statement(job, session, sql::load(file)?, &params, file).await?;
                }
            }
        }
    }
    // The table goes in place only while the locks are held: another run could fill the same `<table>_next`.
    session.prove().await?;
    place::exchange(job.store, next).await?;
    session
        .change(job, table.name, |row| {
            row.done_ins = day;
            // A rebuild ends its state itself.
            if row.state == State::Failed {
                row.state = State::Ok;
            }
        })
        .await?;
    session
        .set_position(&position_of(table), &last_ended(day)?.into())
        .await?;
    Ok(Some(day))
}

/// The chunks of a table with `rows` rows. A chunk groups its rows by author and month, and one such group takes about a
/// quarter of the memory of a key of a slice (docs/spec/statistics.md#author-cohort).
fn chunks(rows: u64, k: u64) -> u64 {
    rows.div_ceil(k.saturating_mul(4)).max(1)
}

/// The last insert day that every table which `table` reads holds. `None`: one is not built yet, is rebuilt now, or is
/// `failed`: it can hold a part of its next day (docs/spec/statistics.md#sum-once).
async fn as_of(session: &Session, table: Table) -> Result<Option<Day>, Error> {
    let mut days = Vec::new();
    for read in table.reads {
        match derived::get(&session.pg, read).await? {
            Some(row) if row.state == State::Ok => days.push(row.done_ins),
            _ => return Ok(None),
        }
    }
    Ok(days.into_iter().min())
}

/// The job row whose checkpoint is the last month that had ended at the last run of `table`, as `YYYYMM`.
fn position_of(table: Table) -> String {
    format!("whole:{}", table.name)
}

/// The last month from 2020 that ended before the insert day `day` began, as `YYYYMM`; 0: none.
fn last_ended(day: Day) -> Result<u32, Error> {
    let mut last = 0;
    for month in (2020..).flat_map(|year| (1..=12).map(move |m| year * 100 + m)) {
        if !ended(month, day)? {
            break;
        }
        last = month;
    }
    Ok(last)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{chunks, last_ended};

    // Property: a month has ended from the first day after it on, over a year end, and not on its own last day; a clock
    // before 2020 has none. Source of truth: the day numbers of `date -u`.
    #[test]
    fn last_ended_month() {
        // 2026-12-31, 2027-01-01, 2027-01-31, 2027-02-01.
        let days = [20_818, 20_819, 20_849, 20_850];
        let months = days.map(|day| last_ended(day).unwrap());
        assert_eq!(months, [202_611, 202_612, 202_612, 202_701]);
        assert_eq!(last_ended(18_293).unwrap(), 202_001, "2020-02-01");
        assert_eq!(last_ended(18_292).unwrap(), 0, "2020-01-31");
        assert_eq!(last_ended(65_535).unwrap(), 214_905, "2149-06-06");
    }

    // Property: a chunk has at most 4 K rows, and an empty table has one. Source of truth: docs/spec/statistics.md
    // (#author-cohort), counted by hand.
    #[test]
    fn chunks_of_four_k_rows() {
        let of = |rows| chunks(rows, 10);
        assert_eq!([0, 1, 40, 41, 80, 81].map(of), [1, 1, 1, 2, 2, 3]);
        assert_eq!(chunks(u64::MAX, u64::MAX), 1);
    }
}
