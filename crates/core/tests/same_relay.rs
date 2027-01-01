//! Which addresses are one relay, as tables worked by hand. The cases are those that real hosts gave (165 of them, on
//! 1 January 2027).

use std::collections::HashSet;

use bigbrotr_core::relay_check::Answer;
use bigbrotr_core::same_relay::{
    Address, Compared, CountsAs, Document, Seen, Shown, compare, counts_as,
};
use bigbrotr_core::{EventId, RelayId};

const DAY: i64 = 86_400_000;

/// Events `from` to `to`.
fn gave(from: u8, to: u8) -> Shown {
    Shown {
        answer: Answer::Online,
        status: None,
        is_whole: true,
        events: (from..to).map(|n| EventId([n; 32])).collect(),
        document: Document::Unknown,
    }
}

fn said(answer: Answer, document: Document) -> Shown {
    Shown {
        answer,
        events: HashSet::new(),
        document,
        ..gave(0, 0)
    }
}

fn status(status: u16) -> Shown {
    Shown {
        status: Some(status),
        ..said(Answer::of_http(status, false), Document::Unknown)
    }
}

fn cut(s: Shown) -> Shown {
    Shown {
        is_whole: false,
        ..s
    }
}

#[test]
fn an_address_is_compared_with_a_path_that_nobody_made() {
    use Answer::{AuthRequired, Later, Online, Silent};
    use Document::{None as No, Sha256, Unknown};
    use Seen::{Alike, Different, Same};
    let doc = |n| Sha256([n; 32]);
    let with = |s: Shown, document| Shown { document, ..s };
    for (why, address, made_up, want) in [
        ("the same events", gave(0, 50), gave(0, 50), Some(Same)),
        (
            "one came between the two",
            gave(0, 50),
            gave(1, 51),
            Some(Same),
        ),
        ("other events", gave(0, 50), gave(50, 100), Some(Different)),
        ("half of them", gave(0, 50), gave(25, 75), Some(Different)),
        (
            "the host knows its paths",
            gave(0, 50),
            status(404),
            Some(Different),
        ),
        ("it gives a page", gave(0, 50), status(200), Some(Different)),
        (
            "only the path is open to us",
            gave(0, 50),
            status(403),
            Some(Different),
        ),
        (
            "the path is silent, twice",
            gave(0, 50),
            said(Silent, Unknown),
            Some(Different),
        ),
        ("the host is in trouble", gave(0, 50), status(503), None),
        ("it slows us down", gave(0, 50), status(429), None),
        (
            "it slows the address down",
            said(Later, Unknown),
            gave(0, 50),
            None,
        ),
        (
            "the address is silent",
            said(Silent, Unknown),
            gave(0, 50),
            None,
        ),
        ("the path broke off", gave(0, 50), cut(gave(0, 9)), None),
        ("the address broke off", cut(gave(0, 9)), gave(0, 50), None),
        (
            "one wants auth",
            said(AuthRequired, doc(1)),
            gave(0, 50),
            Some(Different),
        ),
        (
            "both, with two documents",
            said(AuthRequired, doc(1)),
            said(AuthRequired, doc(2)),
            Some(Different),
        ),
        (
            "both, with one document",
            said(AuthRequired, doc(1)),
            said(AuthRequired, doc(1)),
            Some(Alike),
        ),
        (
            "both, with none",
            said(AuthRequired, No),
            said(AuthRequired, No),
            Some(Alike),
        ),
        (
            "both, not known",
            said(AuthRequired, doc(1)),
            said(AuthRequired, Unknown),
            Some(Alike),
        ),
        (
            "both empty, with one document",
            said(Online, doc(1)),
            said(Online, doc(1)),
            Some(Alike),
        ),
        (
            "both empty, with none",
            said(Online, No),
            said(Online, No),
            Some(Alike),
        ),
        (
            "empty, and not",
            said(Online, doc(1)),
            gave(0, 50),
            Some(Different),
        ),
        (
            "few events",
            with(gave(0, 3), doc(1)),
            with(gave(0, 3), doc(1)),
            Some(Same),
        ),
        (
            "few events, one other",
            gave(0, 3),
            gave(0, 4),
            Some(Different),
        ),
        (
            "few events, and no word of a document",
            gave(0, 3),
            gave(0, 3),
            Some(Alike),
        ),
    ] {
        assert_eq!(compare(&address, &made_up), want, "{why}");
    }
}

/// The first proof decides; a later one is believed when the next says the same. Without a proof it is looked at each day.
#[test]
fn a_verdict_changes_with_two_looks_in_a_row() {
    use Seen::{Alike, Different, Same};
    let mut c = None;
    for (day, look, seen, next_day) in [
        (0, None, None, 1),
        (1, Some(Alike), Some(Alike), 2),
        (40, Some(Alike), Some(Alike), 41),
        // It gives events now.
        (41, Some(Same), Some(Same), 42),
        (42, Some(Same), Some(Same), 43),
        (44, Some(Same), Some(Same), 47),
        (47, Some(Different), Some(Same), 48),
        (48, Some(Same), Some(Same), 55),
        (55, Some(Different), Some(Same), 56),
        (56, None, Some(Same), 57),
        // It wants auth now: what was proven stands.
        (57, Some(Alike), Some(Same), 58),
        (58, Some(Different), Some(Different), 59),
        (150, Some(Different), Some(Different), 180),
    ] {
        let now = Compared::after(c, look, day * DAY);
        assert_eq!((now.seen, now.next_ms / DAY), (seen, next_day), "day {day}");
        c = Some(now);
    }
}

/// `(id, path, wss, beside any path, beside the same path with TLS, by hand)`, and what it counts as.
type Line = (
    u32,
    &'static str,
    bool,
    Option<Seen>,
    Option<Seen>,
    Option<u32>,
    CountsAs,
);

#[test]
fn one_host_and_the_relays_on_it() {
    use CountsAs::Relay;
    use Seen::{Alike, Different, Same};
    let copy = |of| CountsAs::Copy(RelayId(of));
    let unknown = |beside| CountsAs::NotKnown(RelayId(beside));
    // What stands there, its addresses, and the two numbers: the relays, and the addresses not known.
    let hosts: [(&str, Vec<Line>, (usize, usize)); 10] = [
        (
            "the root stands for every path, and a path of its own stays",
            vec![
                (1, "/onyx", true, Some(Same), None, None, copy(9)),
                (9, "", true, Some(Same), None, None, Relay),
                (3, "/inbox", true, Some(Different), None, None, Relay),
            ],
            (2, 0),
        ),
        (
            "a root of its own: the oldest stands for the others",
            vec![
                (5, "", true, Some(Different), None, None, Relay),
                (7, "/onyx", true, Some(Same), None, None, Relay),
                (8, "/zulu", true, Some(Same), None, None, copy(7)),
            ],
            (2, 0),
        ),
        (
            "all want auth: a bot that invents names does not raise the number",
            vec![
                (1, "/onyx", true, Some(Alike), None, None, unknown(2)),
                (2, "", true, Some(Alike), None, None, Relay),
                (3, "/zulu", true, Some(Alike), None, None, unknown(2)),
                (4, "/papa", true, None, None, None, unknown(2)),
            ],
            (1, 3),
        ),
        (
            "the same, and the root is not in our list: one relay is there",
            vec![
                (1, "/onyx", true, Some(Alike), None, None, Relay),
                (3, "/zulu", true, Some(Alike), None, None, unknown(1)),
            ],
            (1, 1),
        ),
        (
            "one of them gives events of its own now",
            vec![
                (2, "", true, Some(Alike), None, None, Relay),
                (3, "/zulu", true, Some(Different), None, None, Relay),
                (4, "/papa", true, Some(Alike), None, None, unknown(2)),
            ],
            (2, 1),
        ),
        (
            "without TLS it is the same relay when the events say so",
            vec![
                (1, "", false, Some(Different), Some(Same), None, copy(2)),
                (2, "", true, Some(Different), None, None, Relay),
                (
                    3,
                    "/b",
                    false,
                    Some(Different),
                    Some(Alike),
                    None,
                    unknown(4),
                ),
                (4, "/b", true, Some(Different), None, None, Relay),
                (
                    5,
                    "/c",
                    false,
                    Some(Different),
                    Some(Different),
                    None,
                    Relay,
                ),
                (6, "/c", true, Some(Different), None, None, Relay),
            ],
            (4, 1),
        ),
        (
            "without TLS, and with it any path",
            vec![
                (1, "", false, None, Some(Same), None, copy(2)),
                (2, "", true, Some(Same), None, None, Relay),
                (3, "/onyx", false, None, Some(Same), None, copy(2)),
                (4, "/onyx", true, Some(Same), None, None, copy(2)),
            ],
            (1, 0),
        ),
        (
            "a person says that it is its own",
            vec![
                (1, "", true, Some(Same), None, None, Relay),
                (2, "/onyx", true, Some(Same), None, Some(2), Relay),
            ],
            (2, 0),
        ),
        (
            "a person names the relay",
            vec![
                (1, "", true, Some(Different), None, None, Relay),
                (2, "/b", true, Some(Different), None, Some(1), copy(1)),
            ],
            (1, 0),
        ),
        (
            "alone",
            vec![(1, "/onyx", true, Some(Same), None, None, Relay)],
            (1, 0),
        ),
    ];
    for (why, lines, numbers) in hosts {
        let addresses: Vec<Address<'_>> = lines
            .iter()
            .map(
                |&(id, path, is_wss, any_path, with_tls, by_hand, _)| Address {
                    id: RelayId(id),
                    path,
                    is_wss,
                    any_path,
                    with_tls,
                    by_hand: by_hand.map(RelayId),
                },
            )
            .collect();
        let got = counts_as(&addresses);
        for &(id, .., want) in &lines {
            assert_eq!(got[&RelayId(id)], want, "{why}: {id}");
            assert_eq!(want.is_signed(), want == Relay, "{why}: {id}");
        }
        let relays = got.values().filter(|c| **c == Relay).count();
        let not_known = got
            .values()
            .filter(|c| matches!(c, CountsAs::NotKnown(_)))
            .count();
        assert_eq!((relays, not_known), numbers, "{why}");
    }
}
