//! `live_journal`: the epochs of live that a sync of the disk of ClickHouse has not covered yet, whole
//! (docs/spec/flow.md#one-sync). `open_epoch::take_whole` writes the rows with the number, in the commit that makes the
//! epoch safe; the epoch transaction says that it is acknowledged; and a later one deletes the rows after a sync.

use futures_util::TryStreamExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_postgres::GenericClient;

use super::get;
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::{Error, pg_error};

/// The most bytes of one row: PostgreSQL holds up to four times a row in memory while it writes or reads it.
const PART: usize = 1 << 20;

/// An epoch of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub epoch: u64,
    /// It has its `batch` row.
    pub is_acked: bool,
    /// The bytes of its rows.
    pub bytes: u64,
}

/// `value` as `whole` holds it.
pub(crate) fn pack(value: &impl Serialize) -> std::io::Result<Vec<u8>> {
    let mut out = zstd::Encoder::new(Vec::new(), 0)?;
    serde_json::to_writer(&mut out, value)?;
    out.finish()
}

pub(crate) fn unpack<T: DeserializeOwned>(whole: &[u8]) -> std::io::Result<T> {
    let plain = std::io::BufReader::new(zstd::Decoder::new(whole)?);
    Ok(serde_json::from_reader(plain)?)
}

/// The cuts of `whole`, one for each row of its epoch.
pub(super) fn parts(whole: &[u8]) -> std::slice::Chunks<'_, u8> {
    whole.chunks(PART)
}

/// The epochs of the table, by number.
pub(crate) async fn list(c: &impl GenericClient) -> Result<Vec<Held>, Error> {
    let at = "read the journal of live";
    let sql = "SELECT epoch, bool_and(acked), sum(octet_length(whole))::bigint FROM live_journal \
               GROUP BY epoch ORDER BY epoch";
    let rows = c.query(sql, &[]).await.map_err(pg_error(at))?;
    rows.iter()
        .map(|row| {
            Ok(Held {
                epoch: number(get(row, 0, at)?),
                is_acked: get(row, 1, at)?,
                bytes: number(get(row, 2, at)?),
            })
        })
        .collect()
}

/// The value that `pack` made of `epoch`; `None` when it has no row: a call covered it. One statement deletes all rows of
/// an epoch, so one that lacks only some of them, or whose bytes are no such value, is an error that names it.
pub(crate) async fn read<T: DeserializeOwned>(
    c: &impl GenericClient,
    epoch: u64,
) -> Result<Option<T>, Error> {
    let at = format!("read epoch {epoch} of the journal of live");
    // Put together here: joined by PostgreSQL, an epoch of 50 MB is over its part of the memory.
    let sql = "SELECT parts, whole FROM live_journal WHERE epoch = $1 ORDER BY part";
    let rows = c.query_raw(sql, &[&key(epoch)]).await;
    let mut rows = std::pin::pin!(rows.map_err(pg_error(at.clone()))?);
    let (mut whole, mut missing) = (Vec::new(), None);
    while let Some(row) = rows.try_next().await.map_err(pg_error(at.clone()))? {
        let parts: i32 = get(&row, 0, &at)?;
        missing = Some(missing.unwrap_or(parts) - 1);
        whole.extend_from_slice(get::<&[u8]>(&row, 1, &at)?);
    }
    let unread = |why: String| Error::DiskSync {
        reason: format!("{at}: {why}"),
    };
    match missing {
        None => Ok(None),
        Some(0) => unpack(&whole).map(Some).map_err(|e| unread(e.to_string())),
        Some(_) => Err(unread("a row is missing".to_owned())),
    }
}

/// Whether `epoch` has a row.
pub(crate) async fn holds(c: &impl GenericClient, epoch: u64) -> Result<bool, Error> {
    let at = "look for an epoch in the journal of live";
    let sql = "SELECT EXISTS (SELECT FROM live_journal WHERE epoch = $1)";
    let row = c.query_one(sql, &[&key(epoch)]).await;
    get(&row.map_err(pg_error(at))?, 0, at)
}

/// `epoch` is acknowledged; `false`: it has no row.
pub(crate) async fn acknowledge(c: &impl GenericClient, epoch: u64) -> Result<bool, Error> {
    let sql = "UPDATE live_journal SET acked = true WHERE epoch = $1";
    let rows = c.execute(sql, &[&key(epoch)]).await;
    rows.map(|n| n > 0)
        .map_err(pg_error("acknowledge an epoch in the journal of live"))
}

/// Deletes the rows of `epochs`: they are on the disk of ClickHouse.
pub(crate) async fn delete(c: &impl GenericClient, epochs: &[u64]) -> Result<(), Error> {
    if epochs.is_empty() {
        return Ok(());
    }
    let epochs: Vec<i64> = epochs.iter().map(|&e| key(e)).collect();
    c.execute("DELETE FROM live_journal WHERE epoch = ANY($1)", &[&epochs])
        .await
        .map(drop)
        .map_err(pg_error("delete epochs of the journal of live"))
}

/// What waits for a sync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unsynced {
    /// The number of the oldest epoch: Unix ms of its seal, or a little later. `None` with no epoch.
    pub oldest: Option<i64>,
    pub bytes: u64,
}

impl Coordination {
    pub async fn unsynced(&self) -> Result<Unsynced, Error> {
        self.run(Again::Always, |c| async move {
            let read = unsynced(&c).await;
            (c, read)
        })
        .await
    }
}

pub(crate) async fn unsynced(c: &impl GenericClient) -> Result<Unsynced, Error> {
    let at = "read what waits for a sync of the disk";
    let sql = "SELECT min(epoch), coalesce(sum(octet_length(whole)), 0)::bigint FROM live_journal";
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    Ok(Unsynced {
        oldest: get(&row, 0, at)?,
        bytes: number(get(&row, 1, at)?),
    })
}

fn key(epoch: u64) -> i64 {
    i64::try_from(epoch).unwrap_or(i64::MAX)
}

fn number(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}
