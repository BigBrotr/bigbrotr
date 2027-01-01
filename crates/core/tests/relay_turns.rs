//! Who goes first and who leaves, as tables: names and pubkeys cost nothing.

use std::collections::HashMap;

use bigbrotr_core::RelayId;
use bigbrotr_core::relay_turns::{Named, domain, first_looks, leave, read};
use bigbrotr_core::same_relay::CountsAs::{Copy, NotKnown, Relay};
use bigbrotr_core::url::canonical;

const HOSTS: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];

/// Named at the minute of its id, by nobody that we know.
fn named(id: u32, host: &'static str, domain: &'static str) -> Named<'static> {
    Named {
        id: RelayId(id),
        door: (host, 443),
        domain,
        is_by_hand: false,
        was_read: false,
        counts_as: None,
        trust: 0.0,
        named_ms: i64::from(id),
    }
}

/// 10,000 invented paths of one host.
fn invented() -> Vec<Named<'static>> {
    (1_000..11_000)
        .map(|id| named(id, "flood", "flood"))
        .collect()
}

fn ids(of: &[RelayId]) -> Vec<u32> {
    of.iter().map(|r| r.0).collect()
}

#[test]
fn what_shares_a_turn() {
    for (url, want) in [
        ("wss://relay.a.example.com/inbox", "example.com"),
        ("wss://example.com", "example.com"),
        ("wss://1.2.3.4:7777", "1.2.3.4"),
        (
            "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
            "onion",
        ),
    ] {
        let Ok(url) = canonical(url) else {
            panic!("{url}")
        };
        assert_eq!(domain(&url), want);
    }
}

/// However many names somebody invents, they take one place in each turn, and one try stands for all paths of a door.
#[test]
fn domains_take_turns_for_a_first_look() {
    let mut due = invented();
    due.extend(
        (20_000..)
            .zip(HOSTS)
            .map(|(id, host)| named(id, host, "wide")),
    );
    due.push(named(30_000, "x", "x"));
    due.push(named(30_001, "y", "y"));
    due.push(Named {
        trust: 2.0,
        ..named(30_002, "z", "y")
    });
    assert_eq!(
        ids(&first_looks(&due, &HashMap::new(), 5)),
        [30_002, 1_000, 20_000, 30_000, 20_001]
    );
    // Somebody lists one of the paths: it is the one to ask at its door.
    due.push(Named {
        trust: 0.5,
        ..named(11_000, "flood", "flood")
    });
    assert_eq!(
        ids(&first_looks(&due, &HashMap::new(), 2)),
        [30_002, 11_000]
    );
}

/// A line: what is said of an address, and its place in the order of its domain.
#[test]
fn the_order_within_a_domain() {
    let n = |id| named(id, "h", "d");
    let other = RelayId(99);
    let in_order = [
        Named {
            is_by_hand: true,
            counts_as: Some(NotKnown(other)),
            ..n(9)
        },
        Named {
            was_read: true,
            counts_as: Some(Relay),
            trust: 1.0,
            ..n(8)
        },
        Named {
            was_read: true,
            counts_as: Some(Relay),
            ..n(7)
        },
        Named {
            counts_as: Some(Relay),
            trust: 0.25,
            ..n(6)
        },
        Named {
            counts_as: Some(Relay),
            ..n(4)
        },
        Named {
            counts_as: Some(Relay),
            ..n(5)
        },
        // Whoever lists it, nothing shows that it is a relay of its own.
        Named {
            counts_as: Some(NotKnown(other)),
            trust: 9.0,
            ..n(3)
        },
    ];
    let mut mixed = in_order.to_vec();
    mixed.reverse();
    mixed.push(Named {
        counts_as: Some(Copy(other)),
        trust: 50.0,
        ..n(1)
    });
    mixed.push(Named {
        trust: 50.0,
        ..n(2)
    });
    assert_eq!(
        ids(&read(&mixed, 100)),
        [9, 8, 7, 6, 4, 5, 3],
        "a copy and what never answered have no place"
    );
    assert_eq!(ids(&read(&mixed, 2)), [9, 8]);
}

/// 10,000 relays of one host, each proven, beside 20 domains with 3 relays each: the others have all their places.
#[test]
fn a_host_that_makes_up_relays_takes_what_others_leave() {
    let proven = |n: Named<'static>| Named {
        counts_as: Some(Relay),
        trust: 5.0,
        ..n
    };
    let mut all: Vec<_> = invented().into_iter().map(proven).collect();
    for (n, host) in (0..).zip(HOSTS) {
        all.extend((0..3).map(|k| Named {
            counts_as: Some(Relay),
            ..named(n * 3 + k, host, host)
        }));
    }
    let places = read(&all, 100);
    assert_eq!(places.iter().filter(|r| r.0 < 1_000).count(), 36);
    assert_eq!(places.len(), 100);
}

#[test]
fn a_full_list_loses_what_never_answered_of_the_largest_domain() {
    let few = [
        named(1, "a", "a"),
        Named {
            trust: 1.0,
            ..named(2, "b", "b")
        },
        Named {
            counts_as: Some(NotKnown(RelayId(1))),
            ..named(3, "flood", "flood")
        },
        Named {
            is_by_hand: true,
            ..named(4, "flood", "flood")
        },
        Named {
            trust: 0.1,
            ..named(20_000, "flood", "flood")
        },
    ];
    let all = [invented(), few.to_vec()].concat();
    assert_eq!(leave(&all, all.len()), []);
    let gone = leave(&all, 9);
    assert_eq!(gone.len(), all.len() - 9);
    let gone = ids(&gone);
    assert!(
        few.iter().all(|n| !gone.contains(&n.id.0)),
        "the flood alone"
    );
    assert_eq!(gone[0], 10_999, "the newest first");
    // What answered stays, however full the list is.
    let gone = ids(&leave(&all, 0));
    assert!(!gone.contains(&3) && !gone.contains(&4) && gone.contains(&2));
}

/// A domain with 10,000 old hosts and one new name elsewhere, one look at a time: the new one has the second look.
#[test]
fn a_domain_with_many_old_names_does_not_come_first_each_time() {
    let old = (0..10_000).map(|id| Named {
        door: ("flood", u16::try_from(id).unwrap()),
        ..named(id, "flood", "flood")
    });
    let due: Vec<_> = old.chain([named(20_000, "x", "x")]).collect();
    let had = HashMap::from([("flood".to_owned(), 1)]);
    assert_eq!(ids(&first_looks(&due, &HashMap::new(), 1)), [0]);
    assert_eq!(ids(&first_looks(&due, &had, 1)), [20_000]);
}
