//! The decisions of the list: which relays a choice takes, and in which order.

#![allow(clippy::unwrap_used)]

use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relays::{NOT_COMPARED, Row, Terms};
use bigbrotr_pages::shape::Thing;
use bigbrotr_pages::things::{RelayState, Standing};

use super::{DAY, One, filters, fits, more, not_checked, order, usual};

const NOW: u64 = 1_798_000_000;

fn one(name: &str, state: RelayState, silent_days: Option<u64>) -> One {
    One {
        row: Row {
            relay: format!("wss://{name}.example"),
            now: Standing {
                state,
                since: silent_days.map(|days| NOW - days * DAY),
            },
            days: vec![Some(state != RelayState::NoAnswer), None],
            events: None,
            on_no_other_relay: None,
            delay_s: None,
            stated: None,
            no_document: None,
            country: None,
            in_relay_lists: None,
        },
        nips: vec![],
        company: None,
        network: "clearnet",
        known_since: NOW,
        found_in: "an event",
        has_kind: false,
    }
}

fn all() -> Vec<One> {
    let mut rich = one("rich", RelayState::Online, None);
    rich.row.stated = Some(Terms {
        writes: Some("payment required".into()),
        max_message_length: Some(65_536),
        max_limit: None,
        software: Some("Strfry 1.0".into()),
    });
    rich.row.country = Some("FI".into());
    rich.row.in_relay_lists = Some(40);
    rich.company = Some("Larkfield Hosting".into());
    rich.nips = vec![1, 77];
    rich.has_kind = true;
    rich.known_since = NOW - DAY;
    let mut onion = one("onion", RelayState::AuthRequired, None);
    onion.network = "tor";
    onion.row.in_relay_lists = Some(41);
    // its document was read and states nothing; those of the others were never read
    onion.row.stated = Some(Terms::default());
    vec![
        one("week", RelayState::NoAnswer, Some(6)),
        one("month", RelayState::NoAnswer, Some(7)),
        one("years", RelayState::NoAnswer, Some(900)),
        one("never", RelayState::NoAnswer, None),
        one("closed", RelayState::Refuses, Some(8)),
        rich,
        onion,
    ]
}

fn names(all: &[One]) -> String {
    let name = |one: &One| {
        let name = one.row.relay.trim_start_matches("wss://");
        name.trim_end_matches(".example").to_owned()
    };
    all.iter().map(name).collect::<Vec<_>>().join(" ")
}

#[test]
fn each_choice_takes_its_relays() {
    let cases: [(&'static str, &str, &str); 22] = [
        ("name", "WSS://Mon", "month"),
        ("name", "", "week month years never closed rich onion"),
        ("now", "online", "rich"),
        ("now", "refuses", "closed"),
        ("no_answer_for", "7d", "week"),
        ("no_answer_for", "30d", "month"),
        ("no_answer_for", "1y", ""),
        ("no_answer_for", "more", "years"),
        ("no_answer_for", "never", "never"),
        ("writes", "payment_required", "rich"),
        ("writes", "not_stated", "onion"),
        ("max_message_length", "65536", "rich"),
        ("max_message_length", "65537", ""),
        ("nip", "77", "rich"),
        ("in_relay_lists", "40", "rich onion"),
        ("in_relay_lists", "41", "onion"),
        ("kind", "1", "rich"),
        ("country", "fi", "rich"),
        ("company", "larkfield hosting", "rich"),
        ("software", "strfry", "rich"),
        ("software", "strfry 1.0", "rich"),
        ("network", "tor", "onion"),
    ];
    for (name, value, wanted) in cases {
        let asked = Asked(vec![(name, value.to_owned())]);
        let filters = filters(&asked).unwrap();
        let mut found = all();
        found.retain(|one| fits(&filters, one, NOW) == Some(true));
        assert_eq!(names(&found), wanted, "{name}={value}");
    }
}

// Source of truth: "no data is said, never guessed".
#[test]
fn a_relay_of_which_it_is_not_known_is_not_left_out_in_silence() {
    let cases: [(&[(&'static str, &str)], &str); 8] = [
        (&[("kind", "1")], "week month years never closed onion"),
        (&[("country", "IT")], "week month years never closed onion"),
        (&[("country", "IT"), ("now", "refuses")], "closed"),
        (&[("country", "IT"), ("now", "online")], ""),
        (&[("writes", "open")], "week month years never closed"),
        (&[("in_relay_lists", "1")], "week month years never closed"),
        (&[("nip", "50")], "week month years never closed"),
        (&[("network", "tor")], ""),
    ];
    for (asked, wanted) in cases {
        let choices = asked
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        let filters = filters(&Asked(choices.collect())).unwrap();
        let mut not_known = all();
        not_known.retain(|one| fits(&filters, one, NOW).is_none());
        assert_eq!(names(&not_known), wanted, "{asked:?}");
    }
}

#[test]
fn a_choice_that_cannot_be_answered_is_refused() {
    let cases: [(&'static str, &str); 6] = [
        ("now", "offline"),
        ("in_relay_lists", "many"),
        ("nip", "x"),
        ("kind", "x"),
        ("network", "mars"),
        ("colour", "red"),
    ];
    for (name, value) in cases {
        let asked = Asked(vec![(name, value.to_owned())]);
        assert!(filters(&asked).is_err(), "{name}={value}");
    }
    assert!(order("size").is_err());
}

#[test]
fn the_order_is_whole_where_a_number_is_missing() {
    let cases = [
        ("", "rich onion closed month never week years"),
        ("name", "closed month never onion rich week years"),
        ("online", "rich onion closed month never week years"),
        ("in_relay_lists", "onion rich closed month never week years"),
        ("new", "onion closed month never week years rich"),
    ];
    for (name, wanted) in cases {
        let order = order(name).unwrap();
        let mut found = all();
        found.sort_by(|a, b| order(a, b).then_with(|| usual(a, b)));
        assert_eq!(names(&found), wanted, "{name}");
    }
    assert!(more(None, Some(0.0)).is_gt() && more(None, None).is_eq());
}

#[test]
fn the_last_tries_that_say_the_same_are_one_line() {
    let tries = [
        (Some("http 502".to_owned()), 2),
        (Some("http 503".to_owned()), 3),
        (None, 4),
    ];
    for (only_listed, never) in [
        (false, "the first try is to come"),
        (true, "it was never tried"),
    ] {
        assert_eq!(not_checked(&tries, 0, only_listed).total, Some(2));
        let counts = not_checked(&tries, 7, only_listed);
        assert_eq!((counts.total, counts.whole), (Some(3), Some(16)));
        let has = |words: &str| {
            (counts.rows.iter()).any(|(of, _)| matches!(of, Thing::Word(is) if *is == words))
        };
        assert!(has(never) && has(NOT_COMPARED), "{:?}", counts.rows);
    }
}
