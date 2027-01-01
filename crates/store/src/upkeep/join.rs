//! Joins a month of the record that stayed in many parts. The engine merges while rows come in; of a month that gets few it
//! leaves what is there, and each search opens every part.

use bigbrotr_core::clock;

use crate::disk::{self, DiskFreeMin};
use crate::ops::bulk::Ids;
use crate::partition::OF_STANDING;
use crate::upkeep::{Turn, Waits};
use crate::{Error, Store, ch_error};

/// The kind of the query ids of these statements.
const KIND: &str = "join";
/// As many parts cost a search nothing that a person notices: 4 ms, against 45 ms with a month in hundreds (measured).
const MOST: u64 = 30;
/// The engine's answer to an `OPTIMIZE` that found a merge at work: `CANNOT_ASSIGN_OPTIMIZE`.
const AT_WORK: &str = "Code: 388.";

/// One step: of the months with too many parts, the one with the most becomes one part. `Done`: there is none, but for
/// those whose largest part is younger than `rests_s` seconds, so a month that gets rows all the time is not written again
/// and again. The old parts stay on the disk for some minutes: the free space says when the next month can go.
pub async fn step(store: &Store, min: DiskFreeMin, rests_s: u64) -> Result<Turn, Error> {
    let ids = Ids::of(store.clickhouse()).await?;
    // One of a worker that was killed goes on in the engine, and takes disk that nobody sees yet.
    let sql = "SELECT count() FROM system.processes WHERE startsWith(query_id, ?)";
    let runs = store.clickhouse().query(sql).bind(ids.each(KIND));
    let runs: u64 = (runs.fetch_one().await).map_err(ch_error("look for a join that runs"))?;
    if runs > 0 {
        return Ok(Turn::Waits(Waits::Engine));
    }
    // Every epoch writes a part of this month and one of the profiles, which the engine joins all day.
    let sql = "SELECT table, partition_id, sum(bytes_on_disk) FROM system.parts \
               WHERE database = currentDatabase() AND active AND table IN ('events', 'copy_changes') \
                 AND partition_id NOT IN (toString(toYYYYMM(toDateTime(?, 'UTC'))), toString(?)) \
               GROUP BY table, partition_id \
               HAVING count() > ? AND argMax(modification_time, bytes_on_disk) <= now() - ? \
               ORDER BY count() DESC, table, partition_id";
    let many = store.clickhouse().query(sql);
    let many = many.bind(clock::now_ms() / 1_000).bind(OF_STANDING);
    let many: Vec<(String, String, u64)> = (many.bind(MOST).bind(rests_s).fetch_all().await)
        .map_err(ch_error("look for months in many parts"))?;
    let mut waits = None;
    for (table, month, bytes) in many {
        if let Some(missing) = disk::missing(store, min, disk::to_rewrite(bytes)).await? {
            waits = waits.or(Some(Waits::Room(missing)));
            continue;
        }
        let sql = format!("OPTIMIZE TABLE {table} PARTITION ID '{month}' FINAL");
        let query = ids.tag(store.clickhouse().query(&sql), KIND);
        match (query.with_setting("optimize_throw_if_noop", "1"))
            .execute()
            .await
        {
            Ok(()) => {
                tracing::info!(table, month, "the parts of a month are joined");
                return Ok(Turn::More);
            }
            Err(clickhouse::error::Error::BadResponse(text)) if text.starts_with(AT_WORK) => {
                waits = Some(Waits::Engine);
            }
            Err(e) => return Err(ch_error(format!("join the parts of {month} of {table}"))(e)),
        }
    }
    Ok(waits.map_or(Turn::Done, Turn::Waits))
}
