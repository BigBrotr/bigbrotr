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
struct Body {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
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
        let ch = store.clickhouse();
        if !provenance {
            let mut rows = ch
                .query(
                    "SELECT DISTINCT created_at, id, kind FROM events \
                     WHERE created_at >= ? AND created_at < ? ORDER BY created_at, id",
                )
                .bind(from)
                .bind(to)
                .fetch::<Body>()
                .map_err(ch_error("load a window from events"))?;
            while let Some(b) = rows
                .next()
                .await
                .map_err(ch_error("load a window from events"))?
            {
                w.index(b.created_at, b.id, b.kind);
            }
            return Ok(w);
        }
        let mut local: HashMap<RelayId, Vec<u32>> =
            relays.iter().map(|&r| (r, Vec::new())).collect();
        // Sorted as the key of sightings, so the rows of one id are adjacent and its index is the last one.
        let mut rows = ch
            .query(
                "SELECT DISTINCT created_at, id, relay, src, kind FROM sightings \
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
