//! The decisions on the rows of a pubkey: where its events are, what its lists say, and what stays unsaid.

use bigbrotr_pages::pubkey::Share;

use super::copies::{Copied, Held, Here};
use super::rows::{Newest, OfKind};
use super::*;

fn held(created_at: u64, relays: &[(u32, bool, u64)]) -> Held {
    Held {
        created_at,
        relays: relays.to_vec(),
    }
}

fn event(kind: u16, tags: &[&[&str]]) -> Newest {
    let tag = |tag: &&[&str]| tag.iter().map(|text| (*text).to_owned()).collect();
    Newest {
        pubkey: String::new(),
        kind,
        id: "ab".to_owned(),
        created_at: 100,
        tags: tags.iter().map(tag).collect(),
        content: Some(" going ".to_owned()),
        has_tags: true,
    }
}

/// Four events: one on 1 and 2, one on 1 alone, one that 2 had, and one that no relay gave.
fn four() -> Copied {
    Copied::of(
        4,
        &[
            held(10, &[(1, true, 50), (2, true, 60)]),
            held(20, &[(1, true, 70)]),
            held(30, &[(2, false, 65)]),
        ],
    )
}

#[test]
fn every_event_is_counted_once_by_its_relays() {
    let all = four();
    assert_eq!(all.by_relays, [(0, 2), (1, 1), (2, 1)]);
    let sum = all.sum;
    assert_eq!(
        (sum.events, sum.found, sum.copies, sum.on_one),
        (4, 2, 3, 1)
    );
    let one = Here {
        events: 2,
        alone: 1,
        last_seen: 70,
    };
    let two = Here {
        events: 1,
        alone: 0,
        last_seen: 65,
    };
    assert_eq!((all.relays[&1], all.relays[&2]), (one, two));
}

// Property: of a relay that gave none of the events nobody says that it has none.
#[test]
fn a_relay_that_gave_nothing_is_not_checked() {
    let all = four();
    assert_eq!(all.share(1), Share::APart);
    assert_eq!(all.share(9), Share::NotChecked);
    let gone = Copied::of(1, &[held(10, &[(1, false, 5)])]);
    assert_eq!(gone.share(1), Share::NoLongerFound);
    let all = Copied::of(1, &[held(10, &[(1, true, 5)])]);
    assert_eq!(all.share(1), Share::Over90);
}

#[test]
fn the_relays_of_a_list_have_a_share_of_the_new_events() {
    let all = four();
    assert_eq!(all.found_on_one_of(&[1], 15), Some(0.5));
    assert_eq!(all.found_on_one_of(&[], 0), Some(0.0));
    assert_eq!(all.found_on_one_of(&[1], 31), None);
}

#[test]
fn a_request_to_vanish_says_where_older_events_still_are() {
    let all = four();
    assert_eq!(all.with_events_until(15).len(), 2);
    assert_eq!(all.with_events_until(5).len(), 0);
    let to_all = Request::of(&event(VANISH, &[&["relay", "ALL_RELAYS"]])).request(None);
    assert_eq!((to_all.relays, to_all.still_found_on), (None, None));
    assert_eq!(to_all.reason, "going");
    let relays = Relays {
        all: Vec::new(),
        by_url: HashMap::from([("wss://one.example".to_owned(), 1)]),
    };
    let tags: [&[&str]; 2] = [
        &["relay", "wss://One.example/"],
        &["relay", "wss://two.example"],
    ];
    let to_two = Request::of(&event(VANISH, &tags)).request(Some((&all, &relays)));
    assert_eq!((to_two.relays, to_two.still_found_on), (Some(2), Some(1)));
}

#[test]
fn a_relay_list_names_each_relay_once() {
    let list = event(
        RELAY_LIST,
        &[
            &["r", "wss://one.example", "write"],
            &["r", "wss://ONE.example/", "read"],
            &["r", "wss://two.example"],
            &["r", "wss://three.example", "sometimes"],
            &["r", "no relay"],
            &["p", "wss://four.example"],
        ],
    );
    let both = |url: &str| (url.to_owned(), true, true);
    assert_eq!(
        named(&list),
        [both("wss://one.example"), both("wss://two.example")]
    );
}

#[test]
fn a_follow_list_names_each_pubkey_once() {
    let (one, two) = ("11".repeat(32), "2a".repeat(32));
    let upper = two.to_uppercase();
    let tags: [&[&str]; 5] = [
        &["p", &one],
        &["p", &two, "wss://x.example"],
        &["p", &one],
        &["p", &upper],
        &["p"],
    ];
    assert_eq!(event(FOLLOWS, &tags).pubkeys(), [one.clone(), two.clone()]);
}

// Property: no list found, a list without its relays, and a list of no relay are three answers.
#[test]
fn a_relay_list_has_three_answers() {
    let none = relay_list(None, None, None, None, 0).expect("none was found");
    assert_eq!((none.id, none.relays), (None, 0));
    let list = event(RELAY_LIST, &[]);
    assert!(relay_list(Some(&list), None, None, None, 0).is_none());
    let relays = Relays {
        all: Vec::new(),
        by_url: HashMap::new(),
    };
    let empty = relay_list(Some(&list), Some(&[]), Some(&relays), None, 0).expect("it is empty");
    assert_eq!((empty.id.as_deref(), empty.relays), (Some("ab"), 0));
}

#[test]
fn only_what_a_newer_event_replaces_has_versions() {
    let of = |kind, month, events, last| OfKind {
        kind,
        month,
        events,
        first: 1,
        last,
    };
    let kinds = [
        of(1, 202_601, 9, 9),
        of(3, 202_601, 2, 5),
        of(3, 202_602, 3, 8),
        of(30_023, 202_601, 4, 4),
    ];
    let versions = versions(&kinds);
    assert_eq!(versions.total, Some(1));
    let (thing, values) = &versions.rows[0];
    assert!(matches!(thing, Thing::Kind(3)));
    assert!(matches!(values[..], [Value::Number(n), Value::At(8)] if n == 5.0));
}

// Property: its months without an event have 0, those before its first event have nothing.
#[test]
fn its_first_month_starts_the_chart() {
    let kinds = [OfKind {
        kind: 1,
        month: 202_611,
        events: 4,
        first: 1,
        last: 2,
    }];
    let today = Date::new(2027, 1, 1).expect("a day");
    let all = over_time(&kinds, today.days() * 86_400_000);
    let values = &all.counts[0].values;
    assert_eq!(
        values[values.len() - 4..],
        [None, Some(4.0), Some(0.0), Some(0.0)]
    );
}
