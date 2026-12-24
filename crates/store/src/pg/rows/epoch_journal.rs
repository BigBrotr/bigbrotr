//! `epoch_journal`: the bodies, the sightings and the `samples` rows of one epoch of collect that is written and
//! not acknowledged (docs/spec/flow.md#epoch, docs/spec/data.md#postgresql). The writer of collect writes the row
//! before the `events` step, the epoch transaction deletes it, and the start of collect writes what a row that a crash
//! left holds (docs/spec/collect.md#start-stop-crash, step 3.0).

use tokio_postgres::GenericClient;
use tokio_postgres::types::{FromSql, Type};

use super::{BoxError, get};
use crate::{Error, pg_error};

/// A body row of the epoch with one sighting of it: the `events` key of the body, `relay`, `method` and `first_seen` of
/// the sighting, and the `level` at which the body arrives. A body with no sighting in the epoch (provenance `off`) has
/// one entry with `NO_RELAY`.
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
    /// The `events.level` of the body when it is the first one of its id or a richer one: once `events` holds that
    /// level, the body has arrived (docs/spec/api.md#arrival). `NO_ARRIVAL` for a body that the store held before the
    /// epoch.
    pub level: i8,
}

/// The `level` of an entry whose body is no arrival: the stored levels start at 10.
pub const NO_ARRIVAL: i8 = 0;

/// The `relay` of an entry with no sighting: the ids of the registry start at 1.
pub const NO_RELAY: u32 = 0;

impl Entry {
    /// Whether the entry holds a sighting.
    pub fn sighted(&self) -> bool {
        self.relay != NO_RELAY
    }
}

/// One `samples` row of the epoch (docs/spec/data.md#samples) with its stored values; its `ins` is the `ins` of the
/// journal row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sample {
    pub relay: u32,
    pub session: u64,
    pub id: [u8; 32],
    pub created_at: u64,
    pub kind: u16,
    /// The stored `claim` number of `samples`.
    pub claim: i8,
    /// The stored `outcome` number of `samples`.
    pub outcome: i8,
    /// The last request for the id, in milliseconds.
    pub asked_at: i64,
}

/// One row: the epoch, the insert day of its sightings and samples, its entries and its samples. A row written before
/// the samples columns has no sample.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub epoch: u64,
    pub ins: u16,
    pub entries: Vec<Entry>,
    pub samples: Vec<Sample>,
}

impl Journal {
    /// The columns of its row but the number.
    pub(super) fn columns(&self) -> Columns {
        Columns::of(self.ins, &self.entries, &self.samples)
    }
}

/// The columns of a row but the number: the insert day, and the count and the bytes of the entries and of the samples.
pub(super) struct Columns {
    pub ins: i32,
    pub n: i32,
    pub rows: Vec<u8>,
    pub m: i32,
    pub samples: Vec<u8>,
}

impl Columns {
    fn of(ins: u16, entries: &[Entry], samples: &[Sample]) -> Columns {
        Columns {
            ins: i32::from(ins),
            n: count(entries),
            rows: encode(entries),
            m: count(samples),
            samples: encode(samples),
        }
    }
}

/// A value of fixed size in the bytes of a row, little-endian, in the order of its fields: an entry in `rows`, a
/// sample in `samples` (docs/spec/data.md#postgresql).
trait Packed: Sized {
    const BYTES: usize;
    fn put(&self, out: &mut Vec<u8>);
    /// The value of a cut of exactly `BYTES`.
    fn take(c: &mut Cut<'_>) -> Self;
}

impl Packed for Entry {
    const BYTES: usize = 2 + 32 + 8 + 32 + 4 + 1 + 8 + 1;

    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&self.pubkey);
        out.extend_from_slice(&self.created_at.to_le_bytes());
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&self.relay.to_le_bytes());
        out.extend_from_slice(&self.method.to_le_bytes());
        out.extend_from_slice(&self.first_seen.to_le_bytes());
        out.extend_from_slice(&self.level.to_le_bytes());
    }

    fn take(c: &mut Cut<'_>) -> Entry {
        Entry {
            kind: u16::from_le_bytes(c.next()),
            pubkey: c.next(),
            created_at: u64::from_le_bytes(c.next()),
            id: c.next(),
            relay: u32::from_le_bytes(c.next()),
            method: i8::from_le_bytes(c.next()),
            first_seen: i64::from_le_bytes(c.next()),
            level: i8::from_le_bytes(c.next()),
        }
    }
}

impl Packed for Sample {
    const BYTES: usize = 4 + 8 + 32 + 8 + 2 + 1 + 1 + 8;

    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.relay.to_le_bytes());
        out.extend_from_slice(&self.session.to_le_bytes());
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&self.created_at.to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&self.claim.to_le_bytes());
        out.extend_from_slice(&self.outcome.to_le_bytes());
        out.extend_from_slice(&self.asked_at.to_le_bytes());
    }

    fn take(c: &mut Cut<'_>) -> Sample {
        Sample {
            relay: u32::from_le_bytes(c.next()),
            session: u64::from_le_bytes(c.next()),
            id: c.next(),
            created_at: u64::from_le_bytes(c.next()),
            kind: u16::from_le_bytes(c.next()),
            claim: i8::from_le_bytes(c.next()),
            outcome: i8::from_le_bytes(c.next()),
            asked_at: i64::from_le_bytes(c.next()),
        }
    }
}

/// The bytes of one packed value, read field by field from the front.
struct Cut<'a>(&'a [u8]);

impl Cut<'_> {
    /// The next `N` bytes. `take` gets exactly the bytes of its fields, so the zeros of a short cut never appear.
    fn next<const N: usize>(&mut self) -> [u8; N] {
        match self.0.split_first_chunk::<N>() {
            Some((head, rest)) => {
                self.0 = rest;
                *head
            }
            None => [0; N],
        }
    }
}

/// The bytes of `values`, one after the other.
fn encode<T: Packed>(values: &[T]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * T::BYTES);
    for v in values {
        v.put(&mut out);
    }
    out
}

/// The count of a column, as `n` and `m` hold it. An epoch holds at most 1,000,000 rows of one table
/// (docs/spec/flow.md#epoch), so it fits; a count that did not would disagree with the bytes, and `read` refuses such
/// a row.
fn count<T>(values: &[T]) -> i32 {
    i32::try_from(values.len()).unwrap_or(i32::MAX)
}

/// Writes the row of `epoch`. `false` when a row of that epoch with other content is there: another writer wrote it
/// (a writer opened earlier does not see rows written after its open), and only the completion of collect may take it.
/// A row with the same content is this writer's own from an earlier try of the epoch, or a twin that holds the same
/// sightings and samples: either one is taken as written.
pub async fn write(
    c: &impl GenericClient,
    epoch: u64,
    ins: u16,
    entries: &[Entry],
    samples: &[Sample],
) -> Result<bool, Error> {
    // The tries of one epoch send the same `Epoch`, so their rows are equal byte for byte. The no-op update makes the
    // count 1 for such a row; the WHERE leaves a foreign row as it is, with a count of 0.
    let row = Columns::of(ins, entries, samples);
    let written = c
        .execute(
            "INSERT INTO epoch_journal (epoch, ins, n, rows, m, samples) VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (epoch) DO UPDATE SET n = EXCLUDED.n \
             WHERE epoch_journal.ins = EXCLUDED.ins AND epoch_journal.n = EXCLUDED.n \
             AND epoch_journal.rows = EXCLUDED.rows AND epoch_journal.m = EXCLUDED.m \
             AND epoch_journal.samples = EXCLUDED.samples",
            &[
                &key(epoch),
                &row.ins,
                &row.n,
                &row.rows,
                &row.m,
                &row.samples,
            ],
        )
        .await
        .map_err(pg_error("write the epoch journal"))?;
    Ok(written == 1)
}

/// Every row, by epoch. A row whose `rows` does not hold `n` entries, or whose `samples` does not hold `m` samples, or
/// whose epoch or `ins` is out of range, is an error that names its epoch: nothing of a torn row is taken for a
/// sighting or a sample.
pub async fn read(c: &impl GenericClient) -> Result<Vec<Journal>, Error> {
    // Each count travels in front of its bytes, so one value of the row decides whether they agree.
    let rows = c
        .query(
            "SELECT epoch, ins, int4send(n) || rows, int4send(m) || samples FROM epoch_journal ORDER BY epoch",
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
            let Counted(entries) = get(r, 2, &at)?;
            let Counted(samples) = get(r, 3, &at)?;
            Ok(Journal {
                epoch,
                ins,
                entries,
                samples,
            })
        })
        .collect()
}

/// Deletes the row of `epoch` that holds `ins`, `entries` and `samples`: the row that `write` made, or the one that
/// `read` gave. `false` when a row of that epoch with other content is there, which stays: another writer wrote it
/// after this one wrote or read its own. `true` when no row of the epoch is left.
pub async fn delete(
    c: &impl GenericClient,
    epoch: u64,
    ins: u16,
    entries: &[Entry],
    samples: &[Sample],
) -> Result<bool, Error> {
    // The SELECT reads the table as it was before the DELETE of its own statement: with no row deleted, it says
    // whether a row of the epoch is there.
    let row = Columns::of(ins, entries, samples);
    let gone = c
        .query_one(
            "WITH gone AS (DELETE FROM epoch_journal \
             WHERE epoch = $1 AND ins = $2 AND n = $3 AND rows = $4 AND m = $5 AND samples = $6 RETURNING 1) \
             SELECT EXISTS (SELECT 1 FROM gone) OR NOT EXISTS (SELECT 1 FROM epoch_journal WHERE epoch = $1)",
            &[
                &key(epoch),
                &row.ins,
                &row.n,
                &row.rows,
                &row.m,
                &row.samples,
            ],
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

/// A count (4 bytes, big-endian, as `int4send` gives it), then that many values of `T::BYTES`: else the read fails.
struct Counted<T>(Vec<T>);

impl<'a, T: Packed> FromSql<'a> for Counted<T> {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Counted<T>, BoxError> {
        let bytes = <&[u8] as FromSql>::from_sql(ty, raw)?;
        let (n, rows) = bytes.split_first_chunk::<4>().ok_or("no count")?;
        let n = usize::try_from(i32::from_be_bytes(*n)).map_err(|_| "a negative count")?;
        if n.checked_mul(T::BYTES) != Some(rows.len()) {
            return Err(format!(
                "{n} values in {} bytes, not {} bytes each",
                rows.len(),
                T::BYTES
            )
            .into());
        }
        Ok(Counted(
            rows.chunks_exact(T::BYTES)
                .map(|b| T::take(&mut Cut(b)))
                .collect(),
        ))
    }

    fn accepts(ty: &Type) -> bool {
        <&[u8] as FromSql>::accepts(ty)
    }
}
