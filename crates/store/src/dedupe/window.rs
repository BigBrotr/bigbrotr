//! The window load of the dedupe map (docs/spec/collect.md#dedupe-map): one read of `sightings` for the `created_at`
//! range of a window the scheduler opens, which gives the ids of the window and the local set of each relay with a
//! history session in it.

use std::collections::HashMap;

use bigbrotr_core::{EventId, Kind, RelayId};
use serde::Deserialize;

use super::removed::{RelayIds, readers};
use crate::{Error, Store, ch_error, count};

/// The ids of one window, sorted by `created_at` then id, and those of each relay: 4 B per sighting, an index into the
/// ids.
pub struct Window {
    ids: Vec<(u64, EventId, Kind)>,
    /// `None` with provenance `off`: no sighting gives a relay's set, so a session compares every id of the window.
    local: Option<HashMap<RelayId, RelayIds<u32>>>,
}

#[derive(clickhouse::Row, Deserialize)]
pub(super) struct Sighting {
    pub(super) created_at: u64,
    pub(super) id: [u8; 32],
    pub(super) relay: u32,
    pub(super) src: u16,
    pub(super) kind: u16,
    pub(super) method: i8,
    pub(super) first_seen: i64,
}

#[derive(clickhouse::Row, Deserialize)]
struct Key {
    created_at: u64,
    id: [u8; 32],
}

/// The ids that `relay` gave this installation (`src = 0`) with a `created_at` in `[from, to)`, each once, sorted by
/// `created_at` then id: the lists that `Window::read` gives it, from the rows of this relay alone. ClickHouse drops
/// the rows of the other relays, so they cost no transfer and no memory here. Each spot check of a walk makes this
/// read, and most relays lost nothing in its range: then it takes the ids alone, 40 B a row in place of 57 B.
pub async fn relay_ids(
    store: &Store,
    from: u64,
    to: u64,
    relay: RelayId,
) -> Result<RelayIds, Error> {
    let at = "read the ids of a relay";
    let mut readers = readers(store, (from, to), &[relay]).await?;
    let mut ids = readers.remove(&relay).unwrap_or_default();
    // No `DISTINCT` (`Window::read`): the rows of one id, one for each method, are adjacent.
    let read = |columns: &str| {
        store
            .clickhouse()
            .query(&format!(
                "SELECT {columns} FROM sightings \
                 WHERE created_at >= ? AND created_at < ? AND relay = ? AND src = 0 ORDER BY created_at, id"
            ))
            .bind(from)
            .bind(to)
            .bind(relay.0)
    };
    if ids.lost_none() {
        let mut rows = read("created_at, id")
            .fetch::<Key>()
            .map_err(ch_error(at))?;
        while let Some(k) = rows.next().await.map_err(ch_error(at))? {
            ids.held((k.created_at, EventId(k.id)));
        }
    } else {
        let mut rows = read("created_at, id, relay, src, kind, method, first_seen")
            .fetch::<Sighting>()
            .map_err(ch_error(at))?;
        while let Some(s) = rows.next().await.map_err(ch_error(at))? {
            ids.row((s.created_at, EventId(s.id)), &s);
        }
    }
    Ok(ids.end())
}

impl Window {
    /// One read of `sightings` for `created_at` in `[from, to)`: every id of the window, and for each relay of `relays`
    /// (those with a history session in the window) the ids it gave this installation (`src = 0`; an import is not a
    /// relay's answer to us), without those recorded as removed there before this read.
    pub async fn read(
        store: &Store,
        from: u64,
        to: u64,
        relays: &[RelayId],
    ) -> Result<Window, Error> {
        let mut w = Window {
            ids: Vec::new(),
            local: None,
        };
        let ch = store.clickhouse();
        let mut local = readers(store, (from, to), relays).await?;
        // The order names the whole id, so the rows of one id are adjacent and its index is the last one. No
        // `DISTINCT`: ClickHouse runs it in that order at 50 to 60 us per id. So a relay can have more than one row of
        // an id (another method, a part not merged), with other relays between them, and its set takes the index once.
        let mut rows = ch
            .query(
                "SELECT created_at, id, relay, src, kind, method, first_seen FROM sightings \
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
                && let Some(r) = local.get_mut(&RelayId(s.relay))
            {
                r.row(at, &s);
            }
        }
        w.local = Some(local.into_iter().map(|(r, ids)| (r, ids.end())).collect());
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

    /// The window of provenance `off`, whose ids are `ids`, sorted.
    pub(super) fn of(ids: Vec<(u64, EventId, Kind)>) -> Window {
        Window { ids, local: None }
    }

    pub(super) fn ids(&self) -> &[(u64, EventId, Kind)] {
        &self.ids
    }

    /// Its ids with a `created_at` below `to`.
    pub(super) fn below(&self, to: u64) -> u64 {
        count(self.ids.partition_point(|&(at, ..)| at < to))
    }

    /// Its ids, and the entries of its local sets.
    pub fn sizes(&self) -> (u64, u64) {
        let sets = self.local.iter().flatten().map(|(_, set)| set.held.len());
        (count(self.ids.len()), count(sets.sum()))
    }

    pub(super) fn local_set(&self, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        match &self.local {
            None => Some(self.ids.iter().map(|&(c, id, _)| (c, id)).collect()),
            Some(local) => Some(self.listed(&local.get(&relay)?.held)),
        }
    }

    pub(super) fn removed(&self, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        match &self.local {
            None => Some(Vec::new()),
            Some(local) => Some(self.listed(&local.get(&relay)?.removed)),
        }
    }

    /// The ids at the indexes `at`.
    fn listed(&self, at: &[u32]) -> Vec<(u64, EventId)> {
        at.iter()
            .filter_map(|&i| self.ids.get(usize::try_from(i).ok()?))
            .map(|&(c, id, _)| (c, id))
            .collect()
    }
}
