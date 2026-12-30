//! The history of a made network, second by second on a clock of its own: the plan, the ways and the ranges are those of
//! the runner, the relays answer at a pace of their own, and one link brings what they give. No I/O.

use std::collections::{BTreeSet, HashSet, VecDeque};

use bigbrotr_core::session::Status;
use bigbrotr_core::{Class, RelayId, Window};
use bigbrotr_net::actor::Fit;
use bigbrotr_store::coverage::Refused;

use super::plan::{Inputs, Relay, left, merged, next};
use super::range::{End, Range, Ranges};
use super::ways::Ways;

/// 2026-12-15 12:00 UTC.
const NOW: u64 = 1_797_336_000;
const DAY: u64 = 86_400;
/// The events of a page, and the bytes of one on the wire (docs/spec/flow.md#history-memory).
const PAGE: u64 = 500;
const EVENT_BYTES: u64 = 2_500;
/// A dial that nobody answers, and the wait after it.
const DIAL_S: u64 = 10;
const AWAY_S: u64 = 600;

/// A relay with `month` events in each of its last `months` months. It gives a page in `answer_s`, at most one a second.
#[derive(Clone, Copy, Debug)]
struct Made {
    month: u64,
    months: u64,
    answer_s: u64,
    dead: bool,
    /// It refuses each window whose top is so many days old, or older, and gives nothing of it (`refused_age`).
    refuses: Option<u64>,
}

impl Made {
    /// Its events in `w`, by the seconds that `w` has of its life.
    fn events(&self, w: Window) -> u64 {
        let born = NOW - self.months * 30 * DAY;
        let seconds = w.t_to.saturating_sub(w.t_from.max(born));
        (seconds * self.month).div_ceil(30 * DAY)
    }

    fn refuses(&self, w: Window) -> bool {
        self.refuses.is_some_and(|days| w.t_to <= NOW - days * DAY)
    }
}

struct Session {
    relay: usize,
    range: Window,
    asked: Window,
    fit: Fit,
    pages: u64,
    /// The second at which its next page is ready.
    ready: u64,
}

/// The seconds until each relay of `net` that lives has given its history, with `places` of the pool and `bandwidth`
/// bytes a second: the plan runs each `every` seconds, and with `again` one second after a session ended.
fn end(net: &[Made], places: usize, bandwidth: u64, every: u64, again: bool) -> u64 {
    let mut ranges = Ranges::default();
    let id = |n: usize| RelayId(u32::try_from(n).unwrap());
    let place = |r: RelayId| usize::try_from(r.0).unwrap();
    let mut relays: Vec<Relay> = (0..net.len())
        .map(|n| Relay {
            id: id(n),
            class: Class::Paged,
            top: Some(NOW),
            served: 0,
            depth_limit: None,
            covered: Vec::new(),
            present: Vec::new(),
            revisited: None,
            rest: None,
            denied: None,
            broad_filters: false,
            probed_at: None,
            refused: Vec::new(),
            recovered: Vec::new(),
            range: Range::default(),
            walks_history: true,
            sync: None,
        })
        .collect();
    let mut away = vec![0; net.len()];
    let mut sessions: Vec<Session> = Vec::new();
    // The pages that wait for the link, by their session, and the bytes that it has room for in this second.
    let mut link: VecDeque<usize> = VecDeque::new();
    let mut room = 0;
    let mut has_ended = false;
    for t in 0.. {
        assert!(t < 400 * DAY, "the walk did not end");
        if t % every == 0 || again && has_ended {
            let busy: HashSet<RelayId> = sessions.iter().map(|s| id(s.relay)).collect();
            let free = |r: &Relay| !busy.contains(&r.id) && away[place(r.id)] <= t;
            let ways = Ways::open(
                places.saturating_sub(busy.len()),
                relays.iter().filter(|r| free(r)).map(|r| r.id),
            );
            let inputs = Inputs {
                clock: NOW,
                since: 0,
                present: false,
                relays: relays.clone(),
                busy,
                credit: 1,
                ways,
            };
            let is_open = |(r, m): (&Relay, &Made)| !m.dead && left(r, &inputs).is_some();
            if !inputs.relays.iter().zip(net).any(is_open) {
                return t;
            }
            for start in next(&inputs) {
                let relay = place(start.relay);
                let made = net[relay];
                let whole = made.events(start.window) <= PAGE;
                let newest = Range::default().of(start.window);
                let (asked, fit) = match whole {
                    true => (start.window, Fit::Whole),
                    false => (newest, Fit::Cut),
                };
                sessions.push(Session {
                    relay,
                    range: start.window,
                    asked,
                    fit,
                    pages: made.events(asked).div_ceil(PAGE).max(1),
                    ready: t + if made.dead { DIAL_S } else { 1 + made.answer_s },
                });
            }
            has_ended = false;
        }
        room = (room + bandwidth).min(bandwidth.max(PAGE * EVENT_BYTES));
        let gives = |s: &Session| !net[s.relay].dead && !net[s.relay].refuses(s.asked);
        for s in sessions.iter().filter(|s| s.ready == t && gives(s)) {
            link.push_back(s.relay);
        }
        let bytes_of =
            |s: &Session| (net[s.relay].events(s.asked) * EVENT_BYTES).min(PAGE * EVENT_BYTES);
        while let Some(&relay) = link.front() {
            let s = sessions.iter_mut().find(|s| s.relay == relay).unwrap();
            let bytes = bytes_of(s);
            if bytes > room {
                break;
            }
            room -= bytes;
            link.pop_front();
            s.pages -= 1;
            s.ready = t + net[relay].answer_s.max(1);
            relays[relay].served += bytes;
        }
        sessions.retain(|s| {
            let dead = net[s.relay].dead;
            if s.pages > 0 && (gives(s) || s.ready != t) {
                return true;
            }
            has_ended = true;
            let r = &mut relays[s.relay];
            let (status, covered) = if dead {
                (Status::Interrupted, Window::EMPTY)
            } else if gives(s) {
                (Status::Ok, s.asked)
            } else {
                // The refusal of a longer range says nothing of the relay: its newest month is asked next.
                if !s.asked.spans_months() {
                    r.refused.push(Refused {
                        status: Status::RefusedAge,
                        top: s.asked.t_to,
                        started_ms: 0,
                    });
                }
                (Status::RefusedAge, Window::EMPTY)
            };
            if dead {
                away[s.relay] = t + AWAY_S;
            }
            r.covered = merged(r.covered.drain(..).chain([covered]));
            let end = End {
                range: s.range,
                asked: s.asked,
                status,
                fit: s.fit,
                covered,
                holes: BTreeSet::new(),
                own_close: dead,
            };
            ranges.end(r.id, end);
            r.range = ranges.of(r.id);
            false
        });
    }
    unreachable!()
}

/// `n` relays of all sizes: one in 20 has 5,000 events a month. A fifth is slow, with 5 s for a page, or dead.
fn mixed(n: u64) -> Vec<Made> {
    let sizes = [20, 500, 100, 400, 50];
    (0..n)
        .zip(sizes.into_iter().cycle())
        .map(|(n, month)| Made {
            month: if n % 20 == 0 { 5_000 } else { month },
            months: 6 + (n * 7) % 19,
            answer_s: if n % 10 == 3 { 5 } else { 0 },
            dead: n % 10 == 8,
            refuses: None,
        })
        .collect()
}

// plan::fewer_sockets_same_end. Property: with a fifth of 500 relays slow or dead, 100 places of the pool end the
// history of all as soon as 400 do, to a tenth: at 5 MB/s the link is what holds them. With 10 places the slow and the
// dead hold it, and the end is later: the made network is one where places count. With the steps alone the end is later
// too. Source of truth: the seconds that the relays and the link of this file take.
#[test]
fn fewer_sockets_same_end() {
    let net = mixed(500);
    let [ten, hundred, most] = [10, 100, 400].map(|places| end(&net, places, 5_000_000, 30, true));
    assert!(hundred.abs_diff(most) * 10 < most, "{hundred} s, {most} s");
    assert!(ten > most * 11 / 10, "{ten} s, {most} s");
    let steps_alone = end(&net, 400, 5_000_000, 30, false);
    assert!(steps_alone > most * 11 / 10, "{steps_alone} s, {most} s");
}

// plan::refusals_hold_no_place. Property: relays that refuse hold nothing that the others can use: beside 200 of them,
// half refusing from the first window and half below their newest 60 days, 300 relays end as soon as alone, to a tenth,
// with 10 places as with 100; and those that refuse are done too. Source of truth: the seconds that the relays and the
// link of this file take.
#[test]
fn refusals_hold_no_place() {
    let alone = mixed(300);
    let refuses = |(n, made): (u64, Made)| Made {
        refuses: Some(n % 2 * 60),
        dead: false,
        ..made
    };
    let beside: Vec<Made> = (0..).zip(mixed(200)).map(refuses).collect();
    let both = [alone.clone(), beside].concat();
    for places in [10, 100] {
        let [alone, both] = [&alone, &both].map(|net| end(net, places, 5_000_000, 30, true));
        assert!(
            both * 10 <= alone * 11,
            "{places} places: {both} s, {alone} s"
        );
    }
}
