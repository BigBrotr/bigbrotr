//! The known read (docs/spec/collect.md#dedupe-map, "The known read"): which ids of copies and of NIP-77 need lists have a
//! stored body, from `sightings`. Its key starts with `created_at`, and the pages of a session are stretches of time, so
//! the read takes a few marks in a row where a read by the key of `events` takes one other place of the disk for each id.
//! It rests on one rule: no body is stored without its sighting, but in a loose month (`Loose`), where an id with no
//! sighting is asked of `events` too; so it is everywhere while an import has not ended.

use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::{EventId, Kind};
use serde::Deserialize;

use super::KnownId;
use super::fallback::{self, Key, bytes_of, with_fields};
use crate::calendar::partition;
use crate::pg::Again;
use crate::{Error, Store, ch_error, pg_error};

/// The months in which `events` can hold a body that `sightings` has no row of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Loose {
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
    /// The loose months. A prune runs while collect is paused, so one read at each start holds for the run; only an import
    /// comes and goes beside it (`importing`).
    pub async fn read(store: &Store) -> Result<Loose, Error> {
        // `prune_kept`, whose partitions are the same months, holds the events that `prune --import` kept with no
        // sighting.
        let row: Pruned = store
            .clickhouse()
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
/// any month can hold one without.
async fn importing(store: &Store) -> Result<bool, Error> {
    store
        .postgres_run(Again::Always, |pg| async move {
            let row = pg
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM job WHERE starts_with(name, 'import:') AND state IN ('running', 'failed'))",
                    &[],
                )
                .await;
            row.map(|r| r.get(0)).map_err(pg_error("read the imports"))
        })
        .await
}

/// The ids of `keys` whose body is stored. With `provenance = "off"` only `events` says it.
pub async fn stored(
    store: &Store,
    loose: &Loose,
    provenance: Provenance,
    keys: &[Key],
) -> Result<HashSet<EventId>, Error> {
    let mut known = HashSet::new();
    let mut left: Vec<Key> = Vec::new();
    match provenance {
        Provenance::Off => left.extend_from_slice(keys),
        Provenance::All => {
            // Before the sightings: an import that begins later is one more writer beside this copy, as a relay is.
            let importing = importing(store).await?;
            for batch in keys.chunks(fallback::BATCH) {
                known.extend(
                    sighted(store, batch)
                        .await?
                        .into_iter()
                        .map(|r| EventId(r.id)),
                );
            }
            let loose = |k: &Key| importing || loose.holds(k.created_at);
            let lacks = |k: &&Key| !known.contains(&k.id) && loose(k);
            left.extend(keys.iter().filter(lacks));
        }
    }
    let found = fallback::resolve(store, &left).await?;
    known.extend(found.into_iter().map(|f| f.key.id));
    Ok(known)
}

/// Those of `ids`, which a relay listed for `created_at` in `[from, to)`, whose body the record says is stored there. One
/// that is stored and not found, in a loose month or with another `created_at`, is asked of the relay, and the known read
/// of its copy finds it. With `provenance = "off"` the locator `id_index` says it.
pub async fn known_ids(
    store: &Store,
    provenance: Provenance,
    (from, to): (u64, u64),
    ids: &[EventId],
) -> Result<Vec<KnownId>, Error> {
    let mut known = Vec::new();
    for batch in ids.chunks(fallback::BATCH) {
        match provenance {
            Provenance::All => {
                let data: Vec<u8> = batch.iter().flat_map(|id| id.0).collect();
                let (bytes, fields) = bytes_of(&data);
                let sql = format!(
                    "SELECT created_at, id, any(kind) AS kind FROM sightings \
                     WHERE created_at >= {from} AND created_at < {to} AND id IN ({bytes} \
                     SELECT toFixedString(substring(bytes, n * 32 + 1, 32), 32) \
                     FROM (SELECT arrayJoin(range(intDiv(length(bytes), 32))) AS n)) \
                     GROUP BY created_at, id SETTINGS local_filesystem_read_method = 'pread'"
                );
                let rows = with_fields(store.clickhouse().query(&sql), &fields)
                    .fetch_all::<Sighted>()
                    .await
                    .map_err(ch_error("known read of listed ids"))?;
                known.extend(rows.into_iter().map(|r| r.known()));
            }
            Provenance::Off => known.extend(indexed(store, batch).await?),
        }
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

/// The ids of `keys` with a sighting. An id is the hash of its event, `created_at` in it, so a row with the id has the
/// second of the key. The seconds pick the marks, so the read never takes more of them than the keys
/// have seconds, however wide the pages of a sparse relay are, and the ids pick the rows.
async fn sighted(store: &Store, keys: &[Key]) -> Result<Vec<Sighted>, Error> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut data = Vec::with_capacity(keys.len() * 40);
    for k in keys {
        data.extend_from_slice(&k.created_at.to_le_bytes());
        data.extend_from_slice(&k.id.0);
    }
    let (bytes, fields) = bytes_of(&data);
    let of = |part: &str| {
        format!(
            "{bytes} SELECT {part} FROM (SELECT arrayJoin(range(intDiv(length(bytes), 40))) AS n)"
        )
    };
    let (seconds, ids) = (
        of("reinterpretAsUInt64(substring(bytes, n * 40 + 1, 8))"),
        of("toFixedString(substring(bytes, n * 40 + 9, 32), 32)"),
    );
    // The read method is for the memory, as in the key read (`fallback`).
    let sql = format!(
        "SELECT created_at, id, any(kind) AS kind FROM sightings \
         WHERE created_at IN ({seconds}) AND id IN ({ids}) \
         GROUP BY created_at, id SETTINGS local_filesystem_read_method = 'pread'"
    );
    with_fields(store.clickhouse().query(&sql), &fields)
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
    let data: Vec<u8> = asked.keys().flatten().copied().collect();
    let (bytes, fields) = bytes_of(&data);
    let sql = format!(
        "SELECT id8, any(created_at) AS created_at, any(kind) AS kind FROM id_index WHERE id8 IN ({bytes} \
         SELECT toFixedString(substring(bytes, n * 8 + 1, 8), 8) \
         FROM (SELECT arrayJoin(range(intDiv(length(bytes), 8))) AS n)) \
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
