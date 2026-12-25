//! How often the census connects to the relays of one host (docs/spec/census.md#pace, rule 2; #host-part; #cadence).
//! One rule for the census, which plans by it, and for `relay show`, which prints it.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::url::RelayUrl;

/// The interval of the `open` + `read` check of an `active` relay that answers, in seconds (start value).
pub const OPEN_READ_S: u32 = 1_800;
/// `OPEN_READ_S` in the unit of a check's time.
pub const OPEN_READ_MS: i64 = 1_800_000;
/// The same interval while the socket of collect delivers: each round since the last check has a `live` row, so a check
/// decides nothing and only measures (start value).
pub const LIVE_OPEN_READ_S: u32 = 7_200;
/// `LIVE_OPEN_READ_S` in the unit of a check's time.
pub const LIVE_OPEN_READ_MS: i64 = 7_200_000;
/// The interval of the slow facts of a relay and of its host, the NIP-11 `GET` among them (start value).
pub const SLOW_S: u32 = 21_600;
/// New connections to a host in a UTC hour, of all roles together (start value, docs/spec/collect.md#limits).
pub const HOST_PER_HOUR: u32 = 60;

/// The part of the census in `HOST_PER_HOUR` (start values): collect needs the rest, or, where it does not run, the CLI.
pub const fn host_part(collects: bool) -> u32 {
    if collects { 10 } else { 50 }
}

/// The hosts of the user, `[resources] own_hosts`: no limit of a host or of its address holds there
/// (docs/spec/collect.md#own-hosts).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnHosts(Arc<BTreeSet<String>>);

impl OwnHosts {
    /// `names`: as `RelayUrl::host` gives them.
    pub fn new(names: impl IntoIterator<Item = String>) -> OwnHosts {
        OwnHosts(Arc::new(names.into_iter().collect()))
    }

    // Not a parser: the host is a key of the set.
    pub fn has(&self, host: &str) -> bool {
        self.0.contains(host)
    }

    /// Whether `url` is on one of them.
    pub fn hold(&self, url: &RelayUrl) -> bool {
        self.has(url.host())
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }
}

/// What the census plans for the `active` relays of one host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostPlan {
    /// The interval of the `open` + `read` check of each of them, in seconds: the smallest multiple of `OPEN_READ_S`
    /// that keeps the plan at 8/10 of the part or less.
    pub interval_s: u32,
    /// The interval of the NIP-11 `GET` of each: `SLOW_S`, or every second check where that is longer.
    pub get_s: u32,
    /// The connections of an hour that the plan leaves of the part to everything else: 2/10 of it or more.
    pub rest: u32,
}

impl HostPlan {
    /// The plan of a host of the user with `active` relays: no part holds them, and the whole of `part` is for the rest.
    pub fn own(active: u64, part: u32) -> HostPlan {
        HostPlan {
            rest: part.max(1),
            ..HostPlan::of(active, u32::MAX)
        }
    }

    /// The plan of a host with `active` relays, whose part is `part` connections an hour.
    pub fn of(active: u64, part: u32) -> HostPlan {
        let part = part.max(1);
        // The number of half hours in the interval. A relay takes 2 connections an hour over that number for its
        // checks, and for its `GET` 1/6, or half of what its checks take from an interval of 3 h on.
        let short = (1..6u64).find(|k| {
            // 2n/k + n/6 <= 8/10 part, times 30k
            let conns = active.saturating_mul(60 + 5 * k);
            conns <= u64::from(part) * 24 * k
        });
        let long = || {
            // 3n/k <= 8/10 part
            let conns = active.saturating_mul(15);
            conns.div_ceil(u64::from(part) * 4).max(6)
        };
        let k = short.unwrap_or_else(long);
        let interval_s = u32::try_from(k.saturating_mul(OPEN_READ_S.into())).unwrap_or(u32::MAX);
        let get_s = SLOW_S.max(interval_s.saturating_mul(2));
        let an_hour = |every_s: u32| active.saturating_mul(3_600).div_ceil(every_s.into());
        let planned = u32::try_from(an_hour(interval_s).saturating_add(an_hour(get_s)));
        HostPlan {
            interval_s,
            get_s,
            rest: part
                .saturating_sub(planned.unwrap_or(u32::MAX))
                .max(part.div_ceil(5)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the interval of a host is the smallest multiple of 30 min at which its `active` relays take 8/10 of the
    // part of the census or less, with one `GET` of a relay every 6 h or every second check, whichever is later; at
    // least 2/10 of the part is left. No relay and the largest count have a plan too. Source of truth: the table of
    // docs/spec/census.md#host-part, read from the file, and its rule, computed here in whole numbers for each count.
    #[test]
    fn host_plans() {
        let spec = include_str!("../../../docs/spec/census.md");
        let table = spec
            .split("| `active` relays on the host | With collect | Monitor only |")
            .nth(1)
            .unwrap_or_default();
        let hours = |text: &str| {
            let (n, unit) = text.trim().split_once(' ').unwrap_or_default();
            let n: f64 = n.parse().unwrap_or(-1.0);
            n * if unit == "h" { 3_600.0 } else { 60.0 }
        };
        let mut rows = 0;
        for line in table
            .lines()
            .skip(2)
            .take_while(|l| l.trim().starts_with('|'))
        {
            let cells: Vec<&str> = line.trim().trim_matches('|').split('|').collect();
            let last = cells[0].trim().rsplit(' ').next().unwrap_or_default();
            let relays: u64 = last.replace(',', "").parse().unwrap_or(0);
            for (cell, collects) in [(cells[1], true), (cells[2], false)] {
                let plan = HostPlan::of(relays, host_part(collects));
                assert!(
                    (f64::from(plan.interval_s) - hours(cell)).abs() < 1.0,
                    "{relays} relays: {plan:?}, the page says {cell}"
                );
            }
            rows += 1;
        }
        assert_eq!(rows, 8);

        // The connections of an hour, times 21,600 s and the interval, against 8/10 of the part.
        let fits = |n: u64, k: u64, part: u64| {
            let (interval, get) = (1_800 * k, 21_600.max(3_600 * k));
            n * 3_600 * (interval + get) * 10 <= 8 * part * interval * get
        };
        for collects in [true, false] {
            let part = host_part(collects);
            for n in 1..=1_500u64 {
                let plan = HostPlan::of(n, part);
                let k = u64::from(plan.interval_s / OPEN_READ_S);
                assert!(fits(n, k, part.into()), "{n} relays: {plan:?}");
                assert!(
                    k == 1 || !fits(n, k - 1, part.into()),
                    "{n} relays: {plan:?}"
                );
                assert_eq!(plan.get_s, SLOW_S.max(2 * plan.interval_s));
                assert!(
                    plan.rest >= part / 5 && plan.rest < part,
                    "{n} relays: {plan:?}"
                );
            }
        }
        // A host of the user: each relay as if it stood alone, however many there are.
        for n in [1, 40, 1_500] {
            let own = HostPlan::own(n, 10);
            assert_eq!(
                (own.interval_s, own.get_s, own.rest),
                (OPEN_READ_S, SLOW_S, 10)
            );
        }
        let none = HostPlan::of(0, 10);
        assert_eq!((none.interval_s, none.rest), (OPEN_READ_S, 10));
        assert_eq!(HostPlan::of(u64::MAX, 10).interval_s, u32::MAX);
        assert_eq!(i64::from(OPEN_READ_S) * 1_000, OPEN_READ_MS);
        assert_eq!(i64::from(LIVE_OPEN_READ_S) * 1_000, LIVE_OPEN_READ_MS);
    }
}
