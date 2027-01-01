//! The known read (docs/spec/collect.md#dedupe-map, "The known read"): which ids of copies and of NIP-77 need lists have a
//! stored body, from `copy_changes`. Its key starts with `created_at`, and the pages of a reading are stretches of time, so
//! the read takes a few marks in a row where a read by the key of `events` takes one other place of the disk for each id.
//! It rests on one rule: no body is stored without its copy. The chain of live asks the same way (`with_copies`): its new
//! events are of the last seconds, side by side in `copy_changes`.

use std::collections::{HashMap, HashSet};

use bigbrotr_core::{EventId, Kind, Window};
use clickhouse::{RowOwned, RowRead};
use serde::Deserialize;

use super::KnownId;
use super::fallback::{self, Key, bytes_of, id8s_of, with_fields};
use crate::client::Client;
use crate::locator::short_key;
use crate::partition::{any_of, partition};
use crate::{Error, Store, ch_error, count};

/// Those of `keys` that have a copy, and so a stored body: one without a copy is on its way, or is about to go.
pub(crate) async fn with_copies(ch: &Client, keys: &[Key]) -> Result<Vec<Key>, Error> {
    let mut ids = HashSet::new();
    for batch in keys.chunks(fallback::BATCH) {
        let at: Vec<_> = batch
            .iter()
            .map(|k| KnownId::of(k.id, k.created_at, k.kind))
            .collect();
        ids.extend(held(ch, &at).await?.into_iter().map(|r| r.id));
    }
    Ok(keys
        .iter()
        .filter(|k| ids.contains(&k.id.0))
        .copied()
        .collect())
}

/// The ids of `keys` whose body is stored.
pub async fn stored(store: &Store, keys: &[Key]) -> Result<HashSet<EventId>, Error> {
    let known = with_copies(store.clickhouse(), keys).await?;
    Ok(known.into_iter().map(|k| k.id).collect())
}

/// The rows of `copy_changes` that cost as much as one row of `ids` (start value): 0.017 us of CPU against 0.068 us, as
/// each id is at another place of each part of the locator, and its blocks are small.
const ROWS_A_ROW: u64 = 4;
/// The rows of a granule of `ids` and of `copy_changes`: what an id costs in a part.
const GRANULE: u64 = 256;
const COPIES_GRANULE: u64 = 2_048;

/// Those of `ids`, which a relay listed for the piece `window`, whose body the record says is stored. A list has no
/// `created_at`, but the ids of a piece are of its seconds: `copy_changes` there tells almost all of them in one read of
/// rows in a row. For the others, and for all when the piece has too many rows (`is_short`), the table `ids`
/// gives the seconds, and `copy_changes` says what is stored there: the locator can have a row of a removed body for a
/// while, and holds 8 bytes of an id. So an event that a relay lists in a piece of other seconds is known too, and is
/// not asked again in each reading. One that is stored and not found, with no row in the locator, is asked of the relay, and the known read of its copy finds it.
pub async fn known_ids(
    store: &Store,
    window: Window,
    ids: &[EventId],
) -> Result<Vec<KnownId>, Error> {
    let mut known = Vec::new();
    for batch in ids.chunks(fallback::BATCH) {
        let mut left = batch.to_vec();
        if is_short(store, window, batch.len()).await? {
            let found = within(store, window, batch).await?;
            let ids: HashSet<[u8; 32]> = found.iter().map(|r| r.id).collect();
            left.retain(|id| !ids.contains(&id.0));
            known.extend(found.into_iter().map(Held::known));
        }
        let found = indexed(store, &left).await?;
        let found = held(store.clickhouse(), &found).await?;
        known.extend(found.into_iter().map(Held::known));
    }
    Ok(known)
}

/// Whether the read of `copy_changes` in `window` costs less than that of as many `ids` by the locator. Both are known before the
/// read: the rows of the granules of the window; and for each id a granule in each part of the table `ids`, then one in each
/// part of `copy_changes` of its partition, which has the mean of the parts of the months of the window.
async fn is_short(store: &Store, window: Window, ids: usize) -> Result<bool, Error> {
    if window.is_empty() {
        return Ok(false);
    }
    // The columns of the answer: database, table, parts, rows, marks; no row for no part.
    let sql =
        "EXPLAIN ESTIMATE SELECT id FROM copy_changes WHERE created_at >= ? AND created_at < ?";
    let estimate = store.clickhouse().query(sql);
    let tables: Vec<(String, String, u64, u64, u64)> = estimate
        .bind(window.t_from)
        .bind(window.t_to)
        .fetch_all()
        .await
        .map_err(ch_error("estimate of the seconds of a piece"))?;
    let (parts, rows) = tables.iter().fold((0_u64, 0_u64), |(parts, rows), t| {
        (parts.saturating_add(t.2), rows.saturating_add(t.3))
    });
    // An id is in one month alone: with the parts of all of them, a few ids would have a range of many months read whole.
    let parts = parts.div_ceil(u64::from(window.month_count()).max(1));
    let ids = count(ids);
    let second = ids.saturating_mul(parts).saturating_mul(COPIES_GRANULE);
    let of_part = ids.saturating_mul(GRANULE);
    // The locator has a part at least: most pieces need no look at how many.
    if rows <= second.saturating_add(of_part.saturating_mul(ROWS_A_ROW)) {
        return Ok(true);
    }
    let sql = "SELECT sum(least(rows, ?)) FROM system.parts \
               WHERE database = currentDatabase() AND table = 'ids' AND active";
    let first: u64 = store
        .clickhouse()
        .query(sql)
        .bind(of_part)
        .fetch_one()
        .await
        .map_err(ch_error("read the parts of ids"))?;
    Ok(rows <= second.saturating_add(first.saturating_mul(ROWS_A_ROW)))
}

/// The ids of `ids` that have a copy in `window`.
async fn within(store: &Store, window: Window, ids: &[EventId]) -> Result<Vec<Held>, Error> {
    let data: Vec<u8> = ids.iter().flat_map(|id| id.0).collect();
    let (bytes, fields) = bytes_of(&data, 0);
    let sql = format!(
        "SELECT created_at, id, any(kind) AS kind FROM copy_changes \
         PREWHERE created_at >= ? AND created_at < ? AND id IN ({bytes} \
         SELECT toFixedString(substring(bytes, n * 32 + 1, 32), 32) \
         FROM (SELECT arrayJoin(range(intDiv(length(bytes), 32))) AS n)) \
         GROUP BY created_at, id SETTINGS local_filesystem_read_method = 'pread'"
    );
    let query = store.clickhouse().query(&sql);
    with_fields(query.bind(window.t_from).bind(window.t_to), &fields)
        .fetch_all()
        .await
        .map_err(ch_error("known read of the seconds of a piece"))
}

#[derive(clickhouse::Row, Deserialize)]
struct Held {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
}

impl Held {
    fn known(self) -> KnownId {
        KnownId {
            id: EventId(self.id),
            created_at: self.created_at,
            kind: Kind(self.kind),
        }
    }
}

/// The start of the pubkey of each of `keys` whose event is stored, by its id; zeros: no copy of it holds one. An event has
/// a copy for as long as it is stored, but for those that an undone import alone brought: from before their copies go until
/// they go themselves, `undone_events` names them.
pub(crate) async fn pubkeys(
    ch: &Client,
    keys: &[KnownId],
) -> Result<HashMap<[u8; 32], [u8; 8]>, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Named {
        #[serde(rename = "created_at")]
        _created_at: u64,
        id: [u8; 32],
        start: [u8; 8],
    }
    let mut found = HashMap::with_capacity(keys.len());
    for batch in keys.chunks(fallback::BATCH) {
        let mut left = batch.to_vec();
        for (table, start) in [
            ("copy_changes", "max(first.pubkey8)".to_owned()),
            ("undone_events", format!("any({})", short_key("pubkey", 8))),
        ] {
            let rows: Vec<Named> = sighted(ch, table, &left, &format!("{start} AS start")).await?;
            found.extend(rows.into_iter().map(|r| (r.id, r.start)));
            left.retain(|k| !found.contains_key(&k.id.0));
        }
    }
    Ok(found)
}

async fn held(ch: &Client, keys: &[KnownId]) -> Result<Vec<Held>, Error> {
    sighted(ch, "copy_changes", keys, "any(kind) AS kind").await
}

/// Those of `keys` that have a row in `table`, each with `what` its rows say. An id is the hash of its event, `created_at`
/// and kind in it, so a row with the id has those of the key, and the read opens only the partitions that they say. The
/// filter is the pair, so a key costs one or two granules in each part of its partition at most, whatever the others are:
/// with the seconds and the ids as two filters, one key in a second with a million rows makes every id of the read be
/// looked for there, and who publishes chooses the second.
async fn sighted<T: RowOwned + RowRead>(
    ch: &Client,
    table: &str,
    keys: &[KnownId],
    what: &str,
) -> Result<Vec<T>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut data = Vec::with_capacity(keys.len() * 40);
    for key in keys {
        data.extend_from_slice(&key.created_at.to_le_bytes());
        data.extend_from_slice(&key.id.0);
    }
    let (bytes, fields) = bytes_of(&data, 0);
    let partitions = any_of(keys.iter().map(|key| partition(key.kind, key.created_at)));
    let at = "FROM (SELECT arrayJoin(range(intDiv(length(bytes), 40))) AS n)";
    let id = "toFixedString(substring(bytes, n * 40 + 9, 32), 32)";
    // The read method is for the memory, as in the key read (`fallback`).
    let sql = format!(
        "SELECT created_at, id, {what} FROM {table} \
         PREWHERE id IN ({bytes} SELECT {id} {at}) \
         WHERE (created_at, id) IN ({bytes} \
         SELECT reinterpretAsUInt64(substring(bytes, n * 40 + 1, 8)), {id} {at}) AND {partitions} \
         GROUP BY created_at, id SETTINGS local_filesystem_read_method = 'pread'"
    );
    with_fields(ch.query(&sql), &fields)
        .fetch_all()
        .await
        .map_err(ch_error("known read"))
}

#[derive(clickhouse::Row, Deserialize)]
struct Indexed {
    id8: [u8; 8],
    created_at: u64,
    kind: u16,
}

/// Those of `ids` that the table `ids` holds, by their first 8 bytes: an id made up from those of a stored one has no copy.
async fn indexed(store: &Store, ids: &[EventId]) -> Result<Vec<KnownId>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let of = |id: &EventId| {
        let mut id8 = [0; 8];
        id8.copy_from_slice(&id.0[..8]);
        id8
    };
    let mut asked: HashMap<[u8; 8], Vec<EventId>> = HashMap::new();
    for id in ids {
        asked.entry(of(id)).or_default().push(*id);
    }
    let (id8s, fields) = id8s_of(&asked.keys().copied().collect::<Vec<_>>());
    let sql = format!(
        "SELECT id8, any(created_at) AS created_at, any(kind) AS kind FROM ids WHERE id8 IN {id8s} \
         GROUP BY id8 SETTINGS local_filesystem_read_method = 'pread'"
    );
    let rows = with_fields(store.clickhouse().query(&sql), &fields)
        .fetch_all::<Indexed>()
        .await
        .map_err(ch_error("known read of listed ids"))?;
    let known = |r: Indexed| {
        let ids = asked.get(&r.id8).cloned().unwrap_or_default();
        ids.into_iter().map(move |id| KnownId {
            id,
            created_at: r.created_at,
            kind: Kind(r.kind),
        })
    };
    Ok(rows.into_iter().flat_map(known).collect())
}
