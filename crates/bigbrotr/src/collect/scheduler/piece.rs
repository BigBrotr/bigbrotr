//! The ids without a body of the open piece of a NIP-77 session (docs/spec/collect.md#nip77, "Bodies"): which of them
//! the session asks next, and which its relay does not serve. In memory alone: a kill loses them, and the window that
//! they are of is then not covered, so the next session finds them again. No I/O and no clock: the stage says what it
//! knows of each id (`Knows`) and gives the ids to the actor.
//!
//! No session waits for another one. An id that another session asks now goes behind the others, and is asked at the end
//! if its body did not come. An id that the relay did not serve is asked `ATTEMPTS` times in all, also when its body came
//! from another relay meanwhile: only the answers of the relay say whether it serves what it lists.

use std::collections::{HashSet, VecDeque};

use bigbrotr_core::{EventId, Window};

use super::unserved;

/// An id that a relay did not serve so often is unserved.
pub(crate) const ATTEMPTS: u8 = 3;
/// The ids of one request.
pub(crate) const REQUEST: usize = bigbrotr_net::walk::PAGE_START;

/// What the stage knows of an id that waits for its body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Knows {
    /// Its body is stored or in an open epoch.
    Body,
    /// It is of a kind at `skip`, of this `created_at`: no body is stored.
    Skipped(u64),
    /// Another session asks it now.
    Flies,
    Nothing,
}

/// The open piece of a session: every id of it that has no body yet.
#[derive(Debug)]
pub(crate) struct Piece {
    pub(crate) window: Window,
    /// When the stage took it, Unix milliseconds.
    pub(crate) since_ms: i64,
    /// The size of the relay's set in it.
    remote: u64,
    /// The ids to ask, each with the answers that did not have it.
    left: VecDeque<(EventId, u8)>,
    /// Those that another session asked when their turn came: they go after `left`.
    last: VecDeque<(EventId, u8)>,
    /// Those of the request in flight.
    given: Vec<(EventId, u8)>,
    unserved: Vec<EventId>,
    /// The `created_at` of its oldest id that was here before the relay was asked for it (`actor::Next::Done`).
    oldest: Option<u64>,
}

/// What came of a request (`Piece::came`).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Came {
    pub(crate) served: usize,
    /// The ids that the relay did not serve at their last attempt.
    pub(crate) unserved: Vec<EventId>,
}

impl Piece {
    pub(crate) fn new(window: Window, remote: u64, ids: Vec<EventId>, since_ms: i64) -> Piece {
        Piece {
            window,
            since_ms,
            remote,
            left: ids.into_iter().map(|id| (id, 0)).collect(),
            last: VecDeque::new(),
            given: Vec::new(),
            unserved: Vec::new(),
            oldest: None,
        }
    }

    /// An id of `created_at` was here. A relay can name one outside the piece of its `created_at`: that one says nothing.
    pub(crate) fn here(&mut self, created_at: u64) {
        if self.window.contains(created_at) {
            self.oldest = self.oldest.into_iter().chain([created_at]).min();
        }
    }

    pub(crate) fn oldest(&self) -> Option<u64> {
        self.oldest
    }

    /// The ids that wait for their body.
    pub(crate) fn len(&self) -> usize {
        self.left.len() + self.last.len() + self.given.len()
    }

    /// What came of the request in flight: the ids `missed` had their attempt, those of `unsent` none.
    pub(crate) fn came(&mut self, missed: &[EventId], unsent: &[EventId]) -> Came {
        let (missed, unsent): (HashSet<_>, HashSet<_>) =
            (missed.iter().collect(), unsent.iter().collect());
        let mut came = Came::default();
        // From the last one, so that those of `unsent` keep their order at the head.
        for (id, attempts) in std::mem::take(&mut self.given).into_iter().rev() {
            if unsent.contains(&id) {
                self.left.push_front((id, attempts));
            } else if !missed.contains(&id) {
                came.served += 1;
            } else if attempts + 1 < ATTEMPTS {
                self.left.push_back((id, attempts + 1));
            } else {
                came.unserved.push(id);
            }
        }
        self.unserved.extend(&came.unserved);
        came
    }

    /// The ids of the next request, at most `REQUEST`; none when every id has its body or its last attempt. `known` gets
    /// each id whose body came another way before the relay was asked for it.
    pub(crate) fn next(
        &mut self,
        knows: impl Fn(&EventId) -> Knows,
        mut known: impl FnMut(EventId),
    ) -> Vec<EventId> {
        let mut here = Vec::new();
        let mut free = |(id, attempts): (EventId, u8)| match knows(&id) {
            Knows::Skipped(created_at) => {
                here.push(created_at);
                None
            }
            Knows::Body if attempts == 0 => {
                known(id);
                None
            }
            knows => Some(knows == Knows::Flies),
        };
        while self.given.len() < REQUEST
            && let Some(id) = self.left.pop_front()
        {
            match free(id) {
                Some(true) => self.last.push_back(id),
                Some(false) => self.given.push(id),
                None => {}
            }
        }
        if self.given.is_empty() {
            while self.given.len() < REQUEST
                && let Some(id) = self.last.pop_front()
            {
                if free(id).is_some() {
                    self.given.push(id);
                }
            }
        }
        here.into_iter().for_each(|at| self.here(at));
        self.given.iter().map(|(id, _)| *id).collect()
    }

    /// The request that `next` gave does not go out.
    pub(crate) fn back(&mut self) {
        for id in self.given.drain(..).rev() {
            self.left.push_front(id);
        }
    }

    /// The ids of the request in flight.
    pub(crate) fn given(&self) -> impl Iterator<Item = &EventId> {
        self.given.iter().map(|(id, _)| id)
    }

    /// The relay did not serve more of its ids than the rule allows (`unserved::too_many`): it is compared once more.
    pub(crate) fn suspect(&self) -> bool {
        let unserved = u64::try_from(self.unserved.len()).unwrap_or(u64::MAX);
        unserved::too_many(unserved, self.remote)
    }

    /// The relay lists `ids` in the piece now: one that it lists no more says nothing. `ids` keeps those that the piece
    /// does not count unserved.
    pub(crate) fn listed_again(&mut self, ids: &mut Vec<EventId>) {
        let listed: HashSet<EventId> = ids.iter().copied().collect();
        self.unserved.retain(|id| listed.contains(id));
        let unserved: HashSet<EventId> = self.unserved.iter().copied().collect();
        ids.retain(|id| !unserved.contains(id));
    }

    /// `ids` wait for their body too.
    pub(crate) fn add(&mut self, ids: Vec<EventId>) {
        self.left.extend(ids.into_iter().map(|id| (id, 0)));
    }

    /// The ids that the relay did not serve, once every id has its body or its last attempt.
    pub(crate) fn unserved(self) -> Vec<EventId> {
        self.unserved
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::{HashMap, HashSet};

    use bigbrotr_core::{EventId, Window};

    use super::{ATTEMPTS, Knows, Piece, REQUEST};

    fn id(n: usize) -> EventId {
        let mut b = [0; 32];
        b[..8].copy_from_slice(&u64::try_from(n).unwrap().to_be_bytes());
        EventId(b)
    }

    fn piece(n: usize) -> Piece {
        let w = Window {
            t_from: 0,
            t_to: 100,
        };
        Piece::new(w, u64::try_from(n).unwrap(), (0..n).map(id).collect(), 0)
    }

    // Property: every id of a piece is asked, each request has 1 to 500 of them and names none twice, an id that the
    // relay serves is asked once, one that it does not serve three times, and one whose request was refused as often as
    // before; the ids left never grow in number, and fall at each answer. Source of truth: docs/spec/collect.md#nip77,
    // "Bodies"; the counts that this test keeps.
    #[test]
    fn each_id_is_asked_until_it_came() {
        for n in [0, 1, REQUEST, REQUEST + 1, 1_730] {
            let mut p = piece(n);
            // Every 7th is never served; every 3rd request is refused.
            let mut asked: HashMap<EventId, u8> = HashMap::new();
            let (mut unserved, mut left, mut round) = (HashSet::new(), n, 0);
            loop {
                let ids = p.next(|_| Knows::Nothing, |_| panic!("no body came"));
                if ids.is_empty() {
                    break;
                }
                assert!(ids.len() <= REQUEST);
                assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
                round += 1;
                if round % 3 == 0 {
                    assert_eq!(p.came(&[], &ids).served, 0);
                    assert_eq!(p.len(), left);
                    continue;
                }
                for id in &ids {
                    *asked.entry(*id).or_default() += 1;
                }
                let missed: Vec<EventId> = (0..n)
                    .step_by(7)
                    .map(id)
                    .filter(|i| ids.contains(i))
                    .collect();
                let came = p.came(&missed, &[]);
                assert_eq!(came.served, ids.len() - missed.len());
                unserved.extend(came.unserved);
                assert!(p.len() < left || came.served == 0);
                left = p.len();
            }
            for i in 0..n {
                let want = if i % 7 == 0 { ATTEMPTS } else { 1 };
                assert_eq!(asked[&id(i)], want, "{i} of {n}");
            }
            let want: HashSet<EventId> = (0..n).step_by(7).map(id).collect();
            assert_eq!(unserved, want);
            assert_eq!(p.unserved().into_iter().collect::<HashSet<_>>(), want);
        }
    }

    // Property: an id that another session asks goes after the others, and is asked at the end whatever that session
    // does; one whose body came is known and asked no more, but for one that the relay did not serve before, which has
    // its three attempts; one of a skipped kind leaves. Source of truth: docs/spec/collect.md#nip77, "Bodies".
    #[test]
    fn another_session_asks_it_first() {
        let mut p = piece(6);
        let mut known = Vec::new();
        let first = p.next(
            |i| match i {
                i if *i == id(0) => Knows::Flies,
                i if *i == id(1) => Knows::Body,
                i if *i == id(2) => Knows::Skipped(7),
                _ => Knows::Nothing,
            },
            |i| known.push(i),
        );
        assert_eq!((first, known), (vec![id(3), id(4), id(5)], vec![id(1)]));
        // The relay does not serve 3; another relay does.
        p.came(&[id(3)], &[]);
        let here = |i: &EventId| match i {
            i if *i == id(3) => Knows::Body,
            i if *i == id(0) => Knows::Flies,
            _ => Knows::Nothing,
        };
        let nobody = |_| panic!("no body came first");
        assert_eq!(p.next(here, nobody), [id(3)]);
        p.came(&[id(3)], &[]);
        assert_eq!(p.next(here, nobody), [id(3)]);
        assert_eq!(p.came(&[id(3)], &[]).unserved, [id(3)]);
        // The other session still asks 0.
        assert_eq!(p.next(here, nobody), [id(0)]);
        assert_eq!(p.came(&[], &[]).served, 1);
        assert_eq!(p.len(), 0);
        assert!(p.next(here, nobody).is_empty());
    }

    // Property: a request that did not go out leaves the piece as it was. A piece with too many unserved ids is suspect;
    // a new list takes those out that the relay lists no more, and gives the ids that the piece does not count. Source
    // of truth: docs/spec/collect.md#nip77, "Unserved ids"; 10 of 300 ids by hand.
    #[test]
    fn listed_again() {
        let mut p = piece(300);
        let ids = p.next(|_| Knows::Nothing, |_| {});
        p.back();
        assert_eq!(p.next(|_| Knows::Nothing, |_| {}), ids);
        let missed: Vec<EventId> = (0..10).map(id).collect();
        for _ in 0..ATTEMPTS {
            assert!(!p.suspect());
            p.came(&missed, &[]);
            p.next(|_| Knows::Nothing, |_| {});
        }
        assert!(p.suspect());
        let mut again: Vec<EventId> = (4..301).map(id).collect();
        p.listed_again(&mut again);
        assert_eq!(again, (10..301).map(id).collect::<Vec<_>>());
        assert!(!p.suspect());
        assert_eq!(p.unserved().len(), 6);
    }
}
