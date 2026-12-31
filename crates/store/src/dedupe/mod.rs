//! The dedupe map (docs/spec/collect.md#dedupe-map): the ids that came last and whose body is stored or in an epoch, in
//! RAM, so that a copy of one of them is only a sighting. It answers "known", never "new": an id that it lacks may only
//! have left it, and the record decides then (`known`).
//!
//! The steps of one copy, in the admission stage of collect: `admit` takes the fingerprint of `lookup` as its
//! closure; a `Known` copy goes to `enter`; an `Unsure` one goes to the known read, or to the chain when it is live, then
//! to `stored` when its body is and to `enter` when it is not. A copy of a kind at level `skip` goes to `skip`: no body
//! of it is stored, so it is never known, but a NIP-77 session does not fetch it again while the map holds its id.

pub mod fallback;
pub mod known;
mod relay;
mod table;

use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Event, EventId, Kind};

use table::Table;

pub use relay::{FirstHeld, NewestIds, first_held, lost_ids, relay_ids, relay_set, stored_ids};

/// The answer of the dedupe map for the id of an admitted copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// No body of this id is stored or in an open epoch: the copy brings its body.
    New,
    /// The body is stored or in an open epoch: the copy is only a sighting. `sig8` is the fingerprint of the
    /// signature that passed the full check; `None` for an id that a read of the record gave, whose first copy gets the
    /// full check and sets it.
    Known { sig8: Option<[u8; 8]> },
    // docs/spec/data.md#events, "`ins` of a stored id".
    /// The map lacks the id: a read of the record decides. A live copy waits for none: it goes to the chain as `Unsure`,
    /// which asks the record before the epoch.
    Unsure,
}

/// An id whose body is stored or in an open epoch, with the two columns its sighting row needs. Only the map and the
/// reads of the record build one, so a `neg` sighting cannot cite an id without a verified body
/// (docs/spec/code.md#interfaces).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownId {
    id: EventId,
    created_at: u64,
    kind: Kind,
}

impl KnownId {
    #[cfg(feature = "testkit")]
    pub(crate) fn of(id: EventId, created_at: u64, kind: Kind) -> KnownId {
        KnownId {
            id,
            created_at,
            kind,
        }
    }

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
    kind: u16,
    /// Only copies of a kind at `skip` brought the id: no body of it is stored or in an epoch.
    skipped: bool,
}

impl Entry {
    fn of(e: &Event) -> Entry {
        Entry {
            created_at: e.created_at,
            sig8: None,
            kind: e.kind.0,
            skipped: false,
        }
    }
}

/// The bytes of one id: its key, its entry and its place in the index (`table`).
const ID_BYTES: u64 = 64;

/// One half of the map.
struct Half {
    ids: Table,
    /// The ids that its index has room for.
    room: usize,
    /// The highest tag of its ids (`Recent::enter`).
    tag: Option<u64>,
}

impl Half {
    fn sized(ids: usize) -> Half {
        Half {
            ids: Table::sized(ids),
            room: ids,
            tag: None,
        }
    }
}

/// The ids at which a half of a map of `bytes` is full.
fn full_of(bytes: u64) -> usize {
    usize::try_from(bytes / ID_BYTES / 2).unwrap_or(usize::MAX)
}

/// The dedupe map, in two halves. A new id enters the young half. When that is full, the old half goes whole and the
/// young one takes its place; a hit in the old half copies the id to the young one. So the ids that come again stay, and
/// nothing removes one id: the lock of the map is never held for longer than one id takes.
pub struct Recent {
    /// The ids at which a half is full.
    full: usize,
    young: Half,
    old: Half,
}

/// The half that left the map: its holder frees its memory, with no lock on the map.
#[must_use]
pub struct Gone {
    _table: Table,
}

/// The map of a test that asks nothing of its size.
#[cfg(any(test, feature = "testkit"))]
impl Default for Recent {
    fn default() -> Recent {
        Recent::new(1 << 20)
    }
}

impl Recent {
    /// A map of `bytes`.
    pub fn new(bytes: u64) -> Recent {
        let full = full_of(bytes);
        Recent {
            full,
            young: Half::sized(full),
            old: Half::sized(0),
        }
    }

    /// From now on the map is one of `bytes`: a smaller half is full at once, or sooner, and `turn` takes the other out.
    /// Nothing leaves before it, so a map that gets a little smaller with each new relay keeps the ids that come again. A
    /// larger half comes with the next `turn`: this one would build its index again, with the lock of the map held. A map
    /// with no id takes its new size here: that of a start, whose first read of the registry finds more relays.
    pub fn resize(&mut self, bytes: u64) {
        if self.len() == 0 {
            *self = Recent::new(bytes);
        }
        self.full = full_of(bytes);
    }

    fn get(&self, id: &EventId) -> Option<&Entry> {
        self.young.ids.get(id).or_else(|| self.old.ids.get(id))
    }

    /// The entry of `id` in the young half: the one that the map has, or `new`.
    fn take(&mut self, id: EventId, new: Entry) -> (bool, Option<&mut Entry>) {
        let held = self.get(&id).copied();
        let entry = self.young.ids.get_or_insert(id, held.unwrap_or(new));
        (held.is_some(), entry)
    }

    /// What the map knows of an id before its copy enters: `Known` when the body is stored or in an epoch, else `Unsure`.
    pub fn lookup(&self, id: &EventId) -> Seen {
        match self.get(id) {
            Some(e) if !e.skipped => Seen::Known { sig8: e.sig8 },
            _ => Seen::Unsure,
        }
    }

    /// The fingerprint of the signature of `id` that passed the full check: the closure of `admit`.
    pub fn fingerprint(&self, id: &EventId) -> Option<[u8; 8]> {
        self.get(id).filter(|e| !e.skipped)?.sig8
    }

    /// A copy that passed the signature check and goes to the chain now, with the tag of the epoch that will hold it. A
    /// known id gives `Known`, and one that a read of the record gave takes the fingerprint of this copy, whose
    /// signature passed the full check. Any other id gives `New` and enters; so does a skipped id, whose kind is kept
    /// now. An id that `lookup` called `Unsure` comes here only after the known read found no body, or as a live copy,
    /// for which the chain asks the record.
    ///
    /// `turn` keeps a half until each row of its tags is acknowledged.
    pub fn enter(&mut self, a: &Admitted, tag: u64) -> Seen {
        let new = Entry {
            sig8: Some(a.fingerprint()),
            ..Entry::of(a.event())
        };
        let (held, entry) = self.take(a.event().id, new);
        let Some(e) = entry else {
            return Seen::New;
        };
        if held && !e.skipped {
            let sig8 = *e.sig8.get_or_insert(a.fingerprint());
            return Seen::Known { sig8: Some(sig8) };
        }
        *e = new;
        self.young.tag = self.young.tag.max(Some(tag));
        Seen::New
    }

    /// A copy of a kind at level `skip`: its id enters as `skipped`, so a NIP-77 session does not fetch it again. The
    /// signature is not checked (a skipped kind is counted before any check), but the id must be the SHA-256 of the
    /// content, kind included: else a relay could name the id of a kept event under a skipped kind and hide it from
    /// NIP-77. False, and nothing enters, when it is not. An id that the map knows stays known.
    pub fn skip(&mut self, e: &Event) -> bool {
        if e.computed_id() != e.id {
            return false;
        }
        let new = Entry {
            skipped: true,
            ..Entry::of(e)
        };
        self.take(e.id, new);
        true
    }

    /// The NIP-77 need split: a need id that is skipped is present, so it gets no `neg` sighting (it is no `KnownId`)
    /// and waits for no body. Its `created_at`; `None`: the id is not skipped.
    pub fn skipped(&self, id: &EventId) -> Option<u64> {
        self.get(id).filter(|e| e.skipped).map(|e| e.created_at)
    }

    /// A copy whose body the known read found: a known copy. Its signature passed the full check, because the map had
    /// no fingerprint for it, or it matched the fingerprint of a signature that passed it: an actor read that
    /// fingerprint, and the id left the map before the copy reached the stage.
    pub fn stored(&mut self, a: &Admitted) -> Seen {
        let mut sig8 = a.fingerprint();
        if let (_, Some(e)) = self.take(a.event().id, Entry::of(a.event())) {
            e.skipped = false;
            sig8 = *e.sig8.get_or_insert(sig8);
        }
        Seen::Known { sig8: Some(sig8) }
    }

    /// The old half leaves the map when the young one is full and each row of its ids is acknowledged: `open` is the
    /// lowest tag with a row that is not. Until then the young half goes past its size. A copy of an id that left before
    /// its row is stored would find no row in the known read and bring the body again.
    pub fn turn(&mut self, open: Option<u64>) -> Option<Gone> {
        let held = open.is_some_and(|open| self.old.tag.is_some_and(|tag| open <= tag));
        if self.young.ids.len() < self.full.min(self.young.room) || held {
            return None;
        }
        let old = std::mem::replace(
            &mut self.old,
            std::mem::replace(&mut self.young, Half::sized(self.full)),
        );
        Some(Gone { _table: old.ids })
    }

    /// The ids that the map holds, one in both halves twice: the value of `bb_store_dedupe_entries`.
    #[expect(
        clippy::len_without_is_empty,
        reason = "only the gauge reads the size, as a count"
    )]
    pub fn len(&self) -> usize {
        self.young.ids.len() + self.old.ids.len()
    }

    /// The id as the cited id of a `neg` sighting, when its body is stored or in an epoch.
    pub fn known_id(&self, id: &EventId) -> Option<KnownId> {
        self.get(id).filter(|e| !e.skipped).map(|e| KnownId {
            id: *id,
            created_at: e.created_at,
            kind: Kind(e.kind),
        })
    }
}

#[cfg(test)]
mod tests {
    // Property: the `skipped` flag costs no byte; an entry is 24 B beside its 32 B key, 56 B in the table, the size
    // that docs/spec/collect.md#dedupe-map counts (64 B per entry with the index). Source of truth: that spec sum.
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
