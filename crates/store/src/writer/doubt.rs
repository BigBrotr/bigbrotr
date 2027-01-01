//! The rows that ClickHouse shows and that can be missing on its disk (docs/spec/flow.md#doubt). The call of its writer
//! puts an insert there, and ClickHouse itself a merged part. A process that ends between a failed call and the next
//! good one takes the failure with it, and the page cache goes on showing the rows until it lets them go. So whoever
//! starts, or goes on with the work of a process that ended, writes again what it is about to take for stored.

use std::collections::BTreeMap;

use super::{ChainIds, Form, Lane, Rewriter};
use crate::client::Query;
use crate::dedupe::fallback::{self, Key, OfMonth};
use crate::disk_sync::DiskSync;
use crate::door::{self, EVENT};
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
pub(crate) async fn again(rewriter: &Rewriter, table: &str, filter: &str) -> Result<bool, Error> {
    let ch = rewriter.ch();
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
    // Through the tray, as every row of the record: what of it went with a removal meanwhile is found there.
    let tray = match table {
        "copy_changes" => Some(("tray_copy_changes", door::COPY, door::COPY)),
        "readings" => Some(("tray_readings", "* EXCEPT (written)", "*")),
        _ => None,
    };
    for (into, columns, of) in tray.into_iter().chain([(table, "*", "*")]) {
        let sql = format!(
            "INSERT INTO {into} ({columns}) SELECT DISTINCT {of} FROM {table} WHERE {filter}"
        );
        let at = format!("write the rows of {into} again");
        rewriter.send(&at, in_one_go(ch.query(&sql))).await?;
    }
    Ok(true)
}

/// `again` of the bodies of `keys`. Returns how many of them were in doubt, by partition.
pub(super) async fn bodies(rewriter: &Rewriter, keys: &[Key]) -> Result<BTreeMap<u32, u64>, Error> {
    let mut again = BTreeMap::new();
    let mut months = fallback::by_month(keys);
    while let Some(of) = months.pop() {
        match of_month(rewriter, &of).await {
            Ok(0) => {}
            Ok(rows) => *again.entry(of.month).or_default() += rows,
            Err(e) => fallback::in_halves(&mut months, of, e)?,
        }
    }
    Ok(again)
}

async fn of_month(rewriter: &Rewriter, of: &OfMonth) -> Result<u64, Error> {
    let (filter, fields) = of.filter();
    let sql = format!(
        "SELECT uniqExact((kind, pubkey, created_at, id)) FROM events {filter} AND {DOUBT}"
    );
    let rows: u64 = fallback::with_fields(rewriter.ch().query(&sql), &fields)
        .fetch_one()
        .await
        .map_err(ch_error("read the bodies in doubt"))?;
    if rows > 0 {
        for table in ["tray_events", "events"] {
            let sql = format!(
                "INSERT INTO {table} ({EVENT}) SELECT DISTINCT {EVENT} FROM events {filter} AND {DOUBT}"
            );
            let query = in_one_go(fallback::with_fields(rewriter.ch().query(&sql), &fields));
            rewriter
                .send("write the bodies in doubt again", query)
                .await?;
        }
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
pub(crate) async fn whole(
    rewriter: &Rewriter,
    disk: &DiskSync,
    tables: &[&str],
) -> Result<(), Error> {
    let since = disk.since();
    let mut wrote = false;
    for table in tables {
        wrote |= again(rewriter, table, DOUBT).await?;
    }
    match wrote {
        true => disk.sync(since).await,
        false => Ok(()),
    }
}

/// The end of a restore: each restored part has one number, so the first start would write every row of the tables of
/// `whole` again. A merge of a partition with one more of its rows spans two numbers. A merge that ClickHouse does not
/// make now costs that start its time, and no row.
pub(crate) async fn merge_restored(store: &Store) -> Result<(), Error> {
    let ids = ChainIds::read(
        store.clickhouse(),
        store.postgres(),
        Form::Collect(Lane::Live),
    )
    .await?;
    let rewriter = ids.rewriter(store.clickhouse());
    let ch = rewriter.ch();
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
            rewriter
                .send(&at, in_one_go(ch.query(&row).bind(&p)))
                .await?;
            ch.query(&format!("OPTIMIZE TABLE {table} PARTITION ID '{p}' FINAL"))
                .execute()
                .await
                .map_err(ch_error(format!("merge the restored parts of {table}")))?;
        }
    }
    Ok(())
}
