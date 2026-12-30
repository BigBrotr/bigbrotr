//! The part of the census in the new connections of a host in a UTC hour (docs/spec/census.md#host-part), counted in
//! memory: a restart begins the hour again, and the 60 of all roles hold through it in PostgreSQL.
//!
//! The checks of the `active` relays take what the plan of the host gives them (`core::pace::HostPlan`). The rest is for
//! everything else, by turns: a unit of it (`Unit`) is one attempt with all its connections. One is open at a time, so
//! an hour passes the part by the end of one unit at most.
//!
//! On a host of the user (`OwnHosts`) the plan has no part: its connections do not count, and the whole part is for the
//! units. Anybody can announce a path on that host, so an attempt on a candidate waits there as on any other.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bigbrotr_core::pace::{HostPlan, OwnHosts};

use crate::judge::Judge;

const HOUR_MS: i64 = 3_600_000;
/// A use of the rest that had no room holds its place in the order this long: it asks again in the next round or pass,
/// 5 min later, or it has nothing left to ask.
const WAITS_MS: i64 = 900_000;

/// What takes a unit of the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Use {
    /// The check of a `dormant` relay.
    Dormant,
    /// An attempt on a candidate, with its alias test.
    Validation,
    /// A test of the alias test of a relay or of an endpoint.
    Alias,
    Ssl,
    Probe,
    /// A redirect of a `GET`, on the host that it leads to.
    Redirect,
    /// The subscription of the census on a relay that names others.
    Discovery,
}

/// How a connection counts in the part of its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Share {
    /// Planned: a check or a `GET` of an `active` relay.
    Plan,
    /// A further connection of a unit that is open.
    Unit,
    /// None: a probe of the canary, or an event to a publish relay.
    Outside,
}

#[derive(Debug, Default)]
struct Host {
    hour: i64,
    /// The connections of the hour, and those of them that are not planned.
    all: u32,
    rest: u32,
    /// A unit of the rest is open.
    open: bool,
    /// The time of the last unit of each use, and the uses that found no room since, each with the time it asked last.
    served: HashMap<Use, i64>,
    waits: HashMap<Use, i64>,
}

impl Host {
    /// The host in the hour of `at_ms`.
    fn at(&mut self, at_ms: i64) -> &mut Host {
        let hour = at_ms.div_euclid(HOUR_MS);
        if self.hour != hour {
            (self.hour, self.all, self.rest) = (hour, 0, 0);
        }
        self
    }
}

#[derive(Debug, Default)]
struct Hosts {
    /// The rest of the part of each host with `active` relays; another host has the whole part.
    rest: HashMap<String, u32>,
    spent: HashMap<String, Host>,
}

/// The hosts of a census run.
#[derive(Debug)]
pub(crate) struct Parts {
    part: u32,
    own: OwnHosts,
    hosts: Arc<Mutex<Hosts>>,
}

/// An open unit of the rest of a host; its drop ends it. The default one is of no host.
#[derive(Debug, Default)]
pub struct Unit {
    host: String,
    hosts: Arc<Mutex<Hosts>>,
}

impl Drop for Unit {
    fn drop(&mut self) {
        if let Some(host) = locked(&self.hosts).spent.get_mut(&self.host) {
            host.open = false;
        }
    }
}

fn locked(hosts: &Mutex<Hosts>) -> MutexGuard<'_, Hosts> {
    hosts.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Parts {
    /// `part`: the connections of an hour that the census opens to a host at most (`core::pace::host_part`).
    pub(crate) fn new(part: u32) -> Parts {
        Parts {
            part,
            own: OwnHosts::default(),
            hosts: Arc::default(),
        }
    }

    /// A judge that knows no relay yet and plans the hosts as the checks do.
    pub(crate) fn judge(&self) -> Judge {
        Judge::new(self.part, self.own.clone())
    }

    /// The same part, with the hosts of the user.
    pub(crate) fn with_own(self, own: OwnHosts) -> Parts {
        Parts { own, ..self }
    }

    /// The plan of `host` with `active` relays.
    pub(crate) fn plan(&self, host: &str, active: u64) -> HostPlan {
        self.own.plan(host, active, self.part)
    }

    /// The `active` relays of each host from the round at `at_ms` on. Forgets the hosts with nothing in this hour.
    pub(crate) fn planned(&self, active: &HashMap<&str, u64>, at_ms: i64) {
        let hour = at_ms.div_euclid(HOUR_MS);
        let mut hosts = locked(&self.hosts);
        hosts.rest = active
            .iter()
            .map(|(host, n)| ((*host).to_owned(), self.plan(host, *n).rest))
            .collect();
        hosts.spent.retain(|_, h| {
            h.open || h.hour == hour || h.waits.values().any(|w| at_ms - w < WAITS_MS)
        });
    }

    /// Counts one connection to `host` at `at_ms`; `false`: it is planned, and the part of the hour is spent.
    pub(crate) fn count(&self, host: &str, share: Share, at_ms: i64) -> bool {
        if share == Share::Outside || (share == Share::Plan && self.own.has(host)) {
            return true;
        }
        let mut hosts = locked(&self.hosts);
        let h = hosts.spent.entry(host.to_owned()).or_default().at(at_ms);
        if share == Share::Plan && h.all >= self.part {
            return false;
        }
        h.all += 1;
        h.rest += u32::from(share == Share::Unit);
        true
    }

    /// Opens a unit of the rest of `host` for `what` at `at_ms`; its connections count with `Share::Unit`. `None`: the
    /// hour has no room for one, another one is open, or a use waits that had its last one before that of `what`.
    pub(crate) fn unit(&self, host: &str, what: Use, at_ms: i64) -> Option<Unit> {
        let mut hosts = locked(&self.hosts);
        let rest = hosts.rest.get(host).copied().unwrap_or(self.part);
        let h = hosts.spent.entry(host.to_owned()).or_default().at(at_ms);
        h.waits.retain(|_, w| at_ms - *w < WAITS_MS);
        let yields = h
            .waits
            .keys()
            .any(|w| h.served.get(w) < h.served.get(&what));
        if h.open || yields || h.rest >= rest || h.all >= self.part {
            h.waits.insert(what, at_ms);
            return None;
        }
        h.waits.remove(&what);
        h.open = true;
        h.served.insert(what, at_ms);
        Some(Unit {
            host: host.to_owned(),
            hosts: Arc::clone(&self.hosts),
        })
    }

    /// The unit of the next connection of an attempt, to `host`: `open`, that of the connection before, on the same host,
    /// where another use can wait by now, else a new one.
    pub(crate) fn goes_on(
        &self,
        open: Option<Unit>,
        host: &str,
        what: Use,
        at_ms: i64,
    ) -> Option<Unit> {
        open.filter(|u| u.host == host)
            .or_else(|| self.unit(host, what, at_ms))
    }

    /// The hosts that have no room for a unit in the hour of `at_ms`.
    pub(crate) fn full(&self, at_ms: i64) -> Vec<String> {
        let hour = at_ms.div_euclid(HOUR_MS);
        let hosts = locked(&self.hosts);
        let spent = hosts.spent.iter().filter(|(_, h)| h.hour == hour);
        spent
            .filter(|(name, h)| {
                let rest = hosts.rest.get(*name).copied().unwrap_or(self.part);
                h.rest >= rest || h.all >= self.part
            })
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const T: i64 = 1_796_853_600_000;
    const MIN: i64 = 60_000;

    // Property: of the 10 of an hour the plan of 5 relays leaves 4 to units; the plan goes on to 10; one unit is open
    // at a time and ends whatever it takes; the next hour starts anew. A host with no `active` relay gives units the
    // whole part. Source of truth: docs/spec/census.md#host-part ("The rest is for everything else"), worked out by
    // hand: 5 relays, an interval of 1 h, 5 checks and 5/6 of a `GET` an hour, so 4 are left.
    #[test]
    fn plan_and_rest() {
        let parts = Parts::new(10);
        parts.planned(&HashMap::from([("h", 5)]), T);
        let unit = parts.unit("h", Use::Validation, T).unwrap();
        assert!(parts.unit("h", Use::Dormant, T).is_none(), "one at a time");
        for _ in 0..3 {
            assert!(parts.count("h", Share::Unit, T));
        }
        drop(unit);
        assert!(parts.full(T).is_empty());
        let unit = parts.unit("h", Use::Dormant, T + MIN).unwrap();
        for _ in 0..2 {
            assert!(parts.count("h", Share::Unit, T + MIN), "a unit ends");
        }
        drop(unit);
        assert_eq!(parts.full(T + MIN), ["h"]);
        assert!(parts.unit("h", Use::Ssl, T + MIN).is_none());
        for _ in 0..5 {
            assert!(parts.count("h", Share::Plan, T + MIN));
        }
        assert!(!parts.count("h", Share::Plan, T + MIN), "10 are spent");
        assert!(parts.count("h", Share::Outside, T + MIN));
        assert!(parts.count("h", Share::Plan, T + 60 * MIN));
        assert!(parts.full(T + 60 * MIN).is_empty());

        for i in 0..10 {
            let _unit = parts.unit("free", Use::Validation, T + i).unwrap();
            assert!(parts.count("free", Share::Unit, T + i));
        }
        assert!(parts.unit("free", Use::Validation, T + 10).is_none());
    }

    // Property: an attempt with a redirect goes on in its unit on the same host, also when another use began to wait
    // there meanwhile; on another host it takes its turn, and leaves the first one free. Source of truth:
    // docs/spec/census.md#host-part ("with all its connections", "by turns when more than one of them waits").
    #[test]
    fn a_redirect_goes_on_in_its_unit() {
        let parts = Parts::new(10);
        let first = parts.unit("h", Use::Discovery, T);
        assert!(
            parts.unit("h", Use::Validation, T).is_none(),
            "one at a time"
        );
        let second = parts.goes_on(first, "h", Use::Discovery, T);
        assert!(second.is_some());
        let away = parts.goes_on(second, "other", Use::Discovery, T);
        assert!(away.is_some());
        assert!(
            parts.unit("h", Use::Discovery, T).is_none(),
            "validation waits"
        );
        assert!(parts.unit("h", Use::Validation, T).is_some());
        assert!(parts.unit("other", Use::Validation, T).is_none());
    }

    // Property: on a host of the user the planned connections have no bound and leave the units the whole part, which
    // bounds the attempts on candidates as on any other host; its relays are planned each as if it stood alone. Another
    // host has its limits. Source of truth: docs/spec/collect.md#own-hosts.
    #[test]
    fn own_hosts_plan_freely() {
        let parts = Parts::new(10).with_own(OwnHosts::new(["mine".to_owned()]));
        parts.planned(&HashMap::from([("mine", 40), ("other", 40)]), T);
        for _ in 0..500 {
            assert!(parts.count("mine", Share::Plan, T));
        }
        for i in 0..10 {
            let _unit = parts.unit("mine", Use::Validation, T + i).unwrap();
            assert!(parts.count("mine", Share::Unit, T + i));
        }
        assert!(parts.unit("mine", Use::Validation, T + 10).is_none());
        assert_eq!(parts.full(T + 10), ["mine"]);
        assert_eq!(parts.plan("mine", 40).interval_s, 1_800);
        assert_eq!(parts.plan("other", 40).interval_s, 27_000);
        assert_eq!(
            (0..11)
                .filter(|_| parts.count("other", Share::Plan, T))
                .count(),
            10
        );
    }

    // Property: two uses that both wait take the rest by turns, whichever asks first; a use that asks no more loses its
    // place after 15 min; a third one that asks less often, as an `ssl` check does, has its turn too. Source of truth:
    // docs/spec/census.md#host-part ("by turns when more than one of them waits").
    #[test]
    fn by_turns() {
        let parts = Parts::new(10);
        parts.planned(&HashMap::from([("h", 5)]), T);
        let one = |what, at| {
            let unit = parts.unit("h", what, at);
            unit.is_some_and(|_unit| {
                for _ in 0..4 {
                    parts.count("h", Share::Unit, at);
                }
                true
            })
        };
        let mut got = Vec::new();
        for hour in 0..4 {
            for round in 0..12 {
                let at = T + (hour * 60 + round * 5) * MIN;
                for what in [Use::Validation, Use::Dormant] {
                    if one(what, at) {
                        got.push(what);
                    }
                }
            }
        }
        let turns = [Use::Validation, Use::Dormant, Use::Validation, Use::Dormant];
        assert_eq!(got, turns);

        let alone = T + 240 * MIN;
        assert!(!one(Use::Dormant, alone), "the candidates wait");
        assert!(one(Use::Dormant, alone + 15 * MIN));

        let mut got = Vec::new();
        for round in 0..36 {
            let at = T + (24 * 60 + round * 5) * MIN;
            for what in [Use::Validation, Use::Dormant, Use::Ssl] {
                if (what != Use::Ssl || round % 2 == 1) && one(what, at) {
                    got.push(what);
                }
            }
        }
        // Nobody waits in the first round; then the one that never had a turn, then the older of the two others.
        assert_eq!(got, [Use::Validation, Use::Ssl, Use::Dormant]);
    }
}
