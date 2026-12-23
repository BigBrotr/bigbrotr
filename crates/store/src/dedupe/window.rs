//! The window load of the dedupe map (docs/spec/collect.md#dedupe-map): one read of the record for the `created_at`
//! range of a window the scheduler opens, which gives the ids of the window and the local set of each relay with a
//! history session in it.

use std::collections::HashMap;

use bigbrotr_core::{EventId, Kind, RelayId};
use serde::Deserialize;

use crate::{Error, Store, ch_error};

/// The ids of one window, sorted by `created_at` then id, and the local sets: 4 B per sighting, an index into the ids.
pub struct Window {
    from: u64,
    to: u64,
    ids: Vec<(u64, EventId, Kind)>,
    /// `None` with provenance `off`: no sighting gives a relay's set, so a session compares every id of the window.
    local: Option<HashMap<RelayId, Vec<u32>>>,
}

#[derive(clickhouse::Row, Deserialize)]
struct Sighting {
    created_at: u64,
    id: [u8; 32],
    relay: u32,
    src: u16,
    kind: u16,
}

#[derive(clickhouse::Row, Deserialize)]
struct Key {
    created_at: u64,
    id: [u8; 32],
}

#[derive(clickhouse::Row, Deserialize)]
struct Id {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
}

/// The ids of the record with a `created_at` in `[from, to)`, sorted by `created_at` then id: from `sightings` with
/// provenance `all`, else from `events`.
fn ids_sql(provenance: bool) -> &'static str {
    if provenance {
        "SELECT DISTINCT created_at, id, kind FROM sightings \
         WHERE created_at >= ? AND created_at < ? ORDER BY created_at, id"
    } else {
        "SELECT DISTINCT created_at, id, kind FROM events \
         WHERE created_at >= ? AND created_at < ? ORDER BY created_at, id"
    }
}

/// The number of ids that `each_id` gives for the same range.
pub(super) async fn count_ids(
    store: &Store,
    provenance: bool,
    from: u64,
    to: u64,
) -> Result<u64, Error> {
    store
        .clickhouse()
        .query(&format!("SELECT count() FROM ({})", ids_sql(provenance)))
        .bind(from)
        .bind(to)
        .fetch_one()
        .await
        .map_err(ch_error("count the ids of a window"))
}

/// Each id of the record with a `created_at` in `[from, to)`, once and in order, given to `f` as it is read: no list
/// of them is kept.
pub(super) async fn each_id(
    store: &Store,
    provenance: bool,
    from: u64,
    to: u64,
    mut f: impl FnMut(u64, EventId, Kind),
) -> Result<(), Error> {
    let at = "load the ids of a window";
    let mut rows = store
        .clickhouse()
        .query(ids_sql(provenance))
        .bind(from)
        .bind(to)
        .fetch::<Id>()
        .map_err(ch_error(at))?;
    while let Some(r) = rows.next().await.map_err(ch_error(at))? {
        f(r.created_at, EventId(r.id), Kind(r.kind));
    }
    Ok(())
}

/// The ids that `relay` served to this installation (`src = 0`) with a `created_at` in `[from, to)`, each once, sorted
/// by `created_at` then id: the local set that `Window::read` gives it, from the rows of this relay alone. ClickHouse
/// drops the rows of the other relays, so they cost no transfer and no memory here.
pub async fn relay_ids(
    store: &Store,
    from: u64,
    to: u64,
    relay: RelayId,
) -> Result<Vec<(u64, EventId)>, Error> {
    let at = "read the ids of a relay";
    // No `DISTINCT` (`Window::read`): the rows of one id, one for each method, are adjacent.
    let mut rows = store
        .clickhouse()
        .query(
            "SELECT created_at, id FROM sightings \
             WHERE created_at >= ? AND created_at < ? AND relay = ? AND src = 0 ORDER BY created_at, id",
        )
        .bind(from)
        .bind(to)
        .bind(relay.0)
        .fetch::<Key>()
        .map_err(ch_error(at))?;
    let mut ids = Vec::new();
    while let Some(Key { created_at, id }) = rows.next().await.map_err(ch_error(at))? {
        let next = (created_at, EventId(id));
        if ids.last() != Some(&next) {
            ids.push(next);
        }
    }
    Ok(ids)
}

impl Window {
    /// One read for `created_at` in `[from, to)`. With provenance `all` it reads `sightings`: every id of the window,
    /// and for each relay of `relays` (those with a history session in the window) the ids it served to this
    /// installation (`src = 0`; an import is not a relay's answer to us). With provenance `off` it reads `events`.
    pub async fn read(
        store: &Store,
        from: u64,
        to: u64,
        relays: &[RelayId],
        provenance: bool,
    ) -> Result<Window, Error> {
        let mut w = Window {
            from,
            to,
            ids: Vec::new(),
            local: None,
        };
        if !provenance {
            each_id(store, false, from, to, |created_at, id, kind| {
                w.index(created_at, id.0, kind.0);
            })
            .await?;
            return Ok(w);
        }
        let ch = store.clickhouse();
        let mut local: HashMap<RelayId, Vec<u32>> =
            relays.iter().map(|&r| (r, Vec::new())).collect();
        // The order names the whole id, so the rows of one id are adjacent and its index is the last one. No
        // `DISTINCT`: ClickHouse runs it in that order at 50 to 60 us per id. So a relay can have more than one row of
        // an id (another method, a part not merged), with other relays between them, and its set takes the index once.
        let mut rows = ch
            .query(
                "SELECT created_at, id, relay, src, kind FROM sightings \
                 WHERE created_at >= ? AND created_at < ? ORDER BY created_at, id",
            )
            .bind(from)
            .bind(to)
            .fetch::<Sighting>()
            .map_err(ch_error("load a window from sightings"))?;
        while let Some(s) = rows
            .next()
            .await
            .map_err(ch_error("load a window from sightings"))?
        {
            let at = w.index(s.created_at, s.id, s.kind);
            if s.src == 0
                && let Some(set) = local.get_mut(&RelayId(s.relay))
                && set.last() != Some(&at)
            {
                set.push(at);
            }
        }
        w.local = Some(local);
        Ok(w)
    }

    /// The index of the id in `ids`, appended when it is not the last one: the rows arrive sorted by id.
    fn index(&mut self, created_at: u64, id: [u8; 32], kind: u16) -> u32 {
        let id = EventId(id);
        if self
            .ids
            .last()
            .is_none_or(|&(c, last, _)| (c, last) != (created_at, id))
        {
            self.ids.push((created_at, id, Kind(kind)));
        }
        // A window holds less than 4 G ids: the scheduler sizes it to the memory left.
        u32::try_from(self.ids.len() - 1).unwrap_or(u32::MAX)
    }

    pub(super) fn range(&self) -> (u64, u64) {
        (self.from, self.to)
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = (u64, EventId, Kind)> + '_ {
        self.ids.iter().copied()
    }

    pub(super) fn local_set(&self, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        let all = |&(c, id, _): &(u64, EventId, Kind)| (c, id);
        match &self.local {
            None => Some(self.ids.iter().map(all).collect()),
            Some(local) => Some(
                local
                    .get(&relay)?
                    .iter()
                    .filter_map(|&i| self.ids.get(usize::try_from(i).ok()?).map(all))
                    .collect(),
            ),
        }
    }
}
