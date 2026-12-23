//! The proven ranges of the dedupe map (docs/spec/collect.md#proven-ranges): the ranges of `created_at` for which the
//! map holds the id of every stored body, so that an id that it lacks there is a new event with no read of the engine.
//! A range is first taken, so no id in it leaves; then the ids that the map can lack are read; then it is proven.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use bigbrotr_core::{EventId, Kind, RelayId};
use serde::Deserialize;

use super::window::Window;
use super::{Map, WindowId, second};
use crate::ops::PER_PARTITION;
use crate::{Error, Store, ch_error};

/// The live range starts this long before now, and a load of its next hours reaches as far ahead.
const LIVE_S: u64 = 48 * 3_600;
/// The next hours are loaded when less than this is left ahead of now (start value).
const LEFT_S: u64 = 24 * 3_600;
/// The ids that enter the map under one hold of its lock: a load of millions never stops the admission.
const STEP: usize = 4_096;

/// The live range: `[from, to)` is taken, `[from, proven)` is proven.
#[derive(Default)]
struct Live {
    from: u64,
    to: u64,
    /// The end of what a load has read, also one that proves nothing beside an import.
    loaded: u64,
    proven: u64,
}

/// The range `[from, to)` of an open window: `[proven, to)` is proven.
struct Taken {
    from: u64,
    to: u64,
    proven: u64,
    /// Its first load runs.
    loading: bool,
    /// The `doubts` at which the ids that it lacks did not fit in the memory.
    no_room: Option<u64>,
    window: Option<Window>,
}

/// What a load proves.
#[derive(Clone, Copy)]
enum Part {
    Live,
    Window(WindowId),
}

/// A range that the map has taken, whose ids of `events` prove `part` when no import could write since its take.
#[derive(Clone, Copy)]
struct Load {
    part: Part,
    from: u64,
    to: u64,
    doubts: u64,
}

/// The ranges that the map has taken.
#[derive(Default)]
pub(super) struct Ranges {
    live: Live,
    windows: HashMap<WindowId, Taken>,
    next_window: u64,
    /// An import can write bodies that the map does not see: nothing is proven.
    importing: bool,
    /// Changes when an import begins or ends: a load that began before the change proves nothing.
    doubts: u64,
}

impl Ranges {
    /// The map holds the id of each stored body of this second.
    pub(super) fn proven(&self, created_at: u64) -> bool {
        let at = created_at;
        (self.live.from <= at && at < self.live.proven)
            || self.windows.values().any(|w| w.proven <= at && at < w.to)
    }

    /// No known id of this second leaves the map.
    pub(super) fn takes(&self, created_at: u64) -> bool {
        let at = created_at;
        (self.live.from <= at && at < self.live.to)
            || self.windows.values().any(|w| w.from <= at && at < w.to)
    }

    /// The first load of a window will tell whether the map lacks an id of this second.
    pub(super) fn loading(&self, created_at: u64) -> bool {
        self.windows
            .values()
            .any(|w| w.loading && w.from <= created_at && created_at < w.proven)
    }

    /// The lower end of the live range follows the clock and never goes back, so an id that has left the map lies in no
    /// proven range.
    pub(super) fn expire(&mut self, now_s: u64) {
        self.live.from = self.live.from.max(now_s.saturating_sub(LIVE_S));
    }

    /// The lower end of what the live range proves of `[from, to)`: `to` when it proves nothing of it.
    pub(super) fn live_from(&self, from: u64, to: u64) -> u64 {
        if self.live.from < to && to <= self.live.proven {
            from.max(self.live.from)
        } else {
            to
        }
    }

    pub(super) fn window(&self, w: WindowId) -> Option<&Window> {
        self.windows.get(&w)?.window.as_ref()
    }

    pub(super) fn close(&mut self, w: WindowId) {
        self.windows.remove(&w);
    }

    fn importing(&mut self, importing: bool) {
        if self.importing == importing {
            return;
        }
        self.importing = importing;
        self.doubts += 1;
        self.live.proven = 0;
        for w in self.windows.values_mut() {
            w.proven = w.to;
        }
    }

    /// Takes the hours that the live range lacks at `now_s`; what of it is to load. Beside an import a load proves
    /// nothing, but the copies of its ids are known: each second is loaded once.
    fn take_live(&mut self, now_s: u64) -> Option<Load> {
        self.expire(now_s);
        let live = &mut self.live;
        if live.to < now_s.saturating_add(LEFT_S) {
            live.to = now_s.saturating_add(LIVE_S);
        }
        let done = if self.importing {
            live.loaded
        } else {
            live.proven
        };
        let from = live.from.max(done);
        (from < live.to).then_some(Load {
            part: Part::Live,
            from,
            to: live.to,
            doubts: self.doubts,
        })
    }

    /// Takes the range of a window; its part in the proven live range is proven at once.
    fn take_window(&mut self, from: u64, to: u64) -> WindowId {
        let w = WindowId(self.next_window);
        self.next_window += 1;
        let taken = Taken {
            from,
            to,
            // The map holds the ids of the live range already, and the window keeps them.
            proven: self.live_from(from, to),
            loading: true,
            no_room: None,
            window: None,
        };
        self.windows.insert(w, taken);
        w
    }

    /// What `w` still needs a load for: its part below the live range.
    fn below(&mut self, w: WindowId) -> Option<Load> {
        let &Taken { from, to, .. } = self.windows.get(&w)?;
        let live_from = self.live_from(from, to);
        let taken = self.windows.get_mut(&w)?;
        taken.proven = taken.proven.min(live_from);
        (taken.from < taken.proven).then_some(Load {
            part: Part::Window(w),
            from: taken.from,
            to: taken.proven,
            doubts: self.doubts,
        })
    }

    /// The ids of `load` are in the map.
    fn loaded(&mut self, load: Load) {
        let proves = !self.importing && self.doubts == load.doubts;
        match load.part {
            Part::Live => {
                self.live.loaded = load.to;
                if proves {
                    self.live.proven = load.to;
                }
            }
            Part::Window(w) => {
                if proves && let Some(taken) = self.windows.get_mut(&w) {
                    taken.proven = taken.from;
                }
            }
        }
    }
}

impl Map {
    /// Whether an import can write bodies that the map does not see: while it can, and from then on until each range is
    /// loaded again, no range is proven (docs/spec/collect.md#proven-ranges, "An import beside collect").
    pub fn importing(&mut self, importing: bool) {
        self.ranges.importing(importing);
    }

    /// The first load of a window will tell whether a stored body has this second: a copy that the map cannot tell
    /// needs no read before its end.
    pub fn loading(&self, created_at: u64) -> bool {
        self.ranges.loading(created_at)
    }

    /// `w` has a part with no proof that `settle_window` can prove: after an import, once the live range is proven again.
    pub fn unsettled(&self, w: WindowId) -> bool {
        let r = &self.ranges;
        !r.importing
            && r.live.proven >= r.live.to
            && r.windows
                .get(&w)
                .is_some_and(|w| w.from < w.proven && w.no_room != Some(r.doubts))
    }
}

/// The ids that a window loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    pub window: WindowId,
    /// The entries that its load added to the map: the others were there.
    pub added: u64,
    /// Those of `added` that no sighting gave (`settle_window`).
    pub unsighted: u64,
}

/// Loads the ids of the live range that the map has not read, and proves them: the whole range at the start and after an
/// import, its next hours when less than a day is left ahead of `now_ms`, and nothing in between.
pub async fn load_live(store: &Store, map: &RwLock<Map>, now_ms: i64) -> Result<(), Error> {
    let load = write(map).ranges.take_live(second(now_ms).into());
    let Some(load) = load else {
        return Ok(());
    };
    if read(map).entries.len() == 0 {
        // A hint: the table grows once, before the ids come, and not beside them.
        let ids = stored(store, load.from, load.to).await?;
        let ids = usize::try_from(ids).unwrap_or(0);
        write(map).entries.reserve(ids);
    }
    prove(store, map, load).await.map(drop)
}

/// Opens a window of the plan on `[from, to)`: the map takes the range, reads its ids and the local set of each relay of
/// `relays`, and proves it (`settle_window`, with `most`). With provenance `off` no sighting gives an id: the ids are
/// those of the map in the proven live range and those of `events` below it. An error leaves no window.
pub async fn open_window(
    store: &Store,
    map: &RwLock<Map>,
    (from, to): (u64, u64),
    relays: &[RelayId],
    provenance: bool,
    most: u64,
) -> Result<Opened, Error> {
    let window = write(map).ranges.take_window(from, to);
    let added = fill(store, map, window, (from, to), relays, provenance, most).await;
    let mut m = write(map);
    if let Some(taken) = m.ranges.windows.get_mut(&window) {
        taken.loading = false;
    }
    match added {
        Ok((added, unsighted)) => Ok(Opened {
            window,
            added,
            unsighted,
        }),
        Err(e) => {
            m.close_window(window);
            Err(e)
        }
    }
}

async fn fill(
    store: &Store,
    map: &RwLock<Map>,
    window: WindowId,
    (from, to): (u64, u64),
    relays: &[RelayId],
    provenance: bool,
    most: u64,
) -> Result<(u64, u64), Error> {
    if provenance {
        let sighted = Window::read(store, from, to, relays).await?;
        let mut added = 0;
        for ids in sighted.ids().chunks(STEP) {
            added += write(map).hold(ids);
        }
        if let Some(taken) = write(map).ranges.windows.get_mut(&window) {
            taken.window = Some(sighted);
        }
        let unsighted = settle_window(store, map, window, most).await?;
        return Ok((added + unsighted, unsighted));
    }
    let below = write(map).ranges.below(window);
    let mut ids = Vec::new();
    let mut added = 0;
    if let Some(load) = below {
        ids = stored_ids(store, load.from, load.to).await?;
        for ids in ids.chunks(STEP) {
            added += write(map).hold(ids);
        }
    }
    let mut live = read(map).known_in(below.map_or(from, |l| l.to), to);
    live.sort_unstable();
    ids.extend(live);
    let mut m = write(map);
    if let Some(load) = below {
        m.ranges.loaded(load);
    }
    if let Some(taken) = m.ranges.windows.get_mut(&window) {
        taken.window = Some(Window::of(ids));
    }
    Ok((added, 0))
}

/// Proves the part of `window` below the live range: one count of `events` that equals the ids that the window read says
/// that `sightings` lack none; with any other count the ids of `events` are read too. When more than `most` could enter
/// the map, that read is not sent and the part has no proof. Returns the entries that it added to the map.
///
/// The count comes after the read of the ids: a body stored meanwhile makes it larger, never hides one that is missing.
pub async fn settle_window(
    store: &Store,
    map: &RwLock<Map>,
    window: WindowId,
    most: u64,
) -> Result<u64, Error> {
    let (load, ids) = {
        let mut m = write(map);
        if m.ranges.importing {
            return Ok(0);
        }
        let Some(load) = m.ranges.below(window) else {
            return Ok(0);
        };
        let ids = m.ranges.window(window).map_or(0, |w| w.below(load.to));
        (load, ids)
    };
    let stored = stored(store, load.from, load.to).await?;
    if stored == ids {
        write(map).ranges.loaded(load);
        return Ok(0);
    }
    // Fewer bodies than sighted ids is damage, and says nothing of the bodies that no sighting names.
    if stored.checked_sub(ids).unwrap_or(stored) > most {
        if let Some(taken) = write(map).ranges.windows.get_mut(&window) {
            taken.no_room = Some(load.doubts);
        }
        tracing::info!(
            t_from = load.from,
            t_to = load.to,
            stored,
            ids,
            most,
            "no memory to prove a history window: each new event of it takes a read"
        );
        return Ok(0);
    }
    prove(store, map, load).await
}

/// Streams the ids of `events` in the range of `load` into the map, which has taken it, then marks it proven. Returns the
/// entries that it added.
async fn prove(store: &Store, map: &RwLock<Map>, load: Load) -> Result<u64, Error> {
    let mut added = 0;
    each_step(store, load.from, load.to, |ids| {
        added += write(map).hold(ids);
    })
    .await?;
    write(map).ranges.loaded(load);
    Ok(added)
}

#[derive(clickhouse::Row, Deserialize)]
struct Id {
    created_at: u64,
    id: [u8; 32],
    kind: u16,
}

/// The ids of `events` with a `created_at` in `[from, to)`, given to `f` in steps of `STEP`, in no order; one that no
/// merge has joined yet comes twice.
async fn each_step(
    store: &Store,
    from: u64,
    to: u64,
    mut f: impl FnMut(&[(u64, EventId, Kind)]),
) -> Result<(), Error> {
    let at = "load the ids of events";
    let mut rows = store
        .clickhouse()
        .query("SELECT created_at, id, kind FROM events WHERE created_at >= ? AND created_at < ?")
        .bind(from)
        .bind(to)
        .fetch::<Id>()
        .map_err(ch_error(at))?;
    let mut step = Vec::with_capacity(STEP);
    while let Some(r) = rows.next().await.map_err(ch_error(at))? {
        step.push((r.created_at, EventId(r.id), Kind(r.kind)));
        if step.len() == STEP {
            f(&step);
            step.clear();
        }
    }
    f(&step);
    Ok(())
}

/// The ids of `events` with a `created_at` in `[from, to)`, each once, sorted by `created_at` then id: the set of a
/// session with provenance `off`.
pub async fn stored_ids(
    store: &Store,
    from: u64,
    to: u64,
) -> Result<Vec<(u64, EventId, Kind)>, Error> {
    let mut ids = Vec::new();
    each_step(store, from, to, |step| ids.extend_from_slice(step)).await?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// The ids of `events` with a `created_at` in `[from, to)`: a body that is stored twice counts once.
pub async fn stored(store: &Store, from: u64, to: u64) -> Result<u64, Error> {
    store
        .clickhouse()
        .query(&format!(
            "SELECT count() FROM events FINAL WHERE created_at >= ? AND created_at < ? {PER_PARTITION}"
        ))
        .bind(from)
        .bind(to)
        .fetch_one()
        .await
        .map_err(ch_error("count the events of a range"))
}

fn read(map: &RwLock<Map>) -> RwLockReadGuard<'_, Map> {
    map.read().unwrap_or_else(PoisonError::into_inner)
}

fn write(map: &RwLock<Map>) -> RwLockWriteGuard<'_, Map> {
    map.write().unwrap_or_else(PoisonError::into_inner)
}
