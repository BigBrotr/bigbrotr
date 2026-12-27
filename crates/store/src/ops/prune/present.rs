//! What a removal of whole months leaves (docs/spec/data.md#present-state): the newest profile, contact list and relay
//! list of each author, with their sightings and transitions. Step 1 writes their keys into `prune_keys`; steps 2 and 3
//! put in place of each partition the rows of its keys, or drop one that has none. A partition changes in one statement,
//! so a reader finds the rows that stay at any moment. A run that stopped after step 1 or 2 writes the
//! keys again first: collect wrote meanwhile, also into these months, and `events` holds every version until step 3.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::policy::PRESENT;

use super::keys::{keys, months};
use super::{Form, Lock, NO_DROP_LIMIT, Part, drop_partitions, parts, window};
use crate::ops::bulk;
use crate::pg::rows::repeats::{self, Table};
use crate::{Error, Store, ch_error};

/// The versions of one author that a removal looks at, the newest first (start value). More than one, as the insert day
/// alone does not say whether a version dated a day after it competes (docs/spec/data.md#current-state).
const NEWEST: usize = 8;

/// `PRESENT` as a list of SQL.
fn kinds() -> String {
    PRESENT.map(|k| k.0.to_string()).join(", ")
}

/// Step 1: the keys of the newest versions of the whole record that lie in the months of `form`, under a proof of the
/// lock. The newest version is that of the table `current`: the highest `created_at`, then the lowest id, not dated over
/// a day after its arrival. That arrival is on the insert day: each version that competes for certain is `sure`, and a
/// newer one that perhaps competes stays with it.
pub(super) async fn write(store: &Store, lock: &Lock, id: u64, form: &Form) -> Result<(), Error> {
    lock.prove().await?;
    let of_form: Vec<String> = form.months().iter().map(|p| window(*p)).collect();
    if of_form.is_empty() {
        return Ok(());
    }
    bulk::limited(store.clickhouse())
        .query(&format!(
            "INSERT INTO prune_keys (run, kind, pubkey, created_at, id) \
             SELECT {id}, kind, pubkey, toUInt64(-version.1) AS created_at, version.2 FROM ( \
               WITH (-toInt64(created_at), id) AS v, created_at <= (toUInt64(ins) + 1) * 86400 AS is_sure \
               SELECT kind, pubkey, max(is_sure) AS has_sure, minIf(v, is_sure) AS sure, \
                 groupArraySorted({NEWEST})(v) AS newest \
               FROM events WHERE kind IN ({}) AND created_at <= (toUInt64(ins) + 2) * 86400 GROUP BY kind, pubkey) \
             ARRAY JOIN if(has_sure, arrayPushBack(arrayFilter(x -> x < sure, newest), sure), newest) AS version WHERE {} \
             SETTINGS optimize_aggregation_in_order = 1",
            kinds(),
            of_form.join(" OR "),
        ))
        .execute()
        .await
        .map_err(ch_error("write the keys of the newest versions"))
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
    for part in some {
        let stays = replace(store, lock, id, table, part.value).await?;
        rows += part.rows.saturating_sub(stays);
    }
    Ok(rows)
}

/// `leave` for one partition; returns the rows that stay.
async fn replace(store: &Store, lock: &Lock, id: u64, of: Table, p: u32) -> Result<u64, Error> {
    let table = of.as_str();
    let ch = bulk::limited(store.clickhouse());
    let run = async |sql: String| {
        let sent = ch.query(&sql).execute().await;
        sent.map_err(ch_error(format!("leave the newest versions in {table}")))
    };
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
    // The engine refuses to replace a partition from an empty one.
    let change = match stays {
        0 => format!("DROP PARTITION ID '{p}'"),
        _ => format!("REPLACE PARTITION ID '{p}' FROM {table}_next"),
    };
    lock.prove().await?;
    run(format!("ALTER TABLE {table} {change} {NO_DROP_LIMIT}")).await?;
    if let (true, Ok(part)) = (stays > 0, i32::try_from(p)) {
        // As after a compaction: the next backup copies the partition whole, so what went leaves the target with the
        // backups from before (docs/spec/deploy.md#backup). The repeated rows of what stays are still there.
        repeats::reset(store.postgres(), of, part, 0, None, SystemTime::now()).await?;
    }
    run(format!("DROP TABLE {table}_next {NO_DROP_LIMIT}")).await?;
    Ok(stays)
}

/// Takes out of `parts` what a next removal of the same months would leave again: of a month that one took already the
/// rows of the kinds of the present state, by their share of its bytes; a part with no other row is out.
pub(super) async fn again(store: &Store, parts: Vec<Part>) -> Result<Vec<Part>, Error> {
    let taken: Vec<String> = store
        .clickhouse()
        .query(
            "SELECT DISTINCT toString(arrayJoin(JSONExtract(arg, 'Array(UInt32)'))) FROM prune_log FINAL \
             WHERE what IN ('months', 'keep')",
        )
        .fetch_all()
        .await
        .map_err(ch_error("read the months that a removal took"))?;
    let taken: BTreeSet<u32> = taken.iter().filter_map(|m| m.parse().ok()).collect();
    let is_present = format!("kind IN ({})", kinds());
    // One statement for each table: a removal of the month before each of many would read them all again.
    let mut other: BTreeMap<&str, BTreeMap<String, u64>> = BTreeMap::new();
    for table in ["events", "sightings", "transitions"] {
        let windows: Vec<String> = (parts.iter())
            .filter(|p| p.table == table && taken.contains(&p.value))
            .map(|p| window(p.value))
            .collect();
        if windows.is_empty() {
            continue;
        }
        let within = format!("({})", windows.join(" OR "));
        let is_other = match table {
            // Its rows name no kind.
            "transitions" => format!(
                "(created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {within} AND {is_present})"
            ),
            _ => format!("NOT ({is_present})"),
        };
        let sql = format!(
            "SELECT _partition_id, count() FROM {table} WHERE {within} AND {is_other} GROUP BY _partition_id"
        );
        let rows: Vec<(String, u64)> = (bulk::limited(store.clickhouse()).query(&sql))
            .fetch_all()
            .await
            .map_err(ch_error(format!(
                "count the rows of {table} that came again"
            )))?;
        other.insert(table, rows.into_iter().collect());
    }
    let mut left = Vec::with_capacity(parts.len());
    for mut part in parts {
        if let Some(of_table) = other.get(part.table.as_str())
            && taken.contains(&part.value)
        {
            let Some(&rows) = of_table.get(&part.value.to_string()) else {
                continue;
            };
            let share = u128::from(part.bytes) * u128::from(rows) / u128::from(part.rows.max(1));
            part.bytes = u64::try_from(share).unwrap_or(part.bytes).max(1);
            part.rows = rows;
        }
        left.push(part);
    }
    Ok(left)
}
