//! Who has an event of NIP-66, what it holds, and what none ever holds: tables worked by hand.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use bigbrotr_core::RelayId;
use bigbrotr_core::nip66::{
    Asked, Candidate, Checks, FREQUENCY_S, Known, Limits, Monitor, NEVER, Own, Private, breaks,
    geohash, has_event, is_due, relay_event,
};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::relay_check::State;
use bigbrotr_core::relay_fact::{FactName, document};
use bigbrotr_core::sign::Template;
use bigbrotr_core::url::{RelayUrl, canonical};
use serde_json::{Value, json};

const NOW_S: i64 = 1_798_761_600;
const MIN: i64 = 60;
const HOUR: i64 = 60 * MIN;
const KEY: &str = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";

fn url(text: &str) -> RelayUrl {
    canonical(text).unwrap()
}

/// Online, looked at a minute ago and again in an hour.
fn good(relay: u32, url: &RelayUrl) -> Candidate<'_> {
    Candidate {
        relay: RelayId(relay),
        url,
        state: State::Online,
        until_ms: (NOW_S + 2 * HOUR) * 1_000,
        answered_ms: (NOW_S - MIN) * 1_000,
        next_ms: (NOW_S + HOUR) * 1_000,
        is_its_own: true,
        is_read: true,
        is_heard: false,
        told_s: None,
    }
}

/// Only a relay that answers, or asks for a login, has an event; and only as long as that is known.
#[test]
fn who_has_an_event() {
    let own = OwnHosts::new(["home.example.com".to_owned()]);
    let has = |c: Candidate<'_>| has_event(&c, &own, NOW_S * 1_000);
    let plain = url("wss://relay.example.com");
    let good = |url| good(1, url);
    for (state, want) in [
        (State::Online, true),
        (State::AuthRequired, true),
        (State::Refuses, false),
        (State::NoAnswer, false),
        (State::NotChecked, false),
    ] {
        assert_eq!(
            has(Candidate {
                state,
                ..good(&plain)
            }),
            want,
            "{state:?}"
        );
    }
    assert!(!has(Candidate {
        until_ms: NOW_S * 1_000,
        ..good(&plain)
    }));
    assert!(!has(Candidate {
        is_its_own: false,
        ..good(&plain)
    }));
    assert!(!has(Candidate {
        is_read: false,
        ..good(&plain)
    }));
    // The next look comes after the end of the event: only who hears it all the time can say that it is there.
    let late = Candidate {
        next_ms: (NOW_S + 4 * HOUR) * 1_000,
        ..good(&plain)
    };
    assert!(!has(late));
    assert!(has(Candidate {
        is_heard: true,
        ..late
    }));
    let secret = url(&format!("wss://relay.example.com/{KEY}"));
    assert!(secret.secret_path());
    assert!(!has(good(&secret)) && !has(good(&url("wss://home.example.com"))));
}

/// In a day of rounds of a minute each relay has one event an hour, at a minute of its own; one that was away for longer has
/// it at once, and one that did not answer again has none.
#[test]
fn each_relay_has_its_minute() {
    let url = url("wss://relay.example.com");
    let mut minutes = BTreeSet::new();
    for relay in 1..=100 {
        let (mut told_s, mut times) = (None, Vec::new());
        for minute in 0..24 * 60 {
            let now_s = NOW_S + minute * MIN;
            let c = Candidate {
                answered_ms: (now_s - 30) * 1_000,
                told_s,
                ..good(relay, &url)
            };
            if is_due(&c, (now_s - MIN) * 1_000, now_s * 1_000) {
                told_s = Some(now_s - 30);
                times.push(minute);
            }
            // The same answer is told once.
            let told = Candidate {
                told_s: Some(now_s - 30),
                ..c
            };
            assert!(!is_due(&told, 0, now_s * 1_000));
        }
        assert!((24..=25).contains(&times.len()), "{relay}: {times:?}");
        assert!(
            times[1..].windows(2).all(|t| t[1] - t[0] == 60),
            "{times:?}"
        );
        minutes.insert(times[1] % 60);
        let gone = Candidate {
            told_s: Some(NOW_S - 2 * FREQUENCY_S - 1),
            ..good(relay, &url)
        };
        assert!(is_due(&gone, (NOW_S - 1) * 1_000, NOW_S * 1_000));
    }
    assert!(minutes.len() > 40, "{}", minutes.len());
}

fn facts() -> BTreeMap<FactName, (Value, i64)> {
    let doc = json!({
        "name": "a", "pubkey": KEY, "software": "strfry", "supported_nips": [1, 11, 11], "tags": ["b"],
        "language_tags": ["en-419", "*", "en"], "attributes": ["Search"],
        "limitation": {"payment_required": false, "min_pow_difficulty": 16, "auth_required": true},
    });
    let certificate = json!({
        "verify": "ok", "issuer": "Example CA", "not_after_ms": 1_801_180_799_000_i64, "protocol": "TLSv1.3",
        "fingerprint": "ab",
    });
    let values = [
        (FactName::Document, document(doc.to_string().as_bytes())),
        (FactName::Certificate, certificate),
        (
            FactName::Addresses,
            json!({"a": ["203.0.113.45"], "aaaa": [], "cname": null, "ns": []}),
        ),
        (
            FactName::Network,
            json!({"asn": 64500, "company": "Example", "prefix": "203.0.113.0/24", "cdn": null}),
        ),
        (
            FactName::Country,
            json!({"country": "IT", "lat": 41.9, "lon": 12.5, "accuracy_km": 20}),
        ),
        (FactName::Server, json!({"server": "nginx"})),
    ];
    let seen = values.map(|(name, value)| (name, (value, NOW_S - 20 * HOUR)));
    seen.into_iter().collect()
}

fn known(url: &RelayUrl) -> Known<'_> {
    Known {
        url,
        state: State::Online,
        answered_s: NOW_S - MIN,
        checks: Checks {
            opened_s: Some(NOW_S - HOUR),
            open_ms: Some(187),
            read_ms: Some(43),
        },
        facts: facts(),
        own: Own {
            events: Some(1_234),
            known_since_s: Some(NOW_S - 90),
            looked: Some(950),
            online: Some(1_000),
        },
    }
}

const ASKED: Asked = Asked {
    is_all_kinds: false,
    since_s: 1_700_000_000,
};

fn event(known: &Known<'_>) -> Template {
    relay_event(known, Some(ASKED), &[], NOW_S).0
}

fn tags(event: &Template) -> Vec<String> {
    event.tags.iter().map(|t| t.join(" ")).collect()
}

/// An event says all that is known, each thing with the time at which it was seen.
#[test]
fn what_an_event_holds() {
    let url = url("wss://relay.example.com");
    let whole = event(&known(&url));
    assert_eq!(whole.created_at, u64::try_from(NOW_S - MIN).unwrap());
    let (check, fact) = (NOW_S - HOUR, NOW_S - 20 * HOUR);
    let want = [
        "d wss://relay.example.com/".to_owned(),
        "n clearnet".into(),
        "rtt-open 187".into(),
        "rtt-read 43".into(),
        // It answered without a login, whatever its document says.
        "R !payment".into(),
        "R pow 16".into(),
        "N 1".into(),
        "N 11".into(),
        "s strfry".into(),
        "t b".into(),
        "L ISO-639-1".into(),
        "l en ISO-639-1".into(),
        "g sr2y".into(),
        "g sr2".into(),
        "g sr".into(),
        "g s".into(),
        format!("c open ok {check}"),
        format!("c read ok {check}"),
        format!("c nip11 ok {fact}"),
        format!("c http ok {fact}"),
        format!("c ssl ok {fact}"),
        format!("c dns ok {fact}"),
        format!("c net ok {fact}"),
        format!("c geo ok {fact}"),
        "W Search".into(),
        "http-server nginx".into(),
        "ssl-expires 1801180799".into(),
        "ssl-issuer Example CA".into(),
        "ssl-protocol TLSv1.3".into(),
        "ssl-fingerprint ab".into(),
        "dns-a 203.0.113.45".into(),
        "net-prefix 203.0.113.0/24".into(),
        "net-asn-org Example".into(),
        "L IANA-asn".into(),
        "l 64500 IANA-asn".into(),
        "L ISO-3166-1".into(),
        "l IT ISO-3166-1".into(),
        "events-found 1234 some 1700000000".into(),
        format!("known-since {}", NOW_S - 90),
        "online-30-days 1.000 0.950".into(),
    ];
    assert_eq!(tags(&whole), want);
    assert!(whole.content.contains("strfry") && !whole.content.contains(KEY));
}

/// Who reads an event finds each of our own tags, and each check, on the two pages that it names.
#[test]
fn the_public_pages_explain_each_tag() {
    let form = include_str!("../../../docs/guide/nip66-bigbrotr-1.md");
    let method = include_str!("../../../docs/guide/nip66.md");
    let url = url("wss://relay.example.com");
    let mut all = known(&url);
    for (name, key, value) in [
        (FactName::Addresses, "aaaa", json!(["2001:db8::45"])),
        (FactName::Addresses, "cname", json!("relay.example.net")),
        (FactName::Network, "cdn", json!("example")),
    ] {
        all.facts.get_mut(&name).unwrap().0[key] = value;
    }
    let event = event(&all);
    let is_named = |page: &str, word: &str| page.contains(&format!("`{word}`"));
    let ours = event.tags.iter().skip_while(|tag| tag[0] != "W");
    let ours: BTreeSet<&str> = ours.map(|tag| tag[0].as_str()).collect();
    assert!(ours.len() > 15 && ours.contains("net-cdn"), "{ours:?}");
    for tag in ours {
        assert!(is_named(form, tag), "{tag}");
    }
    for check in event.tags.iter().filter(|tag| tag[0] == "c") {
        assert!(is_named(method, &check[1]), "{check:?}");
    }
}

/// What is too old is not told, and a relay that only live hears has no word about new connections.
#[test]
fn nothing_old_and_nothing_unseen() {
    let url = url("wss://relay.example.com");
    let mut old = known(&url);
    old.facts
        .values_mut()
        .for_each(|(_, at)| *at = NOW_S - 25 * HOUR - 1);
    old.checks.opened_s = Some(NOW_S - 8 * HOUR - 1);
    old.own = Own::default();
    assert_eq!(
        tags(&event(&old)),
        ["d wss://relay.example.com/", "n clearnet"]
    );

    let mut login = known(&url);
    login.state = State::AuthRequired;
    let login = tags(&event(&login));
    let at = NOW_S - HOUR;
    for word in [
        "R auth".to_owned(),
        format!("c read fail {at} auth-required"),
    ] {
        assert!(login.contains(&word), "{login:?}");
    }
    assert!(!login.iter().any(|t| t.starts_with("rtt-read")));
    let mut bad = known(&url);
    let expired = json!({"verify": "expired", "issuer": "Example CA"});
    bad.facts.insert(FactName::Certificate, (expired, NOW_S));
    let bad = tags(&event(&bad));
    assert!(bad.contains(&format!("c ssl fail {NOW_S} expired")));
    assert!(!bad.iter().any(|t| t.starts_with("ssl-")));
}

/// A relay with low limits gets a smaller event, our own facts gone first; one that takes not even the smallest gets none,
/// and takes nothing from the others.
#[test]
fn a_smaller_event_for_low_limits() {
    let url = url("wss://relay.example.com");
    let known = known(&url);
    let most = |tags: u64| Limits {
        max_event_tags: Some(tags),
        max_message_length: None,
    };
    let (whole, to) = relay_event(&known, Some(ASKED), &[Limits::default()], NOW_S);
    assert_eq!((whole.tags.len(), to), (40, vec![0]));
    let (event, to) = relay_event(
        &known,
        Some(ASKED),
        &[most(24), most(3), Limits::default()],
        NOW_S,
    );
    assert_eq!((event.tags.len(), to), (24, vec![0, 2]));
    let (event, to) = relay_event(&known, Some(ASKED), &[most(14)], NOW_S);
    assert_eq!((event.tags.len(), to), (14, vec![0]));
    // Byte by byte: our own facts, all places but one, the document, the NIPs, the topic, the language, the software, the
    // place. Then not even the smallest is taken.
    let mut steps = Vec::new();
    for most in (1..3_000).rev() {
        let limits = Limits {
            max_message_length: Some(most),
            ..Limits::default()
        };
        let (event, to) = relay_event(&known, Some(ASKED), &[limits], NOW_S);
        if to.is_empty() {
            break;
        }
        assert!(limits.hold(&event), "{most}");
        steps.push((event.tags.len(), !event.content.is_empty()));
    }
    steps.dedup();
    let with_document = [40, 24, 21].map(|tags| (tags, true));
    let without = [21, 19, 18, 16, 15, 14].map(|tags| (tags, false));
    assert_eq!(steps, [&with_document[..], &without].concat());
}

/// Each line of the list of what never goes out, alone: an event that holds it is found by that line, and the same event
/// without it by none. What this installation makes of a relay that gives it all of them breaks no line.
#[test]
fn what_never_goes_out() {
    let own_hosts = OwnHosts::new(["home.example.com".to_owned()]);
    let own_addresses: [IpAddr; 1] = ["198.51.100.7".parse().unwrap()];
    let facts = facts();
    let private = Private {
        own_hosts: &own_hosts,
        own_addresses: &own_addresses,
        facts: &facts,
    };
    let url = url("wss://relay.example.com");
    let good = event(&known(&url));
    assert_eq!(breaks(&good, &private), None);
    let secret = format!("wss://relay.example.com/{KEY}");
    for (line, held) in [
        (0, vec!["c", "read", "fail", "1", "blocked: go away"]),
        (0, vec!["c", "read", "go away", "1"]),
        (1, vec!["geo", "41.9"]),
        (1, vec!["geo", "x", "12.5"]),
        (1, vec!["g", "sr2yk"]),
        (2, vec!["p", "00"]),
        (2, vec!["operator", KEY]),
        (3, vec!["seen-from", "198.51.100.7"]),
        (3, vec!["s", "node198.51.100.7:443"]),
        (4, vec!["d", &secret]),
        (4, vec!["r", &secret, "write"]),
        (4, vec!["relay", &secret]),
        (5, vec!["d", "wss://home.example.com/"]),
        (5, vec!["r", "ws://home.example.com:8080"]),
    ] {
        let mut bad = good.clone();
        bad.tags.push(held.iter().map(|&v| v.to_owned()).collect());
        assert_eq!(breaks(&bad, &private), Some(NEVER[line].0), "{held:?}");
    }
    // Another address that only begins like ours.
    let mut other = good.clone();
    other
        .tags
        .push(vec!["dns-a".into(), "198.51.100.77".into()]);
    assert_eq!(breaks(&other, &private), None);
    for (line, content) in [
        (2, json!({"pubkey": KEY}).to_string()),
        (
            3,
            json!({"motd": "hello 198.51.100.7:443, and more"}).to_string(),
        ),
    ] {
        let bad = Template {
            content,
            ..good.clone()
        };
        assert_eq!(breaks(&bad, &private), Some(NEVER[line].0));
    }
}

/// The event says what the relay said, an IP address too, and a relay is not left out for what its URL is made of.
#[test]
fn what_a_relay_says_goes_out_as_it_came() {
    let url = url("wss://203.0.113.9.example.com/for/203.0.113.9");
    assert!(has_event(
        &good(1, &url),
        &OwnHosts::default(),
        NOW_S * 1_000
    ));
    let doc =
        json!({"description": "hello 203.0.113.9", "software": "x 1.2.3.4", "version": "1.2.3.4"});
    let mut told = known(&url);
    let fact = (document(doc.to_string().as_bytes()), NOW_S);
    told.facts.insert(FactName::Document, fact);
    let event = event(&told);
    assert_eq!(serde_json::from_str::<Value>(&event.content).unwrap(), doc);
    assert!(tags(&event).contains(&"s x 1.2.3.4".to_owned()));
    let private = Private {
        own_hosts: &OwnHosts::default(),
        own_addresses: &["198.51.100.7".parse().unwrap()],
        facts: &told.facts,
    };
    assert_eq!(breaks(&event, &private), None);
}

/// The three events that say who publishes: how often, what is checked, from where, and which page explains our own tags. A
/// relay with a secret path and one of the user are in no list.
#[test]
fn who_publishes() {
    let own = OwnHosts::new(["home.example.com".to_owned()]);
    let secret = format!("wss://relay.example.com/{KEY}");
    let mut monitor = Monitor {
        checks: vec![("open", Some(10_000)), ("http", None)],
        place: Some("sr".into()),
        relays: [
            "wss://a.example.com",
            "wss://a.example.com",
            "wss://home.example.com",
            &secret,
        ]
        .map(url)
        .into(),
        name: Some("A".into()),
        nip05: None,
        about: "b".into(),
        method: "https://example.com/nip66".into(),
        form: "https://example.com/form".into(),
    };
    let events = monitor.events(&own, NOW_S);
    let kinds: Vec<u16> = events.iter().map(|e| e.kind.0).collect();
    assert_eq!(kinds, [10_166, 0, 10_002]);
    let want = [
        "frequency 3600",
        "c open",
        "c http",
        "timeout open 10000",
        "g sr",
        "method https://example.com/nip66",
        "extension bigbrotr-1 https://example.com/form",
    ];
    assert_eq!(tags(&events[0]), want);
    let profile: Value = serde_json::from_str(&events[1].content).unwrap();
    assert_eq!(
        profile,
        json!({"name": "A", "about": "b", "website": "https://example.com/nip66"})
    );
    assert_eq!(tags(&events[2]), ["r wss://a.example.com/ write"]);
    monitor.relays.clear();
    assert_eq!(monitor.events(&own, NOW_S).len(), 2);
}

/// The cell of a known place, at each length the beginning of the longer one, also at the ends of the globe.
#[test]
fn geohashes() {
    let whole = "u4pruydqqvj";
    for letters in 0..=whole.len() {
        assert_eq!(geohash(57.64911, 10.40744, letters), whole[..letters]);
    }
    assert_eq!(geohash(-90.0, -180.0, 2), "00");
    assert_eq!(geohash(90.0, 180.0, 2), "zz");
}
