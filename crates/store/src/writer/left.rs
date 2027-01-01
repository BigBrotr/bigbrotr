//! The blocks that a stopped import left open. The tray has every row of a block before its table does, so a block is
//! finished from there, by whoever goes on with the import, by the worker, or by a removal before it undoes the import, and
//! nothing else has to remember it.

use std::num::NonZeroU16;
use std::time::Instant;

use tokio_postgres::Client as Pg;

use super::doubt::in_one_go;
use super::{ImportIds, Rewriter};
use crate::client::Client;
use crate::dedupe::fallback::{self, Key};
use crate::disk_sync::DiskSync;
use crate::door::{COPY, EVENT};
use crate::locator::short_key;
use crate::ops::rebuild;
use crate::pg::rows::open_epoch::{self, BodyWriter};
use crate::pg::rows::{batch, job};
use crate::{Error, ch_error, pg_error};

/// The events whose index rows go in at once (start value).
const AT_ONCE: usize = 10_000;

/// Finishes the open blocks of the import `run` and closes their numbers; returns how many. The caller holds the job lock
/// of the import on `pg`, and no insert of it runs. So a removal waits for this, and finds after it what came in; one that
/// went before has taken its rows out of the tray.
pub(crate) async fn finish(
    ch: &Client,
    ids: &ImportIds,
    pg: &mut Pg,
    disk: &DiskSync,
) -> Result<u64, Error> {
    let (run, rewriter) = (ids.run(), &ids.rewriter(ch));
    let writer = BodyWriter::Import(run);
    let open = open_epoch::of_writer(pg, writer).await?;
    if open.is_empty() {
        return Ok(0);
    }
    for epoch in &open {
        let start = Instant::now();
        let Finished {
            events,
            copies,
            insert_day,
        } = block(rewriter, disk, run, *epoch).await?;
        let chain_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let at = "close a block that an import left open";
        let tx = pg.transaction().await.map_err(pg_error(at))?;
        let number = u64::try_from(*epoch).unwrap_or(0);
        // With no copy in the tray nothing came in under the number. Else it ends as every other one: a removal, the copy of
        // the day and the walk by arrival ask `batch` what was written.
        if copies > 0 {
            let rows = events + copies;
            batch::add(&tx, writer, number, *epoch, insert_day, rows, chain_ms).await?;
        }
        job::finished(&tx, run, events).await?;
        open_epoch::acknowledged(&tx, number).await?;
        tx.commit().await.map_err(pg_error(at))?;
        tracing::info!(
            run,
            epoch,
            events,
            "a block that an import left open is finished"
        );
    }
    Ok(crate::count(open.len()))
}

/// What the tray had of a block.
struct Finished {
    /// The record had none of them when the import wrote them into the tray.
    events: u64,
    copies: u64,
    insert_day: u16,
}

/// The steps of the chain from the tray on: the events with their lists, the disk, the other indexes and the copies, the
/// disk.
async fn block(
    rewriter: &Rewriter,
    disk: &DiskSync,
    run: NonZeroU16,
    epoch: i64,
) -> Result<Finished, Error> {
    let since = disk.since();
    let of_block = format!("import_id = {run} AND epoch = {epoch}");
    let sql =
        format!("INSERT INTO events ({EVENT}) SELECT {EVENT} FROM tray_events WHERE {of_block}");
    rewriter
        .send(
            "finish the events of a block",
            in_one_go(rewriter.ch().query(&sql)),
        )
        .await?;
    disk.sync(since).await?;
    let sql = format!(
        "SELECT kind, pubkey, created_at, id, insert_day FROM tray_events FINAL WHERE {of_block}"
    );
    let mut rows = rewriter.ch().query(&sql).fetch::<fallback::Row>();
    let mut keys: Vec<Key> = Vec::with_capacity(AT_ONCE);
    let mut events = 0;
    loop {
        let row = rows
            .next()
            .await
            .map_err(ch_error("read the events of a block"))?;
        let is_end = row.is_none();
        keys.extend(row.map(|row| row.key()));
        if keys.len() >= AT_ONCE || is_end {
            rebuild::ids_of_bodies(rewriter, &keys).await?;
            arrivals(rewriter, epoch, &keys).await?;
            events += crate::count(keys.len());
            keys.clear();
        }
        if is_end {
            break;
        }
    }
    // The start of a pubkey finds the events by their key. One that did not get to the tray has no event here.
    let of_copies = format!("FROM tray_copy_changes WHERE {of_block}");
    let sql = format!(
        "INSERT INTO copy_changes ({COPY}) SELECT {COPY} {of_copies} AND (created_at, id) IN ( \
           SELECT created_at, id FROM events \
           PREWHERE (kind, pk4) IN (SELECT kind, {} {of_copies}) \
           WHERE (created_at, id) IN (SELECT created_at, id {of_copies}))",
        short_key("first.pubkey8", 4)
    );
    rewriter
        .send(
            "finish the copies of a block",
            in_one_go(rewriter.ch().query(&sql)),
        )
        .await?;
    disk.sync(since).await?;
    let sql = format!(
        "SELECT count(), max(first.insert_day) FROM tray_copy_changes FINAL WHERE {of_block}"
    );
    let (copies, insert_day) = (rewriter.ch().query(&sql).fetch_one().await)
        .map_err(ch_error("count the copies of a block"))?;
    Ok(Finished {
        events,
        copies,
        insert_day,
    })
}

/// The rows of `by_arrival` of the events of `keys` under the open number `epoch`, as the chain writes them: no walk has
/// passed it.
async fn arrivals(rewriter: &Rewriter, epoch: i64, keys: &[Key]) -> Result<(), Error> {
    for batch in keys.chunks(fallback::BATCH) {
        let (table, fields) = fallback::as_table(batch);
        let sql = format!(
            "INSERT INTO by_arrival (epoch, id8, kind, created_at, pk4) SELECT {epoch}, {}, kind, created_at, {} FROM {table}",
            short_key("id", 8),
            short_key("pubkey", 4)
        );
        let query = in_one_go(fallback::with_fields(rewriter.ch().query(&sql), &fields));
        rewriter
            .send("write the arrivals of a cut block again", query)
            .await?;
    }
    Ok(())
}
