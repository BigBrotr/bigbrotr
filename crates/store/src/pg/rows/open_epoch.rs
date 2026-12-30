//! `open_epoch`: one row per epoch number that a writer of bodies took and that is not acknowledged
//! (docs/spec/flow.md#epoch-number). A writer takes the number at the seal, the transaction of the acknowledgement
//! deletes its row beside the new `batch` row, and a number with no acknowledgement is released only after its writer
//! has stopped (docs/spec/data.md#writer-stopped).

use std::error::Error as StdError;
use std::fmt;
use std::num::NonZeroU16;

use futures_util::future::join_all;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{FromSql, ToSql, Type};
use tokio_postgres::{Client, GenericClient, Row};

use super::epoch_journal::{self, Held, Journal};
use super::{get, live_journal};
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
const TAKE_FROM: &str = "INSERT INTO open_epoch (epoch, writer, authors) \
     SELECT greatest($1, 1, 1 + (SELECT max(epoch) FROM batch), 1 + (SELECT max(epoch) FROM open_epoch)), $2, $3";

/// Takes the number of an epoch that `writer` sealed at `seal_ms` (`TAKE_FROM`). The lock `epoch_number` is held before
/// the statement that computes the number starts, so that statement reads every take that ended before it.
///
/// A lane of collect first deletes its own open rows, with their journal rows: it has one chain in flight, so a row of
/// it that is left at a seal is that of a take whose answer was lost, and nothing was sent under it. So its take runs
/// on the connection that holds the lock of the lane.
///
/// `authors`: the public keys of the bodies of an import block, each once, sorted, one after the other. With them the
/// rows of `by_arrival` name the keys of these bodies, when the block is cut (`doubt::Blocks`); none for collect, whose
/// journal has the keys.
///
/// After an error the transaction can be open or committed: the caller closes the connection, or ends.
pub async fn take(
    c: &Client,
    writer: BodyWriter,
    seal_ms: i64,
    authors: &[u8],
) -> Result<u64, Error> {
    let name = writer.to_string();
    let values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&seal_ms, Type::INT8),
        (&name, Type::TEXT),
        (&authors, Type::BYTEA),
    ];
    let sql = format!("{TAKE_FROM} RETURNING epoch");
    let (row, _) = locked(c, &lost(writer), &sql, &values, "", &[]).await?;
    number(&row)
}

/// `take` of a lane of collect, with the `epoch_journal` rows of the epoch under the number that it gives, in the same
/// transaction: one commit for all. `journal`: `None` for an epoch with neither body nor sample; its number is
/// not read. `CollectLocked` when another writer has journal rows under that number, which stay; none of this epoch is
/// written then.
pub(crate) async fn take_with_journal(
    c: &Client,
    lane: Lane,
    seal_ms: i64,
    journal: Option<&Journal>,
) -> Result<(u64, Option<Held>), Error> {
    let writer = BodyWriter::Collect(lane);
    let name = writer.to_string();
    let authors: &[u8] = &[];
    let sql = format!(
        "WITH taken AS ({TAKE_FROM} RETURNING epoch) SELECT epoch, \
         NOT EXISTS (SELECT 1 FROM epoch_journal AS j WHERE j.epoch = taken.epoch) FROM taken"
    );
    let values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&seal_ms, Type::INT8),
        (&name, Type::TEXT),
        (&authors, Type::BYTEA),
    ];
    let columns: Vec<_> = journal.into_iter().flat_map(Journal::columns).collect();
    let rows: Vec<Vec<(&(dyn ToSql + Sync), Type)>> = columns
        .iter()
        .map(|row| {
            let mut values: Vec<(&(dyn ToSql + Sync), Type)> = vec![(&name, Type::TEXT)];
            values.extend(row.values().into_iter().zip(epoch_journal::Columns::TYPES));
            values
        })
        .collect();
    let (row, written) = locked(c, &lost(writer), &sql, &values, ROW, &rows).await?;
    if !(written && get(&row, 1, AT)?) {
        return Err(Error::CollectLocked);
    }
    let epoch = number(&row)?;
    let rows = columns.iter().map(epoch_journal::Columns::digest).collect();
    Ok((epoch, journal.map(|_| Held { epoch, rows })))
}

/// `take` of the lane live, with its epoch `whole` in `live_journal` under the number that it gives, in the same
/// transaction: with this commit the epoch is safe (docs/spec/flow.md#one-sync). `whole` as `live_journal::pack` made
/// it, `None` for an epoch with no row and no cursor move; `ins`: its insert day. `CollectLocked` as for
/// `take_with_journal`.
pub(crate) async fn take_whole(
    c: &Client,
    seal_ms: i64,
    ins: u16,
    whole: Option<&[u8]>,
) -> Result<u64, Error> {
    let writer = BodyWriter::Collect(Lane::Live);
    let (name, ins) = (writer.to_string(), i32::from(ins));
    let authors: &[u8] = &[];
    let sql = format!("{TAKE_FROM} RETURNING epoch");
    let values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&seal_ms, Type::INT8),
        (&name, Type::TEXT),
        (&authors, Type::BYTEA),
    ];
    let parts: Vec<&[u8]> = whole.map_or(Vec::new(), |w| live_journal::parts(w).collect());
    let n = i32::try_from(parts.len()).unwrap_or(i32::MAX);
    let numbered: Vec<(i32, &[u8])> = (0..).zip(parts).collect();
    let rows: Vec<Vec<(&(dyn ToSql + Sync), Type)>> = numbered
        .iter()
        .map(|(part, bytes)| -> Vec<(&(dyn ToSql + Sync), Type)> {
            vec![
                (&name, Type::TEXT),
                (part, Type::INT4),
                (&n, Type::INT4),
                (&ins, Type::INT4),
                (bytes, Type::BYTEA),
            ]
        })
        .collect();
    let row = "INSERT INTO live_journal (epoch, part, parts, ins, whole) \
               SELECT epoch, $2, $3, $4, $5 FROM open_epoch WHERE writer = $1";
    let (taken, written) = locked(c, &lost(writer), &sql, &values, row, &rows).await?;
    if !written {
        return Err(Error::CollectLocked);
    }
    number(&taken)
}

/// An open number of live for an epoch of `live_journal` that is sent again: a walk by arrival can have passed its own.
/// Unlike `take` it deletes no open row: before the first epoch of a run the epoch that a crash cut has one.
pub(crate) async fn take_again(c: &Client, now_ms: i64) -> Result<u64, Error> {
    let name = BodyWriter::Collect(Lane::Live).to_string();
    let authors: &[u8] = &[];
    let values: [(&(dyn ToSql + Sync), Type); 3] = [
        (&now_ms, Type::INT8),
        (&name, Type::TEXT),
        (&authors, Type::BYTEA),
    ];
    let sql = format!("{TAKE_FROM} RETURNING epoch");
    let (row, _) = locked(c, "", &sql, &values, "", &[]).await?;
    number(&row)
}

/// Whether `epoch` is open.
pub(crate) async fn is_open(c: &impl GenericClient, epoch: u64) -> Result<bool, Error> {
    let at = "look for an open epoch number";
    let epoch = i64::try_from(epoch).unwrap_or(i64::MAX);
    let sql = "SELECT EXISTS (SELECT FROM open_epoch WHERE epoch = $1)";
    let row = c.query_one(sql, &[&epoch]).await.map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// An open number for `held`, the journal rows of an epoch that a crash cut: its own while that is open. After the
/// release of that number (`Store::free_stopped_writers`) a walk by arrival can have passed it, so the rows move to a
/// new number, open for the lane `live`, in one transaction: a crash after it finds the rows under an open number.
/// Unlike `take` it deletes no open row: the others still have journal rows to complete. `CollectLocked` when the rows
/// of the epoch have other content: another writer wrote them, and they stay.
pub(crate) async fn reopen(c: &Client, held: Held, now_ms: i64) -> Result<Held, Error> {
    let epoch = i64::try_from(held.epoch).unwrap_or(i64::MAX);
    let name = BodyWriter::Collect(Lane::Live).to_string();
    let authors: &[u8] = &[];
    let digests = held.digests();
    // Locked before the statement reads them: what it compares is what it moves.
    let lock = format!("SELECT FROM epoch_journal WHERE epoch = {epoch} ORDER BY part FOR UPDATE");
    let sql = format!(
        "WITH own AS (SELECT count(*) = cardinality($5::bytea[]) AS whole FROM epoch_journal AS j \
           JOIN unnest($5::bytea[]) WITH ORDINALITY AS o (digest, nr) \
             ON j.part = o.nr - 1 AND {digest} = o.digest \
           WHERE j.epoch = $4), \
         taken AS ({TAKE_FROM} FROM own \
           WHERE own.whole AND NOT EXISTS (SELECT 1 FROM open_epoch WHERE epoch = $4) RETURNING epoch), \
         moved AS (UPDATE epoch_journal AS j SET epoch = taken.epoch FROM taken WHERE j.epoch = $4) \
         SELECT coalesce((SELECT epoch FROM taken), $4), own.whole FROM own",
        digest = epoch_journal::DIGEST,
    );
    let values: [(&(dyn ToSql + Sync), Type); 5] = [
        (&now_ms, Type::INT8),
        (&name, Type::TEXT),
        (&authors, Type::BYTEA),
        (&epoch, Type::INT8),
        (&digests, Type::BYTEA_ARRAY),
    ];
    let (row, _) = locked(c, &lock, &sql, &values, "", &[]).await?;
    if !get::<bool>(&row, 1, AT)? {
        return Err(Error::CollectLocked);
    }
    Ok(Held {
        epoch: number(&row)?,
        ..held
    })
}

const AT: &str = "take an epoch number";

/// The number of the row of a take.
fn number(row: &Row) -> Result<u64, Error> {
    get::<i64>(row, 0, AT).map(|n| u64::try_from(n).unwrap_or(0))
}

/// Deletes the open rows that a take of `writer`, a lane of collect, left when its answer was lost, with their journal
/// rows. Nothing for an import.
fn lost(writer: BodyWriter) -> String {
    match writer {
        BodyWriter::Collect(lane) => format!(
            "WITH lost AS (DELETE FROM open_epoch WHERE writer = '{}' RETURNING epoch), \
             live AS (DELETE FROM live_journal AS j USING lost WHERE j.epoch = lost.epoch) \
             DELETE FROM epoch_journal AS j USING lost WHERE j.epoch = lost.epoch",
            lane.as_str()
        ),
        BodyWriter::Import(_) => String::new(),
    }
}

const ROW: &str = "INSERT INTO epoch_journal (epoch, part, parts, ins, n, rows, m, samples) \
     SELECT epoch, $2, $3, $4, $5, $6, $7, $8 FROM open_epoch WHERE writer = $1";

/// The one row of `sql` in a transaction that takes the lock `epoch_number`, then runs `first`. After `sql` it writes
/// `journal` with the statement `row`, each the name of a lane and the columns of a journal row, under the open number
/// of that lane: `sql` took it. The second value is `false` when a row of that number and part is there: nothing is
/// committed.
async fn locked(
    c: &Client,
    first: &str,
    sql: &str,
    values: &[(&(dyn ToSql + Sync), Type)],
    row: &str,
    journal: &[Vec<(&(dyn ToSql + Sync), Type)>],
) -> Result<(Row, bool), Error> {
    let begin = format!(
        "BEGIN; SELECT pg_advisory_xact_lock({}); {first}",
        Key::EPOCH_NUMBER.sql()
    );
    // The requests go out in this order, and none waits for the answer before it: a client that stalls holds the lock,
    // and with it the takes of every other writer, for no longer than the server needs. `COMMIT` alone waits for the
    // answers of the journal rows, so no order of theirs can put one after it.
    let rows = async {
        let written = join_all(journal.iter().map(|values| c.execute_typed(row, values))).await;
        (written, c.batch_execute("COMMIT").await)
    };
    let (begun, row, (written, committed)) = tokio::join!(
        biased;
        c.batch_execute(&begin),
        c.query_typed_one(sql, values),
        rows,
    );
    begun.map_err(pg_error(AT))?;
    let row = row.map_err(pg_error(AT))?;
    // The first error is the cause: after it the transaction takes no statement.
    let written = match written.into_iter().collect::<Result<Vec<u64>, _>>() {
        Ok(_) => true,
        Err(e) if e.code() == Some(&SqlState::UNIQUE_VIOLATION) => false,
        Err(e) => return Err(pg_error(AT)(e)),
    };
    committed.map_err(pg_error(AT))?;
    Ok((row, written))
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

/// The open numbers of `writer`.
pub(crate) async fn of_writer(
    c: &impl GenericClient,
    writer: BodyWriter,
) -> Result<Vec<i64>, Error> {
    let at = "read the open numbers of a writer";
    let sql = "SELECT epoch FROM open_epoch WHERE writer = $1 ORDER BY epoch";
    let rows = c.query(sql, &[&writer.to_string()]).await;
    let rows = rows.map_err(pg_error(at))?;
    rows.iter().map(|r| get(r, 0, at)).collect()
}

/// The `authors` of the open number `epoch` (`take`); none when it is no longer open.
pub(crate) async fn authors(c: &impl GenericClient, epoch: i64) -> Result<Vec<u8>, Error> {
    let at = "read the authors of an open number";
    let sql = "SELECT authors FROM open_epoch WHERE epoch = $1";
    let row = c.query_opt(sql, &[&epoch]).await.map_err(pg_error(at))?;
    row.map_or(Ok(Vec::new()), |r| get(&r, 0, at))
}

/// The open numbers of every import.
pub(crate) async fn of_imports(c: &impl GenericClient) -> Result<Vec<u64>, Error> {
    let at = "read the open numbers of the imports";
    let sql = "SELECT epoch FROM open_epoch WHERE starts_with(writer, 'import:')";
    let rows = c.query(sql, &[]).await.map_err(pg_error(at))?;
    let number = |r| get::<i64>(r, 0, at).map(|n| u64::try_from(n).unwrap_or(0));
    rows.iter().map(number).collect()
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
/// For an import only after its `doubt::Blocks`: from here on nothing names the bodies whose locator rows a stop can have
/// cut.
pub async fn release(c: &impl GenericClient, writer: BodyWriter) -> Result<u64, Error> {
    let at = format!("release the epoch numbers of {writer}");
    c.execute(
        "DELETE FROM open_epoch WHERE writer = $1",
        &[&writer.to_string()],
    )
    .await
    .map_err(pg_error(at))
}

/// The epochs that a look at a locator cannot count on (`locator::Look`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unfinished {
    /// The open numbers.
    pub(crate) open: Vec<i64>,
    /// The highest number that was taken; 0 before the first. An epoch that began later has a higher one.
    pub(crate) last: i64,
}

pub(crate) async fn unfinished(c: &impl GenericClient) -> Result<Unfinished, Error> {
    let at = "read the epochs that are not acknowledged";
    let sql = "SELECT coalesce(array_agg(epoch ORDER BY epoch), '{}'), \
               greatest(max(epoch), (SELECT max(epoch) FROM batch), 0) FROM open_epoch";
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    Ok(Unfinished {
        open: get(&row, 0, at)?,
        last: get(&row, 1, at)?,
    })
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
