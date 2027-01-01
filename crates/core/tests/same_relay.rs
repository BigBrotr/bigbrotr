//! Which addresses are one relay, as tables worked by hand. The cases are those that real hosts gave (165 of them, on
//! 1 January 2027).

use std::collections::HashSet;

use bigbrotr_core::relay_check::Answer;
use bigbrotr_core::same_relay::{
    Address, Compared, CountsAs, Document, Seen, Shown, compare, counts_as, folder,
};
use bigbrotr_core::{EventId, RelayId};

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

/// The same events prove one relay at once; "different", and all that turns a proof over, needs two looks in a row, the
/// second an hour later. Without a proof it is looked at each day.
#[test]
fn a_verdict_changes_with_two_looks_in_a_row() {
    use Seen::{Alike, Different, Same};
    const HOUR: i64 = 3_600_000;
    type Look = (i64, Option<Seen>, Option<Seen>, i64);
    // Hours: the look, what it told, what is settled, the next look.
    let stories: [(&str, &[Look]); 4] = [
        (
            "a copy, found out once it gives events",
            &[
                (0, None, None, 24),
                (24, Some(Alike), Some(Alike), 48),
                (960, Some(Alike), Some(Alike), 984),
                (984, Some(Same), Some(Same), 1_008),
                (1_008, Some(Same), Some(Same), 1_032),
                (1_056, Some(Same), Some(Same), 1_128),
                (1_128, Some(Different), Some(Same), 1_129),
                (1_129, Some(Same), Some(Same), 1_274),
                (1_274, Some(Different), Some(Same), 1_275),
                (1_275, None, Some(Same), 1_299),
                // It wants auth now: what was proven stands.
                (1_299, Some(Alike), Some(Same), 1_323),
                (1_323, Some(Different), Some(Different), 1_347),
                (3_483, Some(Different), Some(Different), 4_203),
            ],
        ),
        (
            "a relay of its own: not known until the second look",
            &[
                (0, Some(Different), None, 1),
                (1, Some(Different), Some(Different), 25),
            ],
        ),
        (
            "a copy that one look took for a relay of its own",
            &[
                (0, Some(Different), None, 1),
                (1, Some(Same), Some(Same), 25),
                (25, Some(Different), Some(Same), 26),
                (26, Some(Same), Some(Same), 51),
            ],
        ),
        (
            "nothing told in between",
            &[
                (0, Some(Alike), Some(Alike), 24),
                (24, Some(Different), Some(Alike), 25),
                (25, None, Some(Alike), 49),
                (49, Some(Alike), Some(Alike), 73),
                (73, Some(Different), Some(Different), 97),
            ],
        ),
    ];
    for (story, looks) in stories {
        let mut c = None;
        for &(at, look, seen, next) in looks {
            let now = Compared::after(c, look, at * HOUR);
            assert_eq!(
                (now.seen, now.next_ms / HOUR),
                (seen, next),
                "{story}: hour {at}"
            );
            c = Some(now);
        }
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
    let hosts: [(&str, Vec<Line>, (usize, usize)); 11] = [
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
            "without TLS another server answers, whose root is the one with TLS",
            vec![
                (1, "/onyx", false, Some(Same), None, None, copy(3)),
                (2, "", false, Some(Same), Some(Same), None, copy(3)),
                (3, "", true, Some(Different), None, None, Relay),
                (4, "/zulu", true, Some(Same), None, None, Relay),
            ],
            (2, 0),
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
                    folder: "",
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

/// A server that gives each person a folder answers on every path in it: each folder is one relay, and the root another.
#[test]
fn each_folder_has_its_own_relay() {
    let one = |id, path, any_path| Address {
        id: RelayId(id),
        path,
        is_wss: true,
        any_path: Some(any_path),
        folder: if any_path == Seen::Same {
            folder(path)
        } else {
            ""
        },
        with_tls: None,
        by_hand: None,
    };
    let got = counts_as(&[
        one(1, "", Seen::Same),
        one(2, "/onyx", Seen::Same),
        one(3, "/a/inbox", Seen::Same),
        one(4, "/a/outbox", Seen::Same),
        one(5, "/b/inbox", Seen::Same),
        one(6, "/b/own", Seen::Different),
    ]);
    let want = [
        CountsAs::Relay,
        CountsAs::Copy(RelayId(1)),
        CountsAs::Relay,
        CountsAs::Copy(RelayId(3)),
        CountsAs::Relay,
        CountsAs::Relay,
    ];
    assert_eq!(got.into_values().collect::<Vec<_>>(), want);
}

#[test]
fn the_folder_of_a_path() {
    for (path, want) in [
        ("", ""),
        ("/", ""),
        ("/a", ""),
        ("/a/", ""),
        ("/a/b", "/a"),
        ("/a/b/", "/a"),
        ("/a/b/c", "/a/b"),
    ] {
        assert_eq!(folder(path), want, "{path}");
    }
}
