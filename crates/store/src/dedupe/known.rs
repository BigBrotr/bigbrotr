//! The known read (docs/spec/collect.md#dedupe-map, "The known read"): which ids of copies and of NIP-77 need lists have a
//! stored body, from `copy_changes`. Its key starts with `created_at`, and the pages of a reading are stretches of time, so
//! the read takes a few marks in a row where a read by the key of `events` takes one other place of the disk for each id.
//! It rests on one rule: no body is stored without its copy, but in a loose partition (`Loose`), where an id with no
//! copy is asked of `events` too; so it is everywhere while an import has not ended. The chain of live asks the same
//! way (`possible`): its new events are of the last seconds, side by side in `copy_changes`.

use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::{EventId, Kind, Window};
use serde::Deserialize;
use tokio_postgres::GenericClient;

use super::KnownId;
use super::fallback::{self, Key, bytes_of, id8s_of, with_fields};
use crate::client::Client;
use crate::partition::{any_of, partition};
use crate::pg::Again;
use crate::{Error, Store, ch_error, count, pg_error};

/// The partitions in which `events` can hold a body that `copy_changes` has no row of.
struct Loose {
    /// A collect ran, or runs, with provenance `off`: any one.
    off: bool,
    /// Those whose copies an operator took away.
    pruned: BTreeSet<u32>,
}

#[derive(clickhouse::Row, Deserialize)]
struct Pruned {
    off: u8,
    partitions: Vec<u32>,
}

impl Loose {
    /// The loose partitions now. A prune of provenance does not pause collect, but its row of `prune_log` is there before
    /// its first drop: a read after that of the copies has the partition of each one that is gone.
    async fn read(ch: &Client) -> Result<Loose, Error> {
        // `prune_kept`, whose partitions are those of `events`, holds the events that `prune --import` kept with no copy.
        let row: Pruned = ch
            .query(
                "SELECT toUInt8(countIf(provenance = 'off') > 0) AS off, arrayConcat( \
                   (SELECT groupUniqArrayArray(JSONExtract(arg, 'Array(UInt32)')) FROM prune_log \
                    WHERE what = 'provenance'), \
                   (SELECT groupUniqArray(toUInt32(_partition_id)) FROM prune_kept)) AS partitions \
                 FROM config_log",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the partitions without their copies"))?;
        Ok(Loose {
            off: row.off == 1,
            pruned: row.partitions.into_iter().collect(),
        })
    }

    fn holds(&self, key: &Key) -> bool {
        self.off || self.pruned.contains(&partition(key.kind, key.created_at))
    }
}

/// Whether an import runs, or was cut or failed and has not ended since: it writes its bodies before their copies, so
/// any partition can hold one without. Asked before the copies: an import that begins later is one more writer beside
/// this copy, as a relay is.
pub(crate) async fn importing(pg: &impl GenericClient) -> Result<bool, Error> {
    let sql = "SELECT EXISTS (SELECT 1 FROM job WHERE starts_with(name, 'import:') AND state IN ('running', 'failed'))";
    let row = pg.query_one(sql, &[]).await;
    row.map(|r| r.get(0)).map_err(pg_error("read the imports"))
}

/// The keys of `keys` whose body `events` can hold: those with a copy, and those with none in a loose partition, which
/// every one is with `importing`.
pub(crate) async fn possible(
    ch: &Client,
    importing: bool,
    keys: &[Key],
) -> Result<(Vec<Key>, Vec<Key>), Error> {
    let mut ids = HashSet::new();
    for batch in keys.chunks(fallback::BATCH) {
        let at: Vec<_> = batch
            .iter()
            .map(|k| KnownId::of(k.id, k.created_at, k.kind))
            .collect();
        ids.extend(sighted(ch, &at).await?.into_iter().map(|r| r.id));
    }
    let (known, mut left): (Vec<Key>, Vec<Key>) = keys.iter().partition(|k| ids.contains(&k.id.0));
    if !importing && !left.is_empty() {
        let loose = Loose::read(ch).await?;
        left.retain(|k| loose.holds(k));
    }
    Ok((known, left))
}

/// The ids of `keys` whose body is stored. With `provenance = "off"` only `events` says it.
pub async fn stored(
    store: &Store,
    provenance: Provenance,
    keys: &[Key],
) -> Result<HashSet<EventId>, Error> {
    let (known, left) = match provenance {
        Provenance::Off => (Vec::new(), keys.to_vec()),
        Provenance::All => {
            let importing = store.postgres_run(Again::Always, importing).await?;
            possible(store.clickhouse(), importing, keys).await?
        }
    };
    let found = fallback::resolve(store, &left).await?;
    let known = known.into_iter().map(|k| k.id);
    Ok(known.chain(found.into_iter().map(|f| f.key.id)).collect())
}

/// The rows of `copy_changes` that cost as much as one row of `id_index` (start value): 0.017 us of CPU against 0.068 us, as
/// each id is at another place of each part of the locator, and its blocks are small.
const ROWS_A_ROW: u64 = 4;
/// The rows of a granule of `id_index` and of `copy_changes`: what an id costs in a part.
const GRANULE: u64 = 256;
const COPIES_GRANULE: u64 = 2_048;

/// Those of `ids`, which a relay listed for the piece `window`, whose body the record says is stored. A list has no
/// `created_at`, but the ids of a piece are of its seconds: `copy_changes` there tells almost all of them in one read of
/// rows in a row. For the others, and for all when the piece has too many rows (`is_short`), the locator `id_index`
/// gives the seconds, and `copy_changes` says what is stored there: the locator keeps the row of a pruned body until its
/// rebuild, and holds 8 bytes of an id. So an event that a relay lists in a piece of other seconds is known too, and is
/// not asked again in each reading. One that is stored and not found, in a loose partition or with no row in the locator, is
/// asked of the relay, and the known read of its copy finds it. With `provenance = "off"` the locator alone says it.
pub async fn known_ids(
    store: &Store,
    provenance: Provenance,
    window: Window,
    ids: &[EventId],
) -> Result<Vec<KnownId>, Error> {
    let mut known = Vec::new();
    for batch in ids.chunks(fallback::BATCH) {
        let mut left = batch.to_vec();
        if provenance == Provenance::All && is_short(store, window, batch.len()).await? {
            let found = within(store, window, batch).await?;
            let ids: HashSet<[u8; 32]> = found.iter().map(|r| r.id).collect();
            left.retain(|id| !ids.contains(&id.0));
            known.extend(found.into_iter().map(Held::known));
        }
        let mut found = indexed(store, &left).await?;
        if provenance == Provenance::All {
            let rows = sighted(store.clickhouse(), &found).await?;
            found = rows.into_iter().map(Held::known).collect();
        }
        known.extend(found);
    }
    Ok(known)
}

/// Whether the read of `copy_changes` in `window` costs less than that of `ids` ids by the locator. Both are known before the
/// read: the rows of the granules of the window; and for each id a granule in each part of `id_index`, then one in each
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
               WHERE database = currentDatabase() AND table = 'id_index' AND active";
    let first: u64 = store
        .clickhouse()
        .query(sql)
        .bind(of_part)
        .fetch_one()
        .await
        .map_err(ch_error("read the parts of id_index"))?;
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

/// Those of `keys` that have a copy. An id is the hash of its event, `created_at` and kind in it, so a row with the id has
/// those of the key, and the read opens only the partitions that they say. The filter is the pair, so a key costs one or
/// two granules in each part of its partition at most, whatever the others are: with the seconds and the ids as two
/// filters, one key in a second with a million rows makes every id of the read be looked for there, and who publishes
/// chooses the second.
async fn sighted(ch: &Client, keys: &[KnownId]) -> Result<Vec<Held>, Error> {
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
        "SELECT created_at, id, any(kind) AS kind FROM copy_changes \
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

/// Those of `ids` that `id_index` holds, by their first 8 bytes: an id made up from those of a stored one is no loss, as
/// no relay has its event, and with `provenance = "off"` no copy cites it.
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
        "SELECT id8, any(created_at) AS created_at, any(kind) AS kind FROM id_index WHERE id8 IN {id8s} \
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
