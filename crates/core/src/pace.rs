//! How often the census connects to the relays of one host (docs/spec/census.md#pace, rule 2; #host-part; #cadence).
//! One rule for the census, which plans by it, and for `relay show`, which prints it.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::url::RelayUrl;

/// A budget of new connections, of all roles and the CLI together (docs/spec/collect.md#limits): `size` of them, and
/// each one taken comes back `every_ms` after the one taken before it. It is kept as one time in Unix milliseconds, at
/// which all of them are back; 0 for one that nobody took from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conns {
    pub size: usize,
    pub every_ms: i64,
}

/// The new connections to a relay (start value).
pub const RELAY_CONNS: Conns = Conns {
    size: 12,
    every_ms: 300_000,
};
/// The new connections to a host, over all its relays (start value).
pub const HOST_CONNS: Conns = Conns {
    size: 60,
    every_ms: 60_000,
};

/// The requests that collect sends to a host in any minute, found from the answers of the host
/// (docs/spec/collect.md#pace).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    pub per_minute: u32,
    /// The pace at which the host refused last, and the time in Unix milliseconds until which it stays below.
    pub refused: Option<(u32, i64)>,
}

/// So long after a refusal the pace of a host stays below the one that it refused.
const REFUSED_MS: i64 = 24 * 3_600_000;

impl Pace {
    /// The next larger pace, an eighth more, at most `max` a minute; `None`: the host may get no more at `now_ms`. On a
    /// host of the user (`own`) it grows past the pace that was refused, and at `max` that refusal is forgotten.
    pub fn grown(self, now_ms: i64, max: u32, own: bool) -> Option<Pace> {
        let refused = self.refused.filter(|_| self.is_held(now_ms));
        let below = refused.filter(|_| !own);
        let most = below.map_or(max, |(at, _)| at.saturating_sub(1).min(max));
        let step = (self.per_minute / 8).max(1);
        let per_minute = self.per_minute.saturating_add(step).min(most);
        (per_minute > self.per_minute).then_some(Pace {
            per_minute,
            refused: refused.filter(|_| !own || per_minute < max),
        })
    }

    /// The host refused less than 24 h before `now_ms`, so the pace stays below the refused one; on a host of the user
    /// the pace only holds until it has grown back to the most.
    pub fn is_held(self, now_ms: i64) -> bool {
        self.refused.is_some_and(|(_, until_ms)| now_ms < until_ms)
    }

    /// The pace after a refusal at `now_ms`: half, and at least 1.
    pub fn halved(self, now_ms: i64) -> Pace {
        Pace {
            per_minute: (self.per_minute / 2).max(1),
            refused: Some((self.per_minute, now_ms.saturating_add(REFUSED_MS))),
        }
    }
}

impl Conns {
    /// The time in which all of them come back.
    pub fn whole_ms(self) -> i64 {
        self.every_ms
            .saturating_mul(i64::try_from(self.size).unwrap_or(i64::MAX))
    }

    /// How long after `now_ms` all are back. A time further away than the whole budget needs is that of a clock that
    /// stepped back since: one connection can go, and its count puts the time right.
    fn owed(self, full_ms: i64, now_ms: i64) -> i64 {
        let owed = full_ms.saturating_sub(now_ms).max(0);
        if owed >= self.whole_ms().saturating_add(self.every_ms) {
            return self.whole_ms().saturating_sub(self.every_ms);
        }
        owed.min(self.whole_ms())
    }

    /// The connections that are not back at `now_ms`.
    pub fn used(self, full_ms: i64, now_ms: i64) -> usize {
        let used = self.owed(full_ms, now_ms).cast_unsigned();
        usize::try_from(used.div_ceil(self.every_ms.cast_unsigned())).unwrap_or(self.size)
    }

    /// The connections that can go at `now_ms` and leave `kept` in the budget; `Err`: none can, and the first can
    /// after this many milliseconds.
    pub fn room(self, full_ms: i64, now_ms: i64, kept: usize) -> Result<usize, i64> {
        let left = self
            .size
            .saturating_sub(self.used(full_ms, now_ms))
            .saturating_sub(kept);
        if left > 0 {
            return Ok(left);
        }
        // The time that may still be owed when one more can go; none can beside `size` that stay.
        let may = self.size.saturating_sub(kept).checked_sub(1);
        let wait = may
            .and_then(|n| i64::try_from(n).ok())
            .map_or(self.every_ms, |n| {
                self.owed(full_ms, now_ms)
                    .saturating_sub(n.saturating_mul(self.every_ms))
            });
        Err(wait.max(1))
    }

    /// `room` for a time of a row: `Err` is the time at which the first connection can go.
    pub fn room_at(
        self,
        full: Option<SystemTime>,
        at: SystemTime,
        kept: usize,
    ) -> Result<usize, SystemTime> {
        self.room(full.map_or(0, crate::unix_ms), crate::unix_ms(at), kept)
            .map_err(|ms| at + Duration::from_millis(ms.unsigned_abs()))
    }

    /// The time at which all are back once one is taken at `now_ms`: never later than the whole budget needs, so the
    /// next one is `every_ms` away at most, also after two roles took the last one together.
    pub fn taken(self, full_ms: i64, now_ms: i64) -> i64 {
        full_ms
            .max(now_ms)
            .saturating_add(self.every_ms)
            .min(now_ms.saturating_add(self.whole_ms()))
    }
}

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

/// The part of the census in the 60 new connections that a host gets back in an hour (`HOST_CONNS`; start values):
/// collect needs the rest, or, where it does not run, the CLI.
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

    /// The plan of `host` with `active` relays, whose part is `part` connections an hour. No part holds the relays of a
    /// host of the user, and the whole of it is for the rest.
    // Not a parser: the host is a key of the set.
    pub fn plan(&self, host: &str, active: u64, part: u32) -> HostPlan {
        if !self.has(host) {
            return HostPlan::of(active, part);
        }
        HostPlan {
            rest: part.max(1),
            ..HostPlan::of(active, u32::MAX)
        }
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

    // Property: a budget gives its connections at once and one more every `every_ms`, never more than `size` together; the
    // wait of a spent one is at most `every_ms`, and its end is the first instant with a connection; those that stay are
    // kept from it; a time of a clock that stepped back lets one go, whose count puts the time right. Source of truth: a
    // count by hand of a budget of 3 with one each 10 ms.
    #[test]
    fn a_budget_comes_back_one_by_one() {
        let budget = Conns {
            size: 3,
            every_ms: 10,
        };
        let mut full = 0;
        for left in [3, 2, 1] {
            assert_eq!(budget.room(full, 100, 0), Ok(left));
            full = budget.taken(full, 100);
        }
        assert_eq!((full, budget.used(full, 100)), (130, 3));
        for (now, kept, room) in [
            (100, 0, Err(10)),
            (101, 0, Err(9)),
            (109, 0, Err(1)),
            (110, 0, Ok(1)),
            (110, 1, Err(10)),
            (119, 0, Ok(1)),
            (120, 1, Ok(1)),
            (120, 0, Ok(2)),
            (130, 0, Ok(3)),
            (130, 3, Err(10)),
            (9_000, 0, Ok(3)),
        ] {
            assert_eq!(budget.room(full, now, kept), room, "{now} {kept}");
        }
        // One taken beyond the budget, by two roles together, moves nothing: the next is there after 10.
        assert_eq!(budget.taken(full, 100), 130);
        // The clock stepped back to 50: `full` is further away than the budget can be.
        assert_eq!(budget.room(full, 50, 0), Ok(1));
        let right = budget.taken(full, 50);
        assert_eq!((right, budget.room(right, 50, 0)), (80, Err(10)));
        for wild in [i64::MIN, i64::MAX] {
            assert!(budget.room(wild, 0, 0).is_ok());
            assert!((10..=30).contains(&budget.taken(wild, 0)));
        }
    }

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
        let hosts = OwnHosts::new(["mine".to_owned()]);
        assert_eq!(hosts.plan("other", 40, 10), HostPlan::of(40, 10));
        for n in [1, 40, 1_500] {
            let own = hosts.plan("mine", n, 10);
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
