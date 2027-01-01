//! The rows that ClickHouse shows and that can be missing on its disk (docs/spec/flow.md#doubt). The call of its writer
//! puts an insert there, and ClickHouse itself a merged part. A process that ends between a failed call and the next
//! good one takes the failure with it, and the page cache goes on showing the rows until it lets them go. So whoever
//! starts, or goes on with the work of a process that ended, writes again what it is about to take for stored.

use std::collections::{BTreeMap, HashSet};
use std::num::NonZeroU16;

use tokio_postgres::GenericClient;

use super::CopyDoor;
use crate::client::Query;
use crate::dedupe::fallback::{self, Key, OfMonth};
use crate::disk_sync::DiskSync;
use crate::ops::rebuild;
use crate::pg::rows::open_epoch::{self, OpenBlock};
use crate::{Error, Store, ch_error};

/// The tables that a start of collect trusts: the readings give the times that are not asked again, the changes what is
/// known of each copy.
pub(crate) const OF_COLLECT: [&str; 2] = ["readings", "copy_changes"];
/// Those of the census: a row that is there is not written again.
pub(crate) const OF_CENSUS: [&str; 3] = ["docs", "certs", "ip_info"];

/// The parts that can be missing on the disk, as a filter of the rows of a table: those of one block number. A merge of
/// two parts spans two numbers and ClickHouse syncs it; an insert has one number, and so has a part that a mutation, an
/// ATTACH, a REPLACE or a RESTORE made of one. The level tells nothing: an insert into a table that merges equal keys has
/// level 1 (`optimize_on_insert`). Nor does a number that somebody noted: after the highest part of a table went and
/// ClickHouse started again, new inserts get the old numbers. A name is `<partition>_<first block>_<last block>_<level>`, and
/// no partition id here has a `_`. ClickHouse reads no part that the filter leaves out.
pub(crate) const DOUBT: &str = "(splitByChar('_', _part)[2] = splitByChar('_', _part)[3])";

/// Whether `table` has a row that `filter` keeps, which is then in the table twice: as it was, and in a part that the
/// next call covers. The two have one key, so a merge takes one away; no plain MergeTree may come here. `DISTINCT`: what
/// an earlier try wrote goes in once, so each try adds one copy, however many failed before it.
pub(crate) async fn again(door: &CopyDoor, table: &str, filter: &str) -> Result<bool, Error> {
    let ch = door.ch();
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
    let at = format!("write the rows of {table} again");
    door.send(&at, in_one_go(ch.query(&sql))).await?;
    Ok(true)
}

/// `again` of the bodies of `keys`. Returns how many of them were in doubt, by partition.
pub(super) async fn bodies(door: &CopyDoor, keys: &[Key]) -> Result<BTreeMap<u32, u64>, Error> {
    let mut again = BTreeMap::new();
    let mut months = fallback::by_month(keys);
    while let Some(of) = months.pop() {
        match of_month(door, &of).await {
            Ok(0) => {}
            Ok(rows) => *again.entry(of.month).or_default() += rows,
            Err(e) => fallback::in_halves(&mut months, of, e)?,
        }
    }
    Ok(again)
}

async fn of_month(door: &CopyDoor, of: &OfMonth) -> Result<u64, Error> {
    let (filter, fields) = of.filter();
    let sql = format!(
        "SELECT uniqExact((kind, pubkey, created_at, id)) FROM events {filter} AND {DOUBT}"
    );
    let rows: u64 = fallback::with_fields(door.ch().query(&sql), &fields)
        .fetch_one()
        .await
        .map_err(ch_error("read the bodies in doubt"))?;
    if rows > 0 {
        // Not the richer row of an event that a prune lowered: the insert would put it back into the lists of its tags.
        let sql = format!(
            "INSERT INTO events SELECT DISTINCT * FROM events {filter} AND {DOUBT} \
             AND (lowered = 1 OR id NOT IN (SELECT id FROM events {filter} AND lowered = 1))"
        );
        let query = in_one_go(fallback::with_fields(door.ch().query(&sql), &fields));
        door.send("write the bodies in doubt again", query).await?;
    }
    Ok(rows)
}

/// An INSERT … SELECT is acknowledged after its parts are there, and a table has more partitions than one insert may
/// write by default.
pub(crate) fn in_one_go(query: Query) -> Query {
    query
        .with_setting("async_insert", "0")
        .with_setting("max_partitions_per_insert_block", "0")
}

/// Every row in doubt of `tables`, which the caller alone writes, again and onto the disk. A merge of the two copies ends
/// the doubt, so a start writes what came since the last merge.
pub(crate) async fn whole(door: &CopyDoor, disk: &DiskSync, tables: &[&str]) -> Result<(), Error> {
    let since = disk.since();
    let mut wrote = false;
    for table in tables {
        wrote |= again(door, table, DOUBT).await?;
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
/// A block holds what its source gives, so the work goes by the rows of `open_body`. It goes twice: the bodies and their
/// lists are on the disk before the first row that says so.
pub(crate) struct Blocks {
    run: NonZeroU16,
    open: Vec<OpenBlock>,
    /// Whether the bodies and the lists of every block are on the disk: the first of the two goes is over.
    has_bodies: bool,
    /// Of this go the blocks that are written, and of the next one the rows that are, and what was found of it.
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
            has_bodies: false,
            written: 0,
            parts: 0,
            keys: 0,
            stored: 0,
        })
    }

    pub(crate) fn numbers(&self) -> Vec<i64> {
        self.open.iter().map(|block| block.epoch).collect()
    }

    /// Whether this go is over, but for the disk.
    pub(crate) fn is_done(&self) -> bool {
        self.written == self.open.len()
    }

    /// What `is_done` says is on the disk now. `false`: the second go starts. `true`: the numbers can go.
    pub(crate) fn on_disk(&mut self) -> bool {
        if self.has_bodies || self.open.is_empty() {
            return true;
        }
        (self.has_bodies, self.written) = (true, 0);
        false
    }

    /// Whether these are the open blocks of `other`, whatever is written of them.
    pub(crate) fn is_of(&self, other: &Blocks) -> bool {
        self.open == other.open
    }

    /// Writes the next row of keys. After an error the next call writes the same one. The caller makes the call of the
    /// disk.
    pub(crate) async fn next(&mut self, door: &CopyDoor) -> Result<(), Error> {
        let Some(&block) = self.open.get(self.written) else {
            return Ok(());
        };
        if !block.is_whole {
            // Its other bodies would lack their rows with no sign.
            return Err(Error::Import {
                run: self.run,
                reason: "open_body does not hold the key of each body of a cut block, so its number stays open",
            });
        }
        if self.parts < block.parts {
            let keys = open_epoch::keys(door.pg(), block.epoch, self.parts).await?;
            // A block that was cut before its bodies names some that nobody stored.
            let stored: HashSet<[u8; 32]> = fallback::stored_by_month(door.ch(), &keys)
                .await?
                .into_iter()
                .map(|s| s.id)
                .collect();
            self.keys += keys.len();
            let keys: Vec<Key> = keys
                .into_iter()
                .filter(|key| stored.contains(&key.id.0))
                .collect();
            if self.has_bodies {
                rebuild::ids_of_bodies(door, &keys).await?;
                arrivals(door, block.epoch, &keys).await?;
            } else {
                bodies(door, &keys).await?;
                rebuild::lists_of_bodies(door, &keys).await?;
            }
            (self.parts, self.stored) = (self.parts + 1, self.stored + keys.len());
        }
        if self.parts == block.parts {
            if self.has_bodies {
                tracing::info!(
                    run = self.run,
                    number = block.epoch,
                    bodies = self.keys,
                    stored = self.stored,
                    "the stored bodies of a cut block have their locator rows"
                );
            }
            (self.written, self.parts, self.keys, self.stored) = (self.written + 1, 0, 0, 0);
        }
        Ok(())
    }
}

/// The rows of `by_arrival` of the bodies of `keys` under the open number `epoch`, as the chain writes them: no walk has
/// passed it.
async fn arrivals(door: &CopyDoor, epoch: i64, keys: &[Key]) -> Result<(), Error> {
    for batch in keys.chunks(fallback::BATCH) {
        let (table, fields) = fallback::as_table(batch);
        let sql = format!(
            "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) SELECT {epoch}, substring(id, 1, 8), kind, \
             created_at, substring(pubkey, 1, 4) FROM {table}"
        );
        let query = in_one_go(fallback::with_fields(door.ch().query(&sql), &fields));
        door.send("write the arrivals of a cut block again", query)
            .await?;
    }
    Ok(())
}

/// The end of a restore: each restored part has one number, so the first start would write every row of the tables of
/// `whole` again. A merge of a partition with one more of its rows spans two numbers. A merge that ClickHouse does not
/// make now costs that start its time, and no row.
pub(crate) async fn merge_restored(store: &Store) -> Result<(), Error> {
    let door = store.copy_door().await?;
    let ch = door.ch();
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
            let at = format!("write a row of {table} again");
            door.send(&at, in_one_go(ch.query(&row).bind(&p))).await?;
            ch.query(&format!("OPTIMIZE TABLE {table} PARTITION ID '{p}' FINAL"))
                .execute()
                .await
                .map_err(ch_error(format!("merge the restored parts of {table}")))?;
        }
    }
    Ok(())
}
