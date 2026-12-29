//! The rows that ClickHouse shows and that can be missing on its disk (docs/spec/flow.md#doubt). The call of its writer
//! puts an insert there, and ClickHouse itself a merged part. A process that ends between a failed call and the next
//! good one takes the failure with it, and the page cache goes on showing the rows until it lets them go. So whoever
//! starts, or goes on with the work of a process that ended, writes again what it is about to take for stored.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::client::{Client, Query};
use crate::disk_sync::DiskSync;
use crate::pg::rows::job;
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::{Error, Store, ch_error};

/// The tables that a start of collect trusts and that collect alone writes: the sessions give the windows that history
/// does not ask again, the transitions the removals that are known.
pub(crate) const OF_COLLECT: [&str; 2] = ["sessions", "transitions"];
/// Those of the census: a row that is there is not written again.
pub(crate) const OF_CENSUS: [&str; 3] = ["docs", "certs", "ip_info"];

/// The job rows whose checkpoint is a `Noted`: of the last restore, and of the last start of each role.
const RESTORE: &str = "on_disk:restore";
pub(crate) const COLLECT: &str = "on_disk:collect";
pub(crate) const CENSUS: &str = "on_disk:census";

/// By the UUID of a table, a block number: the rows of each part up to it are on the disk. A new table has a new UUID,
/// so a number never outlives its table.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Noted(BTreeMap<String, i64>);

impl Noted {
    /// Of the job row `name`; a checkpoint that this binary cannot read notes nothing.
    async fn read(pg: &impl GenericClient, name: &str) -> Result<Noted, Error> {
        let noted = job::position(pg, name).await?;
        Ok(noted
            .and_then(|noted| serde_json::from_value(noted).ok())
            .unwrap_or_default())
    }

    /// The parts that the last restore put on the disk with its call. Each has one block number, as an insert has.
    pub(crate) async fn restored(pg: &impl GenericClient) -> Result<Noted, Error> {
        Noted::read(pg, RESTORE).await
    }

    pub(crate) fn of(&self, uuid: &str) -> i64 {
        self.0.get(uuid).copied().unwrap_or(0)
    }

    async fn write(&self, pg: &impl GenericClient, name: &str) -> Result<(), Error> {
        // A map of numbers always serializes.
        let noted = serde_json::to_value(self).unwrap_or_default();
        job::set_position(pg, name, &noted, std::time::SystemTime::now()).await
    }
}

/// The parts of a table that can be missing on the disk, as a filter of its rows: those of one block number, above the
/// noted one. A merge of two parts spans two numbers and ClickHouse syncs it; an insert has one number, and so has a part
/// that a mutation, an ATTACH, a REPLACE or a RESTORE made of one. The level tells nothing: an insert into a table that
/// merges equal keys has level 1 (`optimize_on_insert`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Doubt(i64);

impl Doubt {
    pub(crate) async fn of(ch: &Client, noted: &[&Noted], table: &str) -> Result<Doubt, Error> {
        let uuid = uuid(ch, table).await?;
        Ok(Doubt(noted.iter().map(|n| n.of(&uuid)).max().unwrap_or(0)))
    }

    /// `of` for a table that no start notes.
    pub(crate) async fn since_restore(
        ch: &Client,
        pg: &impl GenericClient,
        table: &str,
    ) -> Result<Doubt, Error> {
        Doubt::of(ch, &[&Noted::restored(pg).await?], table).await
    }

    /// A name is `<partition>_<first block>_<last block>_<level>`, and no partition id here has a `_`. ClickHouse reads no
    /// part that the filter leaves out.
    pub(crate) fn sql(self) -> String {
        let of = |n: u8| format!("splitByChar('_', _part)[{n}]");
        format!(
            "({first} = {last} AND toInt64OrZero({first}) > {})",
            self.0,
            first = of(2),
            last = of(3)
        )
    }
}

async fn uuid(ch: &Client, table: &str) -> Result<String, Error> {
    ch.query(
        "SELECT toString(uuid) FROM system.tables WHERE database = currentDatabase() AND name = ?",
    )
    .bind(table)
    .fetch_one()
    .await
    .map_err(ch_error("read the id of a table"))
}

/// Whether `table` has a row that `filter` keeps, which is then in the table twice: as it was, and in a part that the
/// next call covers. The two have one key, so a merge takes one away; no plain MergeTree may come here.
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
        "INSERT INTO {table} SELECT * FROM {table} WHERE {filter}"
    )))
    .await
    .map_err(ch_error(format!("write the rows of {table} again")))?;
    Ok(true)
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

/// Every row in doubt of `tables`, which the caller alone writes, again and onto the disk; then the number up to which
/// the next start need not do it, in the job row `name`.
pub(crate) async fn whole(
    ch: &Client,
    pg: &impl GenericClient,
    disk: &DiskSync,
    tables: &[&str],
    name: &str,
) -> Result<(), Error> {
    let since = disk.since();
    let restored = Noted::restored(pg).await?;
    let mut noted = Noted::read(pg, name).await?;
    let before = noted.clone();
    for table in tables {
        let doubt = Doubt::of(ch, &[&restored, &noted], table).await?.sql();
        if again(ch, table, &doubt).await? {
            let last: i64 = ch
                .query(&format!(
                    "SELECT max(toInt64OrZero(splitByChar('_', _part)[3])) FROM {table} WHERE {doubt}"
                ))
                .fetch_one()
                .await
                .map_err(ch_error("read the last block of a table"))?;
            // No row in doubt is left when a merge took them all: the part of it is synced.
            let uuid = uuid(ch, table).await?;
            let last = last.max(noted.of(&uuid));
            noted.0.insert(uuid, last);
        }
    }
    if noted != before {
        disk.sync(since).await?;
        noted.write(pg, name).await?;
    }
    Ok(())
}

/// The bodies and the `by_arrival` rows of each block that a stopped import left open, before its numbers are freed: from
/// then on nothing tells that nobody acknowledged them. The `by_arrival` rows of a block go first, so they name each body
/// of it, also one that made a stored row richer. Returns the numbers. The caller makes the call.
pub(crate) async fn blocks(
    ch: &Client,
    pg: &impl GenericClient,
    import: BodyWriter,
) -> Result<Vec<i64>, Error> {
    let open = open_epoch::of_writer(pg, import).await?;
    if open.is_empty() {
        return Ok(Vec::new());
    }
    let restored = Noted::restored(pg).await?;
    let bodies = Doubt::of(ch, &[&restored], "events").await?.sql();
    let arrivals = Doubt::of(ch, &[&restored], "by_arrival").await?.sql();
    for (number, days) in &open {
        again(
            ch,
            "by_arrival",
            &format!("{arrivals} AND epoch = {number}"),
        )
        .await?;
        // The days narrow the read, as the keys of `by_arrival` are not those of `events`. With no day it has no body.
        let days: Vec<String> = days.iter().map(i32::to_string).collect();
        if days.is_empty() {
            continue;
        }
        let filter = format!(
            "{bodies} AND ins IN ({}) AND \
             (kind, created_at, toFixedString(substring(id, 1, 8), 8), toFixedString(substring(pubkey, 1, 4), 4)) IN \
             (SELECT kind, created_at, id8, pk4 FROM by_arrival WHERE epoch = {number})",
            days.join(", ")
        );
        again(ch, "events", &filter).await?;
    }
    Ok(open.into_iter().map(|(number, _)| number).collect())
}

/// The blocks of now, for `restored`: read before the call of the restore.
pub(crate) async fn blocks_of_restore(store: &Store) -> Result<Noted, Error> {
    let rows: Vec<(String, i64)> = store
        .clickhouse()
        .query(
            "SELECT toString(any(t.uuid)), max(p.max_block_number) FROM system.parts AS p \
             INNER JOIN system.tables AS t ON t.database = p.database AND t.name = p.table \
             WHERE p.database = currentDatabase() AND p.active GROUP BY p.table",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the parts of a restore"))?;
    Ok(Noted(rows.into_iter().collect()))
}

/// After the call of a restore. Where ClickHouse syncs each insert there is none, and nothing is noted: the first starts
/// then write the restored rows again, with a sync.
pub(crate) async fn note_restore(store: &Store, blocks: Noted) -> Result<(), Error> {
    match store.disk().is_one_call() {
        true => blocks.write(store.postgres(), RESTORE).await,
        false => Ok(()),
    }
}
