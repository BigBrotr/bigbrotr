//! The source of truth of the walk tests: generated relay content, served by `FakeRelay` with the NIP-01 rules
//! (newest first, `since` and `until` both included, at most `limit` and at most the relay's own cut), and a driver
//! that answers each step of a walk from it (docs/spec/code.md#unit).
//!
//! The generators are proptest strategies: a failing case shrinks and is saved under `proptest-regressions/`.

// Each test binary uses a part of this module.
#![allow(dead_code, unused_imports)]

pub(crate) mod actor;
pub(crate) mod log;
pub(crate) mod meter;
pub(crate) mod raw;
pub(crate) mod socks;
pub(crate) mod tls;

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};

use bigbrotr_core::refusal::Closed;
use bigbrotr_core::{EventId, Kind, Window};
use bigbrotr_net::dial::{Dns, Resolve};
use bigbrotr_net::proof::Seen;
use bigbrotr_net::walk::{CheckResult, Fate, Filter, Outcome, Rejects, Step, Walk};
pub(crate) use bigbrotr_replay::tap;
use proptest::collection;
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

/// A walk that asks more is in a loop: 20,000 generated cases needed at most 4,766 requests (measured, cut relays too).
pub(crate) const MAX_REQUESTS: usize = 20_000;
/// The window of the generated content.
pub(crate) const DAY: u64 = 86_400;

pub(crate) const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// The resolver of a test: every host name is the address of `self`, most often `LOOPBACK`, where the relays of
/// the tests listen, one port each.
pub(crate) struct At(pub(crate) IpAddr);

impl Resolve for At {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![self.0])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ev {
    pub(crate) id: EventId,
    pub(crate) created_at: u64,
    pub(crate) kind: Kind,
}

pub(crate) struct FakeRelay {
    /// Newest first; one second in id order, so a repeated request gets the same page.
    events: Vec<Ev>,
    pub(crate) cut: usize,
    /// Left out of every filter answer, still served by id: the relay that hides events from a walk.
    hidden: HashSet<EventId>,
    /// The kinds at `skip` of the walk: `drive` gives their events to `Walk::on_skipped`, as the actor gives a copy
    /// that admission counts `skipped`, so they are no copies of the run.
    skipped: HashSet<Kind>,
    /// The relay answers every kind, whatever the filter asks.
    any_kind: bool,
}

impl FakeRelay {
    pub(crate) fn new(events: &[Ev], cut: usize) -> Self {
        let mut events = events.to_vec();
        events.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        Self {
            events,
            cut,
            hidden: HashSet::new(),
            skipped: HashSet::new(),
            any_kind: false,
        }
    }

    pub(crate) fn hide(mut self, ids: impl IntoIterator<Item = EventId>) -> Self {
        self.hidden.extend(ids);
        self
    }

    pub(crate) fn skip(mut self, kinds: impl IntoIterator<Item = Kind>) -> Self {
        self.skipped.extend(kinds);
        self
    }

    /// The relay that ignores `kinds`. `drive` holds each event that a page returns inside the filter, so a walk of a
    /// kinds list skips every other kind there.
    pub(crate) fn any_kind(mut self) -> Self {
        self.any_kind = true;
        self
    }

    pub(crate) fn answer(&self, f: &Filter) -> Vec<(EventId, u64, Kind)> {
        let start = self.events.partition_point(|e| e.created_at > f.until);
        self.events[start..]
            .iter()
            .take_while(|e| e.created_at >= f.since)
            .filter(|e| !self.hidden.contains(&e.id))
            .filter(|e| self.any_kind || f.kinds.as_ref().is_none_or(|k| k.contains(&e.kind)))
            .take(f.limit.min(self.cut))
            .map(|e| (e.id, e.created_at, e.kind))
            .collect()
    }

    pub(crate) fn serves(&self, id: EventId) -> bool {
        self.events.iter().any(|e| e.id == id)
    }
}

/// What a walk knows of a relay whose probe got an event of it: it answers questions without ids.
pub(crate) const KNOWN: Seen = Seen {
    largest: Some(0),
    leaves_out: false,
};

/// A stop of the session at a step of the driver.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Stop {
    Silence,
    NoCredit,
    /// `CLOSED` with this text.
    Closed(&'static str),
    /// The host is paused.
    Refused,
    /// The page of the request at that step is this many events that fail admission.
    Rejected(usize),
    /// The 1% rule ended the session.
    Violation,
}

pub(crate) struct Run {
    /// Every id the walk kept: of no kind at `skip`.
    pub(crate) ids: HashSet<EventId>,
    pub(crate) outcome: Outcome,
    pub(crate) requests: Vec<Filter>,
    /// The stretches of the spot checks, with their results, in order.
    pub(crate) checks: Vec<(Window, CheckResult)>,
}

/// Events of the answer to `asked` that fail admission, with the times that they state.
pub(crate) fn rejects(asked: &Filter, stated: &[Option<u64>]) -> Rejects {
    let mut rejects = Rejects::of(asked.since, asked.until);
    stated.iter().for_each(|at| rejects.add(*at));
    rejects
}

/// Runs `walk` against `relay`, one of `KNOWN`, to its end. A spot check asks every known id of its stretch, of an asked kind, outside
/// its saturated seconds, that the walk did not return; it fails when the relay serves one by id. `stop` ends the
/// session at that step. Panics past `MAX_REQUESTS`.
pub(crate) fn drive(
    walk: Walk,
    relay: &FakeRelay,
    kinds: Option<&[Kind]>,
    known: &[Ev],
    stop: Option<(usize, Stop)>,
) -> Run {
    let mut walk = walk.knows(KNOWN);
    let mut ids = HashSet::new();
    // Every id that a page returned, of a kind at `skip` too.
    let mut returned = HashSet::new();
    let mut requests = Vec::new();
    let mut checks = Vec::new();
    for step in 0.. {
        if let Some((at, stop)) = stop
            && at == step
        {
            match stop {
                Stop::Silence => walk.on_break(),
                Stop::NoCredit => walk.on_no_credit(),
                Stop::Closed(text) => walk.on_closed(Closed::parse(text)),
                Stop::Refused => walk.on_refused(),
                Stop::Violation => walk.on_violation(),
                Stop::Rejected(n) => {
                    let Step::Request(asked) = walk.next() else {
                        panic!("no request at {at}")
                    };
                    walk.on_rejected(rejects(&asked, &vec![None; n]));
                    walk.on_page(&[], true);
                }
            }
        }
        match walk.next() {
            Step::Request(f) => {
                requests.push(f.clone());
                assert!(requests.len() <= MAX_REQUESTS, "in a loop at {f:?}");
                let page = relay.answer(&f);
                // Each event alone, then the `EOSE`, as the actor gives them: a page that arrives in parts is one page.
                let keep: Vec<Fate> = page
                    .iter()
                    .map(|&(id, created_at, kind)| {
                        if relay.skipped.contains(&kind) {
                            walk.on_skipped(id, created_at)
                        } else {
                            walk.on_page(&[(id, created_at, kind)], false)[0]
                        }
                    })
                    .collect();
                walk.on_page(&[], true);
                for (e, fate) in page.iter().zip(&keep) {
                    let of_another_kind =
                        relay.any_kind && f.kinds.as_ref().is_some_and(|k| !k.contains(&e.2));
                    if *fate == Fate::Out && of_another_kind {
                        continue;
                    }
                    assert_ne!(
                        *fate,
                        Fate::Out,
                        "an event inside the filter was dropped: {f:?}"
                    );
                    // Rule 2: only an id that an earlier page returned is dropped as seen.
                    assert!(
                        *fate == Fate::New || returned.contains(&e.0),
                        "a new id was dropped as seen: {f:?}"
                    );
                }
                returned.extend(page.iter().map(|e| e.0));
                ids.extend(
                    page.iter()
                        .filter(|e| !relay.skipped.contains(&e.2))
                        .map(|e| e.0),
                );
            }
            Step::Check { stretch, saturated } => {
                let served = known.iter().any(|e| {
                    (stretch.t_from..stretch.t_to).contains(&e.created_at)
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

/// The configuration of every property: the proptest default of 256 cases (docs/spec/code.md#unit), and a failing case
/// saved in `crates/net/proptest-regressions/<file>.txt`. The default place is beside the source file only under a crate
/// with `lib.rs` or `main.rs` above it, which a file of `tests/` does not have. Cargo runs a test in its package root.
pub(crate) fn config(file: &'static str) -> ProptestConfig {
    ProptestConfig {
        cases: 256,
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(file))),
        ..ProptestConfig::default()
    }
}

/// Up to 3,000 events in a day, crowded into few seconds and few kinds, so that boundary seconds, full seconds and
/// kinds that fill a page alone are common. The first 8 bytes of an id order the events of one second; the next 8 are
/// the event's place in the list, so a shrunk case keeps every id distinct.
pub(crate) fn relay_content() -> impl Strategy<Value = Vec<Ev>> {
    let seconds = prop_oneof![
        collection::vec(0..DAY, 1..=8),
        collection::vec(0..DAY, 1..3_000),
    ];
    (
        collection::vec((any::<u64>(), any::<usize>(), any::<u16>()), 0..3_000),
        seconds,
        1..=6u16,
    )
        .prop_map(|(items, seconds, kinds)| {
            items
                .into_iter()
                .zip(0u64..)
                .map(|((order, second, kind), n)| {
                    let mut id = [0u8; 32];
                    id[..8].copy_from_slice(&order.to_be_bytes());
                    id[8..16].copy_from_slice(&n.to_be_bytes());
                    Ev {
                        id: EventId(id),
                        created_at: seconds[second % seconds.len()],
                        kind: Kind(kind % kinds),
                    }
                })
                .collect()
        })
}

/// A page from 1 to 500, small in half the cases.
pub(crate) fn page() -> impl Strategy<Value = usize> {
    prop_oneof![1..=20usize, 1..=500usize]
}

/// The `since` and the `until` of a frame that a tap reads; `None`: it has not both.
pub(crate) fn times(text: &str) -> Option<(u64, u64)> {
    let of = |key: &str| {
        let digits = text.split_once(key)?.1;
        let end = digits.find(|c: char| !c.is_ascii_digit())?;
        digits[..end].parse().ok()
    };
    Some((of(r#""since":"#)?, of(r#""until":"#)?))
}

/// Every kind, or a part of the generated kinds.
pub(crate) fn kinds() -> impl Strategy<Value = Option<Vec<Kind>>> {
    prop_oneof![
        Just(None),
        any::<[bool; 6]>().prop_map(|asked| Some(
            (0..6u16)
                .filter(|k| asked[usize::from(*k)])
                .map(Kind)
                .collect()
        )),
    ]
}

/// A window inside the day, the whole day in a quarter of the cases.
pub(crate) fn window() -> impl Strategy<Value = Window> {
    prop_oneof![
        1 => Just(Window { t_from: 0, t_to: DAY }),
        3 => (0..=DAY, 0..=DAY).prop_map(|(a, b)| Window {
            t_from: a.min(b),
            t_to: a.max(b),
        }),
    ]
}

pub(crate) fn asked(e: &Ev, w: Window, kinds: Option<&[Kind]>) -> bool {
    (w.t_from..w.t_to).contains(&e.created_at) && kinds.is_none_or(|k| k.contains(&e.kind))
}
