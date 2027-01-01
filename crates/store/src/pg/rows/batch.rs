//! `batch`: one row per acknowledged epoch, the history of W. The epoch transaction writes it (`pg::commit_epoch`);
//! `status` reads the newest rows of the live lane (docs/spec/flow.md#status, docs/spec/data.md#postgresql).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use super::open_epoch::BodyWriter;
use crate::{Error, pg_error};

/// One row, without its writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub epoch: i64,
    /// Every row of the writer received up to this time is written.
    pub w: SystemTime,
    /// The insert day of the rows of the epoch, days since 1970-01-01 UTC.
    pub insert_day: i32,
    pub rows: i64,
    pub chain_ms: i32,
}

/// Writes the row of the acknowledged epoch `epoch` of `writer`, inside the transaction of its acknowledgement, and
/// returns the id of that transaction.
pub(crate) async fn add(
    c: &impl GenericClient,
    writer: BodyWriter,
    epoch: u64,
    w_ms: i64,
    insert_day: u16,
    rows: u64,
    chain_ms: u64,
) -> Result<String, Error> {
    c.query_one(
        "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) \
         VALUES ($1, $2, timestamptz 'epoch' + $3::bigint * interval '1 millisecond', $4, $5, $6) \
         RETURNING pg_current_xact_id()::text",
        &[
            &i64::try_from(epoch).unwrap_or(i64::MAX),
            &writer.to_string(),
            &w_ms,
            &i32::from(insert_day),
            &i64::try_from(rows).unwrap_or(i64::MAX),
            &i32::try_from(chain_ms).unwrap_or(i32::MAX),
        ],
    )
    .await
    .map(|r| r.get(0))
    .map_err(pg_error("write the batch row"))
}

/// The last acknowledged epoch of `writer`; `None` before its first one.
pub(crate) async fn last_epoch(
    c: &impl GenericClient,
    writer: BodyWriter,
) -> Result<Option<u64>, Error> {
    let at = "read the last epoch of a writer";
    let row = c
        .query_one(
            "SELECT max(epoch) FROM batch WHERE writer = $1",
            &[&writer.to_string()],
        )
        .await
        .map_err(pg_error(at))?;
    let epoch: Option<i64> = get(&row, 0, at)?;
    Ok(epoch.map(|n| u64::try_from(n).unwrap_or(0)))
}

/// The epochs of a writer at one instant (docs/spec/flow.md#epoch-number).
#[derive(Debug)]
pub struct Epochs {
    /// Those that are acknowledged, the lowest first. A writer has one chain in flight, so none of its epochs can still come
    /// below one of them.
    pub acknowledged: Vec<u64>,
    /// The number that it holds. Without one, each row of the writer that is in the store is of an acknowledged epoch.
    pub open: Option<u64>,
}

/// The epochs of `writer`, the acknowledged ones from the number `from` on, at most `limit`.
pub(crate) async fn epochs_from(
    c: &impl GenericClient,
    writer: BodyWriter,
    from: u64,
    limit: i64,
) -> Result<Epochs, Error> {
    let at = "read the epochs of a writer";
    let row = c
        .query_one(
            "SELECT ARRAY(SELECT epoch FROM batch WHERE writer = $1 AND epoch >= $2 ORDER BY epoch LIMIT $3), \
                    (SELECT min(epoch) FROM open_epoch WHERE writer = $1)",
            &[
                &writer.to_string(),
                &i64::try_from(from).unwrap_or(i64::MAX),
                &limit,
            ],
        )
        .await
        .map_err(pg_error(at))?;
    let number = |n| u64::try_from(n).unwrap_or(0);
    Ok(Epochs {
        acknowledged: get::<Vec<i64>>(&row, 0, at)?
            .into_iter()
            .map(number)
            .collect(),
        open: get::<Option<i64>>(&row, 1, at)?.map(number),
    })
}

/// The last acknowledged epoch of each insert day, of any writer, in the order of the days: (`insert_day`, `epoch`).
pub(crate) async fn last_of_days(c: &impl GenericClient) -> Result<Vec<(i32, i64)>, Error> {
    let at = "read the last epoch of each insert day";
    c.query(
        "SELECT insert_day, max(epoch) FROM batch GROUP BY insert_day ORDER BY insert_day",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| Ok((get(r, 0, at)?, get(r, 1, at)?)))
    .collect()
}

/// The insert days of the acknowledged epochs from `from` to `end`, of any writer, in their order, each with its lowest
/// number.
pub(crate) async fn days_between(
    c: &impl GenericClient,
    from: u64,
    end: u64,
) -> Result<Vec<(i32, u64)>, Error> {
    let at = "read the insert days of the epochs";
    let number = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    c.query(
        "SELECT insert_day, min(epoch) FROM batch WHERE epoch BETWEEN $1 AND $2 GROUP BY insert_day ORDER BY insert_day",
        &[&number(from), &number(end)],
    )
    .await
    .map_err(pg_error(at))?
    .iter()
    .map(|r| {
        let low: i64 = get(r, 1, at)?;
        Ok((get(r, 0, at)?, u64::try_from(low).unwrap_or(0)))
    })
    .collect()
}

/// The rows of the acknowledged epochs of each insert day `first` to `last`, of any writer, in the order of the days:
/// (`insert_day`, the rows). A day with no epoch is absent.
pub async fn rows_of_days(
    c: &impl GenericClient,
    first: i32,
    last: i32,
) -> Result<Vec<(i32, u64)>, Error> {
    let at = "read the rows of the insert days";
    let days = c
        .query(
            "SELECT insert_day, sum(rows)::bigint FROM batch WHERE insert_day BETWEEN $1 AND $2 GROUP BY insert_day ORDER BY insert_day",
            &[&first, &last],
        )
        .await
        .map_err(pg_error(at))?;
    days.iter()
        .map(|r| {
            let rows: i64 = get(r, 1, at)?;
            Ok((get(r, 0, at)?, u64::try_from(rows).unwrap_or(0)))
        })
        .collect()
}

/// The insert day of the first acknowledged epoch with rows, of any writer; `None`: there is none. It is the first
/// insert day of the record, with no read of the record: an epoch has the number of its seal, so the order of the
/// primary key is that of the days.
pub(crate) async fn first_day(c: &impl GenericClient) -> Result<Option<i32>, Error> {
    let at = "read the first insert day";
    c.query_opt(
        "SELECT insert_day FROM batch WHERE rows > 0 ORDER BY epoch LIMIT 1",
        &[],
    )
    .await
    .map_err(pg_error(at))?
    .map(|r| get(&r, 0, at))
    .transpose()
}

/// The `n` rows of `writer` with the highest epochs, the highest first. The first epoch after a restart can have a
/// lower `w` than the one before it (`pg::w_ms`), so the order is by epoch, never by `w`.
pub async fn newest(
    c: &impl GenericClient,
    writer: BodyWriter,
    n: u32,
) -> Result<Vec<Batch>, Error> {
    let at = "read the newest batch rows";
    let rows = c
        .query(
            "SELECT epoch, w, insert_day, rows, chain_ms FROM batch WHERE writer = $1 ORDER BY epoch DESC LIMIT $2",
            &[&writer.to_string(), &i64::from(n)],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Batch {
                epoch: get(r, 0, at)?,
                w: get(r, 1, at)?,
                insert_day: get(r, 2, at)?,
                rows: get(r, 3, at)?,
                chain_ms: get(r, 4, at)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{BodyWriter, last_epoch};
    use crate::ops::doctor::last_closed;
    use crate::testkit::TempDb;
    use crate::writer::Lane;

    // Property: W of a lane and of both, the last epoch of a lane and the last closed day cost the same however many
    // epochs the history holds: none of their reads scans `batch`, and all together take a few entries of its indexes,
    // also beside an import that writes. W is the highest one also when the newest epoch has none, as the first one
    // after a restart. Source of truth: the counters of PostgreSQL for the table, and the 60,000 epochs written here.
    #[tokio::test]
    async fn the_newest_of_a_lane_reads_no_history() {
        let db = TempDb::new().await;
        let store = db.store();
        db.postgres()
            .batch_execute(
                "INSERT INTO batch SELECT n, CASE n % 6 WHEN 0 THEN 'bulk' WHEN 1 THEN 'import:7' ELSE 'live' END, \
                   to_timestamp(CASE WHEN n > 59998 THEN 0 ELSE n END), \
                   n / 6000 + CASE n % 6 WHEN 1 THEN 90 ELSE 100 END, 1, 1 \
                 FROM generate_series(1, 60000) AS n; \
                 INSERT INTO batch VALUES (60001, 'import:7', now(), 107, 1, 1); \
                 INSERT INTO open_epoch VALUES (60002, 'import:7'); \
                 UPDATE collect_stop SET clean = false; ANALYZE batch",
            )
            .await
            .unwrap();
        let counters = async || -> (i64, i64) {
            // of the connection of the reads, at the end of this statement
            let flush = "SELECT pg_stat_force_next_flush()";
            store.postgres().batch_execute(flush).await.unwrap();
            let read = "SELECT seq_scan, idx_tup_read FROM pg_stat_user_tables JOIN \
                          (SELECT relid, sum(idx_tup_read)::bigint AS idx_tup_read FROM pg_stat_user_indexes \
                           GROUP BY relid) AS i USING (relid) WHERE relname = 'batch'";
            let row = db.postgres().query_one(read, &[]).await.unwrap();
            (row.get(0), row.get(1))
        };
        let (scans, entries) = counters().await;

        assert_eq!(store.w_ms().await.unwrap(), Some(59_998_000));
        // the smaller W of the two lanes, as each answer asks it
        assert_eq!(store.as_of_ms().await.unwrap(), Some(59_994_000));
        for (lane, last) in [(Lane::Live, 59_999), (Lane::Bulk, 60_000)] {
            let writer = BodyWriter::Collect(lane);
            assert_eq!(
                last_epoch(store.postgres(), writer).await.unwrap(),
                Some(last)
            );
        }
        // the last day of live is 109, that of the other lane is 110
        assert_eq!(last_closed(store, 200).await.unwrap(), 108);
        let run = "INSERT INTO job (name, state) VALUES ('import:7', 'running')";
        db.postgres().batch_execute(run).await.unwrap();
        // the last block of the import is of day 107
        assert_eq!(last_closed(store, 200).await.unwrap(), 106);

        let (scans_after, entries_after) = counters().await;
        assert_eq!(scans_after, scans);
        assert!(entries_after - entries < 50, "{entries} to {entries_after}");
    }

    // Property: an answer is whole up to the smaller W of the two lanes, and a lane counts from its first epoch on: with
    // no epoch of either there is no time, also beside an import, with one of a single lane it is that of this lane,
    // whichever it is. Source of truth: docs/spec/flow.md#lanes, and the epochs written here.
    #[tokio::test]
    async fn a_lane_with_no_epoch_holds_back_no_answer() {
        let db = TempDb::new().await;
        let as_of = async |epochs: &str| {
            let sql = format!(
                "DELETE FROM batch; INSERT INTO batch SELECT n, writer, to_timestamp(w), 1, 1, 1 \
                 FROM (VALUES {epochs}) AS e (n, writer, w)"
            );
            db.postgres().batch_execute(&sql).await.unwrap();
            db.store().as_of_ms().await.unwrap()
        };
        assert_eq!(db.store().as_of_ms().await.unwrap(), None);
        assert_eq!(as_of("(1, 'import:7', 5)").await, None);
        assert_eq!(
            as_of("(1, 'import:7', 5), (2, 'live', 20)").await,
            Some(20_000)
        );
        assert_eq!(
            as_of("(1, 'import:7', 5), (2, 'bulk', 10)").await,
            Some(10_000)
        );
        assert_eq!(
            as_of("(1, 'live', 20), (2, 'bulk', 10)").await,
            Some(10_000)
        );
        assert_eq!(
            as_of("(1, 'live', 20), (2, 'bulk', 30)").await,
            Some(20_000)
        );
    }
}
