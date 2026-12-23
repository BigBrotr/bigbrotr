//! The ids that a relay gave this installation, without those that an `ok` session recorded as removed there: the
//! local set of docs/spec/collect.md#audit, "Returns". Whether an id is removed is the rule of
//! docs/spec/data.md#presence: a removal of it, a `gone` row or a horizon above its `created_at`, has no `back` after
//! it and is newer than the first time of the id with each method.

use std::collections::HashMap;

use bigbrotr_core::{EventId, Kind, RelayId};
use serde::Deserialize;

use super::window::Sighting;
use crate::{Error, Store, ch_error};

/// The ids of `sightings` that a relay gave this installation (`src = 0`), in the order of the read, each in one of the
/// two lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayIds<I = (u64, EventId)> {
    /// The local set: what the relay still has, as far as the record knows.
    pub held: Vec<I>,
    /// What an `ok` session recorded as gone. An id here that the relay has now is a return.
    pub removed: Vec<I>,
}

impl<I> Default for RelayIds<I> {
    fn default() -> RelayIds<I> {
        RelayIds {
            held: Vec::new(),
            removed: Vec::new(),
        }
    }
}

/// The read of the ids of one relay: `RelayIds`, and what decides the list of the next id.
pub(super) struct Reader<I> {
    ids: RelayIds<I>,
    /// The horizons that meet the range of the read, each cut to it, so all those that cover the whole range are one.
    horizons: Vec<Horizon>,
    /// The last `gone` and the last `back` of each id that has one, in milliseconds; 0 for none.
    marks: HashMap<[u8; 32], (i64, i64)>,
    /// The id of the last row and the time of its removal, while its rows come.
    open: Option<(I, i64)>,
    /// The first time of that id with each method: rows of one method that are not merged yet have more than one.
    firsts: Vec<(i8, i64)>,
}

#[derive(clickhouse::Row, Deserialize)]
struct Horizon {
    relay: u32,
    lo: u64,
    hi: u64,
    last: i64,
}

#[derive(clickhouse::Row, Deserialize)]
struct Mark {
    relay: u32,
    id: [u8; 32],
    gone: i64,
    back: i64,
}

/// A reader of the ids of each of `relays` with a `created_at` in `[from, to)`, with the removals that the record holds
/// now.
pub(super) async fn readers<I: Copy + PartialEq>(
    store: &Store,
    (from, to): (u64, u64),
    relays: &[RelayId],
) -> Result<HashMap<RelayId, Reader<I>>, Error> {
    let mut readers: HashMap<RelayId, Reader<I>> =
        relays.iter().map(|&r| (r, Reader::default())).collect();
    if relays.is_empty() {
        return Ok(readers);
    }
    let ch = store.clickhouse();
    let ids: Vec<u32> = relays.iter().map(|r| r.0).collect();
    let horizons = ch
        .query(
            "SELECT relay, greatest(t_from, ?) AS lo, least(t_min, ?) AS hi, max(at) AS last FROM retention \
             WHERE relay IN ? AND t_from < ? AND t_min > ? GROUP BY relay, lo, hi",
        )
        .bind(from)
        .bind(to)
        .bind(&ids)
        .bind(to)
        .bind(from)
        .fetch_all::<Horizon>();
    let marks = ch
        .query(
            "SELECT relay, id, maxIf(at, state = 'gone') AS gone, maxIf(at, state = 'back') AS back FROM transitions \
             WHERE created_at >= ? AND created_at < ? AND relay IN ? GROUP BY relay, id",
        )
        .bind(from)
        .bind(to)
        .bind(&ids)
        .fetch_all::<Mark>();
    let (horizons, marks) = tokio::join!(horizons, marks);
    for h in horizons.map_err(ch_error("read the horizons of the relays"))? {
        if let Some(r) = readers.get_mut(&RelayId(h.relay)) {
            r.horizons.push(h);
        }
    }
    for m in marks.map_err(ch_error("read the transitions of the relays"))? {
        if let Some(r) = readers.get_mut(&RelayId(m.relay)) {
            r.marks.insert(m.id, (m.gone, m.back));
        }
    }
    Ok(readers)
}

impl<I> Default for Reader<I> {
    fn default() -> Reader<I> {
        Reader {
            ids: RelayIds::default(),
            horizons: Vec::new(),
            marks: HashMap::new(),
            open: None,
            firsts: Vec::new(),
        }
    }
}

impl<I: Copy + PartialEq> Reader<I> {
    /// The record holds no removal of the relay in the range: each row goes to `held`.
    pub(super) fn lost_none(&self) -> bool {
        self.horizons.is_empty() && self.marks.is_empty()
    }

    /// The id of the next row, which the relay did not lose.
    pub(super) fn held(&mut self, id: I) {
        if self.ids.held.last() != Some(&id) {
            self.ids.held.push(id);
        }
    }

    /// The next row of the relay, `id` its id: the rows of one id come one after the other.
    pub(super) fn row(&mut self, id: I, s: &Sighting) {
        if self.ids.held.last() == Some(&id) {
            return;
        }
        if self.open.is_none_or(|(open, _)| open != id) {
            self.settle();
            match self.removal(s) {
                None => return self.ids.held.push(id),
                Some(at) => self.open = Some((id, at)),
            }
        }
        match self.firsts.iter_mut().find(|(m, _)| *m == s.method) {
            Some((_, first)) => *first = s.first_seen.min(*first),
            None => self.firsts.push((s.method, s.first_seen)),
        }
    }

    /// The end of the read.
    pub(super) fn end(mut self) -> RelayIds<I> {
        self.settle();
        self.ids
    }

    /// Every row of the open id came: into its list. A removal that is not newer than the first time of some method is
    /// older than what the relay gave then.
    fn settle(&mut self) {
        let newest = self.firsts.drain(..).map(|(_, first)| first).max();
        if let Some((id, at)) = self.open.take() {
            if newest.is_some_and(|seen| at > seen) {
                self.ids.removed.push(id);
            } else {
                self.ids.held.push(id);
            }
        }
    }

    /// The time of the last removal of the id of `s` with no `back` after it. None for a kind of the restricted set: no
    /// session proves its absence, so no horizon counts for it (docs/spec/collect.md#restricted, rule 3).
    fn removal(&self, s: &Sighting) -> Option<i64> {
        if Kind(s.kind).is_restricted() {
            return None;
        }
        let (gone, back) = self.marks.get(&s.id).copied().unwrap_or_default();
        let horizon = self
            .horizons
            .iter()
            .filter(|h| h.lo <= s.created_at && s.created_at < h.hi)
            .map(|h| h.last)
            .max()
            .unwrap_or_default();
        let at = gone.max(horizon);
        (at > 0 && at >= back).then_some(at)
    }
}
