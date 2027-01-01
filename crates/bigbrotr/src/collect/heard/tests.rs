//! What the reports of the actors become, as stories worked by hand. The rules themselves have their tables in `core`.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use bigbrotr_core::url::Network;
use bigbrotr_net::dial::{Family, Kept, Outcomes, Tcp};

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
        short(self.0.dialled(&d, at(relay), at_ms + 1_000))
    }

    fn answer(&mut self, relay: RelayId, now_ms: i64, first: &FirstAnswer) -> Vec<Row> {
        short(self.0.answered(relay, Some(12), first, now_ms))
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
        short(self.0.delivered(&d, last_ms))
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
    let rows = s.0.answered(A, Some(12), &FirstAnswer::Eose, 500);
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
        ("online", 0, 120 * MIN)
    );
    assert_eq!(
        s.answer(A, 600, &FirstAnswer::Eose),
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
    ] {
        let mut s = Story::default();
        s.dial(A, Kind::Live, 0, Ok(opened()));
        assert_eq!(s.answer(A, 10, &FirstAnswer::Auth), []);
        let rows = s.answer(A, 20, &then);
        assert_eq!((rows[0].3, rows[0].5), (answer, state), "{then:?}");
    }
}

/// Nothing is said of a relay while every other one is silent too; with the answer of another host its silences count, and
/// the second says "no answer".
#[test]
fn our_own_line_is_no_silence_of_a_relay() {
    let mut s = Story::default();
    for r in [A, B] {
        s.dial(r, Kind::Live, 0, Ok(opened()));
        s.answer(r, 500, &FirstAnswer::Eose);
        s.0.ended(&ended(r, LooksAt::Live, End::Complete), MIN);
    }
    for n in 1..5 {
        for r in [A, B] {
            assert_eq!(
                s.dial(r, Kind::Live, n * MIN, Err(failed(DialError::Timeout))),
                [],
                "the line is gone"
            );
        }
        s.0.tick(n * MIN);
    }
    s.0.tick(10 * MIN);
    assert_eq!(
        s.dial(A, Kind::Live, 10 * MIN, Err(failed(DialError::Timeout))),
        []
    );
    s.dial(B, Kind::Live, 10 * MIN + 500, Ok(opened()));
    assert_eq!(
        s.answer(B, 10 * MIN + 900, &FirstAnswer::Event),
        [
            row(A, 10 * MIN, OpenedFor::Live, "silent", "timeout", "online"),
            row(B, 10 * MIN + 500, OpenedFor::Live, "online", "", "online"),
        ]
    );
    s.dial(B, Kind::Other, 12 * MIN, Ok(opened()));
    s.hears(B, 12 * MIN + 200);
    assert_eq!(
        s.dial(A, Kind::Live, 12 * MIN, Err(failed(DialError::PortClosed))),
        [row(
            A,
            12 * MIN,
            OpenedFor::Live,
            "silent",
            "port-closed",
            "no_answer"
        )]
    );
}

/// While live hears a relay, a second connection that fails or gets a no to its question changes nothing.
#[test]
fn what_live_hears_is_online() {
    let mut s = Story::default();
    s.dial(A, Kind::Live, 0, Ok(opened()));
    s.answer(A, 500, &FirstAnswer::Eose);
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
    let rows = short(s.0.ended(&ended(A, LooksAt::Past, end), 2 * MIN));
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
    s.0.ended(&ended(A, LooksAt::Live, End::Complete), 3 * MIN);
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
    s.answer(A, 500, &no());
    s.dial(A, Kind::Other, MIN, Ok(opened()));
    let end = End::Short {
        reached: 0,
        reason: Reason::Said(Closed::AuthRequired),
    };
    let rows = short(s.0.ended(&ended(A, LooksAt::Past, end), MIN));
    assert_eq!((rows[0].3, rows[0].5), ("auth_required", "auth_required"));
}

/// A relay with an address of each family: on a machine with no IPv6 at all one road is ours, and where IPv6 is broken its
/// silence says nothing until somebody is reached over it.
#[test]
fn a_silence_over_both_families() {
    for (v6, rows) in [(Tcp::Monitor, 1), (Tcp::NotTried, 1), (Tcp::Timeout, 0)] {
        let mut s = Story::default();
        s.dial(B, Kind::Live, MIN, Ok(opened()));
        s.answer(B, MIN + 500, &FirstAnswer::Eose);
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
    assert_eq!(short(s.0.ended(&ended(A, LooksAt::Past, end), MIN)), []);
    s.dial(B, Kind::Other, MIN, Ok(opened()));
    assert_eq!(
        s.hears(B, MIN + 100).len(),
        1,
        "and no silence of it waited for a witness"
    );
}
