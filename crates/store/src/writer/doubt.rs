//! The rows that ClickHouse shows and that can be missing on its disk (docs/spec/flow.md#doubt). The call of its writer
//! puts an insert there, and ClickHouse itself a merged part. A process that ends between a failed call and the next
//! good one takes the failure with it, and the page cache goes on showing the rows until it lets them go. So whoever
//! starts, or goes on with the work of a process that ended, writes again what it is about to take for stored.

use std::collections::BTreeMap;

use tokio_postgres::GenericClient;

use crate::client::{Client, Query};
use crate::dedupe::fallback::{self, Key};
use crate::disk_sync::DiskSync;
use crate::locator::LOCATORS;
use crate::ops::rebuild;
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

/// Whether `table` has a row that `filter` keeps, which is then in the table twice: as it was, and in a part that the
/// next call covers. The two have one key, so a merge takes one away; no plain MergeTree may come here. `DISTINCT`: what
/// an earlier try wrote goes in once, so each try adds one copy, however many failed before it.
pub(crate) async fn again(ch: &Client, table: &str, filter: &str) -> Result<bool, Error> {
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
    insert(ch.query(&format!(
        "INSERT INTO {table} SELECT DISTINCT * FROM {table} WHERE {filter}"
    )))
    .await
    .map_err(ch_error(format!("write the rows of {table} again")))?;
    Ok(true)
}

/// `again` of the bodies of `keys`. Returns the rows in doubt, by partition.
pub(super) async fn bodies(ch: &Client, keys: &[Key]) -> Result<BTreeMap<i32, u64>, Error> {
    let mut again = BTreeMap::new();
    for batch in keys.chunks(fallback::BATCH) {
        let (rows, fields) = fallback::of_keys(batch);
        let sql = format!("SELECT toInt32(_partition_id), count() {rows} AND {DOUBT} GROUP BY 1");
        let found: Vec<(i32, u64)> = fallback::with_fields(ch.query(&sql), &fields)
            .fetch_all()
            .await
            .map_err(ch_error("read the bodies in doubt"))?;
        if found.is_empty() {
            continue;
        }
        let sql = format!("INSERT INTO events SELECT DISTINCT * {rows} AND {DOUBT}");
        insert(fallback::with_fields(ch.query(&sql), &fields))
            .await
            .map_err(ch_error("write the bodies in doubt again"))?;
        for (partition, n) in found {
            *again.entry(partition).or_default() += n;
        }
    }
    Ok(again)
}

/// An INSERT … SELECT is acknowledged after its parts are there, and a table has more partitions than one insert may
/// write by default.
pub(crate) async fn insert(query: Query) -> Result<(), clickhouse::error::Error> {
    query
        .with_setting("async_insert", "0")
        .with_setting("max_partitions_per_insert_block", "0")
        .execute()
        .await
}

/// Every row in doubt of `tables`, which the caller alone writes, again and onto the disk. A merge of the two copies ends
/// the doubt, so a start writes what came since the last merge.
pub(crate) async fn whole(ch: &Client, disk: &DiskSync, tables: &[&str]) -> Result<(), Error> {
    let since = disk.since();
    let mut wrote = false;
    for table in tables {
        wrote |= again(ch, table, DOUBT).await?;
    }
    match wrote {
        true => disk.sync(since).await,
        false => Ok(()),
    }
}

/// The bodies, the `by_arrival` rows and the locator rows of each block that a stopped import left open, before its numbers
/// are freed: from then on nothing tells that nobody acknowledged them. The `by_arrival` rows of a block go first, so they
/// name each body of it, also one that made a stored row richer. Its locator rows can be missing: no later run writes them,
/// as it finds the bodies stored. Returns the numbers. The caller makes the call.
pub(crate) async fn blocks(
    ch: &Client,
    pg: &impl GenericClient,
    import: BodyWriter,
) -> Result<Vec<i64>, Error> {
    let open = open_epoch::of_writer(pg, import).await?;
    for (number, days) in &open {
        again(ch, "by_arrival", &format!("{DOUBT} AND epoch = {number}")).await?;
        // The days narrow the read, as the keys of `by_arrival` are not those of `events`. With no day it has no body.
        let days: Vec<String> = days.iter().map(i32::to_string).collect();
        if days.is_empty() {
            continue;
        }
        let of_block = format!(
            "ins IN ({}) AND \
             (kind, created_at, toFixedString(substring(id, 1, 8), 8), toFixedString(substring(pubkey, 1, 4), 4)) IN \
             (SELECT kind, created_at, id8, pk4 FROM by_arrival WHERE epoch = {number})",
            days.join(", ")
        );
        again(ch, "events", &format!("{DOUBT} AND {of_block}")).await?;
        rebuild::of_rows(ch, &LOCATORS, &of_block, &[]).await?;
    }
    Ok(open.into_iter().map(|(number, _)| number).collect())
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
            insert(ch.query(&row).bind(&p))
                .await
                .map_err(ch_error(format!("write a row of {table} again")))?;
            ch.query(&format!("OPTIMIZE TABLE {table} PARTITION ID '{p}' FINAL"))
                .execute()
                .await
                .map_err(ch_error(format!("merge the restored parts of {table}")))?;
        }
    }
    Ok(())
}
