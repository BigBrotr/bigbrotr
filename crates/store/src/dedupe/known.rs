//! The known read (docs/spec/collect.md#dedupe-map, "The known read"): which ids of copies and of NIP-77 need lists have a
//! stored body, from `sightings`. Its key starts with `created_at`, and the pages of a session are stretches of time, so
//! the read takes a few marks in a row where a read by the key of `events` takes one other place of the disk for each id.
//! It rests on one rule: no body is stored without its sighting, but in a loose month (`Loose`), where an id with no
//! sighting is asked of `events` too; so it is everywhere while an import has not ended. The chain of live asks the same
//! way (`possible`): its new events are of the last seconds, side by side in `sightings`.

use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::{EventId, Kind};
use serde::Deserialize;
use tokio_postgres::GenericClient;

use super::KnownId;
use super::fallback::{self, Key, bytes_of, id8s_of, with_fields};
use crate::calendar::partition;
use crate::client::Client;
use crate::pg::Again;
use crate::{Error, Store, ch_error, pg_error};

/// The months in which `events` can hold a body that `sightings` has no row of.
struct Loose {
    /// A collect ran, or runs, with provenance `off`: any month.
    off: bool,
    /// The months, as partitions, whose sightings an operator took away.
    pruned: BTreeSet<u32>,
}

#[derive(clickhouse::Row, Deserialize)]
struct Pruned {
    off: u8,
    months: Vec<u32>,
}

impl Loose {
    /// The loose months now. A prune of provenance does not pause collect, but its row of `prune_log` is there before its
    /// first drop: a read after that of the sightings has the month of each one that is gone.
    async fn read(ch: &Client) -> Result<Loose, Error> {
        // `prune_kept`, whose partitions are the same months, holds the events that `prune --import` kept with no
        // sighting.
        let row: Pruned = ch
            .query(
                "SELECT toUInt8(countIf(provenance = 'off') > 0) AS off, arrayConcat( \
                   (SELECT groupUniqArrayArray(JSONExtract(arg, 'Array(UInt32)')) FROM prune_log \
                    WHERE what = 'provenance'), \
                   (SELECT groupUniqArray(toUInt32(_partition_id)) FROM prune_kept)) AS months \
                 FROM config_log",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the months without sightings"))?;
        Ok(Loose {
            off: row.off == 1,
            pruned: row.months.into_iter().collect(),
        })
    }

    fn holds(&self, created_at: u64) -> bool {
        self.off || self.pruned.contains(&partition(created_at))
    }
}

/// Whether an import runs, or was cut or failed and has not ended since: it writes its bodies before their sightings, so
/// any month can hold one without. Asked before the sightings: an import that begins later is one more writer beside
/// this copy, as a relay is.
pub(crate) async fn importing(pg: &impl GenericClient) -> Result<bool, Error> {
    let sql = "SELECT EXISTS (SELECT 1 FROM job WHERE starts_with(name, 'import:') AND state IN ('running', 'failed'))";
    let row = pg.query_one(sql, &[]).await;
    row.map(|r| r.get(0)).map_err(pg_error("read the imports"))
}

/// The keys of `keys` whose body `events` can hold: those with a sighting, and those with none in a loose month, which
/// every month is with `importing`.
pub(crate) async fn possible(
    ch: &Client,
    importing: bool,
    keys: &[Key],
) -> Result<(Vec<Key>, Vec<Key>), Error> {
    let mut ids = HashSet::new();
    for batch in keys.chunks(fallback::BATCH) {
        let at: Vec<_> = batch.iter().map(|k| (k.created_at, k.id)).collect();
        ids.extend(sighted(ch, &at).await?.into_iter().map(|r| r.id));
    }
    let (known, mut left): (Vec<Key>, Vec<Key>) = keys.iter().partition(|k| ids.contains(&k.id.0));
    if !importing && !left.is_empty() {
        let loose = Loose::read(ch).await?;
        left.retain(|k| loose.holds(k.created_at));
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
            let importing = store
                .postgres_run(Again::Always, |pg| importing(pg))
                .await?;
            possible(store.clickhouse(), importing, keys).await?
        }
    };
    let found = fallback::resolve(store, &left).await?;
    let known = known.into_iter().map(|k| k.id);
    Ok(known.chain(found.into_iter().map(|f| f.key.id)).collect())
}

/// Those of `ids`, which a relay listed, whose body the record says is stored. A list has no `created_at`, so the locator
/// `id_index` gives the seconds, and `sightings` says what is stored there: the locator keeps the row of a pruned body
/// until its rebuild, and holds 8 bytes of an id. One that is stored and not found, in a loose month or with no row in
/// the locator, is asked of the relay, and the known read of its copy finds it. With `provenance = "off"` the locator
/// alone says it.
pub async fn known_ids(
    store: &Store,
    provenance: Provenance,
    ids: &[EventId],
) -> Result<Vec<KnownId>, Error> {
    let mut known = Vec::new();
    for batch in ids.chunks(fallback::BATCH) {
        let mut found = indexed(store, batch).await?;
        if provenance == Provenance::All {
            let at: Vec<_> = found.iter().map(|k| (k.created_at, k.id)).collect();
            let rows = sighted(store.clickhouse(), &at).await?;
            found = rows.into_iter().map(Sighted::known).collect();
        }
        known.extend(found);
    }
    Ok(known)
}

#[derive(clickhouse::Row, Deserialize)]
struct Sighted {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
}

impl Sighted {
    fn known(self) -> KnownId {
        KnownId {
            id: EventId(self.id),
            created_at: self.created_at,
            kind: Kind(self.kind),
        }
    }
}

/// The ids of `keys`, each with its second, that have a sighting. An id is the hash of its event, `created_at` in it, so
/// a row with the id has the second of the key. The filter is the pair, so a key costs one or two granules in each
/// part of its month at most, whatever the others are: with the seconds and the ids as two filters, one key in a second with a
/// million rows makes every id of the read be looked for there, and who publishes chooses the second.
async fn sighted(ch: &Client, keys: &[(u64, EventId)]) -> Result<Vec<Sighted>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut data = Vec::with_capacity(keys.len() * 40);
    for (created_at, id) in keys {
        data.extend_from_slice(&created_at.to_le_bytes());
        data.extend_from_slice(&id.0);
    }
    let (bytes, fields) = bytes_of(&data, 0);
    let keys = "FROM (SELECT arrayJoin(range(intDiv(length(bytes), 40))) AS n)";
    let id = "toFixedString(substring(bytes, n * 40 + 9, 32), 32)";
    // The read method is for the memory, as in the key read (`fallback`).
    let sql = format!(
        "SELECT created_at, id, any(kind) AS kind FROM sightings \
         PREWHERE id IN ({bytes} SELECT {id} {keys}) \
         WHERE (created_at, id) IN ({bytes} \
         SELECT reinterpretAsUInt64(substring(bytes, n * 40 + 1, 8)), {id} {keys}) \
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
/// no relay has its event, and with `provenance = "off"` no sighting cites it.
async fn indexed(store: &Store, ids: &[EventId]) -> Result<Vec<KnownId>, Error> {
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
