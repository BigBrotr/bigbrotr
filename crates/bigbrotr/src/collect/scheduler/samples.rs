//! The ids that each spot check asks (docs/spec/collect.md#spot-checks), and the class of a relay after its failed
//! sessions. Every sample drops the kinds of the restricted set first, in every session and for every access: the
//! functions take no access, so no access can reach a restricted id (docs/spec/collect.md#restricted, rule 1).

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Class, EventId, Kind, Method, Window};
use bigbrotr_store::coverage::{Held, HistoryEnd};

/// A check asks at most this many ids, all of them when there are fewer.
pub(crate) const SAMPLE: usize = 20;
/// Sessions of one method in a row that end `violation` or `inconsistent` move the relay down one class.
pub(crate) const IN_A_ROW: u32 = 3;
/// An `ok` `req` session this recent makes a deeper `inconsistent` one a depth limit.
pub(crate) const RECENT_OK_S: u64 = 7 * 86_400;

/// An id of a claim with its kind and `created_at`, from this installation's record or its map, never from the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) id: EventId,
    pub(crate) kind: Kind,
    pub(crate) created_at: u64,
}

/// The sample of a claim checked at random: the need ids whose body is known, the have ids, the missing known ids
/// of a walk. The three claims sample the same way; only the list differs. `seed` must be one that the relay cannot
/// guess: a relay that knows the sample hides the rest.
pub(crate) fn random(ids: &[Known], seed: u64) -> Vec<Known> {
    let mut seen = HashSet::new();
    let mut sample = Reservoir::new(seed);
    for k in ids
        .iter()
        .filter(|k| !k.kind.is_restricted() && seen.insert(k.id))
    {
        sample.offer(*k);
    }
    sample.ids()
}

/// `random` of the ids of each month (docs/spec/collect.md#spot-checks): a session of several months tests its claim
/// for each as a session of that month alone does.
pub(crate) fn of_months(ids: &[Known], seed: u64) -> Vec<Known> {
    let mut seen = HashSet::new();
    let mut sample = OfMonths::of(seed);
    for k in ids.iter().filter(|k| seen.insert(k.id)) {
        sample.offer(*k);
    }
    sample.ids()
}

/// `of_months` of ids that come one at a time, each once: it holds the sample alone.
#[derive(Debug)]
pub(crate) struct OfMonths {
    months: BTreeMap<Partition, Reservoir>,
    seed: u64,
}

impl OfMonths {
    pub(crate) fn of(seed: u64) -> OfMonths {
        OfMonths {
            months: BTreeMap::new(),
            seed,
        }
    }

    pub(crate) fn offer(&mut self, k: Known) {
        if !k.kind.is_restricted() {
            let month = self.months.entry(Partition::of(k.created_at));
            month.or_insert_with(|| Reservoir::new(self.seed)).offer(k);
        }
    }

    pub(crate) fn ids(self) -> Vec<Known> {
        self.months.into_values().flat_map(Reservoir::ids).collect()
    }
}

/// A random sample of at most `most` of the ids offered one at a time, each id equally likely (Algorithm R, J.
/// Vitter): it holds `most` ids however many come, so a list of any length is sampled in that memory while it
/// arrives. The caller offers each id once; `random` does it, and leaves out the kinds of the restricted set.
#[derive(Clone, Debug)]
pub(crate) struct Reservoir<T = Known> {
    most: usize,
    ids: Vec<T>,
    offered: u64,
    state: u64,
}

impl Reservoir {
    /// One of `SAMPLE` ids; `seed` as for `random`.
    pub(crate) fn new(seed: u64) -> Reservoir {
        Reservoir::of(SAMPLE, seed)
    }
}

impl<T> Reservoir<T> {
    pub(crate) fn of(most: usize, seed: u64) -> Reservoir<T> {
        Reservoir {
            most,
            ids: Vec::new(),
            offered: 0,
            state: seed,
        }
    }

    pub(crate) fn offer(&mut self, id: T) {
        self.offered += 1;
        if self.ids.len() < self.most {
            self.ids.push(id);
            return;
        }
        // The n-th id takes a place with probability most / n, a random one of the places.
        let at = splitmix(&mut self.state) % self.offered;
        if let Some(place) = usize::try_from(at).ok().and_then(|at| self.ids.get_mut(at)) {
            *place = id;
        }
    }

    pub(crate) fn ids(self) -> Vec<T> {
        self.ids
    }
}

/// A check of an absence can ask ids of `kind`: none of the restricted set, and none that can be a replaced version. A
/// relay lists the newest version only (NIP-01) and can serve an older one by id, which hides nothing.
pub(crate) fn checked(kind: Kind) -> bool {
    !kind.is_restricted() && !kind.has_versions()
}

/// The ids of the sample "absence of ids held elsewhere", its first ones first: ids of `window` that other relays gave,
/// the most replicated first, ties in a random order. The caller leaves out the ids of the relay's local set, its need
/// list and the walk's pages, and the kinds not asked, and takes `SAMPLE`: it can need the ones after them, as the relay
/// gave some of the first.
pub(crate) fn elsewhere(held: &[Held], window: Window, seed: u64) -> Vec<Known> {
    let mut seen = HashSet::new();
    let mut pool: Vec<Held> = held
        .iter()
        .filter(|h| window.contains(h.created_at) && checked(h.kind))
        .copied()
        .collect();
    // One entry per id, the one with the most copies: a repeated id would ask the relay the same id twice.
    pool.sort_by_key(|h| Reverse(h.copies));
    pool.retain(|h| seen.insert(h.id));
    shuffle(&mut pool, seed);
    pool.sort_by_key(|h| Reverse(h.copies));
    pool.into_iter()
        .map(|h| Known {
            id: h.id,
            kind: h.kind,
            created_at: h.created_at,
        })
        .collect()
}

/// The window of the ids that step 4 of the probe asks of a relay with no known id (docs/spec/collect.md#class): ids
/// held elsewhere with `created_at` in the last 24 h and at most `until`, now − 1 h.
pub(crate) fn probe_window(until: u64) -> Window {
    Window {
        t_from: until.saturating_sub(86_400 - 3_600),
        t_to: until.saturating_add(1),
    }
}

/// The class and the depth limit of a relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct After {
    pub(crate) class: Class,
    pub(crate) depth_limit: Option<u64>,
}

/// The class and the depth limit after `ends`, the history sessions of the relay in the order of their end: those since
/// its last probe at `probed_at`, and before them those of the last `RECENT_OK_S`, which only show the windows that it
/// serves. `class` is the one of its row: the class that the probe gave, or the one that this rule left there, which
/// the same sessions leave again; and a probe clears the depth limit. `IN_A_ROW` sessions in a row of the method of the
/// class that end `violation` or `inconsistent` move `nip77` to `paged` and `paged` to `live`. The failures of history and
/// of the revisits count together, and any other final status takes only those of its own kind out: an `ok` of the
/// newest hours says nothing of older windows that fail each time. An `inconsistent` `req` session of history whose
/// asked window lies below the window of an `ok` `req` session that ended in the `RECENT_OK_S` before it does not
/// count: its top becomes the depth limit and the class stays (docs/spec/collect.md#spot-checks). Nor does an
/// `inconsistent` range of several months, which says nothing of one of them (docs/spec/collect.md#ranges).
pub(crate) fn class_after(class: Class, probed_at: u64, ends: &[HistoryEnd]) -> After {
    let mut class = class;
    // Of history, and of the revisits.
    let mut failed = [0; 2];
    let mut depth_limit: Option<u64> = None;
    for (i, e) in ends.iter().enumerate() {
        if e.ended < probed_at
            || (e.status == Status::Inconsistent && !e.revisit && e.asked.spans_months())
        {
            continue;
        }
        if e.method == Method::Req && e.status == Status::Inconsistent && !e.revisit {
            let below_recent_ok = ends[..i].iter().any(|o| {
                o.method == Method::Req
                    && o.status == Status::Ok
                    && o.ended.saturating_add(RECENT_OK_S) >= e.ended
                    && e.asked.t_to <= o.asked.t_from
            });
            if below_recent_ok {
                depth_limit = Some(depth_limit.map_or(e.asked.t_to, |d| d.max(e.asked.t_to)));
                continue;
            }
        }
        // A `live` relay has no class below.
        let method = match class {
            Class::Nip77 => Method::Neg,
            Class::Paged => Method::Req,
            Class::Live => continue,
        };
        if e.method != method {
            continue;
        }
        let own = &mut failed[usize::from(e.revisit)];
        match e.status {
            Status::Violation | Status::Inconsistent => {
                *own += 1;
                if failed.iter().sum::<u32>() == IN_A_ROW {
                    class = if class == Class::Nip77 {
                        Class::Paged
                    } else {
                        Class::Live
                    };
                    failed = [0; 2];
                }
            }
            Status::Open => {}
            _ => *own = 0,
        }
    }
    After { class, depth_limit }
}

/// Fisher-Yates with SplitMix64 (S. Vigna): a fixed seed gives a fixed order, so a test repeats; the role's seed
/// makes the order one that the relay cannot guess.
fn shuffle<T>(items: &mut [T], seed: u64) {
    let mut state = seed;
    for i in (1..items.len()).rev() {
        let bound = u64::try_from(i + 1).unwrap_or(u64::MAX);
        let j = usize::try_from(splitmix(&mut state) % bound).unwrap_or(0);
        items.swap(i, j);
    }
}

/// The next number of SplitMix64 (S. Vigna) from `state`.
fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use bigbrotr_core::session::Status;
    use bigbrotr_core::{Class, EventId, Kind, Method, Window};
    use proptest::prelude::*;

    use bigbrotr_core::kinds::{ENCRYPTED, RESTRICTED};
    use bigbrotr_core::policy::Selector;
    use bigbrotr_core::{KindPolicy, Level};

    use super::{
        After, Held, HistoryEnd, Known, Reservoir, class_after, elsewhere, probe_window, random,
    };

    const NOW: u64 = 1_797_336_000;
    const DAY: u64 = 86_400;

    fn id(n: u64) -> EventId {
        let mut b = [0; 32];
        b[..8].copy_from_slice(&n.to_be_bytes());
        EventId(b)
    }

    /// Id `n`, of kind 1.
    fn note(n: u64) -> Known {
        Known {
            id: id(n),
            kind: Kind(1),
            created_at: NOW - n,
        }
    }

    fn ids(of: Vec<Known>) -> Vec<EventId> {
        of.into_iter().map(|k| k.id).collect()
    }

    /// Kinds around the restricted set: each restricted kind, its neighbours, and common kinds.
    fn kind() -> impl Strategy<Value = Kind> {
        prop_oneof![
            prop::sample::select(RESTRICTED.map(|k| k.0).to_vec()),
            prop::sample::select(vec![
                0_u16, 1, 3, 5, 7, 77, 79, 1058, 1060, 30077, 30079, 65535
            ]),
            any::<u16>(),
        ]
        .prop_map(Kind)
    }

    /// Ids drawn from a small range, so a list repeats some ids, with the same or another kind.
    fn known() -> impl Strategy<Value = Vec<Known>> {
        prop::collection::vec(
            (0..60_u64, kind()).prop_map(|(n, kind)| Known {
                id: id(n),
                kind,
                created_at: NOW - n,
            }),
            0..80,
        )
    }

    fn held() -> impl Strategy<Value = Vec<Held>> {
        prop::collection::vec(
            (0..60_u64, kind(), NOW - 2 * DAY..NOW + DAY, 0..30_u32).prop_map(
                |(n, kind, created_at, copies)| Held {
                    id: id(n),
                    kind,
                    created_at,
                    copies,
                },
            ),
            0..80,
        )
    }

    /// The kinds with versions (NIP-01: 0, 3, 10000 to 19999, 30000 to 39999), of which no check asks an id held
    /// elsewhere (docs/spec/collect.md#spot-checks, "Only kinds without versions").
    fn versions(k: Kind) -> bool {
        matches!(k.0, 0 | 3 | 10_000..=19_999 | 30_000..=39_999)
    }

    /// The rules of a random sample: no restricted kind, at most 20 ids, no id twice, every id from the input; when the
    /// ids that may be asked are 20 or fewer, all of them.
    fn check(
        name: &str,
        got: &[EventId],
        eligible: &HashSet<EventId>,
    ) -> Result<(), TestCaseError> {
        let unique: HashSet<EventId> = got.iter().copied().collect();
        prop_assert_eq!(unique.len(), got.len(), "{}: an id twice", name);
        prop_assert!(got.len() <= 20, "{}: {} ids", name, got.len());
        prop_assert!(
            unique.is_subset(eligible),
            "{}: an id that may not be asked",
            name
        );
        if eligible.len() <= 20 {
            prop_assert_eq!(&unique, eligible, "{}: not all of a short list", name);
        } else {
            prop_assert_eq!(got.len(), 20, "{}", name);
        }
        Ok(())
    }

    /// The rules of `elsewhere`, whose caller takes the first `SAMPLE`: no id twice, and every id that may be asked, so
    /// that a caller finds the next one when the relay gave some of the first.
    fn candidates(
        name: &str,
        got: &[EventId],
        eligible: &HashSet<EventId>,
    ) -> Result<(), TestCaseError> {
        let unique: HashSet<EventId> = got.iter().copied().collect();
        prop_assert_eq!(unique.len(), got.len(), "{}: an id twice", name);
        prop_assert_eq!(&unique, eligible, "{}", name);
        Ok(())
    }

    /// `never_restricted` for one input.
    fn samples_ask_no_restricted_id(
        of: &[Known],
        others: &[Held],
        seed: u64,
        at: u64,
    ) -> Result<(), TestCaseError> {
        let restricted = |k: Kind| RESTRICTED.contains(&k);
        let got = random(of, seed);
        prop_assert!(got.iter().all(|k| of.contains(k) && !restricted(k.kind)));
        let eligible = of
            .iter()
            .filter(|k| !restricted(k.kind))
            .map(|k| k.id)
            .collect();
        check("random", &ids(got), &eligible)?;
        let window = Window {
            t_from: NOW - DAY,
            t_to: NOW,
        };
        let got = ids(elsewhere(others, window, seed));
        let eligible = others
            .iter()
            .filter(|h| !restricted(h.kind) && !versions(h.kind) && window.contains(h.created_at))
            .map(|h| h.id)
            .collect();
        candidates("elsewhere", &got, &eligible)?;
        let now = NOW - DAY + at;
        let got = ids(elsewhere(others, probe_window(now - 3_600), seed));
        let eligible = others
            .iter()
            .filter(|h| !restricted(h.kind) && !versions(h.kind))
            .filter(|h| h.created_at + DAY >= now && h.created_at + 3_600 <= now)
            .map(|h| h.id)
            .collect();
        candidates("probe window", &got, &eligible)
    }

    // Property: `never_restricted` with 21 ids of one second that other relays gave, one more than a check asks: the
    // caller gets each, in case the relay gave some of them. That the relay is asked 20 of them is the property of the
    // callers: `spot::ids_of_each_month_from_its_pool`, `spot::ids_of_the_last_days_from_pools_of_hours`. Source of truth:
    // docs/spec/collect.md#held-elsewhere.
    #[test]
    fn one_id_more_than_a_sample() {
        let others: Vec<Held> = (0..21)
            .map(|n| Held {
                id: id(n),
                kind: Kind([1, 5, 20_000][usize::try_from(n % 3).unwrap()]),
                created_at: NOW - DAY,
                copies: 0,
            })
            .collect();
        samples_ask_no_restricted_id(&[], &others, 0, 0).unwrap();
    }

    // Property: the encrypted group decides storage only (docs/spec/config.md#encrypted). With `encrypted = "full"`,
    // which stores kinds 4 and 1059 with their content, no sample takes an id of either: each sample of a list of every
    // kind of the group, of the restricted set and kind 1, all stored at `full`, is exactly the ids whose kind is not in
    // the restricted set; the ids held elsewhere are those of them of a kind without versions. Source of truth:
    // docs/spec/collect.md#restricted (the table, rule 1), #spot-checks and the policy of core with the group at `full`.
    #[test]
    fn encrypted_full_leaves_restricted_unsampled() {
        let policy = KindPolicy::new(&[(Selector::Encrypted, Level::Full)], Level::Meta).unwrap();
        let kinds: Vec<Kind> = ENCRYPTED
            .into_iter()
            .chain([Kind(78), Kind(30078), Kind(1)])
            .collect();
        let stored_full = |k: &Kind| policy.level(*k) == Level::Full;
        assert!(
            kinds
                .iter()
                .filter(|k| k.0 != 78 && k.0 != 30078 && k.0 != 1)
                .all(stored_full)
        );
        let of_kinds: Vec<Known> = (0_u64..)
            .zip(&kinds)
            .map(|(n, &kind)| Known {
                id: id(n),
                kind,
                created_at: NOW - n,
            })
            .collect();
        let held: Vec<Held> = of_kinds
            .iter()
            .map(|k| Held {
                id: k.id,
                kind: k.kind,
                created_at: NOW - 2 * 3_600,
                copies: 1,
            })
            .collect();
        let want: HashSet<EventId> = of_kinds
            .iter()
            .filter(|k| !RESTRICTED.contains(&k.kind))
            .map(|k| k.id)
            .collect();
        assert_eq!(want.len(), kinds.len() - 4);
        let want_elsewhere: HashSet<EventId> = of_kinds
            .iter()
            .filter(|k| want.contains(&k.id) && !versions(k.kind))
            .map(|k| k.id)
            .collect();
        assert!(!want_elsewhere.is_empty());
        let window = Window {
            t_from: NOW - DAY,
            t_to: NOW,
        };
        for seed in 0..64 {
            let set = |v: Vec<Known>| HashSet::<EventId>::from_iter(ids(v));
            assert_eq!(set(random(&of_kinds, seed)), want);
            assert_eq!(set(elsewhere(&held, window, seed)), want_elsewhere);
            let probed = elsewhere(&held, probe_window(NOW - 3_600), seed);
            assert_eq!(set(probed), want_elsewhere);
        }
    }

    proptest! {
        // Property: no sample function returns an id of kind 4, 78, 1059 or 30078, and that of the ids held elsewhere
        // none of a kind with versions. A random sample has at most 20 ids, all when fewer; the ids held elsewhere are
        // the candidates of one, so all that may be asked; each id once. The functions take no access, so the sample of
        // an anonymous session and of an authenticated one are the same call: the property holds for both by
        // construction. Source of truth: docs/spec/collect.md#restricted (the four kinds, rule 1: in every session and
        // for every access), #spot-checks ("at most 20 of each month of the session, random; all if fewer") and
        // #held-elsewhere. An id listed with a restricted kind once is eligible only through another entry with a kept
        // kind: the input lists may repeat an id.
        #[test]
        fn never_restricted(of in known(), others in held(), seed in any::<u64>(), at in 0..4 * DAY) {
            samples_ask_no_restricted_id(&of, &others, seed, at)?;
        }
    }

    // Property: a reservoir keeps every id when 20 or fewer come, and of 50 ids each one with probability 20 / 50:
    // over 4,000 seeds each id is kept 1,600 times, within 6 standard deviations of the binomial count (31 each), so
    // no place of the list is favoured, the first ones that fill the places nor the last ones.
    // Source of truth: docs/spec/collect.md#spot-checks ("at most 20, random; all if fewer"); the binomial
    // distribution, computed here.
    #[test]
    fn reservoir_keeps_each_id_alike() {
        for n in [0_u64, 1, 19, 20] {
            let mut r = Reservoir::new(n);
            (0..n).for_each(|i| r.offer(note(i)));
            assert_eq!(r.ids(), (0..n).map(note).collect::<Vec<_>>(), "{n} ids");
        }
        let mut kept = [0_u32; 50];
        for seed in 0..4_000 {
            let mut r = Reservoir::new(seed);
            (0..50).for_each(|i| r.offer(note(i)));
            let ids = ids(r.ids());
            assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 20);
            for k in ids {
                kept[usize::try_from(u64::from_be_bytes(k.0[..8].try_into().unwrap())).unwrap()] +=
                    1;
            }
        }
        for (i, n) in kept.iter().enumerate() {
            assert!((1_414..=1_786).contains(n), "id {i} kept {n} times");
        }
    }

    // Property: ids held elsewhere go most replicated first; a repeated id counts with its most copies; the 24 h
    // pool of the probe takes `now − 24 h` and `now − 1 h` and nothing newer.
    // Source of truth: docs/spec/collect.md#spot-checks ("the most replicated first") and #class (probe step 4).
    #[test]
    fn elsewhere_most_replicated_first() {
        let h = |n, copies, created_at| Held {
            id: id(n),
            kind: Kind(1),
            created_at,
            copies,
        };
        let mut held: Vec<Held> = (0..30)
            .map(|n| h(n, u32::try_from(n).unwrap(), NOW - 7_200))
            .collect();
        held.push(h(2, 100, NOW - 7_200));
        let window = Window {
            t_from: 0,
            t_to: NOW,
        };
        let got = ids(elsewhere(&held, window, 7));
        let mut want: Vec<EventId> = vec![id(2)];
        want.extend((0..30).rev().filter(|&n| n != 2).map(id));
        assert_eq!(got, want);

        let edges = [
            h(1, 1, NOW - DAY - 1),
            h(2, 1, NOW - DAY),
            h(3, 1, NOW - 3_600),
            h(4, 1, NOW - 3_599),
            Held {
                kind: Kind(1059),
                ..h(5, 9, NOW - 7_200)
            },
        ];
        let mut got = ids(elsewhere(&edges, probe_window(NOW - 3_600), 1));
        got.sort();
        assert_eq!(got, vec![id(2), id(3)]);
    }

    // Property: 3 `violation` or `inconsistent` sessions in a row of the method of the class move `nip77` to `paged`
    // and `paged` to `live`; any other final status ends the run; an `inconsistent` `req` window below a recent `ok`
    // `req` window writes a depth limit (the highest top), keeps the class and does not count in the run. A session
    // that ended before the probe, 10 days ago here, counts in no run and gives no depth limit; an `ok` one of the 7
    // days before the inconsistent window still says what the relay serves. The failures of the
    // revisits count too, and an `ok` ends only those of its own kind.
    // Source of truth: docs/spec/collect.md#spot-checks ("What a failed check does", "Depth limit") and #class.
    #[test]
    fn class_after_case_table() {
        let s = |method, status, t_from: u64, ended: u64| HistoryEnd {
            method,
            status,
            asked: Window {
                t_from,
                t_to: t_from + DAY,
            },
            ended,
            revisit: false,
        };
        let again = |e: HistoryEnd| HistoryEnd { revisit: true, ..e };
        let (neg, req) = (Method::Neg, Method::Req);
        let (bad, odd, ok) = (Status::Violation, Status::Inconsistent, Status::Ok);
        let deep = NOW - 200 * DAY;
        let recent = NOW - 2 * DAY;
        let after = |class, depth_limit| After { class, depth_limit };
        let cases: Vec<(&str, Class, Vec<HistoryEnd>, After)> = vec![
            (
                "no session",
                Class::Nip77,
                vec![],
                after(Class::Nip77, None),
            ),
            (
                "3 neg failures",
                Class::Nip77,
                vec![
                    s(neg, bad, recent, NOW),
                    s(neg, odd, recent, NOW),
                    s(neg, bad, recent, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "2 neg failures",
                Class::Nip77,
                vec![s(neg, bad, recent, NOW), s(neg, odd, recent, NOW)],
                after(Class::Nip77, None),
            ),
            (
                "an ok ends the run",
                Class::Nip77,
                vec![
                    s(neg, bad, recent, NOW),
                    s(neg, bad, recent, NOW),
                    s(neg, ok, recent, NOW),
                    s(neg, bad, recent, NOW),
                ],
                after(Class::Nip77, None),
            ),
            (
                "an interrupted ends the run",
                Class::Paged,
                vec![
                    s(req, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                    s(req, Status::Interrupted, recent, NOW),
                    s(req, bad, recent, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "an open row is no final status",
                Class::Paged,
                vec![
                    s(req, bad, recent, NOW),
                    s(req, Status::Open, recent, NOW),
                    s(req, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                ],
                after(Class::Live, None),
            ),
            (
                "other methods do not count",
                Class::Nip77,
                vec![
                    s(neg, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                    s(Method::Live, bad, recent, NOW),
                    s(neg, bad, recent, NOW),
                ],
                after(Class::Nip77, None),
            ),
            (
                "3 paged failures",
                Class::Paged,
                vec![
                    s(req, odd, recent, NOW),
                    s(req, odd, recent, NOW),
                    s(req, odd, recent, NOW),
                ],
                after(Class::Live, None),
            ),
            (
                "nip77 down twice",
                Class::Nip77,
                vec![
                    s(neg, bad, recent, NOW),
                    s(neg, bad, recent, NOW),
                    s(neg, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                    s(req, odd, recent, NOW),
                    s(req, bad, recent, NOW),
                ],
                after(Class::Live, None),
            ),
            (
                "the run starts again after a move down",
                Class::Nip77,
                vec![
                    s(neg, bad, recent, NOW),
                    s(neg, bad, recent, NOW),
                    s(neg, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "live stays live",
                Class::Live,
                vec![
                    s(req, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                    s(req, bad, recent, NOW),
                ],
                after(Class::Live, None),
            ),
            (
                "deep inconsistent below a recent ok: depth limit",
                Class::Paged,
                vec![
                    s(req, ok, recent, NOW - DAY),
                    s(req, odd, deep, NOW),
                    s(req, odd, deep, NOW),
                    s(req, odd, deep, NOW),
                ],
                after(Class::Paged, Some(deep + DAY)),
            ),
            (
                "the highest top is the depth limit",
                Class::Paged,
                vec![
                    s(req, ok, recent, NOW - DAY),
                    s(req, odd, deep, NOW),
                    s(req, odd, deep + 50 * DAY, NOW),
                ],
                after(Class::Paged, Some(deep + 51 * DAY)),
            ),
            (
                "depth limits do not end a run",
                Class::Paged,
                vec![
                    s(req, ok, recent, NOW - DAY),
                    s(req, bad, recent, NOW),
                    s(req, odd, deep, NOW),
                    s(req, bad, recent, NOW),
                    s(req, odd, recent, NOW),
                ],
                after(Class::Live, Some(deep + DAY)),
            ),
            (
                "the ok is older than 7 days",
                Class::Paged,
                vec![
                    s(req, ok, recent, NOW - 8 * DAY),
                    s(req, odd, deep, NOW),
                    s(req, odd, deep, NOW),
                    s(req, odd, deep, NOW),
                ],
                after(Class::Live, None),
            ),
            (
                "the ok 7 days before, to the second",
                Class::Paged,
                vec![s(req, ok, recent, NOW - 7 * DAY), s(req, odd, deep, NOW)],
                after(Class::Paged, Some(deep + DAY)),
            ),
            (
                "the inconsistent window overlaps the ok one",
                Class::Paged,
                vec![
                    s(req, ok, recent, NOW - DAY),
                    s(req, odd, recent - DAY / 2, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "an ok after the inconsistent one does not count",
                Class::Paged,
                vec![s(req, odd, deep, NOW - DAY), s(req, ok, recent, NOW)],
                after(Class::Paged, None),
            ),
            (
                "an ok neg window is no depth proof",
                Class::Paged,
                vec![s(neg, ok, recent, NOW - DAY), s(req, odd, deep, NOW)],
                after(Class::Paged, None),
            ),
            (
                "an inconsistent neg below an ok req moves down",
                Class::Nip77,
                vec![
                    s(req, ok, recent, NOW - DAY),
                    s(neg, odd, deep, NOW),
                    s(neg, odd, deep, NOW),
                    s(neg, odd, deep, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "an ok revisit after each failed month ends no run",
                Class::Nip77,
                vec![
                    s(neg, bad, deep, NOW),
                    again(s(neg, ok, recent, NOW)),
                    s(neg, bad, deep, NOW),
                    again(s(neg, ok, recent, NOW)),
                    s(neg, bad, deep, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "revisits that fail each time beside history that does not",
                Class::Paged,
                vec![
                    again(s(req, bad, recent, NOW)),
                    s(req, ok, deep, NOW),
                    again(s(req, odd, recent, NOW)),
                    s(req, ok, deep, NOW),
                    again(s(req, bad, recent, NOW)),
                ],
                after(Class::Live, None),
            ),
            (
                "the failures of both count together",
                Class::Nip77,
                vec![
                    s(neg, bad, deep, NOW),
                    again(s(neg, odd, recent, NOW)),
                    s(neg, bad, deep, NOW),
                ],
                after(Class::Paged, None),
            ),
            (
                "an ok takes only the failures of its own kind out",
                Class::Nip77,
                vec![
                    again(s(neg, bad, recent, NOW)),
                    s(neg, bad, deep, NOW),
                    again(s(neg, ok, recent, NOW)),
                    again(s(neg, bad, recent, NOW)),
                    s(neg, ok, deep, NOW),
                    s(neg, bad, deep, NOW),
                ],
                after(Class::Nip77, None),
            ),
            (
                "the rest of a revisit below an ok window is no depth limit",
                Class::Paged,
                vec![
                    s(req, ok, recent, NOW),
                    again(s(req, odd, recent - DAY, NOW)),
                ],
                after(Class::Paged, None),
            ),
            (
                "an ok daily walk shows the depth of an older month",
                Class::Paged,
                vec![again(s(req, ok, recent, NOW)), s(req, odd, deep, NOW)],
                after(Class::Paged, Some(deep + DAY)),
            ),
        ];
        for (name, probed, ends, want) in cases {
            assert_eq!(class_after(probed, NOW - 10 * DAY, &ends), want, "{name}");
        }

        let failures = [NOW - 2 * DAY, NOW - DAY, NOW].map(|at| s(req, odd, recent, at));
        for (name, probed_at, ends, want) in [
            (
                "1 of 3 before the probe",
                NOW - DAY,
                failures.to_vec(),
                after(Class::Paged, None),
            ),
            (
                "the first in the second of the probe",
                NOW - 2 * DAY,
                failures.to_vec(),
                after(Class::Live, None),
            ),
            (
                "an ok before the probe shows the depth",
                NOW - DAY,
                vec![s(req, ok, recent, NOW - 2 * DAY), s(req, odd, deep, NOW)],
                after(Class::Paged, Some(deep + DAY)),
            ),
            (
                "a depth limit before the probe is cleared",
                NOW - DAY,
                vec![
                    s(req, ok, recent, NOW - 3 * DAY),
                    s(req, odd, deep, NOW - 2 * DAY),
                ],
                after(Class::Paged, None),
            ),
        ] {
            assert_eq!(class_after(Class::Paged, probed_at, &ends), want, "{name}");
        }
    }
}
