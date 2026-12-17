//! `epoch_journal`: the sightings of one epoch of collect whose bodies are written and that is not acknowledged
//! (docs/spec/flow.md#epoch). The writer of collect writes the row before the `events` step, the epoch transaction
//! deletes it, and the start of collect writes the sightings of a row that a crash left
//! (docs/spec/collect.md#start-stop-crash, step 3.0).

use tokio_postgres::GenericClient;
use tokio_postgres::types::{FromSql, Type};

use super::{BoxError, get};
use crate::{Error, pg_error};

/// The bytes of one entry in `rows`.
const ENTRY_BYTES: usize = 2 + 32 + 8 + 32 + 4 + 1 + 8;

/// One sighting of the epoch: the `events` key of its body, and its `relay`, `method` and `first_seen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub kind: u16,
    pub pubkey: [u8; 32],
    pub created_at: u64,
    pub id: [u8; 32],
    pub relay: u32,
    /// The stored `method` number of `sightings` (docs/spec/data.md#sightings).
    pub method: i8,
    /// Milliseconds.
    pub first_seen: i64,
}

/// One row: the epoch, the insert day of its sightings, and its entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub epoch: u64,
    pub ins: u16,
    pub entries: Vec<Entry>,
}

/// The `rows` bytes of `entries`, little-endian, in the order of `ENTRY_BYTES`.
fn encode(entries: &[Entry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * ENTRY_BYTES);
    for e in entries {
        out.extend_from_slice(&e.kind.to_le_bytes());
        out.extend_from_slice(&e.pubkey);
        out.extend_from_slice(&e.created_at.to_le_bytes());
        out.extend_from_slice(&e.id);
        out.extend_from_slice(&e.relay.to_le_bytes());
        out.extend_from_slice(&e.method.to_le_bytes());
        out.extend_from_slice(&e.first_seen.to_le_bytes());
    }
    out
}

/// Writes the row of `epoch`. `false` when a row of that epoch with other content is there: another writer wrote it
/// (a writer opened earlier does not see rows written after its open), and only the completion of collect may take it.
/// A row with the same content is this writer's own from an earlier try of the epoch, or a twin that holds the same
/// sightings: either one is taken as written.
pub async fn write(
    c: &impl GenericClient,
    epoch: u64,
    ins: u16,
    entries: &[Entry],
) -> Result<bool, Error> {
    // An epoch holds at most 1,000,000 sightings (docs/spec/flow.md#epoch), so `n` fits; a count that did not would
    // disagree with the bytes, and `read` refuses such a row.
    let n = i32::try_from(entries.len()).unwrap_or(i32::MAX);
    // The tries of one epoch send the same `Epoch`, so their rows are equal byte for byte. The no-op update makes the
    // count 1 for such a row; the WHERE leaves a foreign row as it is, with a count of 0.
    let written = c
        .execute(
            "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (epoch) DO UPDATE SET n = EXCLUDED.n \
             WHERE epoch_journal.ins = EXCLUDED.ins AND epoch_journal.n = EXCLUDED.n \
             AND epoch_journal.rows = EXCLUDED.rows",
            &[&key(epoch), &i32::from(ins), &n, &encode(entries)],
        )
        .await
        .map_err(pg_error("write the epoch journal"))?;
    Ok(written == 1)
}

/// Every row, by epoch. A row whose `rows` does not hold `n` entries of `ENTRY_BYTES`, or whose epoch or `ins` is out
/// of range, is an error that names its epoch: nothing of a torn row is taken for a sighting.
pub async fn read(c: &impl GenericClient) -> Result<Vec<Journal>, Error> {
    // `n` travels in front of the bytes, so one value of the row decides whether they agree.
    let rows = c
        .query(
            "SELECT epoch, ins, int4send(n) || rows FROM epoch_journal ORDER BY epoch",
            &[],
        )
        .await
        .map_err(pg_error("read the epoch journal"))?;
    rows.iter()
        .map(|r| {
            let number: i64 = get(r, 0, "read the epoch journal")?;
            let at = format!("read the journal row of epoch {number}");
            let Number(epoch) = get(r, 0, &at)?;
            let Day(ins) = get(r, 1, &at)?;
            let Entries(entries) = get(r, 2, &at)?;
            Ok(Journal {
                epoch,
                ins,
                entries,
            })
        })
        .collect()
}

/// The highest epoch of a row, 0 with none: a writer numbers its epochs above it.
pub async fn max_epoch(c: &impl GenericClient) -> Result<u64, Error> {
    let at = "read the last journaled epoch";
    let max: i64 = c
        .query_one("SELECT coalesce(max(epoch), 0) FROM epoch_journal", &[])
        .await
        .map_err(pg_error(at))?
        .get(0);
    Ok(u64::try_from(max).unwrap_or(0))
}

/// Deletes the row of `epoch` that holds `ins` and `entries`: the row that `write` made, or the one that `read` gave.
/// `false` when a row of that epoch with other content is there, which stays: another writer wrote it after this one
/// wrote or read its own. `true` when no row of the epoch is left.
pub async fn delete(
    c: &impl GenericClient,
    epoch: u64,
    ins: u16,
    entries: &[Entry],
) -> Result<bool, Error> {
    let n = i32::try_from(entries.len()).unwrap_or(i32::MAX);
    // The SELECT reads the table as it was before the DELETE of its own statement: with no row deleted, it says
    // whether a row of the epoch is there.
    let gone = c
        .query_one(
            "WITH gone AS (DELETE FROM epoch_journal \
             WHERE epoch = $1 AND ins = $2 AND n = $3 AND rows = $4 RETURNING 1) \
             SELECT EXISTS (SELECT 1 FROM gone) OR NOT EXISTS (SELECT 1 FROM epoch_journal WHERE epoch = $1)",
            &[&key(epoch), &i32::from(ins), &n, &encode(entries)],
        )
        .await
        .map_err(pg_error("delete the epoch journal row"))?;
    Ok(gone.get(0))
}

/// Whether no row of `epoch` is there. The writer asks it for an epoch with no entry, for which it writes no row: a
/// row of that number is another writer's.
pub async fn absent(c: &impl GenericClient, epoch: u64) -> Result<bool, Error> {
    let absent = c
        .query_one(
            "SELECT NOT EXISTS (SELECT 1 FROM epoch_journal WHERE epoch = $1)",
            &[&key(epoch)],
        )
        .await
        .map_err(pg_error("read the epoch journal row"))?;
    Ok(absent.get(0))
}

fn key(epoch: u64) -> i64 {
    i64::try_from(epoch).unwrap_or(i64::MAX)
}

/// An epoch number of the row: never negative, else the read fails.
struct Number(u64);

impl<'a> FromSql<'a> for Number {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Number, BoxError> {
        Ok(Number(u64::try_from(i64::from_sql(ty, raw)?)?))
    }

    fn accepts(ty: &Type) -> bool {
        <i64 as FromSql>::accepts(ty)
    }
}

/// An insert day of the row: 0 to 65,535, the `UInt16` of `ins` in ClickHouse, else the read fails.
struct Day(u16);

impl<'a> FromSql<'a> for Day {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Day, BoxError> {
        Ok(Day(u16::try_from(i32::from_sql(ty, raw)?)?))
    }

    fn accepts(ty: &Type) -> bool {
        <i32 as FromSql>::accepts(ty)
    }
}

/// `n` (4 bytes, big-endian, as `int4send` gives it), then `n` entries of `ENTRY_BYTES`: else the read fails.
struct Entries(Vec<Entry>);

impl<'a> FromSql<'a> for Entries {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Entries, BoxError> {
        let bytes = <&[u8] as FromSql>::from_sql(ty, raw)?;
        let (n, rows) = bytes.split_first_chunk::<4>().ok_or("no entry count")?;
        let n = usize::try_from(i32::from_be_bytes(*n)).map_err(|_| "a negative entry count")?;
        if n.checked_mul(ENTRY_BYTES) != Some(rows.len()) {
            return Err(format!(
                "{n} entries in {} bytes, not {ENTRY_BYTES} bytes each",
                rows.len()
            )
            .into());
        }
        Ok(Entries(
            rows.as_chunks::<ENTRY_BYTES>()
                .0
                .iter()
                .map(entry)
                .collect(),
        ))
    }

    fn accepts(ty: &Type) -> bool {
        <&[u8] as FromSql>::accepts(ty)
    }
}

/// One entry of exactly `ENTRY_BYTES`: the cuts of `encode`.
fn entry(b: &[u8; ENTRY_BYTES]) -> Entry {
    let cut = |from: usize, to: usize| &b[from..to];
    let fixed = |from: usize| -> [u8; 32] { cut(from, from + 32).try_into().unwrap_or([0; 32]) };
    Entry {
        kind: u16::from_le_bytes(cut(0, 2).try_into().unwrap_or_default()),
        pubkey: fixed(2),
        created_at: u64::from_le_bytes(cut(34, 42).try_into().unwrap_or_default()),
        id: fixed(42),
        relay: u32::from_le_bytes(cut(74, 78).try_into().unwrap_or_default()),
        method: i8::from_le_bytes(cut(78, 79).try_into().unwrap_or_default()),
        first_seen: i64::from_le_bytes(cut(79, 87).try_into().unwrap_or_default()),
    }
}
