//! The deletion requests that wait for a session to ask their targets (docs/spec/collect.md#spot-checks, "Deleted
//! targets"): a sample of what each relay gave since the last session that asked, so that a check costs what its relay
//! gave and not what the record holds of the day.

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};

use bigbrotr_core::{EventId, RelayId};
use bigbrotr_store::coverage::{Given, GivenBefore, is_old, place};

use super::scheduler::samples::SAMPLE;

/// The new requests of a relay that wait for a session, at most (start value): some name nothing that the relay held, and
/// some are repeats, so more than the targets of a check.
pub(super) const NEW: usize = SAMPLE + SAMPLE / 2;
/// Its old ones (`is_old`), at most (start value).
const OLD: usize = SAMPLE / 2;

/// The place of a request in its sample. True goes last: a request of now that names no event whose body is stored, so a
/// relay that sends thousands of them leaves the others their room.
type Place = (bool, u64);

/// The deletion requests of every relay whose targets no session asked.
pub(super) struct Requests {
    /// The key of the order in which every sample takes its requests.
    seed: u64,
    /// Of each relay a sample of those that are old (`is_old`) and one of the others: a walk down the past gives thousands
    /// of old ones that name nothing, and they take no place of the others.
    relays: HashMap<(RelayId, bool), Waiting>,
    /// Up to which arrival a session asked the targets of each relay, Unix milliseconds.
    asked: HashMap<RelayId, i64>,
    /// The same for a relay that has no such time; `None` until the record was read for what came before this process.
    oldest: Option<i64>,
}

impl Default for Requests {
    fn default() -> Requests {
        Requests {
            seed: RandomState::new().hash_one("requests"),
            relays: HashMap::new(),
            asked: HashMap::new(),
            oldest: None,
        }
    }
}

impl Requests {
    pub(super) fn seed(&self) -> u64 {
        self.seed
    }

    /// `relay` gave the request `given`, for the first time or again. `names_none`: no event that it names is stored, as far as
    /// the RAM says. An old one takes no other place for that: what it names comes after it in a walk down the past.
    pub(super) fn gave(&mut self, relay: RelayId, given: Given, names_none: bool) {
        let place = place(self.seed, &given.id);
        let old = is_old(given.created_at, given.at_ms);
        self.offer((relay, old), (names_none && !old, place), given);
    }

    fn offer(&mut self, of: (RelayId, bool), place: Place, given: Given) {
        let most = if of.1 { OLD } else { NEW };
        self.relays.entry(of).or_default().offer(most, place, given);
    }

    /// What the record, read at `read_ms` with at most `most` requests of each sample, says of the time before this
    /// process: nothing of a request that came before `oldest_ms`.
    pub(super) fn before(
        &mut self,
        before: GivenBefore,
        most: usize,
        (oldest_ms, read_ms): (i64, i64),
    ) {
        self.oldest = Some(oldest_ms);
        self.asked = before.asked;
        for (of, requests) in before.requests {
            let last = requests.last().filter(|_| requests.len() >= most);
            // The read left out every one with a higher place, and says not when the last of them came.
            let cut = last.map(|given| (false, place(self.seed, &given.id)));
            for given in requests {
                self.offer(of, (false, place(self.seed, &given.id)), given);
            }
            if let Some(place) = cut {
                self.relays.entry(of).or_default().cut(place, read_ms);
            }
        }
    }

    /// The requests that a session of `relay` asks the targets of, which came up to `to_ms`, and the time that they came
    /// after; `None`: what came before this process is not known.
    pub(super) fn due(&self, relay: RelayId, to_ms: i64) -> Option<(i64, Vec<(u64, EventId)>)> {
        let oldest = self.oldest?;
        let from = self.asked.get(&relay).copied().unwrap_or(oldest);
        let samples = [false, true].map(|old| self.relays.get(&(relay, old)));
        let due = samples.into_iter().flatten();
        Some((from, due.flat_map(|w| w.due((from, to_ms))).collect()))
    }

    /// A session asked the targets of `relay` up to `to_ms`, or there are none.
    pub(super) fn asked(&mut self, relay: RelayId, to_ms: i64) {
        let to = self.asked.entry(relay).or_insert(to_ms);
        *to = to_ms.max(*to);
        for old in [false, true] {
            if let Some(waiting) = self.relays.get_mut(&(relay, old)) {
                waiting.held.retain(|_, given| given.at_ms > *to);
                waiting.cuts.retain(|(at_ms, _)| at_ms > to);
                if waiting.held.is_empty() && waiting.cuts.is_empty() {
                    self.relays.remove(&(relay, old));
                }
            }
        }
    }
}

/// One sample of a relay: the requests with the lowest places. A place comes from the id alone, so a repeat takes no
/// second one, and the lowest places of any span of time are an even sample of it too.
#[derive(Default)]
struct Waiting {
    held: BTreeMap<Place, Given>,
    /// The requests that found no room, as their arrival and their place: only those that no later one with a lower place
    /// makes useless, so some few.
    cuts: Vec<(i64, Place)>,
}

impl Waiting {
    fn offer(&mut self, most: usize, place: Place, given: Given) {
        let held = self.held.entry(place).or_insert(given);
        held.at_ms = held.at_ms.min(given.at_ms);
        if self.held.len() > most
            && let Some((place, given)) = self.held.pop_last()
        {
            self.cut(place, given.at_ms);
        }
    }

    fn cut(&mut self, place: Place, at_ms: i64) {
        if self.cuts.iter().all(|c| c.0 < at_ms || c.1 > place) {
            self.cuts.retain(|c| c.0 > at_ms || c.1 < place);
            self.cuts.push((at_ms, place));
        }
    }

    /// Those that came in `(from, to]`. A request that came after one that found no room can have a higher place than that
    /// one had: it had the better chance, so it is not in the answer.
    fn due(&self, (from, to): (i64, i64)) -> Vec<(u64, EventId)> {
        let cuts = self.cuts.iter().filter(|(at_ms, _)| *at_ms > from);
        let cut = cuts.map(|(_, place)| *place).min();
        let even = self
            .held
            .iter()
            .filter(|(place, _)| cut.is_none_or(|cut| **place < cut));
        even.filter(|(_, given)| from < given.at_ms && given.at_ms <= to)
            .map(|(_, given)| (given.created_at, given.id))
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    const A: RelayId = RelayId(1);
    const B: RelayId = RelayId(2);
    const MINUTE: i64 = 60_000;

    const DAY: i64 = 1_440 * MINUTE;

    /// The request `n`, which came at `at_ms`; its `created_at` is `n` too, so it is no old one up to the second day.
    fn given(n: u32, at_ms: i64) -> Given {
        let mut id = [7; 32];
        id[..4].copy_from_slice(&n.to_be_bytes());
        Given {
            created_at: u64::from(n),
            id: EventId(id),
            at_ms,
        }
    }

    /// The samples of a process under `seed` that read an empty record at 0.
    fn requests(seed: u64) -> Requests {
        let mut r = Requests {
            seed,
            ..Requests::default()
        };
        r.before(GivenBefore::default(), 81, (0, 0));
        r
    }

    /// The numbers of the requests that a session asks up to `to_ms`, and the time after which they came.
    fn due(r: &Requests, relay: RelayId, to_ms: i64) -> (i64, BTreeSet<u32>) {
        let (from, due) = r.due(relay, to_ms).unwrap();
        let numbers = due.iter().map(|(n, _)| u32::try_from(*n).unwrap());
        (from, numbers.collect())
    }

    // Property: a request waits for the first session that asks up to its arrival or later, and for no other: the session
    // after it asks the later ones alone; those of another relay are not touched; a repeat before that session is no second
    // request and keeps its first time. A session that ends without asking leaves them. Source of truth: the times, by hand
    // from docs/spec/collect.md#spot-checks ("Deleted targets").
    #[test]
    fn a_request_waits_for_one_session() {
        let mut r = requests(1);
        for (n, at) in [(1, 10), (2, 20), (3, 30), (1, 29)] {
            r.gave(A, given(n, at * MINUTE), false);
        }
        r.gave(B, given(1, 15 * MINUTE), false);
        assert_eq!(due(&r, A, 9 * MINUTE), (0, BTreeSet::new()));
        let first = (0, BTreeSet::from([1, 2]));
        assert_eq!(due(&r, A, 20 * MINUTE), first);
        assert_eq!(due(&r, A, 20 * MINUTE), first, "nobody asked them");
        r.asked(A, 20 * MINUTE);
        let second = (20 * MINUTE, BTreeSet::from([3]));
        assert_eq!(due(&r, A, 30 * MINUTE), second);
        r.asked(A, 10 * MINUTE);
        assert_eq!(due(&r, A, 30 * MINUTE), second, "no step back");
        r.asked(A, 30 * MINUTE);
        assert_eq!(due(&r, A, i64::MAX), (30 * MINUTE, BTreeSet::new()));
        assert_eq!(due(&r, B, i64::MAX), (0, BTreeSet::from([1])));
        assert_eq!(due(&r, RelayId(3), i64::MAX), (0, BTreeSet::new()));
        assert_eq!(r.relays.len(), 1, "a relay with none waiting has no entry");
    }

    // Property: of more requests than there is room for, each has the same chance to be asked, whatever its time: the
    // first and the last ones of the span, those of a slow hour after a burst, and one that came five times. A relay with
    // 100,000 of them takes no more room than one with 31. Source of truth: the counts of 2,000 orders against the even
    // share, within 5 standard deviations of a binomial count.
    #[test]
    fn every_request_has_the_same_chance() {
        let (mut first, mut last, mut repeated, mut asked) = (0_u32, 0_u32, 0_u32, 0_u32);
        let orders = 2_000;
        for seed in 0..orders {
            let mut r = requests(seed);
            // 160 in the first minute, then 40 over an hour: the first session asks up to the middle of the hour.
            for n in 0..160 {
                r.gave(A, given(n, MINUTE), false);
            }
            for n in 160..200 {
                r.gave(A, given(n, MINUTE + i64::from(n - 159) * 90_000), false);
            }
            for _ in 0..5 {
                r.gave(A, given(80, 2 * MINUTE), false);
            }
            let (_, got) = due(&r, A, i64::MAX);
            assert_eq!(got.len(), NEW);
            asked += u32::try_from(got.len()).unwrap();
            first += u32::from(got.contains(&0));
            last += u32::from(got.contains(&199));
            repeated += u32::from(got.contains(&80));
        }
        assert_eq!(asked, 200 * 300);
        // 2,000 orders, a chance of 30 in 200 each: 300, with a standard deviation of 16.
        for (what, n) in [("first", first), ("last", last), ("repeated", repeated)] {
            assert!(n.abs_diff(300) < 80, "{what}: {n}");
        }

        let mut r = requests(9);
        for n in 0..100_000 {
            r.gave(A, given(n, i64::from(n)), false);
        }
        let waiting = &r.relays[&(A, false)];
        assert_eq!(waiting.held.len(), NEW);
        assert!(waiting.cuts.len() < 40, "{}", waiting.cuts.len());
    }

    // Property: the requests of one span have the same chance also when a part of them came before the room was free. A burst
    // of 4,000 waits when 400 more come; a session asks the burst, and then 400 more of the same span come: those have no
    // better chance than the ones before them, though there is room for them now. The span after it is whole again.
    // Source of truth: the lowest places of each span, by a sort of all of them.
    #[test]
    fn a_burst_gives_the_next_ones_no_better_chance() {
        let mut r = requests(5);
        for n in 0..4_000 {
            r.gave(A, given(n, 3 * MINUTE), false);
        }
        for n in 5_000..5_400 {
            r.gave(A, given(n, 6 * MINUTE), false);
        }
        let mut burst: Vec<u32> = (0..4_000).collect();
        burst.sort_by_key(|n| place(5, &given(*n, 0).id));
        let (_, got) = due(&r, A, 5 * MINUTE);
        assert!(got.len() > NEW / 2, "{}", got.len());
        assert_eq!(got, burst[..got.len()].iter().copied().collect());
        r.asked(A, 5 * MINUTE);
        for n in 5_400..5_800 {
            r.gave(A, given(n, 7 * MINUTE), false);
        }
        let (_, got) = due(&r, A, 8 * MINUTE);
        assert!(!got.is_empty());
        let mut span: Vec<u32> = (5_000..5_800).collect();
        span.sort_by_key(|n| place(5, &given(*n, 0).id));
        assert_eq!(got, span[..got.len()].iter().copied().collect());
        r.asked(A, 8 * MINUTE);
        for n in 6_000..6_010 {
            r.gave(A, given(n, 9 * MINUTE), false);
        }
        assert_eq!(due(&r, A, i64::MAX).1, (6_000..6_010).collect());
    }

    // Property: what a walk down the past brings takes no place of the requests of now. 10,000 old ones came with 30 of now:
    // a session asks the 30 and the 10 old ones with the lowest places. One of 48 h to the second is of now, one of a
    // second more is old. Once asked, none waits. Source of truth: the lists, by hand, and a sort of the places.
    #[test]
    fn old_requests_take_no_place_of_new_ones() {
        let mut r = requests(4);
        let now = 100 * DAY;
        let of_now = |n: u32| Given {
            created_at: u64::try_from(now / 1_000).unwrap() - 2 * 86_400 + u64::from(n),
            ..given(n, now)
        };
        for n in 1_000..11_000 {
            r.gave(A, given(n, now), false);
        }
        for n in 0..30 {
            r.gave(A, of_now(n), false);
        }
        let second_more = of_now(0).created_at - 1;
        assert!(is_old(second_more, now) && !is_old(second_more + 1, now));
        let mut old: Vec<u32> = (1_000..11_000).collect();
        old.sort_by_key(|n| place(4, &given(*n, 0).id));
        let of_now = (0..30).map(|n| of_now(n).id);
        let want: BTreeSet<EventId> = of_now
            .chain(old[..OLD].iter().map(|n| given(*n, 0).id))
            .collect();
        let (_, got) = r.due(A, now).unwrap();
        assert_eq!(
            got.into_iter().map(|(_, id)| id).collect::<BTreeSet<_>>(),
            want
        );
        r.asked(A, now);
        assert_eq!(r.due(A, i64::MAX).unwrap(), (now, Vec::new()));
        assert!(r.relays.is_empty());
    }

    // Property: of the requests of now those that name no stored event come last. 1,000 of them leave all of 20 others in and
    // take the 10 places left, those with the lowest places first; 40 others leave them none. An old one has the place that
    // it had. Source of truth: the lists, by hand, and a sort of the places.
    #[test]
    fn requests_that_name_nothing_stored_come_last() {
        let lowest = |of: std::ops::Range<u32>, n: usize| {
            let mut all: Vec<u32> = of.collect();
            all.sort_by_key(|n| place(6, &given(*n, 0).id));
            all.truncate(n);
            all
        };
        for (others, of_others, of_none) in [(20, 20, 10), (40, 30, 0)] {
            let mut r = requests(6);
            for n in 1_000..2_000 {
                r.gave(A, given(n, MINUTE), true);
                if n % 25 == 0 && n / 25 - 40 < others {
                    r.gave(A, given(n / 25 - 40, MINUTE), false);
                }
            }
            let want = lowest(0..others, of_others).into_iter();
            let want = want.chain(lowest(1_000..2_000, of_none));
            assert_eq!(due(&r, A, MINUTE), (0, want.collect()), "{others}");
        }
        let mut r = requests(6);
        for n in 0..100 {
            r.gave(A, given(n, 100 * DAY), n % 2 == 0);
        }
        let want = lowest(0..100, OLD).into_iter().collect();
        assert_eq!(due(&r, A, i64::MAX), (0, want));
    }

    // Property: until the record is read nobody asks a target, and nothing that came in the meantime is lost: a request of
    // this process and those of the record are asked together, one that both have once and with its first time; a relay
    // starts at the time that the record gives for it, any other at the oldest one of the read. When the read left some
    // out, those of this process have no better chance. Source of truth: the lists, by hand, and a sort of all the places.
    #[test]
    fn the_read_of_the_start_joins_what_came() {
        let mut r = Requests {
            seed: 3,
            ..Requests::default()
        };
        r.gave(A, given(1, 50), false);
        r.gave(A, given(2, 60), false);
        assert_eq!(r.due(A, i64::MAX), None);
        assert_eq!(r.due(B, i64::MAX), None);
        let mut many: Vec<u32> = (100..1_000).collect();
        many.sort_by_key(|n| place(3, &given(*n, 0).id));
        let read = GivenBefore {
            asked: HashMap::from([(A, 20)]),
            requests: HashMap::from([
                ((A, false), vec![given(2, 40), given(3, 30)]),
                (
                    (B, false),
                    many[..81].iter().map(|n| given(*n, 45)).collect(),
                ),
            ]),
        };
        r.before(read, 81, (10, 70));
        assert_eq!(due(&r, A, i64::MAX), (20, BTreeSet::from([1, 2, 3])));
        assert_eq!(due(&r, A, 45), (20, BTreeSet::from([2, 3])));
        for n in 2_000..2_020 {
            r.gave(B, given(n, 65), false);
        }
        let mut span: Vec<u32> = (100..1_000).chain(2_000..2_020).collect();
        span.sort_by_key(|n| place(3, &given(*n, 0).id));
        let (from, got) = due(&r, B, i64::MAX);
        assert_eq!((from, got), (10, span[..NEW].iter().copied().collect()));
    }
}
