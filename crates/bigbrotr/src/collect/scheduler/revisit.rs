//! The revisits of the recent window (docs/spec/collect.md#scheduler, "Revisits and audit"; #recent-walk): when a relay
//! is asked again for what is newest there, on which window, and what part of the request budget of its host the daily
//! walks take. `Walks` holds what they took in RAM, with the clock of the plan: a restart forgets it, so the walks of
//! the day of a restart can take a second quarter.

use std::collections::{HashMap, VecDeque};

use bigbrotr_core::{Class, RelayId, Window};

use super::plan;

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 24 * HOUR_S;
/// No revisit asks further back.
const RECENT_S: u64 = 48 * HOUR_S;
/// The requests a day that the daily walks of one host may take: a quarter of its 18 a minute (start value).
pub(crate) const HOST_PAGES: u64 = 6_480;
/// The events that a request of a walk brings, by which a `COUNT` gives the pages of the walk.
const PAGE_EVENTS: u64 = 500;

/// The recent sessions of a relay, as its next revisit reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Last {
    /// The top of its newest closed session that covered a window.
    pub(crate) top: Option<u64>,
    /// The top of its newest session that ended `refused_auth`, `refused_size` or `refused_age`: it covered nothing, and
    /// the relay is not asked again before the next revisit is due.
    pub(crate) refused: Option<u64>,
    pub(crate) after: After,
}

/// What the last revisit of a relay in this process left for the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct After {
    /// The part of its window that it did not cover: it ended early, or asked its window in parts.
    pub(crate) rest: Option<Window>,
    /// Its start, when it covered nothing: the relay is asked again no earlier than `HOUR_S` later, so its history goes
    /// on in between.
    pub(crate) failed: Option<u64>,
}

impl Last {
    /// Of `relay`. A session inside the windows of its live recoveries does not count: it would put the revisit off at
    /// each reconnection.
    pub(crate) fn of(relay: &plan::Relay, after: After) -> Last {
        let recovered = plan::merged(relay.recovered.iter().copied());
        let inside =
            |w: &Window| (recovered.iter()).any(|r| r.t_from <= w.t_from && w.t_to <= r.t_to);
        Last {
            top: relay
                .covered
                .iter()
                .filter(|w| !inside(w))
                .map(|w| w.t_to)
                .max(),
            refused: relay.refused.iter().map(|r| r.top).max(),
            after,
        }
    }
}

/// The window of the revisit that is due at `now` of a relay of `class`; `None`: none is. A relay of class `nip77` is
/// asked its last 48 h every hour, by NIP-77. Any other one gets a `REQ` walk a day from 1 h below the top of its last
/// one, and none while it is `live`: its live socket brings each event as it arrives, also the late ones. What the last
/// revisit left of its window comes before a new one.
pub(crate) fn due(class: Class, live: bool, last: Last, now: u64) -> Option<Window> {
    let oldest = now.saturating_sub(RECENT_S);
    let by_neg = class == Class::Nip77;
    let failed = last.after.failed;
    if (live && !by_neg) || failed.is_some_and(|at| now < at.saturating_add(HOUR_S)) {
        return None;
    }
    let from = |t_from: u64, t_to: u64| Window {
        t_from: t_from.max(oldest),
        t_to,
    };
    if let Some(rest) = last.after.rest.map(|r| from(r.t_from, r.t_to))
        && !rest.is_empty()
    {
        return Some(rest);
    }
    let every = if by_neg { HOUR_S } else { DAY_S };
    let asked = last.top.max(last.refused);
    if asked.is_some_and(|t| now < t.saturating_add(every)) {
        return None;
    }
    let top = last.top.filter(|_| !by_neg).unwrap_or(0);
    Some(from(top.saturating_sub(HOUR_S), now))
}

/// What a daily walk of `window` asks when its relay counts `count` events there and its host has `left` requests: the
/// newest part of the window that fits them, with the pages that the count gives it; with no count the whole window, and
/// no page is known. A count that leaves less than a second gets one: with no walk the relay would be due, and counted,
/// at each step. `None`: the host has no request left.
pub(crate) fn part(window: Window, count: Option<u64>, left: u64) -> Option<(Window, u64)> {
    if left == 0 {
        return None;
    }
    let pages = count.map_or(0, |n| n.div_ceil(PAGE_EVENTS).saturating_add(2));
    if pages <= left {
        return Some((window, pages));
    }
    let length = u128::from(window.t_to - window.t_from) * u128::from(left) / u128::from(pages);
    let t_from = window.t_to - u64::try_from(length).unwrap_or(0).max(1);
    Some((Window { t_from, ..window }, left))
}

/// The daily walks that started in the last 24 h: the requests that they take of each host, and those that the quarter
/// of their host cut.
#[derive(Debug, Default)]
pub(crate) struct Walks {
    /// Of each host, in the order of their start: the start and the requests.
    hosts: HashMap<String, VecDeque<(u64, u64)>>,
    cut: HashMap<RelayId, u64>,
}

impl Walks {
    /// The requests that `host` has left for a walk that starts at `now`.
    pub(crate) fn left(&mut self, host: &str, now: u64) -> u64 {
        let Some(walks) = self.hosts.get_mut(host) else {
            return HOST_PAGES;
        };
        while walks.front().is_some_and(|&(at, _)| past(at, now)) {
            walks.pop_front();
        }
        let taken = walks.iter().map(|&(_, pages)| pages).sum::<u64>();
        if walks.is_empty() {
            self.hosts.remove(host);
        }
        HOST_PAGES.saturating_sub(taken)
    }

    /// The walk of `host` that started at `at` takes `pages` requests: what its count gave at its start, and at its end
    /// what it asked, when that is more. One walk of a host runs at a time, so the last one is it.
    pub(crate) fn takes(&mut self, host: &str, at: u64, pages: u64) {
        let walks = self.hosts.entry(host.to_owned()).or_default();
        match walks.back_mut() {
            Some((start, taken)) if *start == at => *taken = pages.max(*taken),
            _ => walks.push_back((at, pages)),
        }
    }

    /// The quarter of its host cut the walk of `relay` that started at `at`.
    pub(crate) fn cuts(&mut self, relay: RelayId, at: u64) {
        self.cut.insert(relay, at);
    }

    /// The relays whose walk was cut in the 24 h before `now`.
    pub(crate) fn cut(&mut self, now: u64) -> usize {
        self.cut.retain(|_, at| !past(*at, now));
        self.cut.len()
    }
}

/// Whether a walk that started at `at` is out of the 24 h before `now`: the walk of the next day finds its place free.
fn past(at: u64, now: u64) -> bool {
    at.saturating_add(DAY_S) <= now
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::session::Status;

    use super::*;

    /// 2026-12-15 12:00 UTC.
    const NOW: u64 = 1_797_336_000;

    fn hours(from: u64, to: u64) -> Window {
        Window {
            t_from: NOW + from * HOUR_S,
            t_to: NOW + to * HOUR_S,
        }
    }

    /// The windows of the revisits of 3 days, a step of the plan each 30 s: each ends `ok` after `lasts` seconds.
    fn three_days(class: Class, live: bool, lasts: u64) -> Vec<Window> {
        let (mut asked, mut last, mut free) = (Vec::new(), Last::default(), 0);
        for now in (NOW..NOW + 3 * DAY_S).step_by(30) {
            if now < free {
                continue;
            }
            if let Some(w) = due(class, live, last, now) {
                asked.push(w);
                last.top = Some(w.t_to);
                free = now + lasts;
            }
        }
        asked
    }

    // Property: over 3 days a `nip77` relay gets 72 revisits of its last 48 h, with a live socket or without; a `paged`
    // relay with a live socket gets none; one out of live, of class `paged` or `live`, gets 3 walks. Source of truth:
    // docs/spec/collect.md#scheduler, the table of "Revisits and audit", and #recent-walk, the windows by hand.
    #[test]
    fn by_class() {
        for live in [true, false] {
            let asked = three_days(Class::Nip77, live, 60);
            assert_eq!(asked.len(), 72);
            for (n, w) in (0..).zip(&asked) {
                let now = NOW + n * HOUR_S;
                assert_eq!((w.t_from, w.t_to), (now - 48 * HOUR_S, now));
            }
        }
        for class in [Class::Paged, Class::Live] {
            assert_eq!(three_days(class, true, 60), []);
            let walks = [
                Window {
                    t_from: NOW - 48 * HOUR_S,
                    t_to: NOW,
                },
                Window {
                    t_from: NOW - HOUR_S,
                    t_to: NOW + DAY_S,
                },
                Window {
                    t_from: NOW + DAY_S - HOUR_S,
                    t_to: NOW + 2 * DAY_S,
                },
            ];
            assert_eq!(three_days(class, false, 60), walks);
        }
    }

    // Property: a walk that lasts 20 h, or longer than a day, leaves no hour between it and the next: each window starts 1 h
    // below the top of the one before. Source of truth: docs/spec/collect.md#recent-walk, the window rule.
    #[test]
    fn window_from_top() {
        for (lasts, walks) in [(20, 3), (30, 3)] {
            let asked = three_days(Class::Paged, false, lasts * HOUR_S);
            assert_eq!(asked.len(), walks, "{lasts} h");
            for pair in asked.windows(2) {
                assert_eq!(pair[1].t_from, pair[0].t_to - HOUR_S, "{lasts} h");
            }
        }
        // A relay that was not walked for longer than its window: no window is longer than 48 h.
        let last = Last {
            top: Some(NOW - 90 * HOUR_S),
            ..Last::default()
        };
        let whole = Window {
            t_from: NOW - 48 * HOUR_S,
            t_to: NOW,
        };
        assert_eq!(due(Class::Paged, false, last, NOW), Some(whole));
        // The last top 24 h ago to the second, and one second less.
        let at = |top| Last {
            top: Some(top),
            ..Last::default()
        };
        assert!(due(Class::Paged, false, at(NOW - DAY_S), NOW).is_some());
        assert_eq!(due(Class::Paged, false, at(NOW - DAY_S + 1), NOW), None);
    }

    // Property: a session inside the window of a live recovery moves no top, one that goes past it does; a refused session
    // puts the next revisit off and moves no window; what an early end left is asked at once, clipped to the last 48 h, and
    // not of a paged relay whose live socket came back; a revisit that covered nothing puts the next one off by an hour. Source of truth: docs/spec/collect.md#recent-walk, by hand.
    #[test]
    fn last_sessions() {
        let mut relay = plan::Relay {
            id: RelayId(1),
            class: Class::Paged,
            cursor: None,
            served: 0,
            wanted: 0,
            depth_limit: None,
            covered: vec![hours(0, 10), hours(20, 22)],
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: vec![hours(19, 21), hours(21, 30)],
            walks_history: true,
        };
        let last = Last::of(&relay, After::default());
        assert_eq!((last.top, last.refused), (Some(NOW + 10 * HOUR_S), None));
        relay.covered.push(hours(29, 31));
        let last = Last::of(&relay, After::default());
        assert_eq!(last.top, Some(NOW + 31 * HOUR_S));
        relay.covered.pop();
        relay.refused.push(plan::Refused {
            status: Status::RefusedAuth,
            top: NOW + 34 * HOUR_S,
            started_ms: 0,
        });
        let last = Last::of(&relay, After::default());
        let at = |h: u64, last| due(Class::Paged, false, last, NOW + h * HOUR_S);
        assert_eq!(at(57, last), None);
        assert_eq!(at(58, last), Some(hours(10, 58)), "48 h back from 58 h");

        let rest = Last {
            top: Some(NOW + 60 * HOUR_S),
            refused: None,
            after: After {
                rest: Some(hours(12, 40)),
                failed: None,
            },
        };
        assert_eq!(at(60, rest), Some(hours(12, 40)));
        assert_eq!(at(70, rest), Some(hours(22, 40)));
        assert_eq!(at(83, rest), Some(hours(35, 40)));
        assert_eq!(at(88, rest), Some(hours(59, 88)), "nothing is left of it");
        assert_eq!(due(Class::Paged, true, rest, NOW + 60 * HOUR_S), None);
        let neg = due(Class::Nip77, true, rest, NOW + 60 * HOUR_S);
        assert_eq!(neg, Some(hours(12, 40)));

        let failed = |rest| Last {
            top: Some(NOW + 10 * HOUR_S),
            refused: None,
            after: After {
                rest,
                failed: Some(NOW + 57 * HOUR_S + 1),
            },
        };
        assert_eq!(at(58, failed(None)), None);
        assert_eq!(at(58, failed(Some(hours(12, 40)))), None);
        assert_eq!(at(59, failed(None)), Some(hours(11, 59)));
        assert_eq!(at(59, failed(Some(hours(12, 40)))), Some(hours(12, 40)));
    }

    // Property: the walks of one host that start in 24 h take at most 6,480 requests by their counts: a relay that counts
    // 3,000,000 events walks its window with 6,002, and one that counts 2,000,000 beside it only the newest part that the
    // 478 left give; the day after both have their whole quarter. Source of truth: docs/spec/collect.md#recent-walk (count
    // ÷ 500 + 2), the numbers by hand. Hostile: counts of 0 and of `u64::MAX`.
    #[test]
    fn quarter_of_a_host() {
        let day = hours(0, 48);
        let mut walks = Walks::default();
        assert_eq!(walks.left("host", NOW), 6_480);
        assert_eq!(part(day, Some(3_000_000), 6_480), Some((day, 6_002)));
        walks.takes("host", NOW, 6_002);
        assert_eq!(walks.left("host", NOW), 478);
        assert_eq!(walks.left("other", NOW), 6_480);
        // 172,800 s × 478 ÷ 4,002.
        let newest = Window {
            t_from: day.t_to - 20_639,
            t_to: day.t_to,
        };
        assert_eq!(part(day, Some(2_000_000), 478), Some((newest, 478)));
        walks.takes("host", NOW + 60, 478);
        walks.cuts(RelayId(2), NOW + 60);
        assert_eq!((walks.left("host", NOW + 60), walks.cut(NOW + 60)), (0, 1));
        // At its end a walk that asked less than its count gave keeps what it took.
        walks.takes("host", NOW + 60, 100);
        assert_eq!(walks.left("host", NOW + DAY_S - 1), 0);
        assert_eq!(walks.left("host", NOW + DAY_S), 6_480 - 478);
        assert_eq!(walks.cut(NOW + DAY_S + 59), 1);
        assert_eq!(walks.left("host", NOW + DAY_S + 60), 6_480);
        assert_eq!(walks.cut(NOW + DAY_S + 60), 0);

        assert_eq!(part(day, None, 478), Some((day, 0)), "no count");
        assert_eq!(part(day, None, 0), None);
        assert_eq!(part(day, Some(0), 2), Some((day, 2)));
        assert_eq!(part(day, Some(1), 3), Some((day, 3)));
        assert_eq!(part(day, Some(0), 0), None);
        let second = Window {
            t_from: day.t_to - 1,
            t_to: day.t_to,
        };
        assert_eq!(part(day, Some(u64::MAX), 6_480), Some((second, 6_480)));
    }
}
