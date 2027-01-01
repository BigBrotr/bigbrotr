//! What the reports of the actors become, as stories worked by hand. The rules themselves have their tables in `core`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;

use bigbrotr_core::url::Network;
use bigbrotr_net::dial::{Family, Kept, Outcomes, Tcp};
use bigbrotr_net::look::Said;

use super::*;

const MIN: i64 = 60_000;
const A: RelayId = RelayId(1);
/// Of another host.
const B: RelayId = RelayId(2);

fn at(relay: RelayId) -> (Network, u32) {
    (Network::Clearnet, relay.0)
}

fn opened() -> Opened {
    Opened {
        peer: Some(SocketAddr::from(([203, 0, 113, 9], 443))),
        family: Some(Family::V4),
        phases: Phases {
            dns_ms: Some(4),
            tcp_ms: Some(10),
            tls_ms: Some(20),
            upgrade_ms: Some(30),
            ms: Some(60),
        },
    }
}

fn failed(reason: DialError) -> Unopened {
    Unopened {
        reason,
        kept: Kept::default(),
        phases: Phases {
            dns_ms: Some(4),
            ..Phases::default()
        },
        peer: None,
        families: Outcomes {
            v4: Some(Tcp::Timeout),
            v6: None,
        },
    }
}

fn ended(relay: RelayId, looks_at: LooksAt, end: End) -> Ended {
    Ended {
        relay,
        started_ms: 0,
        ended_ms: 0,
        access: Access::Anon,
        looks_at,
        end,
        received: 0,
        rejected: BTreeMap::new(),
        bytes: 0,
        listed: None,
        unserved: 0,
        has_lists: None,
        is_last: true,
    }
}

/// The story of some relays; each line gives the rows that it writes.
#[derive(Default)]
struct Story(Heard);

type Row = (u32, i64, OpenedFor, &'static str, String, &'static str);

fn short(rows: Vec<RelayCheck>) -> Vec<Row> {
    rows.into_iter()
        .map(|r| {
            (
                r.relay.0,
                r.at_ms,
                r.opened_for,
                r.answer.word(),
                r.detail,
                r.state.word(),
            )
        })
        .collect()
}

impl Story {
    fn dial(
        &mut self,
        relay: RelayId,
        kind: Kind,
        at_ms: i64,
        outcome: Result<Opened, Unopened>,
    ) -> Vec<Row> {
        let d = Dial {
            relay,
            kind,
            at_ms,
            host_sockets: 0,
            outcome,
        };
        short(self.0.dialled(&d, at(relay)))
    }

    fn answer(&mut self, relay: RelayId, first: &FirstAnswer) -> Vec<Row> {
        short(self.0.answered(relay, Some(12), first))
    }

    fn hears(&mut self, relay: RelayId, last_ms: i64) -> Vec<Row> {
        let d = Delivered {
            relay,
            bucket_ms: last_ms - last_ms.rem_euclid(5 * MIN),
            first_ms: last_ms,
            last_ms,
            events: 1,
            messages: 1,
        };
        short(self.0.delivered(&d))
    }
}

fn row(
    relay: RelayId,
    at_ms: i64,
    of: OpenedFor,
    answer: &'static str,
    detail: &str,
    state: &'static str,
) -> Row {
    (relay.0, at_ms, of, answer, detail.to_owned(), state)
}

/// One row for one connection, with the steps of its dial, its address and the time of its answer; an hour later one more
/// that says live still hears it, and not before.
#[test]
fn a_live_connection_is_a_row_and_then_one_an_hour() {
    let mut s = Story::default();
    assert_eq!(s.dial(A, Kind::Live, 0, Ok(opened())), []);
    let rows = s.0.answered(A, Some(12), &FirstAnswer::Eose);
    let [r] = rows.as_slice() else {
        panic!("{rows:?}")
    };
    assert_eq!(
        (r.dns_ms, r.tcp_ms, r.tls_ms, r.upgrade_ms, r.answer_ms),
        (Some(4), Some(10), Some(20), Some(30), Some(12))
    );
    assert_eq!(r.ip, Some([203, 0, 113, 9].into()));
    assert_eq!(
        (r.state.word(), r.since_ms, r.until_ms),
        ("online", 0, 240 * MIN)
    );
    assert_eq!(
        s.answer(A, &FirstAnswer::Eose),
        [],
        "a later question on the same connection"
    );
    assert_eq!(s.hears(A, 59 * MIN), []);
    assert_eq!(
        s.hears(A, 61 * MIN),
        [row(A, 61 * MIN, OpenedFor::Live, "online", "", "online")]
    );
    assert_eq!(s.hears(A, 62 * MIN), []);
}

/// A challenge is no answer yet: what comes after it is, and silence after it means that it wants the proof.
#[test]
fn a_challenge_waits_for_what_follows() {
    for (then, answer, state) in [
        (FirstAnswer::Event, "online", "online"),
        (
            FirstAnswer::Closed("auth-required: who are you".into()),
            "auth_required",
            "auth_required",
        ),
        (FirstAnswer::Silence, "auth_required", "auth_required"),
        // It told us why it says nothing else.
        (FirstAnswer::SlowDown, "later", "not_checked"),
    ] {
        let mut s = Story::default();
        s.dial(A, Kind::Live, 0, Ok(opened()));
        assert_eq!(s.answer(A, &FirstAnswer::Auth), []);
        let rows = s.answer(A, &then);
        assert_eq!((rows[0].3, rows[0].5), (answer, state), "{then:?}");
    }
}

/// The installation of the trial: five relays, each on a host of its own.
fn five() -> (Story, [RelayId; 5]) {
    let (mut s, five) = (Story::default(), [1, 2, 3, 4, 5].map(RelayId));
    for r in five {
        s.dial(r, Kind::Live, 0, Ok(opened()));
        s.answer(r, &FirstAnswer::Eose);
    }
    (s, five)
}

/// What a connection for the check alone saw: the first answer, or no connection.
fn look(at_ms: i64, first: Option<FirstAnswer>) -> Look {
    Look {
        at_ms,
        outcome: match first {
            Some(_) => Ok(opened()),
            None => Err(failed(DialError::Timeout)),
        },
        server: None,
        said: first.map(|first| Said {
            first,
            first_ms: 12,
            was_challenged: false,
            events: HashSet::new(),
            was_forged: false,
            is_whole: true,
        }),
    }
}

/// One of five dies and the other four are live: what they bring says nothing of our line, so they are asked beside its
/// silence, once a minute until the word is there. Beside four that answer, three silences say "no answer", since the first
/// that counts.
#[test]
fn one_of_five_dies_and_the_others_are_live() {
    let (mut s, five) = five();
    let dead = five[0];
    let died = 30 * MIN;
    s.0.ended(&ended(dead, LooksAt::Live, End::Complete));
    for r in &five[1..] {
        s.hears(*r, died);
    }
    let (mut asked, mut states) = (Vec::new(), Vec::new());
    for second in (0..300).step_by(5) {
        let now = died + second * 1_000;
        if second == 0 {
            assert_eq!(
                s.dial(dead, Kind::Live, now, Err(failed(DialError::Timeout))),
                []
            );
        }
        for (r, _) in s.0.due(now, 100, five.to_vec(), Some) {
            let said = (r != dead).then_some(FirstAnswer::Event);
            asked.push((second, r));
            for row in short(s.0.looked(r, &look(now, said), Some(at(r)), now)) {
                if r == dead {
                    states.push((second, row.5));
                }
            }
        }
    }
    let others: Vec<i64> = asked
        .iter()
        .filter(|(_, r)| *r != dead)
        .map(|(s, _)| *s)
        .collect();
    assert_eq!(
        states[..3],
        [(60, "online"), (120, "online"), (180, "no_answer")]
    );
    assert_eq!(
        others,
        [0, 0, 0, 0, 65, 65, 65, 65, 125, 125, 125, 125],
        "one round of four a minute, and none after the word"
    );
}

/// However many relays are silent and for however long, one that stands online is asked beside them once a minute at most,
/// and for ten minutes: then they have their word. Fifty of 54 can be our own line, so "online" runs out first; then they
/// are no witnesses any more, and the four that answer all the time give each of them its word.
#[test]
fn what_the_others_are_asked() {
    for (silent, by_hour) in [(1, 1), (50, 6)] {
        let mut s = Story::default();
        let all: Vec<RelayId> = (1..=silent + 4).map(RelayId).collect();
        for r in &all {
            s.dial(*r, Kind::Live, 0, Ok(opened()));
            s.answer(*r, &FirstAnswer::Eose);
        }
        let is_gone = |r: RelayId| r.0 <= silent;
        for r in all.iter().filter(|r| is_gone(**r)) {
            s.0.ended(&ended(*r, LooksAt::Live, End::Complete));
            // Its actor connects again at once.
            let none = Err(failed(DialError::Timeout));
            s.dial(*r, Kind::Live, 30 * MIN, none);
        }
        // By hour: the questions that each of the four gets.
        let mut asked = vec![[0_u32; 4]; 7 * 24];
        let mut told: HashMap<RelayId, i64> = HashMap::new();
        for minute in 30..30 + 7 * 24 * 60 {
            let now = minute * MIN;
            for (r, _) in s.0.due(now, 100, all.clone(), Some) {
                let said = (!is_gone(r)).then_some(FirstAnswer::Event);
                for row in short(s.0.looked(r, &look(now, said), Some(at(r)), now)) {
                    assert!(
                        told.is_empty() || !is_gone(r) || row.5 != "online",
                        "{silent}"
                    );
                    if row.5 == "no_answer" {
                        told.entry(r).or_insert((minute - 30) / 60);
                    }
                }
                let hour = usize::try_from((minute - 30) / 60).unwrap();
                if let Some(n) = (r.0.checked_sub(silent + 1)).map(|n| usize::try_from(n).unwrap())
                {
                    asked[hour][n] += 1;
                }
            }
        }
        let most = |of: &[[u32; 4]]| of.iter().flatten().copied().max();
        assert!(most(&asked[..1]) <= Some(11), "{silent}: {:?}", asked[0]);
        // After the word of the last one: its own check, each two hours, or each hour.
        let last = told.values().copied().max().unwrap_or(i64::MAX);
        assert_eq!(
            told.len(),
            usize::try_from(silent).unwrap(),
            "{silent}: {told:?}"
        );
        assert!(last < by_hour, "{silent}: {last}");
        let after = usize::try_from(last).unwrap() + 1;
        assert!(most(&asked[..after]) <= Some(61), "{silent}: {asked:?}");
        assert!(most(&asked[after..]) <= Some(1), "{silent}: {asked:?}");
    }
}

/// A relay that live hears gets a new connection each two hours, one that is only looked at each hour, and nothing has two
/// at once.
#[test]
fn who_is_due() {
    let mut s = Story::default();
    s.0.due(0, 0, Vec::new(), Some);
    s.dial(A, Kind::Live, 0, Ok(opened()));
    s.answer(A, &FirstAnswer::Eose);
    let mut asked = Vec::new();
    for minute in 0..300 {
        let now = minute * MIN;
        // One that left the registry, or has no connection left, takes no place.
        assert_eq!(s.0.due(now, 1, vec![A, B], |_| None::<()>), []);
        for (r, _) in s.0.due(now, 100, vec![A, B], Some) {
            assert_eq!(s.0.due(now, 100, vec![r], Some), [], "it has one");
            asked.push((minute, r.0));
            s.0.looked(r, &look(now, Some(FirstAnswer::Event)), Some(at(r)), now);
        }
    }
    let of =
        |r: RelayId| -> Vec<i64> { asked.iter().filter(|a| a.1 == r.0).map(|a| a.0).collect() };
    assert_eq!(of(A), [120, 240]);
    // Nobody connected to it in the first ten minutes.
    assert_eq!(of(B), [10, 70, 130, 190, 250]);
    let has = |r: RelayId| (r == B).then_some(r);
    assert_eq!(s.0.due(1_000 * MIN, 1, vec![A, B], has), [(B, B)]);
}

/// An event that somebody made up is no first answer of a relay.
#[test]
fn a_forged_event_makes_no_relay() {
    for (is_known, state) in [(false, "not_checked"), (true, "online")] {
        let mut s = Story::default();
        if is_known {
            s.0.looked(A, &look(0, Some(FirstAnswer::Event)), Some(at(A)), 0);
        }
        let mut l = look(MIN, Some(FirstAnswer::Event));
        if let Some(said) = &mut l.said {
            said.was_forged = true;
        }
        assert_eq!(short(s.0.looked(A, &l, Some(at(A)), MIN))[0].5, state);
    }
}

/// Our own line goes, and every relay is silent: no state changes, however long it lasts.
#[test]
fn our_own_line_is_no_silence_of_a_relay() {
    let (mut s, five) = five();
    for r in five {
        s.0.ended(&ended(r, LooksAt::Live, End::Complete));
    }
    for n in 1..30 {
        for r in five {
            let rows = s.dial(r, Kind::Live, n * MIN, Err(failed(DialError::Timeout)));
            assert!(rows.iter().all(|r| r.5 == "online"), "minute {n}: {rows:?}");
            assert!(n < 4 || rows.is_empty(), "minute {n}: {rows:?}");
        }
        s.0.tick(n * MIN);
    }
    s.dial(five[0], Kind::Live, 30 * MIN, Ok(opened()));
    assert_eq!(
        s.answer(five[0], &FirstAnswer::Event),
        [row(
            five[0],
            30 * MIN,
            OpenedFor::Live,
            "online",
            "",
            "online"
        )]
    );
}

/// While live hears a relay, a second connection that fails or gets a no to its question changes nothing.
#[test]
fn what_live_hears_is_online() {
    let mut s = Story::default();
    s.dial(A, Kind::Live, 0, Ok(opened()));
    s.answer(A, &FirstAnswer::Eose);
    assert_eq!(
        s.dial(A, Kind::Other, MIN, Err(failed(DialError::Http(403)))),
        [row(
            A,
            MIN,
            OpenedFor::Reading,
            "later",
            "HTTP 403",
            "online"
        )]
    );
    s.dial(A, Kind::Other, 2 * MIN, Ok(opened()));
    let end = End::Short {
        reached: 0,
        reason: Reason::Said(Closed::Restricted),
    };
    let rows = short(s.0.ended(&ended(A, LooksAt::Past, end)));
    assert_eq!(
        rows,
        [row(
            A,
            2 * MIN,
            OpenedFor::Reading,
            "later",
            "restricted",
            "online"
        )]
    );
    // Once live is gone, the same no is the word of the relay.
    s.0.ended(&ended(A, LooksAt::Live, End::Complete));
    assert_eq!(
        s.dial(A, Kind::Other, 4 * MIN, Err(failed(DialError::Http(403)))),
        [row(
            A,
            4 * MIN,
            OpenedFor::Reading,
            "refuses",
            "HTTP 403",
            "refuses"
        )]
    );
}

/// A relay that wants auth says so on each connection: the second time is no "not now".
#[test]
fn the_same_answer_twice_is_the_same_answer() {
    let mut s = Story::default();
    let no = || FirstAnswer::Closed("auth-required: who are you".into());
    s.dial(A, Kind::Live, 0, Ok(opened()));
    s.answer(A, &no());
    s.dial(A, Kind::Other, MIN, Ok(opened()));
    let end = End::Short {
        reached: 0,
        reason: Reason::Said(Closed::AuthRequired),
    };
    let rows = short(s.0.ended(&ended(A, LooksAt::Past, end)));
    assert_eq!((rows[0].3, rows[0].5), ("auth_required", "auth_required"));
}

/// A relay with an address of each family: on a machine with no IPv6 at all one road is ours, and where IPv6 is broken its
/// silence says nothing until somebody is reached over it.
#[test]
fn a_silence_over_both_families() {
    for (v6, rows) in [(Tcp::Monitor, 1), (Tcp::NotTried, 1), (Tcp::Timeout, 0)] {
        let mut s = Story::default();
        // It stands online from its first answer, and is beside A with its second.
        for at in [0, MIN] {
            s.dial(B, Kind::Live, at, Ok(opened()));
            s.answer(B, &FirstAnswer::Eose);
        }
        let mut silent = failed(DialError::Timeout);
        silent.families.v6 = Some(v6);
        assert_eq!(
            s.dial(A, Kind::Live, MIN, Err(silent)).len(),
            rows,
            "{v6:?}"
        );
    }
}

/// What we stop, and what fails on our side, is no row.
#[test]
fn a_fault_of_ours_is_no_row() {
    let mut s = Story::default();
    for ours in [
        DialError::Monitor,
        DialError::ProxyUnreachable,
        DialError::Dns(Dns::Failed),
    ] {
        assert_eq!(s.dial(A, Kind::Other, 0, Err(failed(ours))), []);
    }
    s.dial(A, Kind::Other, MIN, Ok(opened()));
    let end = End::Short {
        reached: 0,
        reason: Reason::Stopped,
    };
    assert_eq!(short(s.0.ended(&ended(A, LooksAt::Past, end))), []);
    s.dial(B, Kind::Other, MIN, Ok(opened()));
    assert_eq!(
        s.hears(B, MIN + 100).len(),
        1,
        "and no silence of it waited for a witness"
    );
}
