//! Which relays history can give work to now (docs/spec/collect.md#limits, "History sockets"): one value for one choice
//! of the plan, of the probes, of the sweep or of the body fetch, from what the per-address table says of each relay
//! (`Table::reach`). A relay whose work would only wait for a connection has no way, so nothing that another relay could
//! use is held for it: no place of the pool, no month of the plan, no request of the fetch. No I/O and no clock.
//!
//! A place of the pool is free while no work uses it, also under an idle socket, which closes for the next dial. So a
//! choice that takes at most the free places never closes the socket of a relay with work left.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bigbrotr_core::RelayId;
use bigbrotr_net::addr::Reach;

/// The ways to the relays, and what `take` has not given out of the pool and of the connections of the hosts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ways {
    /// The places of the history pool that no work uses.
    places: usize,
    /// The relays with a way. Not in it: a relay with no actor, and one at `Reach::Wait`.
    relays: BTreeMap<RelayId, Way>,
    /// The relays whose history socket is in its visit.
    visits: BTreeSet<RelayId>,
    /// The new connections of the hour that each host has left for history.
    hosts: HashMap<String, usize>,
    /// The relays whose actor runs a session or a probe, and whether it does so for long: it does one thing at a time,
    /// so a body request would wait behind it.
    runs: BTreeMap<RelayId, bool>,
}

/// What more work for a relay takes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Way {
    /// Nothing: work of the relay uses a place already.
    Used,
    /// A place: its socket is open and idle.
    Open,
    /// A place and a new connection of this host.
    Dial(String),
}

impl Ways {
    /// A pool of `places` with no work.
    pub(crate) fn new(places: usize) -> Ways {
        Ways {
            places,
            ..Ways::default()
        }
    }

    /// History works on `relay`, on `host`: its work uses a place, or will once the dial that is on its way ends. Work
    /// that waits for a connection uses none, and more work would wait behind it.
    pub(crate) fn works(&mut self, relay: RelayId, reach: Reach, host: &str) {
        self.add(relay, reach, host);
        if let Some(way) = self.relays.get_mut(&relay)
            && let Way::Open | Way::Dial(_) = way
        {
            if let Way::Dial(host) = way
                && let Some(left) = self.hosts.get_mut(host)
            {
                *left = left.saturating_sub(1);
            }
            *way = Way::Used;
            self.places = self.places.saturating_sub(1);
        }
    }

    /// `relay`, on `host`, has an actor and can get work.
    pub(crate) fn add(&mut self, relay: RelayId, reach: Reach, host: &str) {
        if self.relays.contains_key(&relay) {
            return;
        }
        let way = match reach {
            Reach::Wait => return,
            Reach::Visit | Reach::Open => Way::Open,
            Reach::Dial(left) => {
                self.hosts.entry(host.to_owned()).or_insert(left);
                Way::Dial(host.to_owned())
            }
        };
        if reach == Reach::Visit {
            self.visits.insert(relay);
        }
        self.relays.insert(relay, way);
    }

    /// The actors of these relays run a session or a probe; `true`: for long.
    pub(crate) fn run(&mut self, relays: BTreeMap<RelayId, bool>) {
        self.runs = relays;
    }

    /// The relays of `run`.
    pub(crate) fn running(&self) -> &BTreeMap<RelayId, bool> {
        &self.runs
    }

    /// Leaves `n` of the free places to other work.
    pub(crate) fn keep(&mut self, n: usize) {
        self.places = self.places.saturating_sub(n);
    }

    /// The places that no work uses.
    pub(crate) fn places(&self) -> usize {
        self.places
    }

    /// Whether the history socket of `relay` is in its visit.
    pub(crate) fn visits(&self, relay: RelayId) -> bool {
        self.visits.contains(&relay)
    }

    /// Whether work for `relay` can go out now or once a place is free: it does not wait for a connection.
    pub(crate) fn can(&self, relay: RelayId) -> bool {
        match self.relays.get(&relay) {
            None => false,
            Some(Way::Used | Way::Open) => true,
            Some(Way::Dial(host)) => self.hosts.get(host).is_some_and(|left| *left > 0),
        }
    }

    /// Whether `take` would give work for `relay` out.
    pub(crate) fn fits(&self, relay: RelayId) -> bool {
        self.can(relay) && (self.places > 0 || self.relays.get(&relay) == Some(&Way::Used))
    }

    /// Gives work for `relay` out, when it fits; whether it did.
    pub(crate) fn take(&mut self, relay: RelayId) -> bool {
        if !self.fits(relay) {
            return false;
        }
        let Some(way) = self.relays.get_mut(&relay) else {
            return false;
        };
        let was = std::mem::replace(way, Way::Used);
        if let Way::Dial(host) = &was
            && let Some(left) = self.hosts.get_mut(host)
        {
            *left -= 1;
        }
        if was != Way::Used {
            self.places -= 1;
        }
        true
    }

    /// Relays 0 to 999 with an open socket each, and `places` free.
    #[cfg(test)]
    pub(crate) fn free(places: usize) -> Ways {
        Ways::open(places, (0..1_000).map(RelayId))
    }

    /// `relays` with an open socket each, and `places` free.
    #[cfg(test)]
    pub(crate) fn open(places: usize, relays: impl IntoIterator<Item = RelayId>) -> Ways {
        let mut ways = Ways::new(places);
        for relay in relays {
            ways.add(relay, Reach::Open, "");
        }
        ways
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::RelayId;
    use bigbrotr_net::addr::Reach;

    use super::Ways;

    const A: RelayId = RelayId(1);
    const B: RelayId = RelayId(2);
    const C: RelayId = RelayId(3);

    // Property: a relay at work uses one place, also with work of two kinds, and more work for it takes nothing more; an
    // idle socket and a dial take a place each, and a relay that takes no more finds none left. Source of truth:
    // docs/spec/collect.md#limits ("History sockets"), the places by hand. Hostile: more relays at work than places, after
    // the pool became smaller.
    #[test]
    fn one_place_for_each_relay() {
        let mut ways = Ways::new(2);
        ways.works(A, Reach::Visit, "a");
        ways.works(A, Reach::Visit, "a");
        ways.add(A, Reach::Visit, "a");
        ways.add(B, Reach::Open, "b");
        ways.add(C, Reach::Dial(5), "c");
        assert_eq!(ways.places(), 1);
        assert!(ways.visits(A) && !ways.visits(B));
        assert!(ways.take(B));
        assert_eq!(ways.places(), 0);
        assert!(!ways.take(C) && ways.can(C), "it only waits for a place");
        assert!(ways.take(A) && ways.take(B), "at work already");

        let mut ways = Ways::new(1);
        ways.works(A, Reach::Open, "a");
        ways.works(B, Reach::Open, "b");
        assert_eq!(ways.places(), 0);
        assert!(ways.take(A) && ways.take(B));
    }

    // Property: work that waits for a connection uses no place, and its relay gets no more work; a relay with no actor,
    // which nobody adds, gets none. Source of truth: as above.
    #[test]
    fn a_relay_that_waits_has_no_way() {
        let mut ways = Ways::new(1);
        ways.works(A, Reach::Wait, "a");
        ways.add(B, Reach::Wait, "b");
        for relay in [A, B, C] {
            assert!(!ways.can(relay) && !ways.fits(relay) && !ways.take(relay));
        }
        assert_eq!(ways.places(), 1);
    }

    // Property: a host gives as many relays a new connection as it has left, less the dials that are on their way; a relay
    // past them can be asked only when it has a socket. Source of truth: docs/spec/collect.md#limits (the new connections
    // of a host), the relays by hand. Race: a dial on its way that the table has not counted.
    #[test]
    fn a_host_gives_what_it_has_left() {
        let host = |given: usize, left: usize| {
            let mut ways = Ways::new(100);
            for n in 0..given {
                let relay = RelayId(u32::try_from(n).unwrap());
                ways.works(relay, Reach::Dial(left), "host");
            }
            for n in 100..110 {
                ways.add(RelayId(n), Reach::Dial(left), "host");
            }
            ways.add(RelayId(200), Reach::Open, "host");
            ways.add(RelayId(201), Reach::Dial(1), "another");
            let took = (100..110).filter(|n| ways.take(RelayId(*n))).count();
            assert!(ways.take(RelayId(200)) && ways.take(RelayId(201)));
            took
        };
        assert_eq!(host(0, 3), 3);
        assert_eq!(host(2, 3), 1);
        assert_eq!(host(3, 3), 0);
        assert_eq!(host(5, 3), 0);
    }
}
