//! The rows that ClickHouse shows and that can be missing on its disk (docs/spec/flow.md#doubt). The call of its writer
//! puts an insert there, and ClickHouse itself a merged part. A process that ends between a failed call and the next
//! good one takes the failure with it, and the page cache goes on showing the rows until it lets them go. So whoever
//! starts, or goes on with the work of a process that ended, writes again what it is about to take for stored.

use std::collections::BTreeMap;
use std::num::NonZeroU16;

use bigbrotr_core::{EventId, Kind, PubKey};
use tokio_postgres::GenericClient;

use super::{ImportIds, Writer};
use crate::calendar::partition;
use crate::client::{Client, Query};
use crate::dedupe::fallback::{self, Key, OfMonth};
use crate::disk_sync::DiskSync;
use crate::ops::rebuild;
use crate::pg::lock::JobLock;
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::{Error, Store, ch_error};

/// The tables that a start of collect trusts and that collect alone writes: the sessions give the windows that history
/// does not ask again, the transitions the removals that are known.
pub(crate) const OF_COLLECT: [&str; 2] = ["sessions", "transitions"];
/// Those of the census: a row that is there is not written again.
pub(crate) const OF_CENSUS: [&str; 3] = ["docs", "certs", "ip_info"];

/// The parts that can be missing on the disk, as a filter of the rows of a table: those of one block number. A merge of
/// two parts spans two numbers and ClickHouse syncs it; an insert has one number, and so has a part that a mutation, an
/// ATTACH, a REPLACE or a RESTORE made of one. The level tells nothing: an insert into a table that merges equal keys has
/// level 1 (`optimize_on_insert`). Nor does a number that somebody noted: after the highest part of a table went and
/// ClickHouse started again, new inserts get the old numbers. A name is `<partition>_<first block>_<last block>_<level>`, and
/// no partition id here has a `_`. ClickHouse reads no part that the filter leaves out.
pub(crate) const DOUBT: &str = "(splitByChar('_', _part)[2] = splitByChar('_', _part)[3])";

/// Who sends the INSERT … SELECT of a rewrite. It reads its rows at its start and writes them at its end, and ClickHouse
/// goes on with it when its client has died: beside a removal it brings back what the removal took. So one that a removal
/// waits for carries the id by which the removal finds it (docs/spec/data.md#writer-stopped).
pub(crate) enum Sender<'a> {
    /// One that no removal waits for: the census, whose rows none takes, a restore, or the removal itself.
    Plain,
    /// The start of collect, with its chain ids.
    Collect(&'a Writer),
    /// The blocks of an import run, each insert after an answer on the session of the lock that keeps a prune out.
    Import(&'a JobLock, &'a ImportIds),
}

impl Sender<'_> {
    pub(crate) async fn send(&self, table: &'static str, query: Query) -> Result<(), Error> {
        let at = format!("write the rows of {table} again");
        let query = in_one_go(query);
        match self {
            Sender::Plain => query.execute().await.map_err(ch_error(at)),
            Sender::Collect(writer) => {
                let send = |id| query.clone().with_setting("query_id", id).execute();
                writer.chain_send(table, &at, send).await
            }
            Sender::Import(lock, ids) => {
                lock.prove("prove the lock that keeps a prune out").await?;
                let query = query.with_setting("query_id", ids.next());
                query.execute().await.map_err(|e| ids.error(&at, e))
            }
        }
    }
}

/// Whether `table` has a row that `filter` keeps, which is then in the table twice: as it was, and in a part that the
/// next call covers. The two have one key, so a merge takes one away; no plain MergeTree may come here. `DISTINCT`: what
/// an earlier try wrote goes in once, so each try adds one copy, however many failed before it.
pub(crate) async fn again(
    ch: &Client,
    by: &Sender<'_>,
    table: &'static str,
    filter: &str,
) -> Result<bool, Error> {
    let rows: u64 = ch
        .query(&format!("SELECT count() FROM {table} WHERE {filter}"))
        .fetch_one()
        .await
        .map_err(ch_error(format!("read the rows of {table} in doubt")))?;
    if rows == 0 {
        return Ok(false);
    }
    tracing::debug!(
        table,
        rows,
        "rows that can be missing on the disk are written again"
    );
    let sql = format!("INSERT INTO {table} SELECT DISTINCT * FROM {table} WHERE {filter}");
    by.send(table, ch.query(&sql)).await?;
    Ok(true)
}

/// `again` of the bodies of `keys`. Returns the rows in doubt, by partition.
pub(super) async fn bodies(
    ch: &Client,
    by: &Sender<'_>,
    keys: &[Key],
) -> Result<BTreeMap<u32, u64>, Error> {
    let mut again = BTreeMap::new();
    let mut months = fallback::by_month(keys);
    while let Some(of) = months.pop() {
        match of_month(ch, by, &of).await {
            Ok(0) => {}
            Ok(rows) => *again.entry(of.month).or_default() += rows,
            Err(e) => fallback::in_halves(&mut months, of, e)?,
        }
    }
    Ok(again)
}

async fn of_month(ch: &Client, by: &Sender<'_>, of: &OfMonth) -> Result<u64, Error> {
    let (filter, fields) = of.filter();
    let sql = format!("SELECT count() FROM events {filter} AND {DOUBT}");
    let rows: u64 = fallback::with_fields(ch.query(&sql), &fields)
        .fetch_one()
        .await
        .map_err(ch_error("read the bodies in doubt"))?;
    if rows > 0 {
        let sql = format!("INSERT INTO events SELECT DISTINCT * FROM events {filter} AND {DOUBT}");
        by.send("events", fallback::with_fields(ch.query(&sql), &fields))
            .await?;
    }
    Ok(rows)
}

/// An INSERT … SELECT is acknowledged after its parts are there, and a table has more partitions than one insert may
/// write by default.
fn in_one_go(query: Query) -> Query {
    query
        .with_setting("async_insert", "0")
        .with_setting("max_partitions_per_insert_block", "0")
}

/// Every row in doubt of `tables`, which the caller alone writes, again and onto the disk. A merge of the two copies ends
/// the doubt, so a start writes what came since the last merge.
pub(crate) async fn whole(
    ch: &Client,
    by: &Sender<'_>,
    disk: &DiskSync,
    tables: &[&'static str],
) -> Result<(), Error> {
    let since = disk.since();
    let mut wrote = false;
    for table in tables {
        wrote |= again(ch, by, table, DOUBT).await?;
    }
    match wrote {
        true => disk.sync(since).await,
        false => Ok(()),
    }
}

/// The bodies that `Blocks::next` writes at once (start value).
const SLICE: usize = 10_000;

/// A row of `by_arrival`: the start of the key of a body.
#[derive(Clone, Copy, clickhouse::Row, serde::Deserialize)]
struct Arrival {
    created_at: u64,
    id8: [u8; 8],
    kind: u16,
    pk4: [u8; 4],
}

impl Arrival {
    const COLUMNS: &str = "created_at, id8, kind, pk4";

    fn values(&self) -> String {
        format!(
            "({}, unhex('{}'), {}, unhex('{}'))",
            self.created_at,
            hex::encode(self.id8),
            self.kind,
            hex::encode(self.pk4)
        )
    }
}

/// The blocks that a stopped import left open. Before their numbers are freed their `by_arrival` rows and their bodies are
/// written again, as from then on nothing tells that nobody acknowledged them, and each body gets its rows in the other
/// locators, as no later run writes these for a body that it finds stored. A block holds what its source gives, so the
/// work goes in slices, each by the keys of its own bodies. A slice has bodies of one month: each month that a read by
/// key asks is a statement of its own (`fallback::by_month`).
pub(crate) struct Blocks {
    run: NonZeroU16,
    pub(crate) numbers: Vec<i64>,
    /// The blocks that are written, and of the next one the last row that is, its authors, and what was found of it.
    written: usize,
    after: Option<Arrival>,
    authors: Vec<u8>,
    named: usize,
    stored: usize,
}

impl Blocks {
    pub(crate) async fn of(pg: &impl GenericClient, run: NonZeroU16) -> Result<Blocks, Error> {
        Ok(Blocks {
            run,
            numbers: open_epoch::of_writer(pg, BodyWriter::Import(run)).await?,
            written: 0,
            after: None,
            authors: Vec::new(),
            named: 0,
            stored: 0,
        })
    }

    pub(crate) fn is_done(&self) -> bool {
        self.written == self.numbers.len()
    }

    /// Writes the next slice. After an error the next call writes the same one. The caller makes the call of the disk.
    /// `authors` reads those of an open number: of one block at a time, as a block can have a million.
    pub(crate) async fn next<A>(
        &mut self,
        ch: &Client,
        by: &Sender<'_>,
        authors: impl FnOnce(i64) -> A,
    ) -> Result<(), Error>
    where
        A: Future<Output = Result<Vec<u8>, Error>>,
    {
        let Some(&number) = self.numbers.get(self.written) else {
            return Ok(());
        };
        let columns = Arrival::COLUMNS;
        let mut slice = format!("epoch = {number}");
        if let Some(after) = &self.after {
            slice.push_str(&format!(" AND ({columns}) > {}", after.values()));
        } else {
            (self.authors, self.named, self.stored) = (authors(number).await?, 0, 0);
        }
        let mut rows: Vec<Arrival> = ch
            .query(&format!(
                "SELECT DISTINCT {columns} FROM by_arrival WHERE {slice} ORDER BY {columns} LIMIT {SLICE}"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the arrivals of a stopped import"))?;
        let found = rows.len();
        let month = |row: &Arrival| partition(row.created_at);
        let of_first = rows.first().map(month);
        rows.truncate(rows.partition_point(|row| Some(month(row)) == of_first));
        let mut stored = 0;
        if let Some(last) = rows.last() {
            // First, so that they name each body of it, also one that made a stored row richer.
            let of_slice = format!("{DOUBT} AND {slice} AND ({columns}) <= {}", last.values());
            again(ch, by, "by_arrival", &of_slice).await?;
            let mut starts = Vec::new();
            for (n, row) in rows.iter().enumerate() {
                let authors = begin_with(&self.authors, row.pk4);
                if authors.is_empty() {
                    // Left out, its body would lack its rows with no sign.
                    return Err(Error::Import {
                        run: self.run,
                        reason: "a cut block names an author that its open number does not have, so the number stays open",
                    });
                }
                starts.extend(authors.iter().map(|&pubkey| start_of(row, PubKey(pubkey))));
                // An author costs nothing, so many can share a start.
                if starts.len() >= fallback::BATCH || n + 1 == rows.len() {
                    let keys = fallback::begin(ch, &std::mem::take(&mut starts)).await?;
                    bodies(ch, by, &keys).await?;
                    rebuild::of_bodies(ch, by, &keys).await?;
                    stored += keys.len();
                }
            }
        }
        (self.named, self.stored) = (self.named + rows.len(), self.stored + stored);
        self.after = rows.last().copied();
        if found < SLICE && rows.len() == found {
            // A block that was cut before its bodies names some that nobody stored, so fewer are no error.
            tracing::info!(
                run = self.run,
                number,
                named = self.named,
                stored = self.stored,
                "the stored bodies of a cut block have their locator rows"
            );
            (self.written, self.after) = (self.written + 1, None);
        }
        Ok(())
    }
}

/// Those of `authors`, sorted keys one after the other, that begin with `start`.
fn begin_with(authors: &[u8], start: [u8; 4]) -> &[[u8; 32]] {
    let authors = authors.as_chunks::<32>().0;
    let from = authors.partition_point(|author| author[..4] < start[..]);
    let to = authors.partition_point(|author| author[..4] <= start[..]);
    &authors[from..to]
}

/// The key of a body of `pubkey` with the row `arrival`, whose id has only its start.
fn start_of(arrival: &Arrival, pubkey: PubKey) -> Key {
    let mut id = [0; 32];
    id[..8].copy_from_slice(&arrival.id8);
    Key {
        kind: Kind(arrival.kind),
        pubkey,
        created_at: arrival.created_at,
        id: EventId(id),
    }
}

/// The end of a restore: each restored part has one number, so the first start would write every row of the tables of
/// `whole` again. A merge of a partition with one more of its rows spans two numbers. A merge that ClickHouse does not
/// make now costs that start its time, and no row.
pub(crate) async fn merge_restored(store: &Store) -> Result<(), Error> {
    let ch = store.clickhouse();
    for table in OF_COLLECT.into_iter().chain(OF_CENSUS) {
        let partitions: Vec<String> = ch
            .query(&format!(
                "SELECT DISTINCT _partition_id AS p FROM {table} WHERE {DOUBT} ORDER BY p"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the partitions of a restore"))?;
        for p in partitions {
            let row = format!(
                "INSERT INTO {table} SELECT * FROM {table} WHERE _partition_id = ? LIMIT 1"
            );
            Sender::Plain.send(table, ch.query(&row).bind(&p)).await?;
            ch.query(&format!("OPTIMIZE TABLE {table} PARTITION ID '{p}' FINAL"))
                .execute()
                .await
                .map_err(ch_error(format!("merge the restored parts of {table}")))?;
        }
    }
    Ok(())
}
