//! `prune_kept`: the events that a prune left with no copy, though their insert day and their month say that they have
//! one (docs/spec/data.md#prune-kept). `events_without_copy` of `doctor` leaves out these bodies and no
//! other, `doctor` gives the number of those that still have none, and `restore` removes none of them.

use super::import::IN_ORDER;
use super::{Lock, keys};
use crate::client::Client;
use crate::ops::{bulk, must_have_copy};
use crate::partition::only;
use crate::pg::rows::part_snapshot;
use crate::{Error, Store, ch_error};

/// The bodies of `events` that no row names, as a filter; `rows`: a filter of the same bodies on the columns that both
/// tables have (`insert_day`, `created_at`, `id` and the partition), so that the read holds their keys only.
pub(in crate::ops) fn unnamed(rows: &str) -> String {
    format!(
        "(insert_day, created_at, id) NOT IN (SELECT insert_day, created_at, id FROM prune_kept WHERE {rows})"
    )
}

/// The number of events that the prunes kept and that have no copy now: another source can have brought one since.
/// One partition at a time, so that the read holds the keys of one. `ch` has the limits of the reads of `doctor`.
pub(in crate::ops) async fn count(ch: &Client) -> Result<u64, Error> {
    let at = "count the events that a prune kept";
    let mut n = 0;
    for p in partitions(ch, at).await? {
        let here = only(p);
        n += ch
            .query(&format!(
                "SELECT count() FROM prune_kept FINAL WHERE {here} AND (created_at, id) NOT IN ( \
                   SELECT created_at, id FROM copy_changes WHERE {here} \
                   AND (created_at, id) IN (SELECT created_at, id FROM prune_kept WHERE {here}))"
            ))
            .fetch_one::<u64>()
            .await
            .map_err(ch_error(at))?;
    }
    Ok(n)
}

/// The partitions that hold rows.
async fn partitions(ch: &Client, at: &'static str) -> Result<Vec<u32>, Error> {
    ch.query("SELECT DISTINCT toUInt32(_partition_id) FROM prune_kept")
        .fetch_all()
        .await
        .map_err(ch_error(at))
}

/// Names the events of the partition `p` whose key the query `keys` finds. An event of a day or a month with no copy
/// by design needs no row, and one that has a row gets no second one.
pub(super) async fn write(store: &Store, lock: &Lock, p: u32, keys: &str) -> Result<(), Error> {
    let here = only(p);
    lock.prove().await?;
    bulk::limited(store.clickhouse())
        .query(&format!(
            "INSERT INTO prune_kept (part, insert_day, created_at, id) \
             SELECT DISTINCT toUInt32(_partition_id), insert_day, created_at, id FROM events \
             WHERE {here} AND {must} AND {unnamed} AND (created_at, id) IN ({keys}) {IN_ORDER}",
            must = must_have_copy(),
            unnamed = unnamed(&here),
        ))
        .execute()
        .await
        .map_err(ch_error("name the events that stay"))
}

/// The end of each form: the rows of `months` whose event is gone go too.
pub(super) async fn tidy(store: &Store, lock: &Lock, months: &[u32]) -> Result<(), Error> {
    let at = "delete the rows of the events that a prune kept";
    let ch = bulk::limited(store.clickhouse());
    let held = partitions(&ch, at).await?;
    for p in held.into_iter().filter(|p| months.contains(p)) {
        let here = only(p);
        let gone = format!(
            "{here} AND (insert_day, created_at, id) NOT IN (SELECT insert_day, created_at, id FROM events \
             WHERE {here} AND (created_at, id) IN (SELECT created_at, id FROM prune_kept WHERE {here}))"
        );
        let rows: u64 = ch
            .query(&format!("SELECT count() FROM prune_kept WHERE {gone}"))
            .fetch_one()
            .await
            .map_err(ch_error(at))?;
        if rows == 0 {
            continue;
        }
        lock.prove().await?;
        ch.query(&format!("DELETE FROM prune_kept WHERE {gone}"))
            .execute()
            .await
            .map_err(ch_error(at))?;
        keys::gone(store, "prune_kept", &gone).await?;
        part_snapshot::forget(store.postgres(), "prune_kept", &[p.to_string().as_str()]).await?;
    }
    Ok(())
}
