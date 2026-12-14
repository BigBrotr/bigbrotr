//! The dedupe map (docs/spec/collect.md#dedupe-map): the ids whose body is stored or in an epoch, in RAM, so that a
//! copy of a known id is only a sighting. Entries leave only by the fill rules, never by size: an eviction would turn
//! known copies into repeated reads and bodies that nobody sees.
//!
//! The steps of one copy, in the admission stage of collect: `admit` takes the fingerprint of `lookup` as its
//! closure; a `Known` copy goes to `enter`; an `Unsure` one goes to the fallback read, then to `stray` when `events`
//! holds its key and to `enter` when it does not.

pub mod fallback;
mod window;

use std::collections::HashMap;

use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{EventId, Kind, RelayId};

pub use window::Window;

/// An id that arrived holds 48 h: the live stream and the recovery after a reconnection.
const ARRIVAL_S: u32 = 48 * 3_600;
/// A stray, an id that the fallback read found in `events`, holds 1 h: the same id is not read again.
const STRAY_S: u32 = 3_600;

/// The answer of the dedupe map for the id of an admitted copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// No body of this id is stored or in an open epoch: the copy brings its body.
    New,
    /// The body is stored or in an open epoch: the copy is only a sighting. `sig8` is the fingerprint of the
    /// signature that passed the full check; `None` for an id that a window loaded from the record, whose first copy
    /// gets the full check and sets it.
    Known { sig8: Option<[u8; 8]> },
    /// The map cannot tell; the fallback read on the `events` key decides. The writer writes the body: a body row
    /// of a stored id is harmless, because the version rule keeps the row with the earliest `ins` (docs/spec/data.md#events).
    Unsure,
}

/// An id whose body is stored or in an open epoch, with the two columns its sighting row needs. Only the map builds
/// one, so a `neg` sighting cannot cite an id without a verified body (docs/spec/code.md#interfaces).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownId {
    id: EventId,
    created_at: u64,
    kind: Kind,
}

impl KnownId {
    pub fn id(&self) -> EventId {
        self.id
    }

    pub fn created_at(&self) -> u64 {
        self.created_at
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }
}

/// One id of the map: 24 B beside its 32 B key.
#[derive(Clone, Copy, Debug)]
struct Entry {
    created_at: u64,
    sig8: Option<[u8; 8]>,
    /// The Unix second up to which a time rule holds the entry (48 h after arrival, 1 h after a stray was found);
    /// 0 when only an open window holds it.
    until_s: u32,
    kind: u16,
}

/// The id of a window in the map, from `load_window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(u64);

#[derive(Default)]
pub struct Map {
    entries: HashMap<EventId, Entry>,
    /// The ids that entered with each epoch that is not confirmed yet.
    open: HashMap<u64, Vec<EventId>>,
    windows: HashMap<WindowId, Window>,
    next_window: u64,
}

impl Map {
    pub fn new() -> Map {
        Map::default()
    }

    /// What the map knows of `id` before its copy enters: `Known` when the body is stored or in an epoch, `Unsure`
    /// when the map does not know the id. Never `New`: only the body store can say that an id is not stored, and an
    /// id stored with no sighting (provenance `off`, a pruned provenance month, a crash between the `events` and
    /// `sightings` steps) is in no window. The `sig8` of `Known` is the fingerprint closure of `admit`.
    pub fn lookup(&self, id: &EventId) -> Seen {
        match self.entries.get(id) {
            Some(e) => Seen::Known { sig8: e.sig8 },
            None => Seen::Unsure,
        }
    }

    /// A copy that passed the signature check, in `epoch`. A known id gives `Known`, and an id that a window loaded
    /// takes the fingerprint of this copy, whose signature passed the full check. Any other id gives `New` and enters
    /// with `epoch`. Either way the id holds for 48 h from the receive time of the copy (fill rule 1). An id that
    /// `lookup` called `Unsure` comes here only after the fallback read found no body, or as a live copy when the
    /// fallback queue is full.
    pub fn enter(&mut self, a: &Admitted, epoch: u64) -> Seen {
        let id = a.event().id;
        let until_s = second(a.recv_ms()).saturating_add(ARRIVAL_S);
        if let Some(e) = self.entries.get_mut(&id) {
            e.until_s = e.until_s.max(until_s);
            let sig8 = *e.sig8.get_or_insert(a.fingerprint());
            return Seen::Known { sig8: Some(sig8) };
        }
        self.entries.insert(
            id,
            Entry {
                created_at: a.event().created_at,
                sig8: Some(a.fingerprint()),
                until_s,
                kind: a.event().kind.0,
            },
        );
        self.open.entry(epoch).or_default().push(id);
        Seen::New
    }

    /// A copy whose key the fallback read found in `events`: a known copy. Its signature passed the full check,
    /// because the map had no fingerprint for it; the id holds 1 h from `now_ms`.
    pub fn stray(&mut self, a: &Admitted, now_ms: i64) -> Seen {
        let until_s = second(now_ms).saturating_add(STRAY_S);
        let e = self.entries.entry(a.event().id).or_insert(Entry {
            created_at: a.event().created_at,
            sig8: None,
            until_s,
            kind: a.event().kind.0,
        });
        e.until_s = e.until_s.max(until_s);
        let sig8 = *e.sig8.get_or_insert(a.fingerprint());
        Seen::Known { sig8: Some(sig8) }
    }

    /// The epoch is acknowledged: its ids stay by the fill rules only.
    pub fn confirm(&mut self, epoch: u64) {
        self.open.remove(&epoch);
    }

    /// The epoch failed: the ids that entered with it leave, so the next copy of each is new again.
    pub fn drop_epoch(&mut self, epoch: u64) {
        for id in self.open.remove(&epoch).unwrap_or_default() {
            self.entries.remove(&id);
        }
    }

    /// Adds the ids of a window that `Window::read` loaded; they stay while it is open. They have no fingerprint
    /// yet: the first copy of each gets the full check.
    pub fn load_window(&mut self, w: Window) -> WindowId {
        for (created_at, id, kind) in w.ids() {
            self.entries.entry(id).or_insert(Entry {
                created_at,
                sig8: None,
                until_s: 0,
                kind: kind.0,
            });
        }
        let handle = WindowId(self.next_window);
        self.next_window += 1;
        self.windows.insert(handle, w);
        handle
    }

    /// The scheduler closed the window: its ids leave at the next `expire`, unless another rule holds them.
    pub fn close_window(&mut self, w: WindowId) {
        self.windows.remove(&w);
    }

    /// The set that a NIP-77 session of `relay` in the window compares, sorted by `created_at` then id: the ids that
    /// the relay served to this installation, or with provenance `off` every id of the window. `None` for a closed
    /// window, or a relay that had no history session in it when it was loaded.
    pub fn local_set(&self, w: WindowId, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        self.windows.get(&w)?.local_set(relay)
    }

    /// The id as the cited id of a `neg` sighting, when its body is stored or in an epoch.
    pub fn known_id(&self, id: &EventId) -> Option<KnownId> {
        self.entries.get(id).map(|e| KnownId {
            id: *id,
            created_at: e.created_at,
            kind: Kind(e.kind),
        })
    }

    /// Removes every id that no fill rule holds at `now_ms`: its time rule ended and no open window covers its
    /// `created_at`. One pass over the map: run it after a window closes and once a minute.
    pub fn expire(&mut self, now_ms: i64) {
        let now_s = second(now_ms);
        let ranges: Vec<(u64, u64)> = self.windows.values().map(Window::range).collect();
        self.entries.retain(|_, e| {
            e.until_s > now_s
                || ranges
                    .iter()
                    .any(|&(from, to)| from <= e.created_at && e.created_at < to)
        });
    }
}

/// The Unix second of a time in milliseconds, within the `u32` of an entry (up to 2106).
fn second(ms: i64) -> u32 {
    u32::try_from(ms.div_euclid(1_000).max(0)).unwrap_or(u32::MAX)
}
