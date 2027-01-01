//! The decisions on the rows of one relay.

#![allow(clippy::unwrap_used)]

use bigbrotr_core::time::Date;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relay;
use bigbrotr_pages::things::RelayState;
use serde_json::{Map, Value, json};

use super::reach::read_back;
use super::rows::{Checked, Latest};
use super::standing::{of_check, standing, words};
use super::stated::{changes, stated};
use super::{DAYS, OfChecks, answered, check, is_near, last_days, median, near_to, not_valid};
use bigbrotr_core::doc::{Health, Network, RelayState as Life};
use bigbrotr_core::relay_state::NotAsked;
use bigbrotr_store::lookup::Registered;

use crate::ReadError;

fn registered(url: &str) -> Registered {
    Registered {
        id: 1,
        url: url.to_owned(),
        network: Network::Clearnet,
        state: Life::Active,
        state_at_ms: 0,
        health: Some(Health::Up),
        not_asked: None,
        judged: Health::Up,
        state_reason: String::new(),
        alias_of: None,
        alias_at_ms: None,
        host: (1, "one.example".to_owned()),
        discovered_ms: 0,
        discovered_source: "seed".to_owned(),
        socket: None,
        no_live: None,
        refused_until_ms: None,
        refused_since_ms: None,
        attempts: 0,
        next_attempt_ms: None,
        last_error: None,
        silent_since_ms: None,
        seen_on_no_other: None,
        auth_required: false,
    }
}

fn last(status: &str, reason: &str) -> Latest {
    Latest {
        status: status.to_owned(),
        reason: reason.to_owned(),
        at_ms: 9_000,
        ..Latest::default()
    }
}

#[test]
fn a_check_says_one_thing() {
    use RelayState::{AuthRequired, NoAnswer, NotChecked, Online, Refuses};
    let cases = [
        ("ok", "", 0, Online),
        ("fail", "timeout", 0, NoAnswer),
        ("fail", "http", 502, NoAnswer),
        ("fail", "http", 429, Refuses),
        ("fail", "http", 403, Refuses),
        ("fail", "rate-limited", 0, Refuses),
        ("fail", "auth-required", 0, AuthRequired),
        ("fail", "payment-required", 0, Online),
        ("unknown", "monitor", 0, NotChecked),
        ("", "", 0, NotChecked),
    ];
    for (status, reason, http, wanted) in cases {
        assert_eq!(
            of_check(status, reason, http),
            wanted,
            "{status} {reason} {http}"
        );
    }
    assert_eq!(words("http 502", 0), words("http", 502));
}

#[test]
fn the_registry_speaks_before_the_last_check() {
    let up = registered("wss://one.example");
    let with = |change: fn(&mut Registered)| {
        let mut relay = up.clone();
        change(&mut relay);
        relay
    };
    let failed = last("fail", "timeout");
    type Case<'a> = (
        &'a str,
        Registered,
        Option<&'a Latest>,
        RelayState,
        Option<u64>,
    );
    let cases: [Case<'_>; 9] = [
        (
            "one failed check",
            up.clone(),
            Some(&failed),
            RelayState::Online,
            None,
        ),
        (
            "auth",
            with(|r| r.auth_required = true),
            None,
            RelayState::AuthRequired,
            None,
        ),
        (
            "down",
            with(|r| {
                r.health = Some(Health::Down);
                r.silent_since_ms = Some(5_000);
            }),
            Some(&failed),
            RelayState::NoAnswer,
            Some(5),
        ),
        (
            "down, since a time that is not known",
            with(|r| r.health = Some(Health::Down)),
            Some(&failed),
            RelayState::NoAnswer,
            Some(9),
        ),
        (
            "refuses, whatever the word says",
            with(|r| r.refused_since_ms = Some(7_000)),
            None,
            RelayState::Refuses,
            Some(7),
        ),
        (
            "no word, a check",
            with(|r| r.health = Some(Health::Unknown)),
            Some(&failed),
            RelayState::NoAnswer,
            Some(9),
        ),
        (
            "no word, no check",
            with(|r| r.health = None),
            None,
            RelayState::NotChecked,
            None,
        ),
        (
            "excluded",
            with(|r| r.state = Life::Excluded),
            Some(&failed),
            RelayState::NotChecked,
            None,
        ),
        (
            "its network is off",
            with(|r| r.not_asked = Some(NotAsked::NetworkOff)),
            Some(&failed),
            RelayState::NotChecked,
            None,
        ),
    ];
    for (what, relay, latest, state, since) in cases {
        let now = standing(&relay, latest);
        assert_eq!((now.state, now.since), (state, since), "{what}");
    }
}

fn object(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn a_document_states_what_has_its_type() {
    let s = stated(&object(json!({
        "name": " Tidewater ", "description": "", "pubkey": "AB".repeat(32), "contact": 7,
        "software": "git+https://github.com/hoytech/strfry.git", "version": "1.0",
        "supported_nips": [11, 1, 1, "77", 70_000],
        "limitation": {"payment_required": true, "auth_required": "no", "max_limit": 500, "max_subscriptions": -1},
        "retention": [{"time": 864_000}, {"kinds": [[5, 8]], "time": 172_800}],
        "fees": {"admission": [{"amount": 5_000_000, "unit": "msats"}],
                 "subscription": [{"amount": 3, "unit": "usd", "period": 2_592_000}],
                 "publication": [{"kinds": [4], "amount": 100, "unit": "msats"}, {"amount": "1"}]},
    })));
    assert_eq!(s.name.as_deref(), Some("Tidewater"));
    assert_eq!((s.description, s.contact), (None, None));
    assert_eq!(s.pubkey, Some("ab".repeat(32)));
    assert_eq!(s.software.as_deref(), Some("strfry 1.0"));
    assert_eq!(s.nips, [1, 11]);
    assert_eq!(s.writes.as_deref(), Some("payment required"));
    assert_eq!(
        (s.auth_required, s.max_limit, s.max_subscriptions),
        (None, Some(500), None)
    );
    assert_eq!(s.reactions_kept_days, Some(2));
    let fees = "5,000 sats one time; 3 usd each 30 days; 0 sats an event of kind 4";
    assert_eq!(s.fees.as_deref(), Some(fees));
    // the fields that the product keeps of each document
    let kept = stated(&object(
        json!({"declared_nips": [9], "limitation": {"payment_required": false}}),
    ));
    assert_eq!((kept.nips, kept.writes.as_deref()), (vec![9], Some("open")));
    assert_eq!(stated(&Map::new()).writes, None);
}

#[test]
fn a_change_is_a_field_that_says_something_else() {
    let documents = [
        (
            30,
            json!({"name": "b", "limitation": {"max_limit": 500, "created_at_lower_limit": 3}}),
        ),
        (
            20,
            json!({"name": "b", "limitation": {"max_limit": 100, "created_at_lower_limit": 2}}),
        ),
        (
            10,
            json!({"name": "a", "icon": null, "limitation": {"max_limit": 100}}),
        ),
    ];
    let found = changes(&documents.map(|(at, document)| (at, object(document))));
    let found: Vec<_> = found
        .iter()
        .map(|c| (c.at, c.field.as_str(), c.before.as_str(), c.after.as_str()))
        .collect();
    assert_eq!(
        found,
        [(30, "max_limit", "100", "500"), (20, "name", "a", "b")]
    );
}

/// The first second of a day.
fn at(year: i32, month: u32, day: u32) -> u64 {
    u64::try_from(Date::new(year, month, day).unwrap().days()).unwrap() * 86_400
}

#[test]
fn what_was_read_is_a_share_of_each_month() {
    let now = at(2026, 12, 11);
    let read = [(0, at(2026, 10, 16)), (at(2026, 11, 1), at(2026, 12, 6))];
    let cut_short = [
        (
            2_000,
            at(2026, 10, 1),
            at(2026, 10, 20),
            "connection-lost".to_owned(),
        ),
        (
            1_000,
            at(2026, 10, 1),
            at(2026, 10, 20),
            "turn-ended".to_owned(),
        ),
    ];
    let back = read_back(&read, &cut_short, Some(at(2026, 9, 10)), None, None, now);
    assert_eq!(
        (back.to, back.is_first_event),
        (Some(at(2026, 9, 10)), true)
    );
    let months = back.by_month.unwrap();
    let shares = months.counts.first().unwrap().values.clone();
    assert_eq!(shares, [Some(1.0), Some(15.0 / 31.0), Some(1.0), Some(0.5)]);
    let [october] = back.not_whole.as_slice() else {
        panic!("{:?}", back.not_whole);
    };
    assert_eq!(
        (october.month, october.last_reading_at),
        (at(2026, 10, 1), Some(2))
    );
    assert_eq!(october.words, "the connection was lost");

    // what comes live counts for the month that goes on; nothing is known before what was read
    let live = Some(at(2026, 12, 6));
    let back = read_back(&read[1..], &[], Some(at(2026, 9, 10)), live, None, now);
    assert_eq!(
        (back.to, back.is_first_event),
        (Some(at(2026, 11, 1)), false)
    );
    let months = back.by_month.unwrap();
    assert_eq!(
        months.counts.first().unwrap().values,
        [Some(1.0), Some(1.0)]
    );

    let none = read_back(&[], &[], None, None, None, now);
    assert!(none.to.is_none() && none.by_month.is_none() && !none.is_first_event);
}

// Property: a check says what came, in words where it was no event, and how long its steps took as far as it got.
#[test]
fn a_check_is_one_connection() {
    let of = |got: &str, word: &str, upgrade| {
        check(&Checked {
            at_ms: 5_000,
            purpose: "live".to_owned(),
            got: got.to_owned(),
            word: word.to_owned(),
            steps: (None, Some(20), Some(30), upgrade),
            answer_ms: upgrade.map(|_| 40),
            total: 1,
        })
    };
    let good = of("online", "", Some(50));
    assert_eq!((good.now, good.words), (RelayState::Online, None));
    assert_eq!(
        (good.r#type, good.opened_in_ms, good.first_event_in_ms),
        ("live", Some(100), Some(40))
    );
    for (got, word, now, words) in [
        (
            "silent",
            "no-answer",
            RelayState::NoAnswer,
            "connected, and no answer",
        ),
        (
            "auth_required",
            "auth-required",
            RelayState::AuthRequired,
            "auth required",
        ),
        (
            "later",
            "rate-limited",
            RelayState::Refuses,
            "too many requests",
        ),
        (
            "refuses",
            "HTTP 403",
            RelayState::Refuses,
            "forbidden (HTTP 403)",
        ),
        (
            "error",
            "http-404",
            RelayState::Refuses,
            "nothing at this address (HTTP 404)",
        ),
        (
            "silent",
            "tls: expired",
            RelayState::NoAnswer,
            "no secure connection (TLS)",
        ),
        (
            "silent",
            "no-name",
            RelayState::NoAnswer,
            "host name not found",
        ),
    ] {
        let check = of(got, word, Some(50));
        assert_eq!(
            (check.now, check.words.as_deref()),
            (now, Some(words)),
            "{word}"
        );
        assert_eq!(check.first_event_in_ms, None, "{word}");
    }
    assert_eq!(of("silent", "no-name", None).opened_in_ms, None);
}

#[test]
fn small_decisions() {
    assert!(is_near("wss://tidewatr.example", "wss://tidewater.example"));
    assert!(is_near("ws://tidewater.example", "wss://tidewater.example"));
    assert!(!is_near(
        "wss://stonemaker.example",
        "wss://tidewater.example"
    ));
    assert!(
        !is_near("wss://a.b", "wss://a.c"),
        "short ones are all near"
    );

    assert_eq!((median(&[]), median(&[9, 1, 5, 7])), (None, Some(5)));

    let days = last_days(Some(&vec![(10, true), (12, false), (200, true)]), 10);
    assert_eq!(days.len(), usize::from(DAYS));
    assert_eq!(days.get(..3).unwrap(), [Some(true), None, Some(false)]);
    assert_eq!((answered(&days), answered(&[None])), (Some(0.5), None));

    let rejected = [
        ("bad_id", 1),
        ("too_large", 9),
        ("bad_sig", 4),
        ("bad_json", 0),
    ];
    let counts = not_valid(&rejected.map(|(reason, n)| (reason.to_owned(), n)));
    assert_eq!((counts.total, counts.whole), (Some(2), Some(5)));
}

#[test]
fn an_address_is_compared_with_those_of_its_first_third() {
    let (start, lengths) = near_to("wss://tidewatr.example").unwrap();
    assert_eq!((start.as_str(), lengths), ("wss://tidew", [20, 24]));
    // a short one is near to many
    assert_eq!(near_to("wss://nos.lol"), None);
}

// Property: a day is the whole day, a span counts back from now, and what nothing can answer is refused on its name.
// Source of truth: docs/spec/api.md#time-values; the numbers are of `date -u -d <time> +%s`.
#[test]
fn what_is_asked_of_the_checks() {
    const NOW_MS: i64 = 1_796_119_200_000; // 2026-12-01T10:00:00Z
    let asked = |given: &[(&'static str, &str)]| {
        let given = given
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        OfChecks::of(&Asked(given.collect()), NOW_MS)
    };
    let all = OfChecks {
        opened_for: None,
        since: None,
        until: None,
    };
    assert_eq!(asked(&[]).unwrap(), all);
    let day = asked(&[("since", "2026-11-30"), ("until", "2026-11-30")]).unwrap();
    let day = (day.since, day.until);
    assert_eq!(day, (Some(1_795_996_800_000), Some(1_796_083_199_999)));
    let reading = asked(&[("type", "reading"), ("since", "24h")]).unwrap();
    let since = Some(1_796_032_800_000);
    assert_eq!(
        (reading.opened_for, reading.since),
        (Some("reading"), since)
    );
    for (given, field) in [
        (&[("type", "open")][..], "type"),
        (&[("since", "yesterday")], "since"),
        (&[("until", "-1")], "until"),
        (&[("since", "2026-12-01"), ("until", "2026-11-30")], "since"),
    ] {
        match asked(given) {
            Err(ReadError::InvalidFilter { errors }) => assert_eq!(errors[0].field, field),
            other => panic!("{given:?}: {other:?}"),
        }
    }
    let names = relay::CHOICES.map(|one| one.name);
    assert_eq!(names, ["type", "since", "until"]);
}
