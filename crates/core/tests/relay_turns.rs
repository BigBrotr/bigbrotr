//! Who goes first, as tables: names and pubkeys cost nothing.

use bigbrotr_core::RelayId;
use bigbrotr_core::relay_turns::{Named, domain, read};
use bigbrotr_core::same_relay::CountsAs::{Copy, NotKnown, Relay};
use bigbrotr_core::url::canonical;

const HOSTS: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];

/// Named at the minute of its id, by nobody that we know.
fn named(id: u32, domain: &'static str) -> Named<'static> {
    Named {
        id: RelayId(id),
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
    (1_000..11_000).map(|id| named(id, "flood")).collect()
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

/// A line: what is said of an address, and its place in the order of its domain.
#[test]
fn the_order_within_a_domain() {
    let n = |id| named(id, "d");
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
            ..named(n * 3 + k, host)
        }));
    }
    let places = read(&all, 100);
    assert_eq!(places.iter().filter(|r| r.0 < 1_000).count(), 36);
    assert_eq!(places.len(), 100);
}
