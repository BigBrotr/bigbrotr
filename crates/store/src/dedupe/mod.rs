//! The dedupe map (docs/spec/collect.md#dedupe-map): the ids whose body is stored or in an epoch, in RAM, so that a
//! copy of a known id is only a sighting. Entries leave only by the fill rules, never by size: an eviction would turn
//! known copies into repeated reads and bodies that nobody sees.
//!
//! The steps of one copy, in the admission stage of collect: `admit` takes the fingerprint of `lookup` as its
//! closure; a `Known` copy goes to `enter`; an `Unsure` one goes to the fallback read, then to `stray` when `events`
//! holds its key and to `enter` when it does not. `enter` takes the hold of the copy: 48 h for `live` and the recovery
//! `req` (fill rule 1), the open window alone for a history copy (fill rule 2). A copy of a kind at level `skip` goes
//! to `skip`: no body of it is stored, so it is never known, but a NIP-77 session does not fetch it again for 48 h
//! (`skipped`).

pub mod fallback;
mod removed;
mod table;
mod window;

use std::collections::HashMap;

use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Event, EventId, Kind, RelayId};

use crate::{Error, Store};

use table::Table;

pub use removed::RelayIds;
pub use window::{Window, relay_ids};

/// An id that arrived holds 48 h: the live stream and the recovery after a reconnection.
const ARRIVAL_S: u32 = 48 * 3_600;
/// A stray, an id that the fallback read found in `events`, holds 1 h: the same id is not read again.
const STRAY_S: u32 = 3_600;

/// What holds the id of a copy that enters the map (docs/spec/collect.md#dedupe-map, fill rules 1 and 2). Either
/// way the id stays while its epoch is not acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// 48 h from the receive time of the copy: a copy of `live`, or of the recovery `req` after a reconnection.
    Arrival,
    /// Only an open window that covers its `created_at`: a history copy. The map is sized for the live rule; a
    /// history backfill brings far more ids in 48 h than that size (#2070).
    Window,
}

/// The answer of the dedupe map for the id of an admitted copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// No body of this id is stored or in an open epoch: the copy brings its body.
    New,
    /// The body is stored or in an open epoch: the copy is only a sighting. `sig8` is the fingerprint of the
    /// signature that passed the full check; `None` for an id that a window loaded from the record, whose first copy
    /// gets the full check and sets it.
    Known { sig8: Option<[u8; 8]> },
    /// The map cannot tell; the fallback read on the `events` key decides. A live copy that finds the queue of that
    /// read full goes to the writer as `Unsure`, which writes its body: the version rule keeps the earliest `ins` at an
    /// equal level only, so the chain reads the key first and gives the rows of a stored id its first insert day
    /// (docs/spec/data.md#events, "`ins` of a stored id").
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    created_at: u64,
    sig8: Option<[u8; 8]>,
    /// The Unix second up to which a time rule holds the entry (48 h after arrival or after a skipped copy, the hold of
    /// the start load, 1 h after a stray was found, the next pass of `expire` while its epoch is open); 0 when only an
    /// open window holds it.
    until_s: u32,
    kind: u16,
    /// Only copies of a kind at `skip` brought the id: no body of it is stored or in an epoch.
    skipped: bool,
}

/// The id of a window in the map, from `load_window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(u64);

#[derive(Default)]
pub struct Map {
    entries: Table,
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
            Some(e) if !e.skipped => Seen::Known { sig8: e.sig8 },
            _ => Seen::Unsure,
        }
    }

    /// A copy that passed the signature check, in `epoch`. A known id gives `Known`, and an id that a window loaded
    /// takes the fingerprint of this copy, whose signature passed the full check. Any other id gives `New` and enters
    /// with `epoch`; so does a skipped id, whose kind is kept now. With `Hold::Arrival` the id holds for 48 h from the
    /// receive time of the copy (fill rule 1); with `Hold::Window` the copy adds no time: a new id stays while its
    /// epoch is open and then while an open window covers it, and a known id keeps the hold it had. An id that
    /// `lookup` called `Unsure` comes here only after the fallback read found no body, or as a live copy when the
    /// fallback queue is full.
    pub fn enter(&mut self, a: &Admitted, epoch: u64, hold: Hold) -> Seen {
        let id = a.event().id;
        let until_s = match hold {
            Hold::Arrival => second(a.recv_ms()).saturating_add(ARRIVAL_S),
            Hold::Window => 0,
        };
        if let Some(e) = self.entries.get_mut(&id) {
            e.until_s = e.until_s.max(until_s);
            if !e.skipped {
                let sig8 = *e.sig8.get_or_insert(a.fingerprint());
                return Seen::Known { sig8: Some(sig8) };
            }
            e.skipped = false;
            e.sig8 = Some(a.fingerprint());
            self.open.entry(epoch).or_default().push(id);
            return Seen::New;
        }
        let entry = Entry {
            created_at: a.event().created_at,
            sig8: Some(a.fingerprint()),
            until_s,
            kind: a.event().kind.0,
            skipped: false,
        };
        if self.entries.get_or_insert(id, entry).is_some() {
            self.open.entry(epoch).or_default().push(id);
        }
        Seen::New
    }

    /// A copy of a kind at level `skip`, received at `recv_ms`: its id holds 48 h as `skipped` (fill rule 4), so a
    /// NIP-77 session does not fetch it again. The signature is not checked (a skipped kind is counted before any
    /// check), but the id must be the SHA-256 of the content, kind included: else a relay could name the id of a kept
    /// event under a skipped kind and hide it from NIP-77 for 48 h. False, and nothing enters, when it is not. An id
    /// that the map knows stays known; its hold grows to 48 h from this copy.
    pub fn skip(&mut self, e: &Event, recv_ms: i64) -> bool {
        if e.computed_id() != e.id {
            return false;
        }
        let until_s = second(recv_ms).saturating_add(ARRIVAL_S);
        let new = Entry {
            created_at: e.created_at,
            sig8: None,
            until_s,
            kind: e.kind.0,
            skipped: true,
        };
        if let Some(entry) = self.entries.get_or_insert(e.id, new) {
            entry.until_s = entry.until_s.max(until_s);
        }
        true
    }

    /// The NIP-77 need split: a need id that is skipped is present, so it gets no `neg` sighting (it is no `KnownId`)
    /// and no wanted row.
    pub fn skipped(&self, id: &EventId) -> bool {
        self.entries.get(id).is_some_and(|e| e.skipped)
    }

    /// A copy whose key the fallback read found in `events`: a known copy; the id holds 1 h from `now_ms`. Its
    /// signature passed the full check, because the map had no fingerprint for it, or it matched the fingerprint of a
    /// signature that passed it: an actor read that fingerprint, and the entry left the map before the copy reached
    /// the stage, whose `lookup` then called it `Unsure`.
    pub fn stray(&mut self, a: &Admitted, now_ms: i64) -> Seen {
        let until_s = second(now_ms).saturating_add(STRAY_S);
        let new = Entry {
            created_at: a.event().created_at,
            sig8: None,
            until_s,
            kind: a.event().kind.0,
            skipped: false,
        };
        let Some(e) = self.entries.get_or_insert(a.event().id, new) else {
            return Seen::Known {
                sig8: Some(a.fingerprint()),
            };
        };
        e.until_s = e.until_s.max(until_s);
        e.skipped = false;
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
    /// yet: the first copy of each gets the full check. A skipped id that the record holds (stored before its kind
    /// went to `skip`) is known from now on.
    pub fn load_window(&mut self, w: Window) -> WindowId {
        for (created_at, id, kind) in w.ids() {
            let new = Entry {
                created_at,
                sig8: None,
                until_s: 0,
                kind: kind.0,
                skipped: false,
            };
            if let Some(e) = self.entries.get_or_insert(id, new) {
                e.skipped = false;
            }
        }
        let handle = WindowId(self.next_window);
        self.next_window += 1;
        self.windows.insert(handle, w);
        handle
    }

    /// The start load (docs/spec/collect.md#start-stop-crash, step 4): every id of the record with a `created_at` from
    /// `from` on enters as an id of the arrival rule, held to the second of `until_ms` (fill rule 1), and leaves at the
    /// first `expire` from that second on, unless another rule holds it. No window keeps these ids: no sorted list
    /// and no local set. The rows go one by one into the map, whose table is sized first from a count of the same
    /// ids, so the load costs the entries alone, never a list beside them or the old table of a growth. They have no
    /// fingerprint yet, and a skipped id that the record holds is known from now on, as with `load_window`. With
    /// provenance `off` the ids come from `events`. Returns the ids read.
    pub async fn load_held(
        &mut self,
        store: &Store,
        from: u64,
        until_ms: i64,
        provenance: bool,
    ) -> Result<u64, Error> {
        let count = window::count_ids(store, provenance, from, u64::MAX).await?;
        // A hint only: an id written after the count grows the table.
        self.entries.reserve(usize::try_from(count).unwrap_or(0));
        let until_s = second(until_ms);
        let mut read = 0;
        window::each_id(store, provenance, from, u64::MAX, |created_at, id, kind| {
            read += 1;
            let new = Entry {
                created_at,
                sig8: None,
                until_s,
                kind: kind.0,
                skipped: false,
            };
            if let Some(e) = self.entries.get_or_insert(id, new) {
                e.until_s = e.until_s.max(until_s);
                e.skipped = false;
            }
        })
        .await?;
        Ok(read)
    }

    /// The scheduler closed the window: its ids leave at the next `expire`, unless another rule holds them.
    pub fn close_window(&mut self, w: WindowId) {
        self.windows.remove(&w);
    }

    /// The set that a NIP-77 session of `relay` in the window compares, sorted by `created_at` then id: the ids that
    /// the relay gave this installation and that no `ok` session recorded as removed there before the window was loaded
    /// (`RelayIds::held`), or with provenance `off` every id of the window. `None` for a closed window, or a relay that
    /// had no history session in it when it was loaded.
    pub fn local_set(&self, w: WindowId, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        self.windows.get(&w)?.local_set(relay)
    }

    /// The ids that `local_set` leaves out as removed (`RelayIds::removed`), in the same order: one that the relay has
    /// now is a return. None of them with provenance `off`.
    pub fn removed(&self, w: WindowId, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        self.windows.get(&w)?.removed(relay)
    }

    /// The ids that the map holds, of every fill rule: the value of `bb_store_dedupe_entries`.
    #[expect(
        clippy::len_without_is_empty,
        reason = "only the gauge reads the size, as a count"
    )]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The id as the cited id of a `neg` sighting, when its body is stored or in an epoch.
    pub fn known_id(&self, id: &EventId) -> Option<KnownId> {
        self.entries
            .get(id)
            .filter(|e| !e.skipped)
            .map(|e| KnownId {
                id: *id,
                created_at: e.created_at,
                kind: Kind(e.kind),
            })
    }

    /// Removes every id that no fill rule holds at `now_ms`: its time rule ended, its epoch is acknowledged, and no
    /// open window covers its `created_at`. A window holds only the ids of the record, so a skipped id leaves after
    /// its 48 h. One pass over the map: run it after a window closes and once a minute.
    pub fn expire(&mut self, now_ms: i64) {
        let now_s = second(now_ms);
        // An id of an epoch not acknowledged yet stays to the next pass: its body is not in `events` yet, so a copy
        // that missed the map would find no row in the fallback read and bring the body again. Only a history copy
        // can enter with no time rule (`Hold::Window`).
        for id in self.open.values().flatten() {
            if let Some(e) = self.entries.get_mut(id) {
                e.until_s = e.until_s.max(now_s.saturating_add(1));
            }
        }
        let ranges: Vec<(u64, u64)> = self.windows.values().map(Window::range).collect();
        self.entries.retain(|e| {
            e.until_s > now_s
                || (!e.skipped
                    && ranges
                        .iter()
                        .any(|&(from, to)| from <= e.created_at && e.created_at < to))
        });
    }
}

/// The Unix second of a time in milliseconds, within the `u32` of an entry (up to 2106).
fn second(ms: i64) -> u32 {
    u32::try_from(ms.div_euclid(1_000).max(0)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    // Property: the `skipped` flag costs no byte; an entry is 24 B beside its 32 B key, 56 B in the table, the size
    // the fill rules of docs/spec/collect.md#dedupe-map count (64 B per entry with the index). Source of truth: that
    // spec sum.
    #[test]
    fn entry_is_24_bytes() {
        assert_eq!(std::mem::size_of::<super::Entry>(), 24);
        assert_eq!(std::mem::size_of::<bigbrotr_core::EventId>(), 32);
        assert_eq!(
            std::mem::size_of::<(bigbrotr_core::EventId, super::Entry)>(),
            56
        );
    }
}
