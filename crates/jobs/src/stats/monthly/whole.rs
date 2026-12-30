//! The whole tables of the month end (docs/spec/statistics.md#monthly-whole): a table that needs every month, or the whole
//! record, of each author is computed in chunks of the authors, on the first closed day after a month ends, and one
//! exchange puts it in place. A run that stops starts again from its first chunk.

use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk;
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, State};

use serde_json::Value;

use super::ended;
use crate::stats::failed::{self, Piece};
use crate::stats::run::{self, Job, Session, place};
use crate::stats::sql;
use crate::{Error, NoRoom};

/// One whole table.
#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub name: &'static str,
    /// The tables of the day job that its chunks read.
    pub reads: &'static [&'static str],
    /// The rows count canonical relays, so another relay map gives other rows.
    pub(in crate::stats) relays: bool,
    chunks: Chunks,
}

/// How the authors are cut in chunks. A name is a file of `crates/jobs/sql/`, which writes into `<table>_next`.
#[derive(Clone, Copy, Debug)]
enum Chunks {
    /// One file, by a hash of the author: `{c}` of `{chunks}`.
    Hash(&'static str),
    /// Several files, each by the tables that it reads.
    Files(&'static Files),
}

#[derive(Debug)]
struct Files {
    /// By the first byte `{c}` of the key, the order of the tables that they read. A byte with no key has no chunk.
    by_byte: &'static [&'static str],
    /// In one statement: they hold no group per key.
    once: &'static [&'static str],
    groups: Groups,
}

/// Metrics of rows that are not in the order of their groups. One statement reads the rows once and writes their groups
/// into `<table>_part`, which has them in order; another one reads that table once, with one group in memory at a time.
#[derive(Debug)]
struct Groups {
    /// The kinds of the lists whose rows are read.
    kinds: &'static [u16],
    /// The columns and the engine of `<table>_part`.
    form: &'static str,
    fill: &'static str,
    count: &'static str,
}

/// The most bytes on disk that `<table>_part` takes for a row of the lists: three groups of 18 B that no other row shares,
/// twice while a merge writes them again (start value, docs/spec/statistics.md#lists-once).
const ROW_BYTES: u64 = 110;

pub const TABLES: [Table; 2] = [
    Table {
        name: "author_cohort",
        reads: &["author_day"],
        relays: false,
        chunks: Chunks::Hash("author_cohort"),
    },
    Table {
        name: "author_dist",
        reads: &[
            "author_kind",
            "author_relay",
            "list_span",
            "current",
            "author_counts",
        ],
        relays: true,
        chunks: Chunks::Files(&Files {
            by_byte: &["author_dist", "author_dist_relays"],
            once: &["author_dist_list_age", "author_dist_reports"],
            groups: Groups {
                kinds: &[3, 10_000],
                form: "(kind UInt16, key FixedString(16), named UInt32, names UInt32) \
                       ENGINE = SummingMergeTree ORDER BY (kind, key)",
                fill: "author_dist_groups",
                count: "author_dist_lists",
            },
        }),
    },
];

impl Table {
    /// The month whose events a row counts, as a partition value of the record; `None`: a row has no such time.
    pub(in crate::stats) fn month(self) -> Option<&'static str> {
        match self.chunks {
            // An author is `left` in the month after the one of its events.
            Chunks::Hash(_) => Some("toYYYYMM(if(key = 'left', addMonths(month, -1), month))"),
            Chunks::Files(_) => None,
        }
    }
}

/// Whether a month ended since the last run of `table`, or it never ran. Never while the table is rebuilt or has no
/// `derived` row, which a rebuild makes, nor while a table that it reads is not whole.
pub async fn due(session: &Session, table: Table) -> Result<bool, Error> {
    let row = derived::get(&session.pg, table.name).await?;
    if row.is_none_or(|row| row.state == State::Rebuilding) {
        return Ok(false);
    }
    let read = reads(session, table).await?;
    let Some(day) = read.as_deref().and_then(lowest) else {
        return Ok(false);
    };
    Ok(served(session, table).await? < Some(last_ended(day)?))
}

/// Whether `table` has had each run that is due at the insert day `day`, and none that read a later one.
pub(in crate::stats) async fn stands(
    session: &Session,
    table: Table,
    day: Day,
) -> Result<bool, Error> {
    let row = derived::get(&session.pg, table.name).await?;
    let built = row.is_some_and(|row| row.state != State::Rebuilding && row.done_ins <= day);
    Ok(built && served(session, table).await? >= Some(last_ended(day)?))
}

/// Whether a month ended before the insert day of `now` since the last run of `table`, or it never ran: then it waits
/// while a table that it reads is not whole.
pub(in crate::stats) async fn waits(
    coordination: &Coordination,
    table: Table,
    now: SystemTime,
) -> Result<bool, Error> {
    let today = Day::try_from(unix_ms(now).div_euclid(86_400_000)).unwrap_or(Day::MAX);
    // The name is no prefix of another one.
    let served = coordination.positions(&position_of(table)).await?;
    let served = served.into_iter().next().map(|(_, served)| served);
    Ok(served_of(served)? < Some(last_ended(today - 1)?))
}

/// The last month that had ended at the last run of `table`.
async fn served(session: &Session, table: Table) -> Result<Option<u32>, Error> {
    served_of(session.position(&position_of(table)).await?)
}

fn served_of(served: Option<Value>) -> Result<Option<u32>, Error> {
    served
        .map(serde_json::from_value)
        .transpose()
        .map_err(Error::Json)
}

impl Groups {
    /// Whether the disk has room for the `<table>_part` of the lists as they are now.
    async fn fit(&self, job: Job<'_>, table: &'static str) -> Result<(), Error> {
        const ROWS: &str = "list_rows";
        // What a killed run left takes the room of this one. The engine gives it back some minutes after the drop, so at
        // worst this run waits an hour for it.
        place::drop_part(job.store, table).await?;
        let mut need: u64 = 0;
        for &kind in self.kinds {
            let kind = [("kind", kind.into())];
            let rows: Vec<u64> = run::rows(job, sql::load(ROWS)?, &kind, ROWS).await?;
            need = rows.iter().fold(need, |need, n| {
                need.saturating_add(n.saturating_mul(ROW_BYTES))
            });
        }
        match disk::missing(job.store, job.disk_free_min, need).await? {
            Some(missing) => Err(Error::NoRoom(NoRoom {
                table,
                need,
                missing,
            })),
            None => Ok(()),
        }
    }

    /// Fills `<table>_next` with the metrics of the lists up to the insert day `d`.
    async fn run(
        &self,
        job: Job<'_>,
        session: &Session,
        table: &'static str,
        d: u16,
    ) -> Result<(), Error> {
        // Without the locks `<table>_part` can be that of the run that has them now.
        session.prove().await?;
        place::part(job.store, table, self.form).await?;
        let ran = async {
            run::statement(job, session, sql::load(self.fill)?, &[], self.fill).await?;
            let day = [("d", d.into())];
            run::statement(job, session, sql::load(self.count)?, &day, self.count).await
        }
        .await;
        // After an error too: the table is large, and the next run can be far.
        let dropped = match session.prove().await {
            Ok(()) => place::drop_part(job.store, table).await,
            lost => lost,
        };
        ran.and(dropped)
    }
}

/// Computes `table` whole, as of the last insert day that the tables it reads hold, and puts it in place. `without`: the
/// months of `created_at`, as partition values, that a rebuild leaves out of a table with months. `k`: the rows that the
/// memory of a job holds (docs/spec/statistics.md#slices). `None`: a rebuild, another run or the day job holds one of the
/// tables, or one that it reads is not whole or was rebuilt during the run, and nothing changed. Nothing changed with
/// `Error::NoRoom` and `Error::HistoryGuard` too.
pub async fn run(
    job: Job<'_>,
    session: &Session,
    table: Table,
    without: &[u32],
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
        // The future is large.
        Box::pin(locked(job, session, table, without, k)).await
    } else {
        Ok(None)
    };
    let changed = |e: &Error| !matches!(e, Error::NoRoom(_) | Error::HistoryGuard);
    if let Err(error) = &ran {
        failed::note(session, table.name, Piece::MonthEnd, error).await;
    }
    if ran.as_ref().is_err_and(changed) {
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
    without: &[u32],
    k: u64,
) -> Result<Option<Day>, Error> {
    let read = reads(session, table).await?;
    let Some(day) = read.as_deref().and_then(lowest) else {
        return Ok(None);
    };
    let d = u16::try_from(day).map_err(|_| Error::NoInsertDay { day })?;
    if let Chunks::Files(files) = table.chunks {
        files.groups.fit(job, table.name).await?;
    }
    let next = place::next(job.store, table.name).await?;
    match table.chunks {
        Chunks::Hash(file) => {
            const ROWS: &str = "author_day_rows";
            let rows: Vec<u64> = run::rows(job, sql::load(ROWS)?, &[], ROWS).await?;
            let chunks = chunks(rows.iter().sum(), k);
            for c in 0..chunks {
                let params = [
                    ("chunks", chunks.into()),
                    ("c", c.into()),
                    ("d", d.into()),
                    ("without", without.into()),
                ];
                run::statement(job, session, sql::load(file)?, &params, file).await?;
            }
        }
        Chunks::Files(files) => {
            const BYTES: &str = "author_bytes";
            let bytes: Vec<u8> = run::rows(job, sql::load(BYTES)?, &[], BYTES).await?;
            for file in files.by_byte {
                for &c in &bytes {
                    let params = [("c", c.into()), ("d", d.into())];
                    run::statement(job, session, sql::load(file)?, &params, file).await?;
                }
            }
            for file in files.once {
                run::statement(job, session, sql::load(file)?, &[("d", d.into())], file).await?;
            }
            files.groups.run(job, session, table.name, d).await?;
        }
    }
    let next = run::settled(job, session, next).await?;
    // A rebuild takes `day_pass` and not `day:<table>`, so it can put another table in place between two chunks.
    if reads(session, table).await? != read {
        return Ok(None);
    }
    // The table goes in place only while the locks are held: another run could fill the same `<table>_next`.
    session.prove().await?;
    place::exchange(job.store, next, day).await?;
    failed::settle_all(session, table.name).await?;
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

/// The last insert day and the epoch of each table that `table` reads. `None`: one is not built yet, is rebuilt now, or
/// is `failed`: it can hold a part of its next day (docs/spec/statistics.md#sum-once).
async fn reads(session: &Session, table: Table) -> Result<Option<Vec<(Day, i32)>>, Error> {
    let mut reads = Vec::new();
    for read in table.reads {
        match derived::get(&session.pg, read).await? {
            Some(row) if row.state == State::Ok => reads.push((row.done_ins, row.epoch)),
            _ => return Ok(None),
        }
    }
    Ok(Some(reads))
}

/// The last insert day that every one of `reads` holds.
fn lowest(reads: &[(Day, i32)]) -> Option<Day> {
    reads.iter().map(|read| read.0).min()
}

/// The job row whose checkpoint is the last month that had ended at the last run of `table`, as `YYYYMM`.
fn position_of(table: Table) -> String {
    format!("whole:{}", table.name)
}

/// The last month from 2020 that ended before the insert day `day` began, as `YYYYMM`; 0: none.
pub(super) fn last_ended(day: Day) -> Result<u32, Error> {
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
