//! The one runner of the job statements (docs/spec/statistics.md#limits, #slices, #in-place). The bulk door sets the
//! limits of a statement, so nothing here and no SQL file names one.
//!
//! A step of a table: `place::next` makes `<table>_next`, then `statement` fills it (its SQL file names
//! `<table>_next`), or `sliced` for each slice of a fill that one statement could not hold (its SQL file names
//! `<table>_slice`), then `place::attach`, `replace_partition` or `exchange` puts it in place. The caller holds the job
//! lock of the table meanwhile: two steps of one table would fill the same `<table>_next`.

pub mod place;
mod session;
mod sliced;
mod slices;

use std::time::Duration;

use bigbrotr_store::Store;
use bigbrotr_store::client::{Query, RowStream};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self, Bulk, Turn, Turns};
use clickhouse::{RowOwned, RowRead};
use serde::Serialize;
use serde_json::Value;

use crate::Error;
use crate::stats::sql;

pub use session::Session;
pub(crate) use session::{pg_failed, set_position};
pub(crate) use sliced::{Cut, Keys, Statement, in_parts};
pub(in crate::stats) use sliced::{Fill, fill_in_parts, halves, is_over_memory};
pub use sliced::{Sliced, sliced};
pub use slices::{Counts, Slice, count, slices};

/// Short beside the 10 s between two `governor` rows, so a waiting job starts soon after the go-ahead.
pub(crate) const GO_AHEAD_POLL: Duration = Duration::from_secs(1);

/// What the blocks of a job run on.
#[derive(Clone, Copy)]
pub struct Job<'s> {
    pub store: &'s Store,
    /// The PostgreSQL URL of `store`: a job lock lives on a session of its own (`Session`).
    pub postgres_url: &'s str,
    /// `[resources] disk_free_min` of the file that collect runs with, never a guessed value: the disk guard of a
    /// go-ahead while collect does not run (docs/spec/flow.md#governor).
    pub disk_free_min: DiskFreeMin,
    /// Of a job of maintain.
    pub turns: Option<InTurns<'s>>,
}

/// How a job of maintain goes beside the others.
#[derive(Clone, Copy)]
pub struct InTurns<'s> {
    /// Each block takes a turn of these, so another job goes between two blocks.
    pub of: &'s Turns,
    /// The daily statistics: they go on past the history guard, where every other job ends with `Error::HistoryGuard`.
    /// One that waited there for free space would hold the place and the locks that they need.
    pub days: bool,
}

/// The bounds of a run of a job. A number alone is `k`, with the start values of the others.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    // docs/spec/statistics.md#slices.
    /// The most rows of a slice.
    pub k: u64,
    // docs/spec/statistics.md#day-tags.
    /// A facet keeps this many values of free text, those with the most keys; the uses of the others count together.
    pub most_values: u64,
    /// `cited_day` keeps so many events of an insert day for each kind of reference: ten times what a reader sees, so an
    /// author more or less moves no event over the edge that is shown (docs/spec/statistics.md#cited-day).
    pub most_cited: u64,
    /// One pass of the day job takes the insert days that wait together, up to this many rows; at least one day
    /// (docs/spec/statistics.md#day-job).
    pub pass: u64,
}

impl From<u64> for Limits {
    fn from(k: u64) -> Limits {
        Limits {
            k,
            most_values: 1_000,
            most_cited: 1_000,
            pass: k.saturating_mul(32),
        }
    }
}

/// The named parameters of a statement: `("d", 20_796.into())` is `{d:UInt16}` in its SQL. The type is the one that
/// the SQL names; a list is an `Array`, a null is the NULL of a `Nullable`. The engine refuses a value of more than
/// 128 KiB as text (`http_max_field_value_size`), about 20,000 relay ids: a longer list is a table that the SQL reads.
pub type Params<'a> = &'a [(&'a str, Value)];

/// Runs one block of a job: waits until the governor gives it the go-ahead, proves that `session` still holds the
/// job lock of the table that it fills, then sends `sql`, an `INSERT … SELECT`, and returns when the engine has ended it.
/// `kind` names the statement in its query id: the name of its SQL file. A block that fails wrote whole parts or
/// nothing, into a `<table>_next` that the next run makes new.
///
/// The proof is the last thing before the send, because the wait can take hours: a run that lost its session, and with
/// it the lock, sends nothing into the table of the run that has the lock now. A block that the engine works on when the
/// session ends is not waited for and not killed: its rows follow the table that it opened, and the other run drops
/// that table before its own first block (docs/spec/statistics.md#working-new, #in-place).
pub async fn statement(
    job: Job<'_>,
    session: &Session,
    sql: &str,
    params: Params<'_>,
    kind: &str,
) -> Result<(), Error> {
    send(job, session, open(job.store, sql, params, kind)?, kind).await
}

/// Sends `query`, a block that fills a table (`statement`).
async fn send(job: Job<'_>, session: &Session, query: Query, kind: &str) -> Result<(), Error> {
    let _turn = may_start(job).await?;
    session.prove().await?;
    query.execute().await.map_err(failed(kind))
}

/// The rows of `sql`, a `SELECT`, sent as a block (`statement`).
pub async fn rows<T: RowOwned + RowRead>(
    job: Job<'_>,
    sql: &str,
    params: Params<'_>,
    kind: &str,
) -> Result<Vec<T>, Error> {
    let _turn = may_start(job).await?;
    read(job, sql, params, kind).await
}

/// The rows of `sql`, a `SELECT` sent as a block (`statement`), one after the other: for an answer that no memory holds
/// whole. The block ends with the last row: the caller holds its turn up to there.
pub(crate) async fn stream<'s, T>(
    job: Job<'s>,
    sql: &str,
    params: Params<'_>,
    kind: &str,
) -> Result<(Option<Turn<'s>>, RowStream<T>), Error> {
    let turn = may_start(job).await?;
    Ok((turn, open(job.store, sql, params, kind)?.fetch()))
}

/// The bytes of a block that `through` sends (start value): a day of relay lists is some tens of statements, and the
/// process holds a few of them beside the 10 MB that maintain has at rest.
const BLOCK: usize = 4 << 20;

/// Sends `file`, a `SELECT` whose rows the engine cannot finish, puts each one through `rule` and writes it into `into`,
/// an `INSERT … SELECT … FROM input(…)`. The rows are never together in the process: it holds one of them and one block of
/// `BLOCK` bytes, whatever the statement reads (docs/spec/config.md#shares). The blocks go beside the open read, in its
/// turn. After an error the rows of some blocks are written.
pub(in crate::stats) async fn through<T: RowOwned + RowRead + Serialize>(
    job: Job<'_>,
    session: &Session,
    (file, params): (&'static str, Params<'_>),
    rule: impl Fn(&mut T),
    into: &'static str,
) -> Result<(), Error> {
    let head = format!("{} FORMAT JSONEachRow\n", sql::load(into)?);
    let mut block = head.clone();
    let (_turn, mut rows) = stream::<T>(job, sql::load(file)?, params, file).await?;
    loop {
        let mut row = rows.next().await.map_err(failed(file))?;
        if let Some(row) = &mut row {
            rule(row);
            block += &serde_json::to_string(row).map_err(Error::Json)?;
            block.push('\n');
        }
        if block.len() > head.len() && (row.is_none() || block.len() >= BLOCK) {
            session.prove().await?;
            let query = open(job.store, &block, &[], into)?;
            block.truncate(head.len());
            query.execute().await.map_err(failed(into))?;
        }
        if row.is_none() {
            return Ok(());
        }
    }
}

/// The rows of `sql`, a `SELECT` that waits for no go-ahead: a small table, or what a person reads before a question.
pub(crate) async fn read<T: RowOwned + RowRead>(
    job: Job<'_>,
    sql: &str,
    params: Params<'_>,
    kind: &str,
) -> Result<Vec<T>, Error> {
    let query = open(job.store, sql, params, kind)?;
    query.fetch_all().await.map_err(failed(kind))
}

/// The wait before a block, and the turn that the block holds. A block that is not one statement of this module, a file
/// of `export`, asks for it too. The error: `InTurns::days`.
pub async fn may_start<'s>(job: Job<'s>) -> Result<Option<Turn<'s>>, Error> {
    let (turns, days) = (
        job.turns.map(|turns| turns.of),
        job.turns.is_some_and(|turns| turns.days),
    );
    loop {
        match governor::may_start(job.store, job.disk_free_min, turns, days).await {
            Ok(turn) => return Ok(turn),
            Err(Bulk::Days) if turns.is_some() => return Err(Error::HistoryGuard),
            Err(_) => tokio::time::sleep(GO_AHEAD_POLL).await,
        }
    }
}

/// The prune actions that remove a month whole from `events`, and those that remove one from `sightings`.
pub(crate) const FROM_EVENTS: &[&str] = &["months", "keep"];
pub(crate) const FROM_SIGHTINGS: &[&str] = &["months", "keep", "provenance"];

/// The months, as partition values, that the prune actions `what` removed whole, each with the first action that did. A
/// `running` action marks its months already (docs/spec/data.md#small-record).
pub(crate) async fn removed(job: Job<'_>, what: &[&str]) -> Result<Vec<(u32, u64)>, Error> {
    const FILE: &str = "removed_months";
    read(job, sql::load(FILE)?, &[("what", what.into())], FILE).await
}

/// `sql` on the bulk door with its parameters, not sent yet. A `?` of the SQL stays a `?`: the values of a job
/// statement have names.
pub(crate) fn open(
    store: &Store,
    sql: &str,
    params: Params<'_>,
    kind: &str,
) -> Result<Query, Error> {
    let query = store.job_query(&sql.replace('?', "??"), kind)?;
    Ok(params
        .iter()
        .fold(query, |query, (name, value)| match value {
            // The client has a form for `None`, and none for the null of JSON.
            Value::Null => query.param(name, None::<u32>),
            value => query.param(name, value),
        }))
}

pub(crate) fn failed(kind: &str) -> impl FnOnce(clickhouse::error::Error) -> Error {
    move |source| {
        Error::Store(bigbrotr_store::Error::ClickHouse {
            at: format!("run the job statement {kind}"),
            source,
        })
    }
}
