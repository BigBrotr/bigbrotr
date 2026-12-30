//! The ids that a relay listed by NIP-77 and did not serve (docs/spec/collect.md#nip77, "Unserved ids"): what they make
//! of the end of a session. No I/O and no clock.
//!
//! An id that no relay serves says nothing against one of them when relays of two hosts listed it: an event that expired,
//! was deleted or is ephemeral. So an id that another host listed and did not serve when asked counts for nobody, while
//! its body is not here; the row of the session has the full number all the same (`Excuses`).

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

use bigbrotr_core::EventId;

/// The ids of `unserved` in the final row.
pub(crate) const UNSERVED_KEPT: usize = 100;
/// The unserved ids that a session keeps; one above it counts, with no excuse.
const KEPT: usize = 100_000;
/// At least so many ids are too many (`too_many`).
const LEAST: u64 = 10;
/// The ids of each half of `Excuses`: about 24 B each.
const EXCUSES: usize = 200_000;

/// The rule for `unserved` ids of a set of `remote`: over 1%, and at least 10, the shape of the rule for invalid
/// signatures (docs/spec/collect.md#nip77, #verification).
pub(crate) fn too_many(unserved: u64, remote: u64) -> bool {
    unserved >= LEAST && u128::from(unserved) * 100 > u128::from(remote)
}

/// The unserved ids of one NIP-77 session, with those of the sessions whose piece it went on with.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    /// The size of the relay's set in its pieces, each id once.
    remote: u64,
    /// The need ids with a body that the relay did not serve to its samples.
    known: Vec<EventId>,
    /// How many of all need ids with a body that makes, by the share of those that it was asked.
    estimate: u64,
    /// The ids of its finished pieces that the relay did not serve, in that order.
    unserved: Vec<EventId>,
    /// Those above `KEPT`.
    over: u64,
}

/// What the unserved ids of a session say at its end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) remote_ids: u64,
    /// Every id that the relay listed and did not serve.
    pub(crate) missing: u64,
    /// The first `UNSERVED_KEPT` of them, those with a body first.
    pub(crate) unserved: Vec<EventId>,
    /// The ones that count against the relay are too many.
    pub(crate) too_many: bool,
}

impl Tally {
    /// The set of the relay in a piece holds `n` ids that no other piece counted.
    pub(crate) fn remote(&mut self, n: u64) {
        self.remote = self.remote.saturating_add(n);
    }

    /// `n` ids of the last piece are named again by the next one.
    pub(crate) fn again(&mut self, n: u64) {
        self.remote = self.remote.saturating_sub(n);
    }

    /// The unserved ids of a finished piece.
    pub(crate) fn unserved(&mut self, ids: Vec<EventId>) {
        let room = KEPT.saturating_sub(self.unserved.len());
        self.over = self
            .over
            .saturating_add(count(ids.len().saturating_sub(room)));
        self.unserved.extend(ids.into_iter().take(room));
    }

    /// The ids that it keeps.
    pub(crate) fn len(&self) -> usize {
        self.unserved.len()
    }

    /// The samples of the session asked `asked` of its `known` need ids with a body, and the relay did not serve
    /// `failed`. Returns whether they alone are too many: each has a body, so another relay serves it.
    pub(crate) fn known(&mut self, known: u64, asked: u64, failed: Vec<EventId>) -> bool {
        let share = u128::from(known) * u128::from(count(failed.len())) / u128::from(asked.max(1));
        self.estimate = u64::try_from(share).unwrap_or(u64::MAX);
        self.known = failed;
        too_many(self.estimate, self.remote)
    }

    /// Takes out of `named`, ids that the relay listed, those that it did not serve.
    pub(crate) fn served(&self, named: &mut Vec<(u64, EventId)>) {
        if named.is_empty() {
            return;
        }
        let unserved: HashSet<&EventId> = self.known.iter().chain(&self.unserved).collect();
        named.retain(|(_, id)| !unserved.contains(id));
    }

    /// The end of the session. `excused`: the id counts for nobody.
    pub(crate) fn end(self, excused: impl Fn(&EventId) -> bool) -> End {
        let mut seen: HashSet<EventId> = self.known.iter().copied().collect();
        let mut unserved = self.known;
        let known = unserved.len();
        // A relay can name an id in two pieces.
        unserved.extend(self.unserved.into_iter().filter(|id| seen.insert(*id)));
        let counts = unserved[known..].iter().filter(|id| !excused(id)).count();
        let against = count(counts)
            .saturating_add(self.over)
            .saturating_add(self.estimate);
        let missing = count(unserved.len()).saturating_add(self.over);
        unserved.truncate(UNSERVED_KEPT);
        End {
            remote_ids: self.remote,
            missing,
            unserved,
            too_many: too_many(against, self.remote),
        }
    }
}

/// Which hosts listed an id and did not serve it. In RAM, the last `EXCUSES` ids at least: after a restart an id has no
/// excuse until a second host fails it again.
#[derive(Debug, Default)]
pub(crate) struct Excuses {
    /// Of this process, so no relay can choose an id that excuses another one.
    key: RandomState,
    halves: [HashMap<u64, Failed>; 2],
}

/// The first host that did not serve an id, as its hash, and whether another one did not either.
#[derive(Clone, Copy, Debug)]
struct Failed {
    host: u64,
    another: bool,
}

impl Excuses {
    /// A relay of `host` listed `id` and did not serve it when it was asked.
    pub(crate) fn failed(&mut self, host: &str, id: &EventId) {
        self.add(host, id, EXCUSES);
    }

    fn add(&mut self, host: &str, id: &EventId, most: usize) {
        let (id, host) = (self.key.hash_one(id), self.key.hash_one(host));
        let failed = match self.of(id) {
            Some(f) => Failed {
                another: f.another || f.host != host,
                ..f
            },
            None => Failed {
                host,
                another: false,
            },
        };
        if self.halves[0].len() >= most && !self.halves[0].contains_key(&id) {
            self.halves.swap(0, 1);
            self.halves[0].clear();
        }
        self.halves[0].insert(id, failed);
    }

    fn of(&self, id: u64) -> Option<Failed> {
        self.halves.iter().find_map(|half| half.get(&id)).copied()
    }

    /// A relay of another host than `host` listed `id` and did not serve it.
    pub(crate) fn elsewhere(&self, host: &str, id: &EventId) -> bool {
        self.of(self.key.hash_one(id))
            .is_some_and(|f| f.another || f.host != self.key.hash_one(host))
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::EventId;

    use super::{End, Excuses, KEPT, Tally, UNSERVED_KEPT, too_many};

    fn id(n: usize) -> EventId {
        let mut b = [0; 32];
        b[..8].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    fn ids(of: std::ops::Range<usize>) -> Vec<EventId> {
        of.map(id).collect()
    }

    // Property: unserved ids are too many above 1% of the set of the relay, from 10 on. Source of truth:
    // docs/spec/collect.md#nip77, "Unserved ids"; the boundaries by hand.
    #[test]
    fn too_many_case_table() {
        for (unserved, remote, want) in [
            (0, 0, false),
            (9, 9, false),
            (10, 10, true),
            (10, 999, true),
            (10, 1_000, false),
            (11, 1_000, true),
            (100, 10_000, false),
            (101, 10_000, true),
        ] {
            assert_eq!(too_many(unserved, remote), want, "{unserved} of {remote}");
        }
    }

    // Property: of the ids that a relay listed, those that it did not serve go, whether its samples or its pieces asked them,
    // also those that the row has no room for. Source of truth: the numbers by hand.
    #[test]
    fn served_case_table() {
        let mut t = Tally::default();
        t.known(20, 20, ids(0..2));
        t.unserved(ids(10..10 + 2 * UNSERVED_KEPT));
        let named =
            |of: Vec<EventId>| -> Vec<(u64, EventId)> { of.into_iter().map(|i| (7, i)).collect() };
        let mut back = named(ids(0..300));
        t.served(&mut back);
        let mut want = ids(2..10);
        want.extend(ids(10 + 2 * UNSERVED_KEPT..300));
        assert_eq!(back, named(want));
    }

    // Property: the row has every unserved id once, with those of the samples first and 100 at most by name; an excused
    // one counts in the row and not against the relay; the samples count by their share of all need ids with a body.
    // Source of truth: docs/spec/collect.md#nip77, "Unserved ids"; the numbers by hand.
    #[test]
    fn end_case_table() {
        let tally = || {
            let mut t = Tally::default();
            t.remote(600);
            t.remote(400);
            t
        };
        assert_eq!(
            tally().end(|_| false),
            End {
                remote_ids: 1_000,
                ..End::default()
            }
        );
        // 11 of 1,000, with one named in two pieces.
        let mut t = tally();
        t.unserved(ids(0..8));
        t.unserved(ids(7..11));
        let end = t.end(|_| false);
        assert_eq!((end.missing, end.unserved), (11, ids(0..11)));
        assert!(end.too_many);
        let mut t = tally();
        t.unserved(ids(0..150));
        let end = t.end(|i| *i >= id(10));
        assert_eq!((end.missing, end.unserved.len()), (150, UNSERVED_KEPT));
        assert!(!end.too_many);
        // The samples: 1 of 20 asked of 200 is 10 of 200; 1 of 18 is 11.
        let mut t = tally();
        assert!(!t.known(200, 20, ids(0..1)));
        assert!(t.known(200, 18, ids(0..1)));
        t.unserved(ids(0..2));
        let end = t.end(|_| true);
        assert_eq!((end.missing, end.unserved), (2, ids(0..2)));
        assert!(end.too_many);
        // More than it keeps: they count, with no excuse.
        let mut t = tally();
        t.unserved(ids(0..KEPT + 11));
        assert_eq!(t.len(), KEPT);
        let end = t.end(|_| true);
        assert_eq!(end.missing, u64::try_from(KEPT + 11).unwrap_or(0));
        assert!(end.too_many);
    }

    // Property: an id is excused for a host once a relay of another host did not serve it either, in both orders; two
    // relays of one host are one witness; the map forgets the oldest ids alone. Source of truth:
    // docs/spec/collect.md#nip77, "Unserved ids".
    #[test]
    fn excuses() {
        let mut e = Excuses::default();
        assert!(!e.elsewhere("a", &id(1)));
        e.failed("a", &id(1));
        e.failed("a", &id(1));
        assert!(!e.elsewhere("a", &id(1)) && e.elsewhere("b", &id(1)));
        assert!(!e.elsewhere("b", &id(2)));
        e.failed("b", &id(1));
        assert!(e.elsewhere("a", &id(1)) && e.elsewhere("b", &id(1)) && e.elsewhere("c", &id(1)));

        for n in 10..20 {
            e.add("a", &id(n), 5);
        }
        // Of 11 ids the last 5 at least.
        assert!((15..20).all(|n| e.elsewhere("b", &id(n))));
        assert!(!e.elsewhere("b", &id(1)));
    }
}
