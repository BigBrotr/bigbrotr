//! The revisits of the recent window (docs/spec/collect.md#scheduler, "Revisits and audit"; #recent-walk): when a relay
//! is asked again for what is newest there, on which window, and what part of the request budget of its host the daily
//! walks take. `Walks` holds what they took in RAM, with the clock of the plan: a restart forgets it, so the walks of
//! the day of a restart can take a second quarter.

use std::collections::{HashMap, VecDeque};

use bigbrotr_core::session::Status;
use bigbrotr_core::{Class, RelayId, Window};
use bigbrotr_store::coverage::Revisited;

use super::plan;

const HOUR_S: u64 = 3_600;
pub(crate) const DAY_S: u64 = 24 * HOUR_S;
/// No revisit asks further back, but of a relay that nothing read since (`Last::unread`).
pub(crate) const RECENT_S: u64 = 48 * HOUR_S;

/// Under `transfer_per_month` a revisit is due so much before its hour (start value). History gets its traffic at each half
/// hour (docs/spec/flow.md#transfer), and a revisit goes out before the backlog only when it is due then: one that started
/// some minutes after a half hour would wait for the next one, and run each hour and a half. A daily walk keeps its 24 h:
/// before their end the walk of the day before still counts in the quarter of its host (`Walks::left`), which would cut
/// this one, and no walk asks again what the quarter cut.
pub(crate) const EARLY_S: u64 = 900;

/// The requests a day that the daily walks of a host may take, which gets `pace` a minute: a quarter (start value).
pub(crate) fn quarter(pace: u64) -> u64 {
    pace.saturating_mul(24 * 60 / 4)
}

/// The recent sessions of a relay, as its next revisit reads them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Last {
    /// The top of its newest closed session that covered a window.
    pub(crate) top: Option<u64>,
    /// The top of its newest session that ended `refused_auth`, `refused_size` or `refused_age`: it covered nothing, and
    /// the relay is not asked again before the next revisit is due.
    pub(crate) refused: Option<u64>,
    /// The newest window that its revisits owe, and the class of the method that asks it.
    pub(crate) rest: Option<(Class, Window)>,
    /// The start of its last revisit, when it covered nothing and the relay did not refuse it: the relay is asked again no
    /// earlier than `HOUR_S` later, so its history goes on in between.
    pub(crate) failed: Option<u64>,
    /// No revisit of the relay starts up to this second: its history has its turn, for as long as the last revisit took
    /// and at most `HOUR_S`. Else a relay whose revisits take longer than the time between two gets no history.
    pub(crate) turn: Option<u64>,
    /// The top of its last revisit that asked all of the recent window (`whole`), when live has read the relay with no
    /// break since that top: what came to the relay late since then came to collect too.
    pub(crate) whole: Option<u64>,
    /// Of a relay with no live place, the second up to which live, a revisit or its history read it, less an hour: no
    /// one else asks what came in a longer stop of its revisits, as when the month had used its traffic.
    pub(crate) unread: Option<u64>,
    /// So many seconds before its hour the next one is due, but for a daily walk: `EARLY_S` or 0.
    pub(crate) early: u64,
}

/// The top that `r` covered when it asked all of the recent window and covered a part of it: what it left is its rest,
/// which the next revisit asks. A NIP-77 one that goes on with what a stopped one left covers up to the top of that one,
/// below its own.
pub(crate) fn whole(r: &Revisited) -> Option<u64> {
    let all = r.asked.t_to.saturating_sub(r.asked.t_from) >= RECENT_S;
    (all && !r.written.is_empty()).then_some(r.written.t_to)
}

impl Last {
    /// Of `relay` with its last `revisit`; `history`: it still has a window to ask it. A session of history above the top
    /// of the range is one on the window of a live recovery and does not count: it would put the revisit off at each
    /// reconnection.
    pub(crate) fn of(relay: &plan::Relay, revisit: Option<&Revisited>, history: bool) -> Last {
        let of_history = relay.top.and_then(|top| {
            let below = relay.covered.iter().filter(|w| w.t_from < top);
            below.map(|w| w.t_to.min(top)).max()
        });
        // What the relay refused is asked by a method that it did not refuse, or after the next probe.
        let by = match relay.denied {
            None => Some(relay.class),
            Some(Status::RefusedSize) if !relay.broad_filters => Some(Class::Paged),
            Some(_) => None,
        };
        let mut last = Last {
            top: of_history.max(relay.revisited),
            refused: relay.refused.iter().map(|r| r.top).max(),
            rest: by.zip(relay.rest),
            ..Last::default()
        };
        let Some(r) = revisit else {
            return last;
        };
        let took = r.ended.saturating_sub(r.started);
        last.turn = history.then(|| r.ended.saturating_add(took.min(HOUR_S)));
        if !r.written.is_empty() {
            last.top = last.top.max(Some(r.written.t_to));
        } else if matches!(
            r.status,
            Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize
        ) {
            last.refused = last.refused.max(Some(r.asked.t_to));
        } else {
            last.failed = Some(r.started);
        }
        last
    }
}

/// The revisit that is due at `now` of a relay of `class`, with the class of its method; `None`: none is. The rest of the
/// ones before comes after it: a part that fails each time, or is larger than the quarter of its host, keeps no newer event
/// away.
pub(crate) fn due(class: Class, live: bool, last: Last, now: u64) -> Option<(Class, Window)> {
    let waits = last.turn.is_some_and(|until| now <= until)
        || (last.failed).is_some_and(|at| now + last.early < at.saturating_add(HOUR_S));
    if waits {
        return None;
    }
    let next = next(class, live, last, now).map(|w| (class, w));
    next.or(last.rest)
}

/// The window up to the newest second that a revisit of a relay of `class` asks when it is due at `now`. A relay of class
/// `nip77` is asked every hour, by NIP-77, up to the last settled second (`plan::newest`): its last 48 h, more when nothing
/// read it for longer (`Last::unread`), and for a day after a revisit of all of them the time from 1 h below its last top
/// (`Last::whole`). Any other one gets a `REQ` walk a day from 1 h below the top of its last one, and none while it is
/// `live`: its live socket brings each event as it arrives, also the late ones.
fn next(class: Class, live: bool, last: Last, now: u64) -> Option<Window> {
    let by_neg = class == Class::Nip77;
    let newest = plan::newest(class, now);
    let every = if by_neg { HOUR_S - last.early } else { DAY_S };
    let waits = (last.top.max(last.refused)).is_some_and(|t| newest < t.saturating_add(every));
    if waits || (live && !by_neg) {
        return None;
    }
    let recent = newest.saturating_sub(RECENT_S);
    let oldest = last.unread.map_or(recent, |from| from.min(recent));
    let day = (last.whole).is_some_and(|top| newest < top.saturating_add(DAY_S));
    let below_top = (last.top.filter(|_| !by_neg || day)).map_or(0, |t| t.saturating_sub(HOUR_S));
    Some(Window {
        t_from: below_top.max(oldest),
        t_to: newest,
    })
}

/// What a daily walk of `window` asks when its relay counts `count` events there and its host has `left` requests: the
/// newest part of the window that fits them, with the pages of `page` events that the count gives it; with no count the
/// whole window, and no page is known. A count that leaves less than a second gets one: with no walk the relay would be
/// due, and counted, at each step. `None`: the host has no request left.
pub(crate) fn part(
    window: Window,
    count: Option<u64>,
    page: usize,
    left: u64,
) -> Option<(Window, u64)> {
    if left == 0 {
        return None;
    }
    let page = u64::try_from(page).unwrap_or(u64::MAX).max(1);
    let pages = count.map_or(0, |n| n.div_ceil(page).saturating_add(2));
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
    /// The requests of its `quarter` that `host` has left for a walk that starts at `now`.
    pub(crate) fn left(&mut self, host: &str, quarter: u64, now: u64) -> u64 {
        let Some(walks) = self.hosts.get_mut(host) else {
            return quarter;
        };
        while walks.front().is_some_and(|&(at, _)| past(at, now)) {
            walks.pop_front();
        }
        let taken = walks.iter().map(|&(_, pages)| pages).sum::<u64>();
        if walks.is_empty() {
            self.hosts.remove(host);
        }
        quarter.saturating_sub(taken)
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

    /// Credit 0 ended the walk of `host` that started at `at` after `pages` requests: what its count gave beyond them is
    /// free again, for the walk that goes on with its rest.
    pub(crate) fn stopped(&mut self, host: &str, at: u64, pages: u64) {
        let last = self.hosts.get_mut(host).and_then(VecDeque::back_mut);
        if let Some((_, taken)) = last.filter(|(start, _)| *start == at) {
            *taken = pages;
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
    use std::time::{Duration, UNIX_EPOCH};

    use bigbrotr_core::SessionId;
    use bigbrotr_core::session::Status;
    use bigbrotr_store::coverage::{Closed, Coverage, Refused};
    use bigbrotr_store::transfer::MonthCount;
    use bigbrotr_store::writer::SessionMethod;

    use super::super::range::Range;
    use super::*;

    /// 2026-12-15 12:00 UTC.
    const NOW: u64 = 1_797_336_000;

    fn window_due(class: Class, live: bool, last: Last, now: u64) -> Option<Window> {
        due(class, live, last, now).map(|(_, w)| w)
    }

    fn hours(from: u64, to: u64) -> Window {
        Window {
            t_from: NOW + from * HOUR_S,
            t_to: NOW + to * HOUR_S,
        }
    }

    /// The windows of the revisits of 3 days, a step of the plan each 30 s: each ends `ok` after `lasts` seconds. With
    /// `live` the live socket reads the relay with no break.
    fn three_days(class: Class, live: bool, lasts: u64) -> Vec<Window> {
        let (mut asked, mut last, mut free) = (Vec::new(), Last::default(), 0);
        for now in (NOW..NOW + 3 * DAY_S).step_by(30) {
            if now < free {
                continue;
            }
            if let Some(w) = window_due(class, live, last, now) {
                asked.push(w);
                last.top = Some(w.t_to);
                let covered = Revisited {
                    written: w,
                    ..ended(Status::Ok, w, 0)
                };
                last.whole = whole(&covered).or(last.whole).filter(|_| live);
                free = now + lasts;
            }
        }
        asked
    }

    // Property: over 3 days a `nip77` relay that live does not read gets 72 revisits of 48 h up to 10 minutes before the
    // clock; a `paged` relay with a live socket gets none; one out of live, of class `paged` or `live`, gets 3 walks.
    // Source of truth: docs/spec/collect.md#scheduler, the table of "Revisits and audit", and #recent-walk, the windows
    // by hand.
    #[test]
    fn by_class() {
        let asked = three_days(Class::Nip77, false, 60);
        assert_eq!(asked.len(), 72);
        for (n, w) in (0..).zip(&asked) {
            let now = NOW + n * HOUR_S;
            assert_eq!((w.t_from, w.t_to), (now - 600 - 48 * HOUR_S, now - 600));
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

    // Property: over 3 days a `nip77` relay that live reads gets a revisit each hour: the first one of each day asks
    // the last 48 h, each other one the time from 1 h below the top of the one before. Source of truth:
    // docs/spec/collect.md#scheduler, the table of "Revisits and audit", the windows by hand.
    #[test]
    fn nip77_whole_window_daily() {
        let asked = three_days(Class::Nip77, true, 60);
        assert_eq!(asked.len(), 72);
        for (n, w) in (0..).zip(&asked) {
            let top = NOW + n * HOUR_S - 600;
            let hours = if n % 24 == 0 { 48 } else { 2 };
            assert_eq!((w.t_from, w.t_to), (top - hours * HOUR_S, top), "hour {n}");
        }
    }

    // Property: a revisit of a relay that live reads and that covers nothing moves no top, so the next one, an hour later,
    // asks from the same second; one that failed on the last 48 h is that of the day still. With no revisit of 48 h since
    // which live reads, and before a first revisit, each asks 48 h; none asks more. Source of truth:
    // docs/spec/collect.md#hourly-window, by hand.
    #[test]
    fn nip77_window_from_top() {
        let at = |h: u64| NOW + h * HOUR_S;
        let last = Last {
            top: Some(at(5)),
            whole: Some(at(0)),
            ..Last::default()
        };
        let from = |last: Last, h: u64| {
            let w = window_due(Class::Nip77, true, last, at(h) + 600).unwrap();
            assert_eq!(w.t_to, at(h));
            (at(h) - w.t_from) / HOUR_S
        };
        assert_eq!(from(last, 6), 2);
        let failed = Last {
            failed: Some(at(6) + 600),
            ..last
        };
        assert_eq!(window_due(Class::Nip77, true, failed, at(7) + 599), None);
        assert_eq!(from(failed, 7), 3);
        let unread = Last {
            whole: None,
            ..last
        };
        assert_eq!(from(unread, 6), 48);
        assert_eq!(from(Last { top: None, ..last }, 6), 48);
        assert_eq!(from(last, 23), 19);
        assert_eq!(from(last, 24), 48);

        // Only a revisit of the last 48 h that covered a part is that of the day.
        let day = hours(0, 48);
        let covered = |status, asked, reached| whole(&ended(status, asked, reached));
        assert_eq!(covered(Status::Ok, day, 0), Some(at(48)));
        assert_eq!(covered(Status::Interrupted, day, 40), Some(at(48)));
        assert_eq!(covered(Status::Interrupted, day, 48), None);
        assert_eq!(covered(Status::Ok, hours(1, 48), 1), None);
        // It went on with what a stopped one left, whose top was an hour lower: live is asked from that one.
        let goes_on = Revisited {
            written: hours(2, 49),
            ..ended(Status::Ok, hours(2, 50), 2)
        };
        assert_eq!(whole(&goes_on), Some(at(49)));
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
        assert_eq!(window_due(Class::Paged, false, last, NOW), Some(whole));
        // But of one with no live place, whose revisits stopped for as long: nothing else read it since.
        let unread = Last {
            unread: Some(NOW - 91 * HOUR_S),
            ..last
        };
        for (class, newest) in [(Class::Paged, NOW), (Class::Nip77, NOW - 600)] {
            let window = Window {
                t_from: NOW - 91 * HOUR_S,
                t_to: newest,
            };
            assert_eq!(window_due(class, false, unread, NOW), Some(window));
            // It covered its newest part alone: the rest comes next, whole, as the first part moved the top up.
            let rest = Window {
                t_to: NOW - 20 * HOUR_S,
                ..window
            };
            let part = Last {
                top: Some(newest),
                unread: Some(newest - HOUR_S),
                rest: Some((class, rest)),
                ..last
            };
            assert_eq!(window_due(class, false, part, NOW), Some(rest));
        }
        // The last top 24 h ago to the second, and one second less.
        let at = |top| Last {
            top: Some(top),
            ..Last::default()
        };
        assert!(window_due(Class::Paged, false, at(NOW - DAY_S), NOW).is_some());
        assert_eq!(
            window_due(Class::Paged, false, at(NOW - DAY_S + 1), NOW),
            None
        );
    }

    /// A paged relay with no live socket whose first history session began at the top of `covered`, which it covered.
    fn relay(covered: Vec<Window>) -> plan::Relay {
        plan::Relay {
            id: RelayId(1),
            class: Class::Paged,
            top: covered.last().map(|w| w.t_to),
            served: 0,
            depth_limit: None,
            covered,
            present: Vec::new(),
            revisited: None,
            rest: None,
            denied: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            owed: Vec::new(),
            range: Range::default(),
            walks_history: true,
            sync: None,
        }
    }

    // Property: a session of history on the window of a live recovery, above the start of the first one, moves no top,
    // also when what it covered touches the rest; a revisit always does; a refused session puts the next revisit off
    // and moves no window. Source of truth: docs/spec/collect.md#recent-walk, by hand.
    #[test]
    fn last_sessions() {
        let mut relay = relay(vec![hours(0, 10)]);
        for covered in [vec![hours(0, 10), hours(20, 22)], vec![hours(0, 12)]] {
            relay.covered = covered;
            let last = Last::of(&relay, None, true);
            assert_eq!((last.top, last.refused), (Some(NOW + 10 * HOUR_S), None));
        }
        relay.revisited = Some(NOW + 31 * HOUR_S);
        assert_eq!(Last::of(&relay, None, true).top, relay.revisited);
        relay.revisited = None;
        let inside = ended(Status::Ok, hours(20, 22), 20);
        let last = Last::of(&relay, Some(&inside), true);
        assert_eq!(last.top, Some(NOW + 22 * HOUR_S));
        relay.refused.push(Refused {
            status: Status::RefusedAuth,
            top: NOW + 34 * HOUR_S,
            started_ms: 0,
        });
        let last = Last::of(&relay, None, true);
        let at = |h: u64| window_due(Class::Paged, false, last, NOW + h * HOUR_S);
        assert_eq!(at(57), None);
        assert_eq!(at(58), Some(hours(10, 58)), "48 h back from 58 h");
    }

    // Property: under `transfer_per_month`, with a backlog of history that takes all the traffic it can, each relay out of
    // live is asked each hour, all of two days, and the backlog gets the rest of the quota. The revisits that are due take
    // their places first, as in the runner. Source of truth: docs/spec/flow.md#transfer, the counts here: with the whole
    // quota at 00:00 UTC the backlog uses it in minutes, and each relay is asked once a day. Hostile: 30 relays on 4 places,
    // so the revisits of an hour take some steps, a start of collect within a half hour, and a backlog whose last step takes
    // half a part too much: then a relay waits once for the part after, and keeps its hour from there. Restricted: the quota
    // of a half hour is what the revisits of an hour take, and a third more.
    #[test]
    fn revisits_go_on_beside_a_backlog() {
        const PLACES: u64 = 4;
        const REVISIT: u64 = 1_000_000;
        const PART: u64 = 40_000_000;
        // A month of 31 days, of whose cap history plans with 99%.
        let cap = 48 * PART * 31 * 100 / 99 + 1_000;
        let day = 20_788 * DAY_S;
        for (start, speed, late) in [
            (day, 2, 0),
            (day + 700, 2, 0),
            (day, 5, 1),
            (day + 700, 5, 1),
        ] {
            let at = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
            let mut count = MonthCount::start(at(start));
            let mut relays = vec![(start - 2 * HOUR_S, Vec::new()); 30];
            let (mut revisits, mut backlog) = (0, 0);
            for now in (start..day + 2 * DAY_S).step_by(10) {
                count = count.at(at(now));
                if count.waits(cap, at(now)) {
                    continue;
                }
                let mut free = PLACES;
                for (top, starts) in &mut relays {
                    let last = Last {
                        top: Some(*top),
                        early: EARLY_S,
                        ..Last::default()
                    };
                    let window = window_due(Class::Nip77, false, last, now);
                    let Some(window) = window.filter(|_| free > 0) else {
                        continue;
                    };
                    free -= 1;
                    *top = window.t_to;
                    starts.push(now);
                    revisits += REVISIT;
                    count = count.add(0, REVISIT);
                }
                backlog += speed * REVISIT * free;
                count = count.add(0, speed * REVISIT * free);
            }
            for (_, starts) in &relays {
                assert!(starts.len() >= 47, "{start}: {starts:?}");
                let gaps = starts.windows(2).map(|w| w[1] - w[0]);
                let half = HOUR_S / 2;
                let of =
                    |from: u64, to| gaps.clone().filter(|gap| (from..=to).contains(gap)).count();
                let longer = of(HOUR_S + 121, HOUR_S + half + 120);
                assert!(longer <= late, "{start}: {starts:?}");
                let hourly = of(HOUR_S - EARLY_S, HOUR_S + 120);
                assert_eq!(hourly + longer, starts.len() - 1, "{starts:?}");
            }
            let quota = 2 * 48 * PART;
            assert!(
                (quota - PART..=quota + PART).contains(&(backlog + revisits)),
                "{backlog} {revisits}"
            );
        }
    }

    // Property: under `transfer_per_month` the quarter of a host cuts no daily walk that fits it, though the walk before it
    // was a day ago and not longer, and though each half hour lets a walk ask a part of its pages and the next one goes on
    // with the rest. Source of truth: docs/spec/collect.md#recent-walk, by hand: 2,400,000 events a day are 5,002 pages for
    // the 25 h of a walk, of the 6,480 of the quarter; 1,000,000 are 2,086, in 7 parts of 300. Hostile: with the pages of
    // its count for each of the 7, the fourth walk of a day is cut.
    #[test]
    fn the_quarter_holds_a_walk_in_parts() {
        for (events, of_a_part) in [(2_400_000, 6_480), (1_000_000, 300)] {
            let mut walks = Walks::default();
            let mut last = Last {
                top: Some(NOW - DAY_S),
                early: EARLY_S,
                ..Last::default()
            };
            let (mut free, mut below) = (0, NOW - DAY_S);
            for now in (NOW..NOW + 5 * DAY_S).step_by(30) {
                if now % (HOUR_S / 2) == 0 {
                    free = of_a_part;
                }
                let left = walks.left("host", quarter(18), now);
                let window = window_due(Class::Paged, false, last, now).filter(|_| free > 0);
                let Some(window) = window else { continue };
                let count = (window.t_to - window.t_from) * events / DAY_S;
                let (asked, pages) = part(window, Some(count), 500, left).unwrap();
                assert_eq!(asked, window, "{events}: {left} pages left at {now}");
                walks.takes("host", now, pages);
                let took = pages.min(free);
                free -= took;
                let length = (asked.t_to - asked.t_from) * took / pages;
                if took < pages {
                    walks.stopped("host", now, took);
                }
                let reached = asked.t_to - length;
                last.top = last.top.max(Some(asked.t_to));
                let rest = Window {
                    t_from: asked.t_from,
                    t_to: reached,
                };
                last.rest = (!rest.is_empty()).then_some((Class::Paged, rest));
                if reached == asked.t_from {
                    below = last.top.unwrap();
                }
            }
            assert!(below > NOW + 4 * DAY_S - HOUR_S, "{events}: {below}");
        }
    }

    /// A revisit of `asked` that ended `status`, covered it down to the hour `reached` and started at its top, for 1 s.
    fn ended(status: Status, asked: Window, reached: u64) -> Revisited {
        Revisited {
            status,
            asked,
            written: Window {
                t_from: NOW + reached * HOUR_S,
                t_to: asked.t_to,
            },
            started: asked.t_to,
            ended: asked.t_to + 1,
        }
    }

    /// The closed session of `r`, by a set or by pages; `cut`: the piece of it that is not shown whole.
    fn closed(r: &Revisited, method: SessionMethod, cut: Option<Window>) -> Closed {
        let ms = |s: u64| i64::try_from(s * 1_000).unwrap();
        Closed {
            id: SessionId(r.started),
            relay: RelayId(1),
            method,
            status: r.status,
            revisit: true,
            audit: false,
            present: false,
            sync: false,
            retry: false,
            since: Some(r.asked.t_from),
            window: r.written,
            unclaimed: None,
            cut,
            started_ms: ms(r.started),
            ended_ms: ms(r.ended),
            found: 0,
            bytes: 0,
            missing: 0,
        }
    }

    /// The relay of `relay` whose history covered the hours 0 to 10, as `coverage` says it at the hour `h`.
    fn covered(coverage: &Coverage, class: Class, probed_at: Option<i64>, h: u64) -> plan::Relay {
        let of = coverage.of(RelayId(1), []);
        let mut covered = of.covered(None, false);
        covered.push(hours(0, 10));
        let (rest, _) = of.owed(NOW + h * HOUR_S - RECENT_S, probed_at, false);
        plan::Relay {
            class,
            covered,
            top: Some(NOW + 10 * HOUR_S),
            revisited: of.revisited,
            rest: rest.map(|(w, _)| w),
            denied: rest.and_then(|(_, denied)| denied),
            ..relay(Vec::new())
        }
    }

    // Property: a revisit goes first when it is due, from 1 h below the top of the last one that covered a part, and what the
    // ones before left comes after it, whole, until a session covers it: also when a later one covered nothing, was refused,
    // or is of another method. A revisit that covered nothing puts the next one off by 1 h; one that the relay refused is
    // asked again when the next one is due, and a refused rest after the next probe alone, but by pages when a set was refused
    // for its size. A paged relay that live reads is asked its rest and no more. A rest older than 48 h is history's. Source
    // of truth: docs/spec/collect.md#the-rest, by hand. Each case is a fold of closed rows, as a start of collect reads them.
    #[test]
    fn after_a_revisit() {
        let neg = |r: &Revisited, cut| closed(r, SessionMethod::Neg, cut);
        let req = |r: &Revisited| closed(r, SessionMethod::Req, None);
        let of = |rows: &[Closed]| {
            let mut coverage = Coverage::default();
            rows.iter().for_each(|s| coverage.add(s));
            coverage
        };
        let at = |class, live, coverage: &Coverage, last: &Revisited, h: u64| {
            let relay = covered(coverage, class, None, h);
            due(
                class,
                live,
                Last::of(&relay, Some(last), false),
                NOW + h * HOUR_S,
            )
        };
        let paged = |rows: &[&Revisited], h| {
            let coverage = of(&rows.iter().map(|r| req(r)).collect::<Vec<_>>());
            let due = at(Class::Paged, false, &coverage, rows[rows.len() - 1], h);
            due.map(|(class, w)| {
                assert_eq!(class, Class::Paged);
                w
            })
        };
        // The relay covered the hours 0 to 10, then the revisit of the hours 9 to 34 went down to the hour 20.
        let early = ended(Status::Interrupted, hours(9, 34), 20);
        let rest = hours(9, 20);
        assert_eq!(paged(&[&early], 35), Some(rest));
        assert_eq!(paged(&[&early], 57), Some(rest));
        assert_eq!(paged(&[&early], 58), Some(hours(33, 58)));
        let whole = ended(Status::Ok, hours(33, 58), 33);
        assert_eq!(paged(&[&early, &whole], 58), Some(rest));
        assert_eq!(paged(&[&early, &whole], 67), Some(rest));
        assert_eq!(paged(&[&early, &whole], 68), None, "history has it");
        let relay = of(&[req(&early), req(&whole)]).of(RelayId(1), []);
        let (_, old) = relay.owed(NOW + 20 * HOUR_S, None, false);
        assert_eq!(old, [rest]);
        let done = Revisited {
            started: NOW + 35 * HOUR_S,
            ended: NOW + 35 * HOUR_S + 1,
            ..ended(Status::Ok, rest, 9)
        };
        assert_eq!(paged(&[&early, &done], 35), None);

        let failed = |status, asked: Window, started| Revisited {
            started: NOW + started * HOUR_S,
            ended: NOW + started * HOUR_S + 1,
            ..ended(status, asked, (asked.t_to - NOW) / HOUR_S)
        };
        // The rest failed at hour 36, and the walk of hour 58 too.
        let again = failed(Status::Interrupted, rest, 36);
        assert_eq!(paged(&[&early, &again], 36), None);
        assert_eq!(paged(&[&early, &again], 37), Some(rest));
        assert_eq!(paged(&[&early, &again], 58), Some(hours(33, 58)));
        let nothing = failed(Status::Inconsistent, hours(33, 58), 58);
        assert_eq!(paged(&[&early, &again, &nothing], 58), None);
        assert_eq!(paged(&[&early, &again, &nothing], 59), Some(hours(33, 59)));
        let whole = ended(Status::Ok, hours(33, 59), 33);
        assert_eq!(paged(&[&early, &again, &nothing, &whole], 59), Some(rest));
        // The relay refused the walk of hour 58: the next one comes a day later, and after a probe the newest rest, its own.
        let refused = failed(Status::RefusedAuth, hours(33, 58), 58);
        let rows = [&early, &again, &refused];
        assert_eq!(paged(&rows, 81), None);
        assert_eq!(paged(&rows, 82), Some(hours(34, 82)));
        let coverage = of(&rows.map(req));
        let of_probe = |hour: u64| {
            let probed_at = i64::try_from((NOW + hour * HOUR_S) * 1_000).unwrap();
            let relay = covered(&coverage, Class::Paged, Some(probed_at), 60);
            due(
                Class::Paged,
                false,
                Last::of(&relay, Some(&refused), false),
                NOW + 60 * HOUR_S,
            )
        };
        assert_eq!(of_probe(57), None);
        assert_eq!(of_probe(59), Some((Class::Paged, hours(33, 58))));

        // A paged relay that got a live place, and a NIP-77 one, which live never excuses from its hour.
        let coverage = of(&[req(&early)]);
        let live = |class, h| at(class, true, &coverage, &early, h);
        assert_eq!(live(Class::Paged, 60), Some((Class::Paged, rest)));
        assert_eq!(live(Class::Nip77, 34), Some((Class::Nip77, rest)));
        // Its set for the rest is not shown whole, so pages ask it; and the next hourly set is cut too, so all that it left.
        let set = failed(Status::RefusedSize, rest, 35);
        let hourly = Revisited {
            started: NOW + 36 * HOUR_S,
            ..ended(Status::Ok, hours(0, 36), 30)
        };
        let rows = [
            req(&early),
            neg(&set, Some(rest)),
            neg(&hourly, Some(hours(20, 30))),
        ];
        assert_eq!(
            at(Class::Nip77, true, &of(&rows[..2]), &set, 35),
            Some((Class::Paged, rest))
        );
        assert_eq!(
            at(Class::Nip77, true, &of(&rows), &hourly, 36),
            Some((Class::Paged, hours(0, 30)))
        );
        // Its hourly set leaves its window to pages.
        let coverage = of(&[neg(&hourly, Some(hours(20, 30)))]);
        assert_eq!(
            at(Class::Nip77, false, &coverage, &hourly, 36),
            Some((Class::Paged, hours(0, 30)))
        );
    }

    // Property: after a revisit the history of its relay has its turn for as long as that one took, at most 1 h, when it
    // still has a window to ask: neither the rest nor the next revisit starts before. Source of truth:
    // docs/spec/collect.md#recent-walk ("History has its turn"), by hand: revisits from hour 34 on, for 20 min and for 5 h.
    #[test]
    fn history_has_its_turn() {
        for (took, turn) in [(1_200, 1_200), (5 * HOUR_S, HOUR_S)] {
            let end = NOW + 34 * HOUR_S + took;
            let part = Revisited {
                ended: end,
                ..ended(Status::Ok, hours(9, 34), 20)
            };
            let relay = plan::Relay {
                rest: Some(hours(9, 20)),
                ..relay(vec![hours(20, 34)])
            };
            let last = |history| Last::of(&relay, Some(&part), history);
            for class in [Class::Nip77, Class::Paged] {
                let at = |history, now| window_due(class, false, last(history), now);
                assert_eq!(at(true, end + turn), None);
                assert!(at(true, end + turn + 1).is_some());
                assert!(at(false, end).is_some());
            }
        }
    }

    // Property: the walks of one host that start in 24 h take at most a quarter of what its pace gives, 6,480 requests at
    // 18 a minute and 21,600 at 60, by their counts: a relay that counts 3,000,000 events walks its window with 6,002, and
    // one that counts 2,000,000 beside it only the newest part that the 478 left give; the day after both have their whole
    // quarter. Source of truth: docs/spec/collect.md#recent-walk (count ÷ 500 + 2), the numbers by hand. Hostile: counts
    // of 0 and of `u64::MAX`.
    #[test]
    fn quarter_of_a_host() {
        let day = hours(0, 48);
        let mut walks = Walks::default();
        assert_eq!(walks.left("host", 6_480, NOW), 6_480);
        assert_eq!(part(day, Some(3_000_000), 500, 6_480), Some((day, 6_002)));
        walks.takes("host", NOW, 6_002);
        assert_eq!(walks.left("host", 6_480, NOW), 478);
        assert_eq!(walks.left("other", 6_480, NOW), 6_480);
        // 172,800 s × 478 ÷ 4,002.
        let newest = Window {
            t_from: day.t_to - 20_639,
            t_to: day.t_to,
        };
        assert_eq!(part(day, Some(2_000_000), 500, 478), Some((newest, 478)));
        walks.takes("host", NOW + 60, 478);
        walks.cuts(RelayId(2), NOW + 60);
        assert_eq!(
            (walks.left("host", 6_480, NOW + 60), walks.cut(NOW + 60)),
            (0, 1)
        );
        // At its end a walk that asked less than its count gave keeps what it took.
        walks.takes("host", NOW + 60, 100);
        assert_eq!(walks.left("host", 6_480, NOW + DAY_S - 1), 0);
        assert_eq!(walks.left("host", 6_480, NOW + DAY_S), 6_480 - 478);
        assert_eq!(walks.cut(NOW + DAY_S + 59), 1);
        assert_eq!(walks.left("host", 6_480, NOW + DAY_S + 60), 6_480);
        assert_eq!(walks.cut(NOW + DAY_S + 60), 0);

        assert_eq!((quarter(18), quarter(60)), (6_480, 21_600));
        let larger = part(day, Some(3_000_000), 1_500, 6_480);
        assert_eq!(larger, Some((day, 2_002)), "a relay that cuts at 1,500");
        assert_eq!(part(day, None, 500, 478), Some((day, 0)), "no count");
        assert_eq!(part(day, None, 500, 0), None);
        assert_eq!(part(day, Some(0), 500, 2), Some((day, 2)));
        assert_eq!(part(day, Some(1), 500, 3), Some((day, 3)));
        assert_eq!(part(day, Some(0), 500, 0), None);
        let second = Window {
            t_from: day.t_to - 1,
            t_to: day.t_to,
        };
        assert_eq!(part(day, Some(u64::MAX), 500, 6_480), Some((second, 6_480)));
    }
}
