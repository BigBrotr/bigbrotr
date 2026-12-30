//! `epoch_journal`: the bodies, the sightings and the `samples` rows of one epoch of collect that is written and
//! not acknowledged (docs/spec/flow.md#epoch, docs/spec/data.md#postgresql), in rows of at most `PART` of each. The
//! writer of collect writes the rows before the `events` step, the epoch transaction deletes them, and the start of
//! collect writes what the rows that a crash left hold (docs/spec/collect.md#start-stop-crash, step 3.0).
//!
//! One transaction writes all rows of an epoch, and one deletes them. Each row says how many there are, so a reader
//! never takes a part of an epoch for the whole.

use std::ops::Range;
use std::pin::pin;

use futures_util::StreamExt as _;
use sha2::Digest as _;
use tokio_postgres::types::{FromSql, ToSql, Type};
use tokio_postgres::{GenericClient, Row};

use super::{BoxError, get};
use crate::{Error, pg_error};

/// The most entries, and the most samples, of one row (start value). A backend of PostgreSQL takes up to four times the
/// bytes of a row while it writes or reads it, and an epoch of history can have 77 MB
/// (docs/spec/config.md#shares-measured).
pub const PART: usize = 5_000;

/// The most rows that the start of collect reads at once (start value): 25,000 entries, one insert of each table.
pub const AT_ONCE: usize = 5;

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

/// An epoch, or one row of it: the number, the insert day of its sightings and samples, its entries and its samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub epoch: u64,
    pub ins: u16,
    pub entries: Vec<Entry>,
    pub samples: Vec<Sample>,
}

impl Journal {
    /// The columns of its rows but the number, by `part`: one row for an epoch of at most `PART` entries and samples.
    pub(super) fn columns(&self) -> impl ExactSizeIterator<Item = Columns> {
        let rows = |n: usize| n.div_ceil(PART);
        let parts = rows(self.entries.len())
            .max(rows(self.samples.len()))
            .max(1);
        (0..parts).map(move |part| {
            let (entries, samples) = (cut(&self.entries, part), cut(&self.samples, part));
            Columns {
                part: number(part),
                parts: number(parts),
                ins: i32::from(self.ins),
                n: number(entries.len()),
                rows: encode(entries),
                m: number(samples.len()),
                samples: encode(samples),
            }
        })
    }
}

/// The values of the row `part`.
fn cut<T>(values: &[T], part: usize) -> &[T] {
    values.chunks(PART).nth(part).unwrap_or_default()
}

/// The columns of a row but the number of the epoch: its place among the rows of the epoch, the insert day, and the
/// count and the bytes of the entries and of the samples.
pub(super) struct Columns {
    pub part: i32,
    pub parts: i32,
    pub ins: i32,
    pub n: i32,
    pub rows: Vec<u8>,
    pub m: i32,
    pub samples: Vec<u8>,
}

impl Columns {
    pub(super) const TYPES: [Type; 7] = [
        Type::INT4,
        Type::INT4,
        Type::INT4,
        Type::INT4,
        Type::BYTEA,
        Type::INT4,
        Type::BYTEA,
    ];

    pub(super) fn values(&self) -> [&(dyn ToSql + Sync); 7] {
        [
            &self.part,
            &self.parts,
            &self.ins,
            &self.n,
            &self.rows,
            &self.m,
            &self.samples,
        ]
    }

    pub(super) fn digest(&self) -> Digest {
        digest(
            [self.ins, self.parts, self.n, self.m],
            [&self.rows, &self.samples],
        )
    }
}

/// What a row holds, as its writer or a reader knows it: the SHA-256 of its numbers and of the SHA-256 of its bytes.
type Digest = [u8; 32];

/// `Digest` of the row `j`, as PostgreSQL computes it: with no copy of the bytes.
pub(super) const DIGEST: &str = "sha256(int4send(j.ins) || int4send(j.parts) || int4send(j.n) || int4send(j.m) \
     || sha256(j.rows) || sha256(j.samples))";

/// `numbers`: `ins`, `parts`, `n` and `m`; `bytes`: `rows` and `samples`.
fn digest(numbers: [i32; 4], bytes: [&[u8]; 2]) -> Digest {
    let mut sha = sha2::Sha256::new();
    for number in numbers {
        sha.update(number.to_be_bytes());
    }
    for bytes in bytes {
        sha.update(sha2::Sha256::digest(bytes));
    }
    sha.finalize().into()
}

/// The rows of one epoch, as their writer or a reader knows them: `delete` and `open_epoch::reopen` take these rows
/// and no others, so an epoch that another writer wrote under the same number stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub epoch: u64,
    /// By `part`.
    pub(super) rows: Vec<Digest>,
}

impl Held {
    /// How many rows the epoch has.
    pub fn parts(&self) -> usize {
        self.rows.len()
    }

    /// The digests by `part`, as `$n::bytea[]` binds them.
    pub(super) fn digests(&self) -> Vec<&[u8]> {
        self.rows.iter().map(|d| &d[..]).collect()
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

/// A count as its column holds it. An epoch holds at most 1,000,000 rows of one table (docs/spec/flow.md#epoch), so it
/// fits; a count that did not would disagree with the bytes, and `each` refuses such a row.
fn number(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// Writes the rows of `journal`, all or none: a savepoint in a transaction of the caller, else its own transaction.
/// `None` when a row of that epoch with other content is there: another writer wrote it (a writer opened earlier does
/// not see rows written after its open), and only the completion of collect may take it. Rows with the same content are
/// this writer's own from an earlier try of the epoch, or a twin that holds the same sightings and samples: either ones
/// are taken as written.
pub async fn write(c: &mut impl GenericClient, journal: &Journal) -> Result<Option<Held>, Error> {
    let at = "write the epoch journal";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    let mut rows = Vec::new();
    for row in journal.columns() {
        // The tries of one epoch send the same `Epoch`, so their rows are equal byte for byte. The no-op update makes
        // the count 1 for such a row; the WHERE leaves a foreign row as it is, with a count of 0. An epoch with more or
        // fewer rows differs in `parts`, from its first row on.
        let epoch = key(journal.epoch);
        let mut values: Vec<&(dyn ToSql + Sync)> = vec![&epoch];
        values.extend(row.values());
        let written = tx
            .execute(
                "INSERT INTO epoch_journal (epoch, part, parts, ins, n, rows, m, samples) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (epoch, part) DO UPDATE SET n = EXCLUDED.n \
                 WHERE epoch_journal.parts = EXCLUDED.parts AND epoch_journal.ins = EXCLUDED.ins \
                 AND epoch_journal.n = EXCLUDED.n AND epoch_journal.rows = EXCLUDED.rows \
                 AND epoch_journal.m = EXCLUDED.m AND epoch_journal.samples = EXCLUDED.samples",
                &values,
            )
            .await
            .map_err(pg_error(at))?;
        if written == 0 {
            tx.rollback().await.map_err(pg_error(at))?;
            return Ok(None);
        }
        rows.push(row.digest());
    }
    tx.commit().await.map_err(pg_error(at))?;
    Ok(Some(Held {
        epoch: journal.epoch,
        rows,
    }))
}

/// Reads every row of every epoch, by epoch and part, one at a time: `see` gets each as a `Journal`, and the memory of
/// the read is that of one row. Returns the rows of each epoch. A row whose `rows` does not hold `n` entries, or whose
/// `samples` does not hold `m` samples, whose epoch or `ins` is out of range, or that is not the next of the `parts`
/// rows of its epoch, is an error that names its epoch: nothing of a torn row is taken for a sighting or a sample, and no
/// part of an epoch for the whole.
pub async fn each(
    c: &impl GenericClient,
    mut see: impl FnMut(Journal),
) -> Result<Vec<Held>, Error> {
    const AT: &str = "read the epoch journal";
    // Sorted before the bytes are read: the outer columns are made of one row at a time.
    let sql = format!(
        "SELECT {COLUMNS}, int4send(j.part) || int4send(j.parts) || int4send(j.nr::integer) || int4send(j.found::integer) \
         FROM (SELECT *, row_number() OVER (PARTITION BY epoch ORDER BY part) - 1 AS nr, \
                 count(*) OVER (PARTITION BY epoch) AS found \
               FROM epoch_journal ORDER BY epoch, part) AS j"
    );
    let none: [&(dyn ToSql + Sync); 0] = [];
    let mut rows = pin!(c.query_raw(&sql, none).await.map_err(pg_error(AT))?);
    let mut epochs: Vec<Held> = Vec::new();
    while let Some(row) = rows.next().await {
        let row = row.map_err(pg_error(AT))?;
        let (journal, digest) = decode(&row)?;
        let Place = get(&row, 4, &at(journal.epoch))?;
        match epochs.last_mut() {
            Some(last) if last.epoch == journal.epoch => last.rows.push(digest),
            _ => epochs.push(Held {
                epoch: journal.epoch,
                rows: vec![digest],
            }),
        }
        see(journal);
    }
    Ok(epochs)
}

/// The rows `parts` of `held` as one `Journal`; `None` when they are not there any more as `each` or `write` gave them.
pub async fn rows(
    c: &impl GenericClient,
    held: &Held,
    parts: Range<usize>,
) -> Result<Option<Journal>, Error> {
    let found = c
        .query(
            &format!(
                "SELECT {COLUMNS} FROM epoch_journal AS j \
                 WHERE epoch = $1 AND part >= $2 AND part < $3 ORDER BY part"
            ),
            &[&key(held.epoch), &number(parts.start), &number(parts.end)],
        )
        .await
        .map_err(pg_error("read rows of the epoch journal"))?;
    let mut digests = Vec::with_capacity(found.len());
    let mut joined: Option<Journal> = None;
    for row in &found {
        let (journal, digest) = decode(row)?;
        digests.push(digest);
        match &mut joined {
            Some(joined) => {
                joined.entries.extend(journal.entries);
                joined.samples.extend(journal.samples);
            }
            None => joined = Some(journal),
        }
    }
    Ok(joined.filter(|_| held.rows.get(parts) == Some(&digests[..])))
}

/// The columns that `decode` reads of the row `j`. The counts travel with the lengths of their bytes, so one value of
/// the row decides whether they agree.
const COLUMNS: &str = "j.epoch, int4send(j.ins) || int4send(j.parts) || int4send(j.n) || int4send(j.m) \
     || int4send(octet_length(j.rows)) || int4send(octet_length(j.samples)), j.rows, j.samples";

/// The context of an error of a row: a negative number too.
fn at(epoch: impl std::fmt::Display) -> String {
    format!("read the journal row of epoch {epoch}")
}

fn decode(row: &Row) -> Result<(Journal, Digest), Error> {
    let epoch: i64 = get(row, 0, "read the epoch journal")?;
    let at = at(epoch);
    let Number(epoch) = get(row, 0, &at)?;
    let Head { ins, numbers } = get(row, 1, &at)?;
    let (rows, samples): (&[u8], &[u8]) = (get(row, 2, &at)?, get(row, 3, &at)?);
    let journal = Journal {
        epoch,
        ins,
        entries: values(rows),
        samples: values(samples),
    };
    Ok((journal, digest(numbers, [rows, samples])))
}

/// The values of `bytes`, which holds whole ones (`Head`).
fn values<T: Packed>(bytes: &[u8]) -> Vec<T> {
    let cuts = bytes.chunks_exact(T::BYTES);
    cuts.map(|b| T::take(&mut Cut(b))).collect()
}

/// Deletes the rows of `held`. `false` when a row of that epoch with other content is there: another writer wrote it
/// after this one wrote or read its own. The caller then ends its transaction with no commit, and every row stays.
/// `true` when no row of the epoch is left.
pub async fn delete(c: &impl GenericClient, held: &Held) -> Result<bool, Error> {
    // The SELECT reads the table as it was before the DELETE of its own statement: with no row deleted, it says
    // whether a row of the epoch is there.
    let gone = c
        .query_one(
            &format!(
                "WITH gone AS (DELETE FROM epoch_journal AS j \
                   USING unnest($2::bytea[]) WITH ORDINALITY AS own (digest, nr) \
                   WHERE j.epoch = $1 AND j.part = own.nr - 1 AND {DIGEST} = own.digest RETURNING 1) \
                 SELECT (SELECT count(*) FROM gone) = cardinality($2::bytea[]) \
                   OR NOT EXISTS (SELECT 1 FROM epoch_journal WHERE epoch = $1)"
            ),
            &[&key(held.epoch), &held.digests()],
        )
        .await
        .map_err(pg_error("delete the rows of the epoch journal"))?;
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

/// The number of the epochs that the next start of collect writes again with what they say of an event, stored or not:
/// those of live, with its bodies, and `with_samples` those of history that hold samples. A sighting of these comes back
/// only with a stored body.
pub(crate) async fn come_again(c: &impl GenericClient, with_samples: bool) -> Result<i64, Error> {
    let at = "count the epochs that collect writes again";
    let sql = "SELECT count(*) FROM (SELECT epoch FROM live_journal \
               UNION SELECT epoch FROM epoch_journal WHERE $1 AND m > 0) AS again";
    let row = c.query_one(sql, &[&with_samples]).await;
    get(&row.map_err(pg_error(at))?, 0, at)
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

/// The numbers of a row: `ins`, `parts`, `n` and `m`, and the lengths of `rows` and `samples`.
struct Head {
    /// 0 to 65,535, the `UInt16` of `ins` in ClickHouse, else the read fails.
    ins: u16,
    /// As `digest` takes them. The read fails when the bytes are not `n` entries and `m` samples.
    numbers: [i32; 4],
}

impl<'a> FromSql<'a> for Head {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Head, BoxError> {
        let [ins, parts, n, m, rows, samples] = integers(ty, raw)?;
        for (n, length, bytes) in [(n, rows, Entry::BYTES), (m, samples, Sample::BYTES)] {
            let n = usize::try_from(n).map_err(|_| "a negative count")?;
            if n.checked_mul(bytes) != usize::try_from(length).ok() {
                return Err(format!("{n} values in {length} bytes, not {bytes} bytes each").into());
            }
        }
        Ok(Head {
            ins: u16::try_from(ins)?,
            numbers: [ins, parts, n, m],
        })
    }

    fn accepts(ty: &Type) -> bool {
        <&[u8] as FromSql>::accepts(ty)
    }
}

/// The place of a row, `part` of `parts`, against the row that is there, `nr` of `found`: equal, else the read fails.
struct Place;

impl<'a> FromSql<'a> for Place {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Place, BoxError> {
        let [part, parts, nr, found] = integers(ty, raw)?;
        if (part, parts) != (nr, found) {
            return Err(format!(
                "the epoch has {found} of its {parts} rows, and row {nr} is its part {part}"
            )
            .into());
        }
        Ok(Place)
    }

    fn accepts(ty: &Type) -> bool {
        <&[u8] as FromSql>::accepts(ty)
    }
}

/// `N` integers, as `int4send` gives them.
fn integers<const N: usize>(ty: &Type, raw: &[u8]) -> Result<[i32; N], BoxError> {
    let bytes = <&[u8] as FromSql>::from_sql(ty, raw)?;
    let (cuts, []) = bytes.as_chunks::<4>() else {
        return Err("no integers".into());
    };
    let all: Vec<i32> = cuts.iter().map(|c| i32::from_be_bytes(*c)).collect();
    <[i32; N]>::try_from(all).map_err(|all| format!("{} integers", all.len()).into())
}
