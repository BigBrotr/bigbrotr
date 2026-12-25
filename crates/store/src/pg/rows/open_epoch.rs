//! `open_epoch`: one row per epoch number that a writer of bodies took and that is not acknowledged
//! (docs/spec/flow.md#epoch-number). A writer takes the number at the seal, the transaction of the acknowledgement
//! deletes its row beside the new `batch` row, and a number with no acknowledgement is released only after its writer
//! has stopped (docs/spec/data.md#writer-stopped).

use std::error::Error as StdError;
use std::fmt;
use std::num::NonZeroU16;

use tokio_postgres::types::{FromSql, ToSql, Type};
use tokio_postgres::{Client, GenericClient, Row};

use super::epoch_journal::Journal;
use super::get;
use super::marked_day::{LOCATORS, Locator};
use crate::pg::lock::Key;
use crate::writer::{Lane, Lanes};
use crate::{Error, pg_error};

/// A writer of body rows, as `open_epoch.writer` and `batch.writer` name it: `live` or `bulk`, the lanes of collect
/// (docs/spec/flow.md#lanes), or `import:<id>`, which is the name of the job of that run too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BodyWriter {
    Collect(Lane),
    /// The run `imports.id`, never 0: a sighting with `src` 0 is one of this installation.
    Import(NonZeroU16),
}

impl BodyWriter {
    /// The writer that `name` names; `None` for a text that no writer writes.
    pub fn parse(name: &str) -> Option<BodyWriter> {
        let writer = match name.strip_prefix("import:") {
            Some(id) => BodyWriter::Import(id.parse().ok()?),
            None => BodyWriter::Collect(Lane::ALL.into_iter().find(|l| l.as_str() == name)?),
        };
        // `import:007` and `import:+7` parse as a number, and are the name of no run.
        (writer.to_string() == name).then_some(writer)
    }
}

impl fmt::Display for BodyWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BodyWriter::Collect(lane) => f.write_str(lane.as_str()),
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

/// The open row of an epoch sealed at `$1`. Its number: `$1`, or 1 above the highest number of `batch` and `open_epoch`
/// when that is higher; never 0, as a writer starts at 1 with a clock at 1970.
const TAKE_FROM: &str = "INSERT INTO open_epoch (epoch, writer, days) \
     SELECT greatest($1, 1, 1 + (SELECT max(epoch) FROM batch), 1 + (SELECT max(epoch) FROM open_epoch)), $2, $3";

/// Takes the number of an epoch that `writer` sealed at `seal_ms` (`TAKE_FROM`). The lock `epoch_number` is held before
/// the statement that computes the number starts, so that statement reads every take that ended before it.
///
/// A lane of collect first deletes its own open rows, with their journal rows: it has one chain in flight, so a row of
/// it that is left at a seal is that of a take whose answer was lost, and nothing was sent under it. So its take runs
/// on the connection that holds the lock of the lane.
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
    let name = writer.to_string();
    let values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&seal_ms, Type::INT8),
        (&name, Type::TEXT),
        (&days, Type::INT4_ARRAY),
    ];
    number(&taken(c, writer, &format!("{TAKE_FROM} RETURNING epoch"), &values).await?)
}

/// `take` of a lane of collect, with the `epoch_journal` row of the epoch under the number that it gives, in the same
/// transaction: one commit for both. `journal`: `None` for an epoch with neither body nor sample; its number is
/// not read. The second value is `false` when another writer has a journal row under that number, which stays, as in
/// `epoch_journal::write` and `epoch_journal::absent`.
pub(crate) async fn take_with_journal(
    c: &Client,
    lane: Lane,
    seal_ms: i64,
    journal: Option<&Journal>,
) -> Result<(u64, bool), Error> {
    let writer = BodyWriter::Collect(lane);
    let name = writer.to_string();
    let days: &[i32] = &[];
    let number_values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&seal_ms, Type::INT8),
        (&name, Type::TEXT),
        (&days, Type::INT4_ARRAY),
    ];
    let row = match journal {
        None => {
            let sql = format!(
                "WITH taken AS ({TAKE_FROM} RETURNING epoch) SELECT epoch, \
                 NOT EXISTS (SELECT 1 FROM epoch_journal AS j WHERE j.epoch = taken.epoch) FROM taken"
            );
            taken(c, writer, &sql, &number_values).await?
        }
        Some(journal) => {
            let sql = format!(
                "WITH taken AS ({TAKE_FROM} RETURNING epoch), written AS (\
                   INSERT INTO epoch_journal (epoch, ins, n, rows, m, samples) \
                   SELECT epoch, $4, $5, $6, $7, $8 FROM taken ON CONFLICT (epoch) DO NOTHING RETURNING 1) \
                 SELECT epoch, EXISTS (SELECT 1 FROM written) FROM taken"
            );
            let row = journal.columns();
            let journal_values: [(&(dyn ToSql + Sync), Type); 5] = [
                (&row.ins, Type::INT4),
                (&row.n, Type::INT4),
                (&row.rows, Type::BYTEA),
                (&row.m, Type::INT4),
                (&row.samples, Type::BYTEA),
            ];
            let values = [&number_values[..], &journal_values[..]].concat();
            taken(c, writer, &sql, &values).await?
        }
    };
    Ok((number(&row)?, get(&row, 1, AT)?))
}

/// An open number for `journal`, the row of an epoch that a crash cut: its own while that is open. After the release of
/// that number (`Store::free_stopped_writers`) a walk by arrival can have passed it, so the row moves to a new number,
/// open for the lane `live`, in one transaction: a crash after it finds the row under an open number. Unlike `take` it
/// deletes no open row: the others still have journal rows to complete. The second value is `false` when the row of the
/// epoch has other content: another writer wrote it, and it stays.
pub(crate) async fn reopen(
    c: &Client,
    journal: &Journal,
    now_ms: i64,
) -> Result<(u64, bool), Error> {
    let epoch = i64::try_from(journal.epoch).unwrap_or(i64::MAX);
    let name = BodyWriter::Collect(Lane::Live).to_string();
    let days: &[i32] = &[];
    let sql = format!(
        "WITH taken AS ({TAKE_FROM} WHERE NOT EXISTS (SELECT 1 FROM open_epoch WHERE epoch = $4) RETURNING epoch), \
         moved AS (UPDATE epoch_journal AS j SET epoch = taken.epoch FROM taken \
           WHERE j.epoch = $4 AND j.ins = $5 AND j.n = $6 AND j.rows = $7 AND j.m = $8 AND j.samples = $9 \
           RETURNING 1) \
         SELECT coalesce((SELECT epoch FROM taken), $4), \
           EXISTS (SELECT 1 FROM moved) OR NOT EXISTS (SELECT 1 FROM taken)"
    );
    let row = journal.columns();
    let values: [(&(dyn ToSql + Sync), Type); 9] = [
        (&now_ms, Type::INT8),
        (&name, Type::TEXT),
        (&days, Type::INT4_ARRAY),
        (&epoch, Type::INT8),
        (&row.ins, Type::INT4),
        (&row.n, Type::INT4),
        (&row.rows, Type::BYTEA),
        (&row.m, Type::INT4),
        (&row.samples, Type::BYTEA),
    ];
    let row = locked(c, "", &sql, &values).await?;
    Ok((number(&row)?, get(&row, 1, AT)?))
}

const AT: &str = "take an epoch number";

/// The number of the row of a take.
fn number(row: &Row) -> Result<u64, Error> {
    get::<i64>(row, 0, AT).map(|n| u64::try_from(n).unwrap_or(0))
}

/// The one row of `sql`, the statement of a take by `writer`, in a transaction that holds the lock `epoch_number`.
async fn taken(
    c: &Client,
    writer: BodyWriter,
    sql: &str,
    values: &[(&(dyn ToSql + Sync), Type)],
) -> Result<Row, Error> {
    let lost = match writer {
        BodyWriter::Collect(lane) => format!(
            "WITH lost AS (DELETE FROM open_epoch WHERE writer = '{}' RETURNING epoch) \
             DELETE FROM epoch_journal AS j USING lost WHERE j.epoch = lost.epoch",
            lane.as_str()
        ),
        BodyWriter::Import(_) => String::new(),
    };
    locked(c, &lost, sql, values).await
}

/// The one row of `sql` in a transaction that takes the lock `epoch_number`, then runs `first`.
async fn locked(
    c: &Client,
    first: &str,
    sql: &str,
    values: &[(&(dyn ToSql + Sync), Type)],
) -> Result<Row, Error> {
    let begin = format!(
        "BEGIN; SELECT pg_advisory_xact_lock({}); {first}",
        Key::EPOCH_NUMBER.sql()
    );
    // The three requests go out in this order, none waits for the answer before it: a client that stalls holds the
    // lock, and with it the takes of every other writer, for no longer than the server needs.
    let (begun, row, committed) = tokio::join!(
        biased;
        c.batch_execute(&begin),
        c.query_typed_one(sql, values),
        c.batch_execute("COMMIT"),
    );
    begun.map_err(pg_error(AT))?;
    let row = row.map_err(pg_error(AT))?;
    committed.map_err(pg_error(AT))?;
    Ok(row)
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

/// The oldest open number of each lane of collect, the ms of its seal or later; `None` with none.
pub(crate) async fn of_collect(c: &impl GenericClient) -> Result<Lanes<Option<i64>>, Error> {
    let at = "read the open epochs of collect";
    let sql = "SELECT min(epoch) FILTER (WHERE writer = 'live'), min(epoch) FILTER (WHERE writer = 'bulk') \
               FROM open_epoch";
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    Ok(Lanes {
        live: get(&row, 0, at)?,
        bulk: get(&row, 1, at)?,
    })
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
/// (docs/spec/data.md#locators), and until then a read by a locator says that the day is incomplete. The marks go in
/// the order of `Writer::mark_days`: an epoch of collect that marks the same days waits for them, never in a cycle.
pub async fn release(c: &impl GenericClient, writer: BodyWriter) -> Result<u64, Error> {
    let at = format!("release the epoch numbers of {writer}");
    let row = c
        .query_one(
            "WITH gone AS (DELETE FROM open_epoch WHERE writer = $1 RETURNING epoch, days), \
             marks AS (INSERT INTO marked_day (tbl, ins, since) \
               SELECT tbl, ins, to_timestamp(min(epoch) / 1000.0) \
               FROM gone, unnest(days) AS ins, unnest($2::text[]) AS tbl GROUP BY tbl, ins \
               ORDER BY ins, tbl COLLATE \"C\" \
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
