//! What a removal of whole months leaves (docs/spec/data.md#present-state): the newest profile, contact list and relay
//! list of each author, the requests that name one of them, and the sightings and transitions of both. Step 1 writes
//! their keys into `prune_keys`; steps 2 and 3 put in place of each partition the rows of its keys, or drop one that has
//! none. A partition changes in one statement, so a reader finds the rows that stay at any moment. A run that stopped
//! after step 1 or 2 writes the keys again first: collect wrote meanwhile, also into these months, and `events` holds
//! every version until step 3.

use std::collections::BTreeMap;
use std::time::SystemTime;

use bigbrotr_core::policy::{BELOW_SINCE, PRESENT};
use serde::Deserialize;

use super::kept;
use super::keys::{self, PARTITION, keys, months};
use super::{Form, Lock, NO_DROP_LIMIT, Part, drop_partitions, parts, window};
use crate::ops::bulk;
use crate::pg::rows::repeats::{self, Table};
use crate::writer::REQUESTS;
use crate::{Error, Store, ch_error};

/// The versions of one author that a removal looks at, the newest first (start value). More than one, as the insert day
/// alone does not say whether a version dated a day after it competes (docs/spec/data.md#current-state).
const NEWEST: usize = 8;

/// `PRESENT` as a list of SQL.
fn kinds() -> String {
    PRESENT.map(|k| k.0.to_string()).join(", ")
}

/// The rows of the newest versions of the whole record, those of the authors that `of` gives. The newest version is that
/// of the table `current`: the highest `created_at`, then the lowest id, not dated over a day after its arrival. That
/// arrival is on the insert day: each version that competes for certain is `sure`, and a newer one that perhaps competes
/// stays with it.
fn newest(of: &str) -> String {
    format!(
        "SELECT kind, pubkey, toUInt64(-version.1) AS created_at, version.2 AS id FROM ( \
           WITH (-toInt64(created_at), id) AS v, created_at <= (toUInt64(ins) + 1) * 86400 AS is_sure \
           SELECT kind, pubkey, max(is_sure) AS has_sure, minIf(v, is_sure) AS sure, \
             groupArraySorted({NEWEST})(v) AS versions \
           FROM events WHERE kind IN ({}) AND created_at <= (toUInt64(ins) + 2) * 86400{of} GROUP BY kind, pubkey) \
         ARRAY JOIN if(has_sure, arrayConcat(arrayFilter(x -> x <= sure, versions), if(has(versions, sure), [], [sure])), \
                       versions) AS version",
        kinds()
    )
}

/// The `created_at` of the partitions `months`.
fn within(months: &[u32]) -> String {
    let windows: Vec<String> = months.iter().map(|p| format!("({})", window(*p))).collect();
    format!("({})", windows.join(" OR "))
}

/// The rows of `events` that stay in the partitions `months`: the newest versions, and the requests to delete and to vanish
/// that name one, wherever it is, by the rules of a mark (docs/spec/data.md#current-state). Without its request a deleted
/// profile would show as live. A request to vanish from some relays stays too: the reads about these relays mark by it.
fn stays(months: &[u32]) -> String {
    let within = within(months);
    let requests = format!("FROM events WHERE kind IN {REQUESTS} AND {within}");
    format!(
        "SELECT kind, pubkey, created_at, id FROM ({}) WHERE {within} \
         UNION ALL \
         SELECT r.kind, r.pubkey, r.created_at, r.id FROM (SELECT kind, pubkey, created_at, id, tags {requests}) AS r \
         INNER JOIN (SELECT pubkey, groupArray((concat(toString(kind), ':', lower(hex(pubkey)), ':'), created_at, \
                                               lower(hex(id)))) AS named FROM ({}) GROUP BY pubkey) AS v \
           ON v.pubkey = r.pubkey \
         WHERE arrayExists(x -> if(r.kind = 62, x.2 <= r.created_at, \
             arrayExists(t -> t[1] = 'e' AND t[2] = x.3 OR t[1] = 'a' AND t[2] = x.1 AND x.2 <= r.created_at, \
                         r.tags)), v.named)",
        newest(""),
        newest(&format!(" AND pubkey IN (SELECT pubkey {requests})")),
    )
}

/// Step 1: the keys of `stays` in the months of `form`, in the place of those of an earlier try, under a proof of the lock.
pub(super) async fn write(store: &Store, lock: &Lock, id: u64, form: &Form) -> Result<(), Error> {
    keys::forget(store, lock, id).await?;
    lock.prove().await?;
    bulk::limited(store.clickhouse())
        .query(&format!(
            "INSERT INTO prune_keys (run, kind, pubkey, created_at, id) \
             SELECT {id}, kind, pubkey, created_at, id FROM ({}) SETTINGS optimize_aggregation_in_order = 1",
            stays(form.months())
        ))
        .execute()
        .await
        .map_err(ch_error("write the keys of the newest versions"))
}

/// Names in `prune_kept` what stays by the keys of the run `id` and has no sighting: a request that named nothing when
/// step 2 took its sightings, and that names a version that came after the run stopped.
pub(super) async fn name(store: &Store, lock: &Lock, id: u64) -> Result<(), Error> {
    for p in months(store, id).await? {
        let window = window(p);
        // Of the sightings, those of the keys alone: step 2 can have stopped before it took the others of the month.
        let unseen = format!(
            "SELECT created_at, id FROM prune_keys WHERE run = {id} AND {window} \
               AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {window} AND {})",
            keys(id, p)
        );
        kept::write(store, lock, p, &unseen).await?;
    }
    Ok(())
}

/// Those of the partitions `months` that hold an event of a kind that history asks above its bottom alone
/// (docs/spec/collect.md#present-state).
pub(super) async fn with_history(store: &Store, months: &[u32]) -> Result<Vec<u32>, Error> {
    let below = BELOW_SINCE.map(|k| k.0.to_string()).join(", ");
    bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT DISTINCT toUInt32(_partition_id) FROM events WHERE {} AND kind NOT IN ({below})",
            within(months)
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the months that history asked for"))
}

/// What a removal of whole months takes of `parts`: each without what stays, and none of which nothing goes. The events
/// are counted, each stored row; the sightings and the transitions go in the proportion of their events, and the bytes in
/// that of the rows, an estimate: a count would read the ids of every sighting.
pub(super) async fn goes(store: &Store, parts: Vec<Part>) -> Result<Vec<Part>, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Stays {
        month: u32,
        rows: u64,
    }
    let events = parts.iter().filter(|p| p.table == "events");
    let held: BTreeMap<u32, u64> = events.map(|p| (p.value, p.rows)).collect();
    if held.is_empty() {
        return Ok(parts);
    }
    let months: Vec<u32> = held.keys().copied().collect();
    let stays: Vec<Stays> = bulk::limited(store.clickhouse())
        .query(&format!(
            "SELECT {PARTITION} AS month, count() AS rows FROM ({}) GROUP BY month SETTINGS optimize_aggregation_in_order = 1",
            stays(&months)
        ))
        .fetch_all()
        .await
        .map_err(ch_error("count the newest versions, which stay"))?;
    let stays: BTreeMap<u32, u64> = stays.into_iter().map(|s| (s.month, s.rows)).collect();
    let gone = |mut part: Part| {
        let (of, stays) = match part.table.as_str() {
            "samples" => (0, 0),
            _ => (
                held.get(&part.value).copied().unwrap_or(0),
                stays.get(&part.value).copied().unwrap_or(0),
            ),
        };
        if of > 0 {
            let left = |n: u64| {
                let stays = u128::from(n) * u128::from(stays.min(of)) / u128::from(of);
                n - u64::try_from(stays).unwrap_or(n)
            };
            (part.rows, part.bytes) = (left(part.rows), left(part.bytes));
        }
        (part.rows > 0).then_some(part)
    };
    Ok(parts.into_iter().filter_map(gone).collect())
}

/// Leaves of the partitions of `form` in `table` only the rows of the keys of the run `id`, under a proof of the lock;
/// returns the rows that went. The rows that stay are written beside the partition first, which the engine refusal does
/// not hold back: they are few, and a removal is the way out of a full disk (docs/spec/flow.md#disk). A partition that
/// went before is no error.
pub(super) async fn leave(
    store: &Store,
    lock: &Lock,
    (id, form): (u64, &Form),
    table: Table,
) -> Result<u64, Error> {
    let stored = parts(store, &[table.as_str()]).await?;
    let stored = stored.iter().filter(|p| form.months().contains(&p.value));
    let of_keys = months(store, id).await?;
    let (some, none): (Vec<&Part>, Vec<&Part>) = stored.partition(|p| of_keys.contains(&p.value));
    let gone: Vec<u32> = none.iter().map(|p| p.value).collect();
    let mut rows = drop_partitions(store, lock, table.as_str(), &gone).await?;
    // A run that stopped can have replaced a partition and set no mark. Its `_next` has the rows still, and nothing more
    // goes from that partition now.
    let next = format!("{}_next", table.as_str());
    for part in parts(store, &[&next]).await? {
        mark(store, table, part.value).await?;
    }
    for part in some {
        let stays = replace(store, lock, id, table, (part.value, part.rows)).await?;
        rows += part.rows.saturating_sub(stays);
    }
    Ok(rows)
}

/// As after a compaction: the next backup copies the partition whole, so what went leaves the target with the backups from
/// before (docs/spec/deploy.md#backup). The repeated rows of what stays are still there.
async fn mark(store: &Store, table: Table, p: u32) -> Result<(), Error> {
    let Ok(part) = i32::try_from(p) else {
        return Ok(());
    };
    repeats::reset(store.postgres(), table, part, 0, None, SystemTime::now()).await
}

/// `leave` for the partition `p` of `rows` rows; returns those that stay.
async fn replace(
    store: &Store,
    lock: &Lock,
    id: u64,
    of: Table,
    (p, rows): (u32, u64),
) -> Result<u64, Error> {
    let table = of.as_str();
    let ch = bulk::limited(store.clickhouse());
    let run = async |sql: String| {
        let sent = ch.query(&sql).execute().await;
        sent.map_err(ch_error(format!("leave the newest versions in {table}")))
    };
    let since = store.disk().since();
    lock.prove().await?;
    // A name of the steps of the statistics, which no backup and no part snapshot takes for a table of the record.
    run(format!("DROP TABLE IF EXISTS {table}_next {NO_DROP_LIMIT}")).await?;
    run(format!(
        "CREATE TABLE {table}_next AS {table} \
         SETTINGS min_free_disk_bytes_to_perform_insert = 0, min_free_disk_ratio_to_perform_insert = 0"
    ))
    .await?;
    run(format!(
        "INSERT INTO {table}_next SELECT * FROM {table} WHERE {} AND {}",
        window(p),
        keys(id, p)
    ))
    .await?;
    let stays: u64 = ch
        .query(&format!("SELECT count() FROM {table}_next"))
        .fetch_one()
        .await
        .map_err(ch_error(format!("count the newest versions in {table}")))?;
    if stays == rows {
        // Nothing goes, so no backup has to copy the partition again.
        run(format!("DROP TABLE {table}_next {NO_DROP_LIMIT}")).await?;
        return Ok(stays);
    }
    // The engine refuses to replace a partition from an empty one.
    let change = match stays {
        0 => format!("DROP PARTITION ID '{p}'"),
        _ => format!("REPLACE PARTITION ID '{p}' FROM {table}_next"),
    };
    // ClickHouse removes the replaced parts at once.
    store.disk().sync(since).await?;
    let change = ch.query(&format!("ALTER TABLE {table} {change} {NO_DROP_LIMIT}"));
    let at = format!("leave the newest versions in {table}");
    lock.remove(lock.removals.send(&at, change)).await?;
    if stays > 0 {
        mark(store, of, p).await?;
    }
    run(format!("DROP TABLE {table}_next {NO_DROP_LIMIT}")).await?;
    Ok(stays)
}
