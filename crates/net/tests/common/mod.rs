//! The source of truth of the walk tests: generated relay content, served by `FakeRelay` with the NIP-01 rules
//! (newest first, `since` and `until` both included, at most `limit` and at most the relay's own cut), and a driver
//! that answers each step of a walk from it (docs/spec/code.md#unit).
//!
//! The properties run `CASES` cases, each from the seeded generator `rng(seed)`; a failing case prints its seed.
//! proptest, which code.md#unit names, is not a dependency of this crate: adding it changes `Cargo.lock` (lock
//! `deps`).

// Each test binary uses a part of this module.
#![allow(dead_code)]

pub(crate) mod actor;

use std::collections::HashSet;

use bigbrotr_core::{EventId, Kind};
use bigbrotr_net::walk::{CheckResult, Filter, Outcome, Step, Walk, Window};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

/// The proptest default (docs/spec/code.md#unit).
pub(crate) const CASES: u64 = 256;
/// A walk that asks more is in a loop: the generated cases need at most 2,845 requests (measured, cut relays too).
pub(crate) const MAX_REQUESTS: usize = 20_000;
/// The window of the generated content.
pub(crate) const DAY: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ev {
    pub(crate) id: EventId,
    pub(crate) created_at: u64,
    pub(crate) kind: Kind,
}

pub(crate) struct FakeRelay {
    /// Newest first; one second in id order, so a repeated request gets the same page.
    events: Vec<Ev>,
    cut: usize,
    /// Left out of every filter answer, still served by id: the relay that hides events from a walk.
    hidden: HashSet<EventId>,
}

impl FakeRelay {
    pub(crate) fn new(events: &[Ev], cut: usize) -> Self {
        let mut events = events.to_vec();
        events.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        Self {
            events,
            cut,
            hidden: HashSet::new(),
        }
    }

    pub(crate) fn hide(mut self, ids: impl IntoIterator<Item = EventId>) -> Self {
        self.hidden.extend(ids);
        self
    }

    pub(crate) fn answer(&self, f: &Filter) -> Vec<(EventId, u64, Kind)> {
        let start = self.events.partition_point(|e| e.created_at > f.until);
        self.events[start..]
            .iter()
            .take_while(|e| e.created_at >= f.since)
            .filter(|e| !self.hidden.contains(&e.id))
            .filter(|e| f.kinds.as_ref().is_none_or(|k| k.contains(&e.kind)))
            .take(f.limit.min(self.cut))
            .map(|e| (e.id, e.created_at, e.kind))
            .collect()
    }

    pub(crate) fn serves(&self, id: EventId) -> bool {
        self.events.iter().any(|e| e.id == id)
    }
}

/// A stop of the session at a step of the driver.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Stop {
    Silence,
    Budget,
    Closed(&'static str),
}

pub(crate) struct Run {
    /// Every id the walk kept.
    pub(crate) ids: HashSet<EventId>,
    pub(crate) outcome: Outcome,
    pub(crate) requests: Vec<Filter>,
    /// The stretches of the spot checks, with their results, in order.
    pub(crate) checks: Vec<(Window, CheckResult)>,
}

/// Runs `walk` against `relay` to its end. A spot check asks every known id of its stretch, of an asked kind, outside
/// its saturated seconds, that the walk did not return; it fails when the relay serves one by id. `stop` ends the
/// session at that step. Panics past `MAX_REQUESTS`.
pub(crate) fn drive(
    mut walk: Walk,
    relay: &FakeRelay,
    kinds: Option<&[Kind]>,
    known: &[Ev],
    stop: Option<(usize, Stop)>,
) -> Run {
    let mut ids = HashSet::new();
    let mut requests = Vec::new();
    let mut checks = Vec::new();
    for step in 0.. {
        if let Some((at, stop)) = stop
            && at == step
        {
            match stop {
                Stop::Silence => walk.on_silence(),
                Stop::Budget => walk.on_budget(),
                Stop::Closed(prefix) => walk.on_closed(prefix),
            }
        }
        match walk.next() {
            Step::Request(f) => {
                requests.push(f.clone());
                assert!(requests.len() <= MAX_REQUESTS, "in a loop at {f:?}");
                let page = relay.answer(&f);
                // Two messages, so a page that arrives in parts is one page.
                let (head, tail) = page.split_at(page.len() / 2);
                let keep: Vec<bool> = walk
                    .on_page(head, false)
                    .into_iter()
                    .chain(walk.on_page(tail, true))
                    .collect();
                assert!(
                    keep.iter().all(|k| *k),
                    "an event inside the filter was dropped: {f:?}"
                );
                ids.extend(page.iter().map(|e| e.0));
            }
            Step::Check { stretch, saturated } => {
                let served = known.iter().any(|e| {
                    (stretch.from..stretch.to).contains(&e.created_at)
                        && !saturated.contains(&e.created_at)
                        && kinds.is_none_or(|k| k.contains(&e.kind))
                        && !ids.contains(&e.id)
                        && relay.serves(e.id)
                });
                let result = if served {
                    CheckResult::Served
                } else {
                    CheckResult::Passed
                };
                checks.push((stretch, result));
                walk.on_check(result);
            }
            Step::Done(outcome) => {
                return Run {
                    ids,
                    outcome,
                    requests,
                    checks,
                };
            }
        }
    }
    unreachable!()
}

pub(crate) fn rng(seed: u64) -> StdRng {
    StdRng::seed_from_u64(seed)
}

pub(crate) fn id(rng: &mut StdRng) -> EventId {
    EventId(rng.random())
}

/// Up to 3,000 events in a day, crowded into few seconds and few kinds, so that boundary seconds, full seconds and
/// kinds that fill a page alone are common.
pub(crate) fn relay_content(rng: &mut StdRng) -> Vec<Ev> {
    let n = rng.random_range(0..3_000usize);
    let seconds: Vec<u64> = (0..rng.random_range(1..=n.max(1)))
        .map(|_| rng.random_range(0..DAY))
        .collect();
    let kinds = rng.random_range(1..=6u16);
    (0..n)
        .map(|_| Ev {
            id: id(rng),
            created_at: seconds[rng.random_range(0..seconds.len())],
            kind: Kind(rng.random_range(0..kinds)),
        })
        .collect()
}

/// A page from 1 to 500, small in half the cases.
pub(crate) fn page(rng: &mut StdRng) -> usize {
    if rng.random() {
        rng.random_range(1..=20)
    } else {
        rng.random_range(1..=500)
    }
}

/// Every kind, or a random part of the generated kinds.
pub(crate) fn kinds(rng: &mut StdRng) -> Option<Vec<Kind>> {
    rng.random::<bool>()
        .then(|| (0..6u16).filter(|_| rng.random()).map(Kind).collect())
}

/// A window inside the day, the whole day in a quarter of the cases.
pub(crate) fn window(rng: &mut StdRng) -> Window {
    if rng.random_range(0..4) == 0 {
        return Window { from: 0, to: DAY };
    }
    let a = rng.random_range(0..=DAY);
    let b = rng.random_range(0..=DAY);
    Window {
        from: a.min(b),
        to: a.max(b),
    }
}

pub(crate) fn asked(e: &Ev, w: Window, kinds: Option<&[Kind]>) -> bool {
    (w.from..w.to).contains(&e.created_at) && kinds.is_none_or(|k| k.contains(&e.kind))
}
