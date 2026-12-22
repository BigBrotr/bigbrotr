//! `wanted`: the NIP-77 ids that a relay announced and whose body is missing, the pending sightings on disk
//! (docs/spec/collect.md#nip77). At most 1,000,000 rows per relay: the history plan reads `count_relay` and gives a
//! relay at its cap no NIP-77 credit; after 3 failed attempts an id leaves and counts in the session's `missing`.
//! `wanted_count` holds the number of rows beside the table (docs/spec/data.md#wanted-count).

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{Id, get};
use crate::{Error, pg_error};

/// The attempt that removes an id: the third failed one (docs/spec/data.md#postgresql).
pub const ATTEMPTS: i16 = 3;

/// One id announced by one relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub id: [u8; 32],
    pub relay: i32,
}

/// One row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub key: Key,
    pub at: SystemTime,
    pub attempts: i16,
}

/// The two arrays of a list of keys, for `unnest($1::bytea[], $2::integer[])`.
fn columns(keys: &[Key]) -> (Vec<&[u8]>, Vec<i32>) {
    keys.iter().map(|k| (&k.id[..], k.relay)).unzip()
}

/// Adds the ids that `relay` announced at `at`. An id already wanted from that relay keeps its row and its
/// attempts. Returns the rows added.
pub async fn insert(
    c: &impl GenericClient,
    relay: i32,
    at: SystemTime,
    ids: &[[u8; 32]],
) -> Result<u64, Error> {
    let ids: Vec<&[u8]> = ids.iter().map(|id| &id[..]).collect();
    c.execute(
        "INSERT INTO wanted (id, relay, at) SELECT id, $2, $3 FROM unnest($1::bytea[]) AS u(id) \
         ON CONFLICT (id, relay) DO NOTHING",
        &[&ids, &relay, &at],
    )
    .await
    .map_err(pg_error("insert wanted rows"))
}

/// Deletes the rows of `keys`: their bodies arrived (in the epoch transaction), or their session ended
/// `inconsistent` or `violation`. Returns the rows deleted.
pub async fn delete_in(c: &impl GenericClient, keys: &[Key]) -> Result<u64, Error> {
    let (ids, relays) = columns(keys);
    c.execute(
        "DELETE FROM wanted w USING unnest($1::bytea[], $2::integer[]) AS d(id, relay) \
         WHERE w.id = d.id AND w.relay = d.relay",
        &[&ids, &relays],
    )
    .await
    .map_err(pg_error("delete wanted rows"))
}

/// Counts one failed fetch of each of `keys`. A row whose attempts reach `ATTEMPTS` is deleted, and its key is
/// returned, in key order: the session counts it in `missing`.
pub async fn attempt(c: &impl GenericClient, keys: &[Key]) -> Result<Vec<Key>, Error> {
    let (ids, relays) = columns(keys);
    let limit = i32::from(ATTEMPTS);
    // The two parts read the same snapshot and touch disjoint rows: one statement, no row changed twice.
    let rows = c
        .query(
            "WITH d AS (SELECT DISTINCT id, relay FROM unnest($1::bytea[], $2::integer[]) AS u(id, relay)), \
             gone AS (DELETE FROM wanted w USING d WHERE w.id = d.id AND w.relay = d.relay \
                        AND w.attempts + 1 >= $3 RETURNING w.id, w.relay), \
             kept AS (UPDATE wanted w SET attempts = w.attempts + 1 FROM d \
                        WHERE w.id = d.id AND w.relay = d.relay AND w.attempts + 1 < $3) \
             SELECT id, relay FROM gone ORDER BY id, relay",
            &[&ids, &relays, &limit],
        )
        .await
        .map_err(pg_error("count wanted attempts"))?;
    rows.iter()
        .map(|r| {
            Ok(Key {
                id: get::<Id>(r, 0, "read wanted rows")?.0,
                relay: get(r, 1, "read wanted rows")?,
            })
        })
        .collect()
}

/// Counts the rows of `wanted` themselves and writes `wanted_count` new: one read of the whole table, so only at the
/// first tick of a governor. The triggers of `wanted` keep the counts right through a rollback, a restart and a crash;
/// a restore does not: it loads the rows and the counts, and its load of the rows counts them once more. One message
/// without `BEGIN` is one transaction, and an error leaves none open. In one snapshot: the count of a statement that
/// commits after the snapshot is neither deleted nor counted here, so it stays beside the new ones; a `fold` at the
/// same time makes this an error (40001), which changes nothing.
pub async fn recount(c: &impl GenericClient) -> Result<(), Error> {
    c.batch_execute(
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
         DELETE FROM wanted_count; \
         INSERT INTO wanted_count (relay, n) SELECT relay, count(*) FROM wanted GROUP BY relay",
    )
    .await
    .map_err(pg_error("count wanted rows"))
}

/// Puts the sum of the `wanted_count` rows of each relay in their place, so the counts stay a few rows per relay. One
/// statement: it takes the committed rows that it deletes and no other, so a count that commits beside it stays.
pub async fn fold(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "WITH folded AS (DELETE FROM wanted_count WHERE relay IN \
           (SELECT relay FROM wanted_count GROUP BY relay HAVING count(*) > 1) RETURNING relay, n) \
         INSERT INTO wanted_count (relay, n) \
         SELECT relay, sum(n)::bigint FROM folded GROUP BY relay HAVING sum(n) <> 0",
        &[],
    )
    .await
    .map_err(pg_error("fold the counts of wanted"))?;
    Ok(())
}

/// The number of rows of `wanted`, from `wanted_count`: the `wanted` signal of the governor
/// (docs/spec/flow.md#governor).
pub async fn count(c: &impl GenericClient) -> Result<i64, Error> {
    let row = c
        .query_one("SELECT coalesce(sum(n), 0)::bigint FROM wanted_count", &[])
        .await
        .map_err(pg_error("read the counts of wanted"))?;
    get(&row, 0, "read the counts of wanted")
}

/// The number of rows of one relay, from `wanted_count`, against its cap of 1,000,000.
pub async fn count_relay(c: &impl GenericClient, relay: i32) -> Result<i64, Error> {
    let row = c
        .query_one(
            "SELECT coalesce(sum(n), 0)::bigint FROM wanted_count WHERE relay = $1",
            &[&relay],
        )
        .await
        .map_err(pg_error("read the counts of wanted"))?;
    get(&row, 0, "read the counts of wanted")
}
