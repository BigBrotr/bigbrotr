//! `open_epoch`: one row per epoch number that a writer of bodies took and that is not acknowledged
//! (docs/spec/flow.md#epoch-number). A writer takes the number at the seal, the transaction of the acknowledgement
//! deletes its row beside the new `batch` row, and a number with no acknowledgement is released only after its writer
//! has stopped (docs/spec/data.md#writer-stopped).

use std::error::Error as StdError;
use std::fmt;
use std::num::NonZeroU16;

use tokio_postgres::types::{FromSql, ToSql, Type};
use tokio_postgres::{Client, GenericClient};

use super::get;
use super::marked_day::{LOCATORS, Locator};
use crate::pg::lock::Key;
use crate::{Error, pg_error};

/// A writer of body rows, as `open_epoch.writer` and `batch.writer` name it: `collect`, or `import:<id>`, which is
/// the name of the job of that run too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BodyWriter {
    Collect,
    /// The run `imports.id`, never 0: a sighting with `src` 0 is one of this installation.
    Import(NonZeroU16),
}

impl BodyWriter {
    /// The writer that `name` names; `None` for a text that no writer writes.
    pub fn parse(name: &str) -> Option<BodyWriter> {
        let writer = match name.strip_prefix("import:") {
            Some(id) => BodyWriter::Import(id.parse().ok()?),
            None => BodyWriter::Collect,
        };
        // `import:007` and `import:+7` parse as a number, and are the name of no run.
        (writer.to_string() == name).then_some(writer)
    }
}

impl fmt::Display for BodyWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BodyWriter::Collect => f.write_str("collect"),
            BodyWriter::Import(id) => write!(f, "import:{id}"),
        }
    }
}

/// A text that names no writer is an error, never a row that is left out: it holds the walk.
impl<'a> FromSql<'a> for BodyWriter {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        let name = <&str>::from_sql(ty, raw)?;
        BodyWriter::parse(name).ok_or_else(|| format!("{name} names no writer of bodies").into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// The oldest epoch of collect that is not acknowledged; `None` with none. A number is the ms of its seal, or a little
/// more.
pub async fn of_collect(c: &impl GenericClient) -> Result<Option<i64>, Error> {
    let at = "read the open epoch of collect";
    let sql = "SELECT min(epoch) FROM open_epoch WHERE writer = $1";
    let row = c
        .query_one(sql, &[&BodyWriter::Collect.to_string()])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Takes the number of an epoch that `writer` sealed at `seal_ms`: `seal_ms`, or 1 above the highest number of
/// `batch` and `open_epoch` when that is higher; never 0, as a writer starts at 1 with a clock at 1970. The lock
/// `epoch_number` is held before the statement that computes the number starts, so that statement reads every take that
/// ended before it.
///
/// `collect` first deletes its open rows: its chain has one epoch in flight, so a row that is left at a seal is that of
/// a take whose answer was lost, and nothing was sent under it. So its take runs on the connection of the collect
/// lock.
///
/// `days`: the insert days of the bodies of an import block, which `release` marks; none for collect, whose journal
/// and marks keep its locators whole.
///
/// After an error the transaction can be open or committed: the caller closes the connection, or ends.
pub async fn take(
    c: &Client,
    writer: BodyWriter,
    seal_ms: i64,
    days: &[i32],
) -> Result<u64, Error> {
    let at = "take an epoch number";
    let lost = match writer {
        BodyWriter::Collect => "; DELETE FROM open_epoch WHERE writer = 'collect'",
        BodyWriter::Import(_) => "",
    };
    let begin = format!(
        "BEGIN; SELECT pg_advisory_xact_lock({}){lost}",
        Key::EPOCH_NUMBER.sql()
    );
    let writer = writer.to_string();
    let values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&seal_ms, Type::INT8),
        (&writer, Type::TEXT),
        (&days, Type::INT4_ARRAY),
    ];
    // The three requests go out in this order, none waits for the answer before it: a client that stalls holds the
    // lock, and with it the takes of every other writer, for no longer than the server needs.
    let (begun, number, committed) = tokio::join!(
        biased;
        c.batch_execute(&begin),
        c.query_typed_one(
            "INSERT INTO open_epoch (epoch, writer, days) \
             SELECT greatest($1, 1, 1 + (SELECT max(epoch) FROM batch), 1 + (SELECT max(epoch) FROM open_epoch)), $2, $3 \
             RETURNING epoch",
            &values,
        ),
        c.batch_execute("COMMIT"),
    );
    begun.map_err(pg_error(at))?;
    let row = number.map_err(pg_error(at))?;
    committed.map_err(pg_error(at))?;
    get::<i64>(&row, 0, at).map(|n| u64::try_from(n).unwrap_or(0))
}

/// The writers that hold an open number.
pub(crate) async fn writers(c: &Client) -> Result<Vec<BodyWriter>, Error> {
    let at = "read the writers of the open epoch numbers";
    c.query(
        "SELECT DISTINCT writer FROM open_epoch ORDER BY writer",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| get(r, 0, at))
    .collect()
}

/// The open numbers, each with its writer.
pub(crate) async fn list(c: &impl GenericClient) -> Result<Vec<(i64, BodyWriter)>, Error> {
    let at = "read the open epoch numbers";
    c.query("SELECT epoch, writer FROM open_epoch ORDER BY epoch", &[])
        .await
        .map_err(pg_error(at))?
        .iter()
        .map(|r| Ok((get(r, 0, at)?, get(r, 1, at)?)))
        .collect()
}

/// Deletes the row of `epoch`, in the transaction that writes its `batch` row: the number is acknowledged.
pub async fn acknowledged(c: &impl GenericClient, epoch: u64) -> Result<(), Error> {
    let epoch = i64::try_from(epoch).unwrap_or(i64::MAX);
    c.execute("DELETE FROM open_epoch WHERE epoch = $1", &[&epoch])
        .await
        .map(drop)
        .map_err(pg_error("delete the open row of an acknowledged epoch"))
}

/// Deletes every row of `writer`, and returns how many. Only after that writer has stopped
/// (docs/spec/data.md#writer-stopped): a row of the record that lands under a number later can be below a position
/// that a walk by arrival has passed.
///
/// The same statement marks the `days` of each row for the four locators: the block stopped after its bodies, perhaps,
/// and no later run writes their locator rows, as it finds the bodies stored. So the rebuild of the marked days does
/// (docs/spec/data.md#locators), and until then a read by a locator says that the day is incomplete.
pub async fn release(c: &impl GenericClient, writer: BodyWriter) -> Result<u64, Error> {
    let at = format!("release the epoch numbers of {writer}");
    let row = c
        .query_one(
            "WITH gone AS (DELETE FROM open_epoch WHERE writer = $1 RETURNING epoch, days), \
             marks AS (INSERT INTO marked_day (tbl, ins, since) \
               SELECT tbl, ins, to_timestamp(min(epoch) / 1000.0) \
               FROM gone, unnest(days) AS ins, unnest($2::text[]) AS tbl GROUP BY tbl, ins \
               ON CONFLICT (tbl, ins) DO NOTHING) \
             SELECT count(*) FROM gone",
            &[
                &writer.to_string(),
                &LOCATORS.map(Locator::as_str).as_slice(),
            ],
        )
        .await
        .map_err(pg_error(at.clone()))?;
    get::<i64>(&row, 0, &at).map(|n| u64::try_from(n).unwrap_or(0))
}

/// The end of the walk by arrival: the last acknowledged epoch below every open one, as the smaller of the highest
/// `batch.epoch` and the lowest `open_epoch.epoch` minus 1; `None` before the first acknowledged epoch. A reader of
/// `by_arrival` reads no row above it.
pub async fn end_of_walk(c: &impl GenericClient) -> Result<Option<u64>, Error> {
    let at = "read the end of the walk by arrival";
    let row = c
        .query_opt(
            "SELECT least(max(epoch), (SELECT min(epoch) - 1 FROM open_epoch)) FROM batch HAVING max(epoch) IS NOT NULL",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    row.map(|r| get::<i64>(&r, 0, at).map(|n| u64::try_from(n).unwrap_or(0)))
        .transpose()
}
