//! The ids of the spot checks (docs/spec/collect.md#spot-checks): collect chooses them and the actor asks them by id,
//! so collect sends no `REQ` of its own. The admission stage holds the claims of each NIP-77 session (`Claims`): its
//! need ids whose body is known, which are its `neg` sightings until its samples pass (with those of the bodies that
//! come on other relays meanwhile), and a random sample of its have ids; it answers `Report::Samples` from them. The
//! runner gives each check of a walk the missing known ids of its stretch (`missing_known`). No id of a kind of the
//! restricted set is in a sample (docs/spec/collect.md#restricted). The ids held elsewhere need a read of the record
//! that the store does not give yet (#1879): until then that sample is empty, which tests nothing.

use std::collections::HashSet;

use bigbrotr_core::session::Status;
use bigbrotr_core::{EventId, Kind, Window};
use bigbrotr_net::actor::Samples;
use bigbrotr_store::dedupe::KnownId;

use super::scheduler::samples::{self, Known, Reservoir};

/// What the stage holds of the claims of one NIP-77 session, from its need and have lists to its end.
#[derive(Debug)]
pub(super) struct Claims {
    /// The need ids whose body is stored or in an open epoch: the `neg` sightings of the session, held until its
    /// samples pass (docs/spec/collect.md#nip77, "Announced is not served").
    announced: Vec<KnownId>,
    /// The ids of `announced` whose body came on another relay: their `wanted` rows go after their sightings.
    arrived: Vec<EventId>,
    /// A random sample of the have ids: a have list can name every id of a local set, so only the sample is held.
    have: Reservoir,
    seed: u64,
    /// The actor asked the samples. With `provenance = "off"` it asks none, and the session has no `neg` sighting.
    asked: bool,
    /// `None` until the actor reports the end; then whether it ended `ok`, which it does only when its samples passed.
    passed: Option<bool>,
}

impl Claims {
    /// `seed`: one that the relay cannot guess.
    pub(super) fn new(seed: u64) -> Claims {
        Claims {
            announced: Vec::new(),
            arrived: Vec::new(),
            have: Reservoir::new(seed),
            seed,
            asked: false,
            passed: None,
        }
    }

    pub(super) fn need(&mut self, known: KnownId) {
        self.announced.push(known);
    }

    /// The body of a `wanted` id of this session's relay came on another relay (docs/spec/collect.md#nip77, "When a
    /// body arrives"): true when the claims take its `neg` sighting and the delete of its row. Before the end the
    /// sighting is held with the others; after a failed end the relay gets none, and the delete of the failed
    /// session's rows takes its row. False after an `ok` end: both go now.
    pub(super) fn arrived(&mut self, known: KnownId) -> bool {
        match self.passed {
            None => {
                self.announced.push(known);
                self.arrived.push(known.id());
                true
            }
            Some(passed) => !passed,
        }
    }

    /// A have id with the kind of its body, `None` when the map does not know it: an unknown kind may be one of the
    /// restricted set, so such an id is never sampled. The actor names each have id of a session once.
    pub(super) fn have(&mut self, id: EventId, kind: Option<Kind>) {
        if kind.is_some_and(|k| !k.is_restricted()) {
            self.have.offer(id);
        }
    }

    /// The three samples, the answer to `Report::Samples`: at most 20 need ids whose body is known and 20 have ids,
    /// at random; no id held elsewhere yet (#1879).
    pub(super) fn samples(&mut self) -> Samples {
        self.asked = true;
        let known: Vec<Known> = self
            .announced
            .iter()
            .map(|k| Known {
                id: k.id(),
                kind: k.kind(),
            })
            .collect();
        let have = std::mem::replace(&mut self.have, Reservoir::new(self.seed));
        Samples {
            need: samples::random(&known, self.seed),
            have: have.ids(),
            elsewhere: Vec::new(),
        }
    }

    /// The `neg` sightings that go to the writer at the end of the session that the actor reported with `status`,
    /// with the ids whose `wanted` rows go after them: all of them when it asked its samples and ended `ok`, which it
    /// does only when every sample passed; none on any other end (docs/spec/collect.md#spot-checks, "What a failed
    /// check does"). With `provenance = "off"` it asks no samples and no sighting exists: an `ok` end gives the rows
    /// only. A second end, the final row of the session, gets nothing.
    pub(super) fn verdict(&mut self, status: Status) -> (Vec<KnownId>, Vec<EventId>) {
        if self.passed.is_some() {
            return (Vec::new(), Vec::new());
        }
        let ok = status == Status::Ok;
        self.passed = Some(ok);
        self.have = Reservoir::new(self.seed);
        let (announced, arrived) = (
            std::mem::take(&mut self.announced),
            std::mem::take(&mut self.arrived),
        );
        match (ok, self.asked) {
            (true, true) => (announced, arrived),
            (true, false) => (Vec::new(), arrived),
            (false, _) => (Vec::new(), Vec::new()),
        }
    }
}

/// A stretch of a walk at its spot check, as the stage saw it.
#[derive(Debug)]
pub(super) struct Stretch {
    pub(super) window: Window,
    /// The seconds that the walk could not read whole: it claims nothing there (docs/spec/collect.md#req-walk).
    pub(super) saturated: Vec<u64>,
    /// The kinds that the walk asked; `None` for every kind.
    pub(super) kinds: Option<Vec<u16>>,
    /// The ids that the walk returned in the stretch.
    pub(super) returned: HashSet<EventId>,
}

/// The sample of the missing known ids of a stretch (docs/spec/collect.md#spot-checks): the ids of `known`, the
/// ids that the relay gave this installation in the window with their `created_at`, that lie in the stretch outside its
/// saturated seconds, that the walk did not return, and whose kind `kind_of` names and the walk asked.
pub(super) fn missing_known(
    known: &[(u64, EventId)],
    stretch: &Stretch,
    kind_of: impl Fn(&EventId) -> Option<Kind>,
    seed: u64,
) -> Vec<EventId> {
    let missing: Vec<Known> = known
        .iter()
        .filter(|(at, id)| {
            stretch.window.contains(*at)
                && !stretch.saturated.contains(at)
                && !stretch.returned.contains(id)
        })
        .filter_map(|(_, id)| {
            let kind = kind_of(id)?;
            let asked = stretch.kinds.as_ref().is_none_or(|k| k.contains(&kind.0));
            asked.then_some(Known { id: *id, kind })
        })
        .collect();
    samples::random(&missing, seed)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::session::Status;
    use bigbrotr_core::verify::admit;
    use bigbrotr_core::{
        Event, EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId, Window,
    };
    use bigbrotr_replay::fixtures;
    use bigbrotr_store::dedupe::{KnownId, Map};

    use super::{Claims, Stretch, missing_known};

    fn id(n: u32) -> EventId {
        let mut b = [0; 32];
        b[..4].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    // Property: the missing known ids of a stretch are the known ids in it, outside its saturated seconds, of an asked
    // kind outside the restricted set and of a known kind, that the walk did not return; all of them when there are
    // 20 or fewer, else 20 of them.
    // Source of truth: docs/spec/collect.md#spot-checks (the row "REQ walk", "at most 20, random; all if fewer"),
    // #req-walk (a saturated second claims nothing), #restricted (rule 1); the cases written out here.
    #[test]
    fn missing_known_case_table() {
        let w = Window {
            t_from: 100,
            t_to: 200,
        };
        // Id n at second n, of kind 1, but 4 and 1059 for ids 150 and 151, and no kind known for 152.
        let kinds: HashMap<EventId, Kind> = (90..210)
            .filter(|n| *n != 152)
            .map(|n| {
                let kind = match n {
                    150 => 4,
                    151 => 1059,
                    _ => 1,
                };
                (id(n), Kind(kind))
            })
            .collect();
        let known: Vec<(u64, EventId)> = (90..210).map(|n| (u64::from(n), id(n))).collect();
        let kind_of = |i: &EventId| kinds.get(i).copied();
        let stretch = Stretch {
            window: Window {
                t_from: 140,
                t_to: 160,
            },
            saturated: vec![141, 159],
            kinds: None,
            returned: [142, 143, 199].map(id).into_iter().collect(),
        };
        let mut got = missing_known(&known, &stretch, kind_of, 3);
        got.sort();
        let want: Vec<EventId> = [
            140, 144, 145, 146, 147, 148, 149, 153, 154, 155, 156, 157, 158,
        ]
        .map(id)
        .to_vec();
        assert_eq!(got, want);

        let whole = |kinds| Stretch {
            window: w,
            saturated: Vec::new(),
            kinds,
            returned: HashSet::new(),
        };
        assert!(missing_known(&known, &whole(Some(vec![7])), kind_of, 3).is_empty());
        let mut got = missing_known(&known, &whole(Some(vec![1, 4])), kind_of, 3);
        assert_eq!(got.len(), 20);
        got.retain(|i| *i == id(150));
        assert!(
            got.is_empty(),
            "a kind 4 id asked by name is still restricted"
        );
        let whole = whole(None);
        let got = missing_known(&known, &whole, kind_of, 3);
        let set: HashSet<EventId> = got.iter().copied().collect();
        assert_eq!((got.len(), set.len()), (20, 20));
        assert!(set.iter().all(|i| {
            let n = u32::from_be_bytes(i.0[..4].try_into().unwrap());
            (100..200).contains(&n) && ![150, 151, 152].contains(&n)
        }));
    }

    /// The `KnownId` of each event, as the map gives it once a copy of it entered.
    fn known(events: &[Event]) -> Vec<KnownId> {
        let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
        let mut map = Map::new();
        events
            .iter()
            .map(|e| {
                let r = Received {
                    relay: RelayId(1),
                    session: SessionId(1),
                    method: Method::Live,
                    raw: e.to_json().into(),
                    recv_ms: 0,
                    permit: pool.try_take(PoolKind::Live, 1).unwrap(),
                };
                let copy = admit(&r, &KindPolicy::all(Level::Full), 512 << 10, |_| None).unwrap();
                map.enter(&copy, 1);
                map.known_id(&e.id).unwrap()
            })
            .collect()
    }

    // Property: the need sample is taken from the held need ids and the have sample from the have ids, both without
    // an id of a restricted kind or an id whose kind the map does not know; the held `neg` sightings go to the writer,
    // all of them, only after the samples were asked and the session ended `ok`, on no other end, and once. Race: a
    // body that comes on another relay before the end is held with them, and its `wanted` row goes only with them;
    // one that comes after a failed end is taken and gives nothing; one after a passed end is not taken, so its
    // sighting and its delete go at once.
    // Source of truth: docs/spec/collect.md#nip77 ("Announced is not served", "When a body arrives"), #spot-checks (the
    // NIP-77 rows, "What a failed check does"), #restricted (rule 1); the kinds of the events made here.
    #[test]
    fn claims_sample_and_verdict() {
        let keys = fixtures::keys();
        let events: Vec<Event> = (1_000_u64..)
            .zip([1_u16, 4, 1059, 78, 30078, 7])
            .map(|(at, k)| fixtures::signed(&keys[0], at, Kind(k), Vec::new(), format!("{at}")))
            .collect();
        let held = known(&events);
        let came = known(&events[5..]);
        let kept: Vec<EventId> = vec![events[0].id, events[5].id];
        for status in Status::ALL {
            let mut c = Claims::new(9);
            for k in &held[..5] {
                c.need(*k);
            }
            for k in &held {
                c.have(k.id(), Some(k.kind()));
            }
            c.have(id(3), None);
            assert!(c.arrived(came[0]), "held before the end");
            let s = c.samples();
            for sample in [&s.need, &s.have] {
                let mut got = sample.clone();
                got.sort();
                let mut want = kept.clone();
                want.sort();
                assert_eq!(got, want, "{status:?}");
            }
            assert!(s.elsewhere.is_empty());
            let handed = c.verdict(status);
            if status == Status::Ok {
                assert_eq!(handed, (held.clone(), vec![events[5].id]));
            } else {
                assert_eq!(handed, (Vec::new(), Vec::new()), "{status:?}");
            }
            assert_eq!(c.arrived(came[0]), status != Status::Ok, "{status:?}");
            assert_eq!(c.verdict(Status::Ok), (Vec::new(), Vec::new()), "once");
        }
        // With provenance `off`: no samples, no sighting; the row of a body that came goes.
        let mut c = Claims::new(9);
        c.need(held[0]);
        assert!(c.arrived(came[0]));
        assert_eq!(
            c.verdict(Status::Ok),
            (Vec::new(), vec![events[5].id]),
            "no samples asked"
        );
    }
}
