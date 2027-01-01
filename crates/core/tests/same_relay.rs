//! Which addresses are one relay, as tables worked by hand. The cases are those that real hosts gave (165 of them, on
//! 1 January 2027).

use std::collections::HashSet;

use bigbrotr_core::relay_check::Answer;
use bigbrotr_core::same_relay::{Address, Compared, Document, Shown, counts_as, is_any_path};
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
    let doc = |n| Sha256([n; 32]);
    for (why, address, made_up, want) in [
        ("the same events", gave(0, 50), gave(0, 50), Some(true)),
        (
            "one came between the two",
            gave(0, 50),
            gave(1, 51),
            Some(true),
        ),
        ("other events", gave(0, 50), gave(50, 100), Some(false)),
        ("half of them", gave(0, 50), gave(25, 75), Some(false)),
        (
            "the host knows its paths",
            gave(0, 50),
            status(404),
            Some(false),
        ),
        ("it gives a page", gave(0, 50), status(200), Some(false)),
        (
            "only the path is open to us",
            gave(0, 50),
            status(403),
            Some(false),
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
        (
            "the path is silent",
            gave(0, 50),
            said(Silent, Unknown),
            None,
        ),
        ("the path broke off", gave(0, 50), cut(gave(0, 9)), None),
        ("the address broke off", cut(gave(0, 9)), gave(0, 50), None),
        (
            "one wants auth",
            said(AuthRequired, doc(1)),
            gave(0, 50),
            Some(false),
        ),
        (
            "both, with one document",
            said(AuthRequired, doc(1)),
            said(AuthRequired, doc(1)),
            Some(true),
        ),
        (
            "both, with two",
            said(AuthRequired, doc(1)),
            said(AuthRequired, doc(2)),
            Some(false),
        ),
        (
            "both, with none",
            said(AuthRequired, No),
            said(AuthRequired, No),
            Some(true),
        ),
        (
            "both, and a document is not known",
            said(AuthRequired, doc(1)),
            said(AuthRequired, Unknown),
            None,
        ),
        (
            "both empty, with one document",
            said(Online, doc(1)),
            said(Online, doc(1)),
            Some(true),
        ),
        ("few events, the same", gave(0, 3), gave(0, 3), None),
        ("few events, one other", gave(0, 3), gave(0, 4), Some(false)),
        (
            "empty, and not",
            said(Online, doc(1)),
            gave(0, 50),
            Some(false),
        ),
    ] {
        assert_eq!(is_any_path(&address, &made_up), want, "{why}");
    }
}

/// The first look decides; a later one is believed when the next says the same; what stands is looked at ever more rarely.
#[test]
fn a_verdict_changes_with_two_looks_in_a_row() {
    let mut c = None;
    for (day, look, is_any_path, next_day) in [
        (0, Some(true), true, 1),
        (1, Some(true), true, 2),
        (2, Some(true), true, 4),
        (4, Some(false), true, 5),
        (5, Some(true), true, 10),
        (10, Some(false), true, 11),
        (11, None, true, 12),
        (12, Some(false), false, 13),
        (60, Some(false), false, 90),
    ] {
        c = Compared::after(c, look, day * DAY);
        let c = c.unwrap();
        assert_eq!(
            (c.is_any_path, c.next_ms / DAY),
            (is_any_path, next_day),
            "day {day}"
        );
    }
    assert_eq!(Compared::after(None, None, 0), None);
}

/// `(id, path, wss, answers, any path, by hand)`, and what it counts as.
type Line = (u32, &'static str, bool, bool, bool, Option<u32>, u32);

#[test]
fn one_host_and_the_relays_on_it() {
    let hosts: [(&str, &[Line]); 7] = [
        (
            "the root stands for every path, and a path of its own stays",
            &[
                (1, "/onyx", true, true, true, None, 9),
                (9, "", true, true, true, None, 9),
                (3, "/inbox", true, true, false, None, 3),
            ],
        ),
        (
            "a root of its own: the oldest stands for the others",
            &[
                (5, "", true, true, false, None, 5),
                (7, "/onyx", true, true, true, None, 7),
                (8, "/zulu", true, true, true, None, 7),
            ],
        ),
        (
            "without TLS it is the same relay, while both answer",
            &[
                (1, "/a", false, true, false, None, 2),
                (2, "/a", true, true, false, None, 2),
                (3, "/b", false, true, false, None, 3),
                (4, "/b", true, false, false, None, 4),
            ],
        ),
        (
            "without TLS, and with it any path",
            &[
                (1, "", false, true, false, None, 2),
                (2, "", true, true, true, None, 2),
                (3, "/onyx", false, true, false, None, 2),
                (4, "/onyx", true, true, true, None, 2),
            ],
        ),
        (
            "a person says that it is its own",
            &[
                (1, "", true, true, true, None, 1),
                (2, "/onyx", true, true, true, Some(2), 2),
            ],
        ),
        (
            "a person names the relay",
            &[
                (1, "", true, true, false, None, 1),
                (2, "/b", true, true, false, Some(1), 1),
            ],
        ),
        ("alone", &[(1, "/onyx", true, true, true, None, 1)]),
    ];
    for (why, lines) in hosts {
        let addresses: Vec<Address<'_>> = lines
            .iter()
            .map(
                |&(id, path, is_wss, answers, is_any_path, by_hand, _)| Address {
                    id: RelayId(id),
                    path,
                    is_wss,
                    answers,
                    is_any_path,
                    by_hand: by_hand.map(RelayId),
                },
            )
            .collect();
        let got = counts_as(&addresses);
        for &(id, .., want) in lines {
            assert_eq!(got[&RelayId(id)], RelayId(want), "{why}: {id}");
        }
    }
}
