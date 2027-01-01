//! The live budget (docs/spec/collect.md#relays, "The live budget. No rotation"): which of the relays that collect
//! reads hold a live socket, and why each other one does not; and the order in which they connect (`turns`). The relays
//! that the traffic limit takes out come from `live_cap`. Pure: the history runner gives it what it knows of the relays
//! at each read of the registry, and starts and stops the live parts that it says.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;

use bigbrotr_core::RelayId;
use bigbrotr_net::actor::status::NoLive;

use crate::settings::fit::Demand;

/// What the placement knows of a relay with regard to live sockets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// It holds a live place: its live socket is on this address, or was at its last connection. `None`: no address
    /// that a cap holds (it has not connected yet, a CDN, a proxy).
    Live(Option<IpAddr>),
    /// No dial of this run said that its addresses are full.
    Free,
    /// Its dial found no live place on any of its addresses, which are these; none while they are looked up.
    Full(Vec<IpAddr>),
}

/// A relay that collect reads now.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Candidate {
    pub(super) relay: RelayId,
    pub(super) standing: Standing,
    /// Its share of the last 7 days (`flow::Shares::week`); 0 with no sample.
    pub(super) alone: f64,
    /// Its line in the seed list.
    pub(super) seed: Option<usize>,
    /// What it refuses of what live asks: a live place would stay empty (docs/spec/collect.md#no-live).
    pub(super) refuses: Option<NoLive>,
    /// A relay of its own, as far as anybody can tell (`core::same_relay`).
    pub(super) is_known: bool,
}

/// Why a relay has socket state `revisit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reason {
    /// The collect share holds no more live sockets.
    LiveBudget,
    /// Each of its addresses has all its live sockets: more memory gives it none.
    AddressCap,
    /// `transfer_per_month` has no bytes for its live traffic: it gives its socket back.
    TrafficLimit,
    /// It refuses what live asks: it gives its place back until a probe says otherwise.
    Refuses(NoLive),
}

impl Reason {
    /// The words of docs/spec/collect.md#relays, rule 3.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Reason::LiveBudget => "live budget",
            Reason::AddressCap => "address cap",
            Reason::TrafficLimit => "traffic limit",
            Reason::Refuses(NoLive::AuthRequired) => "auth required",
            Reason::Refuses(NoLive::Blocked) => "blocked",
        }
    }
}

/// The relays with a live place, and the others, each with its reason.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Placement {
    pub(super) live: BTreeSet<RelayId>,
    pub(super) revisit: BTreeMap<RelayId, Reason>,
}

/// The placement of `candidates` with at most `budget` live sockets in all and `per_address` on one address. A relay that
/// refuses what live asks, or that the traffic limit takes out (`is_out`), has no place. Any other one that holds a place
/// keeps it, whatever comes, also past a budget that a new start made smaller. A free place goes to one that is a relay of
/// its own for all that is known, then to the highest `alone`,
/// then in the order of the seed list, relays outside it last, then by relay id. A relay whose addresses are all full takes
/// none, so the next one gets it.
pub(super) fn place(
    candidates: &[Candidate],
    is_out: impl Fn(RelayId) -> bool,
    budget: usize,
    per_address: usize,
) -> Placement {
    let mut placed = Placement::default();
    let mut on: HashMap<IpAddr, usize> = HashMap::new();
    let mut waits = Vec::new();
    for c in candidates {
        let of_traffic = || is_out(c.relay).then_some(Reason::TrafficLimit);
        if let Some(why) = c.refuses.map(Reason::Refuses).or_else(of_traffic) {
            placed.revisit.insert(c.relay, why);
            continue;
        }
        match &c.standing {
            Standing::Live(address) => {
                placed.live.insert(c.relay);
                if let Some(a) = address {
                    *on.entry(*a).or_default() += 1;
                }
            }
            Standing::Free | Standing::Full(_) => waits.push(c),
        }
    }
    let line = |c: &Candidate| c.seed.unwrap_or(usize::MAX);
    waits.sort_by(|a, b| {
        (b.is_known.cmp(&a.is_known))
            .then_with(|| b.alone.total_cmp(&a.alone))
            .then_with(|| line(a).cmp(&line(b)))
            .then_with(|| a.relay.cmp(&b.relay))
    });
    for c in waits {
        let room = match &c.standing {
            Standing::Full(addresses) => {
                let free = |a: &&IpAddr| on.get(*a).copied().unwrap_or(0) < per_address;
                let Some(a) = addresses.iter().find(free) else {
                    placed.revisit.insert(c.relay, Reason::AddressCap);
                    continue;
                };
                Some(*a)
            }
            Standing::Live(_) | Standing::Free => None,
        };
        if placed.live.len() >= budget {
            placed.revisit.insert(c.relay, Reason::LiveBudget);
            continue;
        }
        placed.live.insert(c.relay);
        if let Some(a) = room {
            *on.entry(a).or_default() += 1;
        }
    }
    placed
}

/// What the connections are for: the relays of `candidates` that would have a live place under a budget with no end, those
/// that have one, and every one for history. A relay that refuses what live asks, that is out for the traffic limit, or
/// whose addresses are full, takes no place, so history has it.
pub(super) fn demand(
    candidates: &[Candidate],
    is_out: impl Fn(RelayId) -> bool,
    per_address: usize,
) -> Demand {
    let placed = place(candidates, is_out, usize::MAX, per_address);
    let held =
        |c: &&Candidate| matches!(c.standing, Standing::Live(_)) && placed.live.contains(&c.relay);
    let count = |n| u64::try_from(n).unwrap_or(u64::MAX);
    Demand {
        live: count(placed.live.len()),
        live_held: count(candidates.iter().filter(held).count()),
        history: count(candidates.len()),
    }
}

/// What decides when a relay connects (docs/spec/collect.md#limits, "The order of the turns").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Given {
    pub(super) relay: RelayId,
    /// The events dated the last closed day that it gave on that day; 0 with no such number.
    pub(super) events: u64,
    /// Its line in the seed list.
    pub(super) seed: Option<usize>,
}

/// The order of `relays` in the turns of the pace: the most events first, then the order of the seed list, relays
/// outside it last, then by relay id.
pub(super) fn turns(mut relays: Vec<Given>) -> Vec<RelayId> {
    relays.sort_by_key(|r| (Reverse(r.events), r.seed.unwrap_or(usize::MAX), r.relay));
    relays.into_iter().map(|r| r.relay).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::net::Ipv4Addr;

    use super::*;
    use bigbrotr_core::service::Service;

    use crate::settings::defaults;
    use crate::settings::fit::{self, Layout, Split};

    const A: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
    const B: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 2));

    fn relay(id: u32, standing: Standing, alone: f64, seed: Option<usize>) -> Candidate {
        Candidate {
            relay: RelayId(id),
            standing,
            alone,
            seed,
            refuses: None,
            is_known: true,
        }
    }

    fn free(id: u32, alone: f64, seed: Option<usize>) -> Candidate {
        relay(id, Standing::Free, alone, seed)
    }

    // Property: a case table of the live budget: the relays with a live place and the reason of each other one. Source
    // of truth: docs/spec/collect.md#relays, rules 1 to 3 (a relay with a live socket keeps it; a free place goes to
    // the highest share of the last 7 days, then in the order of the seed list, then by relay id; the reasons `live
    // budget` and `address cap`); the sets by hand. Restricted: a budget of 0, and one smaller than the places in use.
    // Hostile: a relay on a full address with the highest share takes no place from the others.
    #[test]
    fn live_budget_order() {
        use Reason::{AddressCap, LiveBudget, TrafficLimit};
        struct Case {
            name: &'static str,
            candidates: Vec<Candidate>,
            budget: usize,
            live: &'static [u32],
            revisit: &'static [(u32, Reason)],
        }
        let cases = [
            Case {
                name: "no relay",
                candidates: vec![],
                budget: 5,
                live: &[],
                revisit: &[],
            },
            Case {
                name: "room for all",
                candidates: vec![free(1, 0.0, None), free(2, 0.0, None)],
                budget: 2,
                live: &[1, 2],
                revisit: &[],
            },
            Case {
                name: "a budget of 0",
                candidates: vec![free(1, 0.9, Some(1))],
                budget: 0,
                live: &[],
                revisit: &[(1, LiveBudget)],
            },
            Case {
                name: "the share before the seed list",
                candidates: vec![
                    free(1, 0.0, Some(1)),
                    free(2, 0.1, Some(9)),
                    free(3, 0.2, None),
                ],
                budget: 2,
                live: &[2, 3],
                revisit: &[(1, LiveBudget)],
            },
            Case {
                name: "the seed list at the same share, a relay outside it last",
                candidates: vec![
                    free(1, 0.0, None),
                    free(2, 0.0, Some(7)),
                    free(3, 0.0, Some(2)),
                ],
                budget: 2,
                live: &[2, 3],
                revisit: &[(1, LiveBudget)],
            },
            Case {
                name: "the relay id at the same line",
                candidates: vec![free(9, 0.0, None), free(4, 0.0, None), free(6, 0.0, None)],
                budget: 1,
                live: &[4],
                revisit: &[(6, LiveBudget), (9, LiveBudget)],
            },
            Case {
                name: "a place in use stays, whatever comes",
                candidates: vec![
                    relay(5, Standing::Live(Some(A)), 0.0, None),
                    free(1, 1.0, Some(1)),
                ],
                budget: 1,
                live: &[5],
                revisit: &[(1, LiveBudget)],
            },
            Case {
                name: "a smaller budget takes no place back",
                candidates: vec![
                    relay(1, Standing::Live(None), 0.0, None),
                    relay(2, Standing::Live(Some(A)), 0.0, None),
                    free(3, 1.0, Some(1)),
                ],
                budget: 1,
                live: &[1, 2],
                revisit: &[(3, LiveBudget)],
            },
            Case {
                name: "one that refuses what live asks gives its place to the next",
                candidates: vec![
                    Candidate {
                        refuses: Some(NoLive::AuthRequired),
                        ..relay(1, Standing::Live(Some(A)), 1.0, Some(1))
                    },
                    relay(2, Standing::Live(None), 0.0, None),
                    free(3, 0.0, Some(3)),
                    free(4, 0.0, None),
                    Candidate {
                        refuses: Some(NoLive::Blocked),
                        ..free(5, 1.0, Some(2))
                    },
                ],
                budget: 2,
                live: &[2, 3],
                revisit: &[
                    (1, Reason::Refuses(NoLive::AuthRequired)),
                    (4, LiveBudget),
                    (5, Reason::Refuses(NoLive::Blocked)),
                ],
            },
            Case {
                name: "full addresses take no place, so the next relay gets it",
                candidates: vec![
                    relay(1, Standing::Live(Some(A)), 0.0, None),
                    relay(2, Standing::Live(Some(A)), 0.0, None),
                    relay(3, Standing::Full(vec![A]), 1.0, Some(1)),
                    free(4, 0.0, None),
                ],
                budget: 3,
                live: &[1, 2, 4],
                revisit: &[(3, AddressCap)],
            },
            Case {
                name: "an address with room again, up to its cap",
                candidates: vec![
                    relay(1, Standing::Live(Some(A)), 0.0, None),
                    relay(2, Standing::Full(vec![A]), 0.1, None),
                    relay(3, Standing::Full(vec![A]), 0.2, None),
                    relay(4, Standing::Full(vec![A, B]), 0.0, None),
                ],
                budget: 9,
                live: &[1, 3, 4],
                revisit: &[(2, AddressCap)],
            },
            Case {
                name: "addresses not known yet",
                candidates: vec![relay(1, Standing::Full(vec![]), 1.0, Some(1))],
                budget: 9,
                live: &[],
                revisit: &[(1, AddressCap)],
            },
            Case {
                name: "the address before the budget: more memory gives it none",
                candidates: vec![
                    relay(1, Standing::Live(Some(A)), 0.0, None),
                    relay(2, Standing::Live(Some(A)), 0.0, None),
                    relay(3, Standing::Full(vec![A]), 0.0, None),
                    relay(4, Standing::Full(vec![B]), 0.0, None),
                ],
                budget: 2,
                live: &[1, 2],
                revisit: &[(3, AddressCap), (4, LiveBudget)],
            },
        ];
        for c in cases {
            let want = Placement {
                live: c.live.iter().map(|&r| RelayId(r)).collect(),
                revisit: c
                    .revisit
                    .iter()
                    .map(|&(r, why)| (RelayId(r), why))
                    .collect(),
            };
            let none = |_| false;
            assert_eq!(place(&c.candidates, none, c.budget, 2), want, "{}", c.name);
            // The order in which the registry gives the relays changes nothing.
            let reversed: Vec<Candidate> = c.candidates.into_iter().rev().collect();
            assert_eq!(
                place(&reversed, none, c.budget, 2),
                want,
                "{}, reversed",
                c.name
            );
        }
        // A relay that the traffic limit takes out gives its place to the next one, also a place in use.
        let held = relay(1, Standing::Live(None), 0.9, Some(1));
        let three = [held, free(2, 0.5, None), free(3, 0.1, None)];
        let placed = place(&three, |r| r == RelayId(1), 1, 2);
        assert_eq!(placed.live, [RelayId(2)].into());
        let revisit = [(RelayId(1), TrafficLimit), (RelayId(3), LiveBudget)];
        assert_eq!(placed.revisit, revisit.into());
        assert_eq!(LiveBudget.as_str(), "live budget");
        assert_eq!(AddressCap.as_str(), "address cap");
    }

    // Property: the relays connect in the order of the events of the last closed day, those with an equal number and those
    // with none in the order of the seed list, then those outside it, by relay id; before the first closed day the seed
    // list alone decides. Source of truth: docs/spec/collect.md#limits, "The order of the turns"; the orders by hand.
    #[test]
    fn turns_go_to_the_relays_that_give_most() {
        let given = |id, events, seed| Given {
            relay: RelayId(id),
            events,
            seed,
        };
        let cases: [(&str, Vec<Given>, &[u32]); 4] = [
            ("no relay", vec![], &[]),
            (
                "no number stored",
                vec![
                    given(1, 0, None),
                    given(2, 0, Some(9)),
                    given(3, 0, Some(4)),
                ],
                &[3, 2, 1],
            ),
            (
                "the number before the list, also of a relay outside it",
                vec![
                    given(1, 5, Some(1)),
                    given(2, 0, Some(2)),
                    given(3, 700, None),
                    given(4, 0, None),
                    given(5, 80, Some(3)),
                ],
                &[3, 5, 1, 2, 4],
            ),
            (
                "equal numbers",
                vec![
                    given(9, 5, None),
                    given(7, 5, None),
                    given(8, 5, Some(2)),
                    given(6, u64::MAX, None),
                ],
                &[6, 8, 7, 9],
            ),
        ];
        for (name, relays, want) in cases {
            let want: Vec<RelayId> = want.iter().map(|&r| RelayId(r)).collect();
            let reversed = relays.iter().rev().copied().collect();
            assert_eq!(turns(relays), want, "{name}");
            assert_eq!(turns(reversed), want, "{name}, reversed");
        }
    }

    // relays::places_that_no_relay_can_take. Property (#2955): a relay whose addresses are full, or that the traffic limit
    // takes out, asks for no live place, so where the room is short history has what it leaves; one with a second address
    // that has room asks for one, and so does one that no dial has tried. Source of truth: docs/spec/flow.md#sizes-follow; by
    // hand, 1,300 relays in a room of 1,200 with 32 places on an address.
    #[test]
    fn places_that_no_relay_can_take() {
        let mut relays: Vec<Candidate> = (1..=32)
            .map(|id| relay(id, Standing::Live(Some(A)), 0.0, None))
            .collect();
        relays.extend((33..=332).map(|id| relay(id, Standing::Full(vec![A]), 0.0, None)));
        relays.push(relay(333, Standing::Full(vec![A, B]), 0.0, None));
        relays.push(relay(334, Standing::Live(None), 0.0, None));
        relays.extend((335..=1_300).map(|id| relay(id, Standing::Free, 0.0, None)));
        let asks = demand(&relays, |r| r.0 >= 1_299, 32);
        let want = Demand {
            live: 32 + 1 + 1 + 964,
            live_held: 33,
            history: 1_300,
        };
        assert_eq!(asks, want);
        let share = fit::CollectShare {
            bytes: fit::part_for(1_200),
            bandwidth: Some(5_000_000),
            connections: None,
        };
        let c = share.split(asks);
        assert_eq!((c.live, c.history_pool), (998, 202));
        assert_eq!(share.split(Demand::of(1_300)).history_pool, 20);
        // The first looks of an installation that knows no relay go out on these; live gives none of its own to them.
        assert_eq!(share.split(Demand::of(0)).history_pool, 20);
        let few = fit::CollectShare {
            connections: Some(20),
            ..share
        };
        let c = few.split(Demand::of(3));
        assert_eq!((c.live, c.history_pool), (3, 17));
        // One place on the address is free again: the first of those that wait for it asks for it.
        relays.remove(0);
        assert_eq!(demand(&relays, |r| r.0 >= 1_299, 32).live, want.live);
        // A live relay that the limit takes out holds no place.
        assert_eq!(demand(&relays, |r| r.0 == 334, 32).live_held, 31);
    }

    // Property: at "3GB", 5 MB/s and 1,812 active relays, the first 107 of the seed list hold a live socket beside a
    // history pool of 20, and each other relay is in `revisit` for the live budget. Source of truth: the worked case
    // "the smallest memory, discovered" and the test sentence of docs/spec/config.md#shares, by hand. Restricted: a
    // machine that holds less than half of the relays live.
    #[test]
    fn live_first_under_memory() {
        let share = fit::CollectShare {
            bytes: Split::of(3_000_000_000, &Layout::of(defaults())).part(Service::Collect),
            bandwidth: Some(5_000_000),
            connections: None,
        };
        let sockets = share.split(Demand::of(1_812));
        assert_eq!((sockets.live, sockets.history_pool), (107, 20));
        // The registry ids go against the order of the seed list.
        let relays: Vec<Candidate> = (1..=1_812)
            .map(|line| free(2_000 - u32::try_from(line).unwrap(), 0.0, Some(line)))
            .collect();
        let placed = place(&relays, |_| false, 107, 32);
        let first: BTreeSet<RelayId> = relays[..107].iter().map(|c| c.relay).collect();
        assert_eq!(placed.live, first);
        assert_eq!(placed.revisit.len(), 1_705);
        assert!(placed.revisit.values().all(|r| *r == Reason::LiveBudget));
    }
}
