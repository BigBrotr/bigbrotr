//! The rows that ClickHouse shows and that can be missing on its disk (docs/spec/flow.md#doubt). The call of its writer
//! puts an insert there, and ClickHouse itself a merged part. A process that ends between a failed call and the next
//! good one takes the failure with it, and the page cache goes on showing the rows until it lets them go. So whoever
//! starts, or goes on with the work of a process that ended, writes again what it is about to take for stored.

use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU16;

use tokio_postgres::GenericClient;

use super::{ImportIds, Writer};
use crate::client::{Client, Query};
use crate::dedupe::fallback::{self, Key, OfMonth};
use crate::disk_sync::DiskSync;
use crate::ops::rebuild;
use crate::pg::lock::JobLock;
use crate::pg::rows::open_epoch::{self, OpenBlock};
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

/// The blocks that a stopped import left open. Before their numbers are freed their bodies are written again, as from then
/// on nothing tells that nobody acknowledged them, and each body gets its row in every locator, as no later run writes
/// these for a body that it finds stored. The keys come from `open_body` and never from a table of ClickHouse: a rebuild,
/// a trim or a power cut can take a row of `by_arrival` while the number is open, and with it the only name of a body.
/// A block holds what its source gives, so the work goes by the rows of `open_body`.
pub(crate) struct Blocks {
    run: NonZeroU16,
    open: Vec<OpenBlock>,
    /// The blocks that are written, and of the next one the rows that are, and what was found of it.
    written: usize,
    parts: i32,
    keys: usize,
    stored: usize,
}

impl Blocks {
    pub(crate) async fn of(pg: &impl GenericClient, run: NonZeroU16) -> Result<Blocks, Error> {
        Ok(Blocks {
            run,
            open: open_epoch::blocks(pg, run).await?,
            written: 0,
            parts: 0,
            keys: 0,
            stored: 0,
        })
    }

    pub(crate) fn numbers(&self) -> Vec<i64> {
        self.open.iter().map(|block| block.epoch).collect()
    }

    pub(crate) fn is_done(&self) -> bool {
        self.written == self.open.len()
    }

    /// Whether these are the open blocks of `other`, whatever is written of them.
    pub(crate) fn is_of(&self, other: &Blocks) -> bool {
        self.open == other.open
    }

    /// Writes the next row of keys. After an error the next call writes the same one. The caller makes the call of the
    /// disk. It holds `lock`, which keeps a prune out.
    pub(crate) async fn next(
        &mut self,
        ch: &Client,
        lock: &JobLock,
        ids: &ImportIds,
    ) -> Result<(), Error> {
        let Some(&block) = self.open.get(self.written) else {
            return Ok(());
        };
        if !block.is_whole {
            // Its other bodies would lack their rows with no sign.
            return Err(Error::Import {
                run: self.run,
                reason: OPEN_BODY,
            });
        }
        if self.parts < block.parts {
            let keys = open_epoch::keys(&lock.pg, block.epoch, self.parts).await?;
            // A block that was cut before its bodies names some that nobody stored.
            let stored: HashSet<[u8; 32]> = fallback::stored_by_month(ch, &keys)
                .await?
                .into_iter()
                .map(|s| s.id)
                .collect();
            self.keys += keys.len();
            let keys: Vec<Key> = keys
                .into_iter()
                .filter(|key| stored.contains(&key.id.0))
                .collect();
            let by = Sender::Import(lock, ids);
            bodies(ch, &by, &keys).await?;
            rebuild::of_bodies(ch, &by, &keys).await?;
            arrivals(ch, &by, block.epoch, &keys).await?;
            (self.parts, self.stored) = (self.parts + 1, self.stored + keys.len());
        }
        if self.parts == block.parts {
            tracing::info!(
                run = self.run,
                number = block.epoch,
                bodies = self.keys,
                stored = self.stored,
                "the stored bodies of a cut block have their locator rows"
            );
            (self.written, self.parts, self.keys, self.stored) = (self.written + 1, 0, 0, 0);
        }
        Ok(())
    }
}

/// Why a cut block of an import stays open for good (docs/spec/data.md#import).
const OPEN_BODY: &str =
    "open_body does not hold the key of each body of a cut block, so its number stays open";

/// The rows of `by_arrival` of the bodies of `keys` under the open number `epoch`, as the chain writes them: no walk has
/// passed it.
async fn arrivals(ch: &Client, by: &Sender<'_>, epoch: i64, keys: &[Key]) -> Result<(), Error> {
    for batch in keys.chunks(fallback::BATCH) {
        let (table, fields) = fallback::as_table(batch);
        let sql = format!(
            "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) SELECT {epoch}, substring(id, 1, 8), kind, \
             created_at, substring(pubkey, 1, 4) FROM {table}"
        );
        by.send("by_arrival", fallback::with_fields(ch.query(&sql), &fields))
            .await?;
    }
    Ok(())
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
