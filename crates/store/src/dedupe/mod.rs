//! The dedupe map (docs/spec/collect.md#dedupe-map): the ids whose body is stored or in an epoch, in RAM, so that a
//! copy of a known id is only a sighting. Entries leave only by the fill rules, never by size: an eviction would turn
//! known copies into repeated reads and bodies that nobody sees.
//!
//! The steps of one copy, in the admission stage of collect: `admit` takes the fingerprint of `lookup` as its
//! closure; a `Known` copy goes to `enter`; an `Unsure` one goes to the fallback read, then to `stray` when `events`
//! holds its key and to `enter` when it does not. `enter` takes the hold of the copy: 48 h for `live` and the recovery
//! `req` (fill rule 1), the open window alone for a history copy (fill rule 2). A copy of a kind at level `skip` goes
//! to `skip`: no body of it is stored, so it is never known, but a NIP-77 session does not fetch it again for 48 h
//! (`skipped`). An id that `lookup` calls `New` lies in a proven range (`proven`): it goes to `enter` with no read.

pub mod fallback;
mod proven;
mod removed;
mod table;
mod window;

use std::collections::HashMap;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Event, EventId, Kind, RelayId};

use crate::count;
use proven::Ranges;
use table::Table;

pub use proven::{Opened, load_live, open_window, settle_window, stored, stored_ids};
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
    /// Only a range that the map has taken, the live range or that of an open window: a history copy. The map is sized
    /// for the live rule; a history backfill brings far more ids in 48 h than that size.
    Window,
}

/// The answer of the dedupe map for the id of an admitted copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    // docs/spec/collect.md#proven-ranges.
    /// No body of this id is stored or in an open epoch: the copy brings its body. The map says it where a range is
    /// proven.
    New,
    /// The body is stored or in an open epoch: the copy is only a sighting. `sig8` is the fingerprint of the
    /// signature that passed the full check; `None` for an id that a window loaded from the record, whose first copy
    /// gets the full check and sets it.
    Known { sig8: Option<[u8; 8]> },
    // docs/spec/data.md#events, "`ins` of a stored id".
    /// The map cannot tell; the fallback read on the `events` key decides. A live copy that finds the queue of that
    /// read full goes to the writer as `Unsure`, which writes its body: the version rule keeps the earliest `ins` at an
    /// equal level only, so the chain reads the key first and gives the rows of a stored id its first insert day.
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
    /// The Unix second up to which a time rule holds the entry (48 h after arrival or after a skipped copy, 1 h after a
    /// stray was found, the next pass of `expire` while its epoch is open); 0 when only a range that the map has taken
    /// holds it.
    until_s: u32,
    kind: u16,
    /// Only copies of a kind at `skip` brought the id: no body of it is stored or in an epoch.
    skipped: bool,
}

/// The id of a window in the map, from `open_window`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(u64);

#[derive(Default)]
pub struct Map {
    entries: Table,
    /// The ids that entered with each epoch that is not confirmed yet.
    open: HashMap<u64, Vec<EventId>>,
    ranges: Ranges,
}

impl Map {
    pub fn new() -> Map {
        Map::default()
    }

    /// What the map knows of an id with this `created_at` before its copy enters: `Known` when the body is stored or in an
    /// epoch; `New` when the map lacks the id and its second lies in a proven range, where the map holds the id of every
    /// stored body, also of one stored with no sighting; else `Unsure`: only the body store can tell.
    pub fn lookup(&self, id: &EventId, created_at: u64) -> Seen {
        match self.entries.get(id) {
            Some(e) if !e.skipped => Seen::Known { sig8: e.sig8 },
            _ if self.ranges.proven(created_at) => Seen::New,
            _ => Seen::Unsure,
        }
    }

    /// The fingerprint of the signature of `id` that passed the full check: the closure of `admit`.
    pub fn fingerprint(&self, id: &EventId) -> Option<[u8; 8]> {
        self.entries.get(id).filter(|e| !e.skipped)?.sig8
    }

    /// A copy that passed the signature check, in `epoch`. A known id gives `Known`, and an id that a window loaded
    /// takes the fingerprint of this copy, whose signature passed the full check. Any other id gives `New` and enters
    /// with `epoch`; so does a skipped id, whose kind is kept now. With `Hold::Arrival` the id holds for 48 h from the
    /// receive time of the copy (fill rule 1); with `Hold::Window` the copy adds no time: a new id stays while its
    /// epoch is open and then while a range that the map has taken covers it, and a known id keeps the hold it had. An
    /// id that `lookup` called `Unsure` comes here only after the fallback read found no body, or as a live copy when the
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
    /// NIP-77 session does not fetch it again; one of an ephemeral kind holds 1 h, as relays list it only for minutes
    /// and hundreds come a second. The signature is not checked (a skipped kind is counted before any
    /// check), but the id must be the SHA-256 of the content, kind included: else a relay could name the id of a kept
    /// event under a skipped kind and hide it from NIP-77 for 48 h. False, and nothing enters, when it is not. An id
    /// that the map knows stays known; its hold grows to 48 h from this copy.
    pub fn skip(&mut self, e: &Event, recv_ms: i64) -> bool {
        if e.computed_id() != e.id {
            return false;
        }
        let hold = match e.kind.class() {
            Some(KindClass::Ephemeral) => STRAY_S,
            _ => ARRIVAL_S,
        };
        let until_s = second(recv_ms).saturating_add(hold);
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

    /// Adds ids of the record, of a range that the map has taken. They have no fingerprint yet: the first copy of each
    /// gets the full check. A skipped id that the record holds (stored before its kind went to `skip`) is known from now
    /// on. Returns the entries that it added.
    fn hold(&mut self, ids: &[(u64, EventId, Kind)]) -> u64 {
        let before = self.entries.len();
        for &(created_at, id, kind) in ids {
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
        count(self.entries.len() - before)
    }

    /// The known ids with a `created_at` in `[from, to)`, in no order: one pass over the entries.
    fn known_in(&self, from: u64, to: u64) -> Vec<(u64, EventId, Kind)> {
        if from >= to {
            return Vec::new();
        }
        let known = |(id, e): &(EventId, Entry)| {
            let of = !e.skipped && from <= e.created_at && e.created_at < to;
            of.then_some((e.created_at, *id, Kind(e.kind)))
        };
        self.entries.iter().filter_map(known).collect()
    }

    /// What the proven live range holds of `[from, to)`: its first second, and the known ids of each second from there
    /// on, in one pass over the entries. `to` and nothing when it proves no part.
    pub fn live_seconds(&self, from: u64, to: u64) -> (u64, Vec<u32>) {
        let from = self.ranges.live_from(from, to);
        if from >= to {
            return (to, Vec::new());
        }
        // A window lies in one month.
        let mut seconds = vec![0_u32; usize::try_from(to - from).unwrap_or(0)];
        for (_, e) in self.entries.iter().filter(|(_, e)| !e.skipped) {
            let at = e.created_at.checked_sub(from);
            let at = at.and_then(|at| usize::try_from(at).ok());
            if let Some(n) = at.and_then(|at| seconds.get_mut(at)) {
                *n += 1;
            }
        }
        (from, seconds)
    }

    /// The scheduler closed the window: its ids leave at the next `expire`, unless another rule holds them.
    pub fn close_window(&mut self, w: WindowId) {
        self.ranges.close(w);
    }

    /// The set that a NIP-77 session of `relay` in the window compares, sorted by `created_at` then id: the ids that
    /// the relay gave this installation and that no `ok` session recorded as removed there before the window was loaded
    /// (`RelayIds::held`), or with provenance `off` every id of the window. `None` for a closed window, or a relay that
    /// had no history session in it when it was loaded.
    pub fn local_set(&self, w: WindowId, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        self.ranges.window(w)?.local_set(relay)
    }

    /// The ids that `local_set` leaves out as removed (`RelayIds::removed`), in the same order: one that the relay has
    /// now is a return. None of them with provenance `off`.
    pub fn removed(&self, w: WindowId, relay: RelayId) -> Option<Vec<(u64, EventId)>> {
        self.ranges.window(w)?.removed(relay)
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

    /// Removes every id that no fill rule holds at `now_ms`: its time rule ended, its epoch is acknowledged, and its
    /// `created_at` lies in no range that the map has taken, whose lower live end moves up first. A range holds only the
    /// ids of the record, so a skipped id leaves after its 48 h. One pass over the map: run it after a window closes and
    /// once a minute.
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
        self.ranges.expire(now_s.into());
        let ranges = &self.ranges;
        self.entries
            .retain(|e| e.until_s > now_s || (!e.skipped && ranges.takes(e.created_at)));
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
