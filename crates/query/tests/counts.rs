//! What the pages of tags, of a kind and of the statistics say of the counts of two nights, of which the second one corrects the
//! first. That the nights count right is the matter of `crates/jobs`.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::keep::Keep;
use bigbrotr_core::time::Date;
use bigbrotr_core::url::canonical;
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::shape::{Counts, Measure, OverTime};
use bigbrotr_pages::statistics::{self, Form, One};
use bigbrotr_pages::text::{self, Screen};
use bigbrotr_query::{Query, ReadError, RelayAsked};
use bigbrotr_store::pg::rows::keep_rule;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::upkeep::floor::Floors;
use serde_json::{Value, json};

use common::{A1, ANSWER, INS, T0, anonymous, database, rebuild, run};

/// The counts up to 2026-11-30, a Monday, by the numbers 4 and 7; 8 did not get to its end.
async fn record() -> TempDb {
    let db = database().await;
    for sql in [
        format!(
            "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, sample, ended) VALUES \
             (4, {0}, 1, 0, NULL, 0, [(4, {0})], 1, now64(3)), (7, {INS}, 1, 0, NULL, 0, [(4, {0}), (7, {INS})], 16, now64(3))",
            INS - 30
        ),
        "INSERT INTO copies_per_event (month, kind, by, relays, number, events) VALUES \
         (202610, 1, 'ever', 1, 4, 60), (202611, 1, 'ever', 1, 7, 40), (202611, 1984, 'ever', 1, 7, 10), (202611, 7, 'ever', 1, 7, 90)"
            .to_owned(),
        "INSERT INTO tag_month (month, tag, kind, number, events, tags) VALUES \
         (202610, 't', 1, 4, 30, 60), (202611, 't', 1, 7, 20, 40), (202611, 't', 7, 7, 10, 10), (202610, 't', 1, 7, -10, -10), \
         (202611, 'zz', 1, 7, 5, 5), (202611, 'gone', 1, 4, 3, 3), (202611, 'gone', 1, 7, -3, -3), (202611, 't', 1, 8, 500, 500)"
            .to_owned(),
        "INSERT INTO tag_30_days (month, tag, number, events, pubkeys, tag_values) VALUES \
         (202610, 't', 4, 24, 9, 5), (202611, 't', 7, 30, 12, 6), (202611, 'zz', 7, 5, 20, 1)"
            .to_owned(),
        "INSERT INTO tag_value_30_days (month, tag, value, number, events, pubkeys) VALUES \
         (202610, 't', 'old', 4, 24, 9), (202611, 't', 'ferry', 7, 8, 4), (202611, 't', 'harbor', 7, 20, 3), \
         (202611, 'client', 'Skiff', 7, 9, 2), (202611, '', 'img.example', 7, 3, 1)"
            .to_owned(),
        "INSERT INTO facet_month (month, facet, kind, value, number, events) VALUES \
         (202610, 'length', 1, '0', 4, 10), (202610, 'length', 1, '5', 4, 50), (202611, 'length', 1, '6', 7, 40), \
         (202611, 'note', 1, 'note', 7, 70), (202611, 'note', 1, 'reply', 7, 30), \
         (202611, 'report', 1984, 'spam', 7, 9), (202611, 'report', 1984, 'nudity', 7, 2)"
            .to_owned(),
        // 4 pubkeys signed 10 events together, and one alone 90
        "INSERT INTO pubkeys_30_days (month, kind, step, number, pubkeys, events) VALUES \
         (202610, -1, 0, 4, 3, 3), (202611, -1, 4, 7, 4, 10), (202611, -1, 25, 7, 1, 90), (202611, 1, 4, 7, 2, 40), (202611, 1984, 0, 7, 7, 10)"
            .to_owned(),
        "INSERT INTO pubkey_volume (month, kind, step, number, pubkeys, events) VALUES \
         (202610, -1, 0, 4, 200, 400), (202611, -1, 4, 7, 5, 100), (202610, 1, 0, 4, 1, 60)"
            .to_owned(),
        "INSERT INTO pubkey_cohort (month, first, month_before, number, pubkeys) VALUES \
         (202609, 202609, false, 4, 40), (202610, 202609, true, 4, 10), (202610, 202610, false, 7, 5), (202611, 202610, true, 7, 1)"
            .to_owned(),
        format!(
            "INSERT INTO pubkey_life (month, last, life, signed, number, pubkeys) VALUES \
             (202607, {0}, 0, 1, 4, 30), (202607, {0}, 3, 4, 7, 10), (202611, {INS}, 5, 6, 7, 5)",
            INS - 120
        ),
        // to the first relay: three of November within 1 s and one of a day later; one of October after 5 s
        format!(
            "INSERT INTO delay_day (month, day, kind, nth, at_most, number, events) VALUES \
             (202610, {0}, 1, 1, 5000, 4, 1), (202611, {INS}, 1, 1, 300, 7, 1), (202611, {INS}, 1, 1, 1000, 7, 2), \
             (202611, {INS}, 7, 1, 4294967295, 7, 1), (202611, {INS}, 1, 2, 2000, 7, 3), (202611, {INS}, 1, 1, 100, 8, 900)",
            INS - 40
        ),
        format!(
            "INSERT INTO first_relay_day (month, day, relay_id, at_most, number, events) VALUES \
             (202611, {INS}, 1, 300, 7, 1), (202611, {INS}, 1, 1000, 7, 2), (202611, {INS}, 2, 4294967295, 7, 1)"
        ),
        format!(
            "INSERT INTO zap_day (month, day, service, target, at_most, number, receipts, msat) VALUES \
             (202610, {0}, unhex(repeat('0a', 32)), 'event', 100, 4, 5, 400000), \
             (202611, {INS}, unhex(repeat('0a', 32)), 'event', 21, 7, 3, 63000), \
             (202611, {INS}, unhex(repeat('0b', 32)), 'pubkey', 1000, 7, 1, 500000), \
             (202611, {INS}, unhex(repeat('0c', 32)), 'event', 4294967295, 7, 5, 10500000000000000005)",
            INS - 40
        ),
        format!(
            "INSERT INTO cited_day (month, day, event_id, number, pubkeys, replies, reactions, reposts, quotes, zaps) VALUES \
             (202610, {0}, unhex(repeat('01', 32)), 4, 90, 90, 0, 0, 0, 0), (202611, {INS}, unhex(repeat('01', 32)), 7, 7, 1, 6, 0, 0, 0), \
             (202611, {INS}, unhex(repeat('02', 32)), 7, 5, 4, 1, 0, 0, 0), (202611, {INS}, unhex(repeat('03', 32)), 7, 40, 0, 40, 0, 0, 0)",
            INS - 40
        ),
        // the third cited event is not here
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) VALUES \
             (1, unhex('{A1}'), {T0}, unhex(repeat('01', 32)), unhex(repeat('00', 64)), [], 'one', 3, {INS}), \
             (7, unhex('{A1}'), {T0}, unhex(repeat('02', 32)), unhex(repeat('00', 64)), [], '+', 1, {INS})"
        ),
        // Sunday at 23 and Monday at 0; an hour of five weeks ago
        format!(
            "INSERT INTO kind_hour (month, kind, day, hour, number, events, bytes) VALUES \
             (202611, 1, {INS}, 0, 7, 40, 0), (202611, 7, {}, 23, 7, 80, 0), (202610, 1, {}, 5, 4, 5200, 0)",
            INS - 1,
            INS - 35
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db).await;
    db.postgres()
        .batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE SELECT n, n || '.example', 'clearnet' FROM generate_series(1, 2) n; \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, health_until, state_at, discovered_at, \
                                    discovered_source) OVERRIDING SYSTEM VALUE \
             SELECT n, 'wss://' || n || '.example', 1, n, 'clearnet', 'active', 'unknown', now(), now(), now(), 'event' \
             FROM generate_series(1, 2) n",
        )
        .await
        .unwrap();
    db
}

fn asked(all: &[(&'static str, &str)]) -> Asked {
    Asked(
        all.iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect(),
    )
}

fn rows(counts: &Option<Counts>) -> Vec<Value> {
    let counts = serde_json::to_value(counts.as_ref().unwrap()).unwrap();
    counts["rows"].as_array().unwrap().clone()
}

// Property: the names of tags come in the order and by the choices of the reader, without those that a correction took away, and
// the values are those of the 30 days alone.
#[tokio::test(flavor = "multi_thread")]
async fn the_tags_are_those_of_the_last_night() {
    let db = record().await;
    let q = anonymous(&db).await;
    let all =
        async |choices: &[(&'static str, &str)]| q.tags(asked(choices), 50, ANSWER).await.unwrap();
    let names = |t: &bigbrotr_pages::tags::Tags| -> Vec<(String, u64)> {
        let row = |row: Value| {
            (
                row["tag"].as_str().unwrap().to_owned(),
                row["events"].as_u64().unwrap(),
            )
        };
        rows(&t.tags).into_iter().map(row).collect()
    };
    let usual = all(&[]).await;
    assert_eq!(usual.known, Some(2));
    let whole = |t: &bigbrotr_pages::tags::Tags| t.tags.as_ref().unwrap().whole;
    assert_eq!(whole(&usual), Some(200));
    assert_eq!(whole(&all(&[("kind", "7")]).await), Some(90));
    assert_eq!(whole(&all(&[("period", "30d")]).await), Some(100));
    for (choices, wanted) in [
        (&[][..], &[("t", 50), ("zz", 5)][..]),
        (&[("order", "pubkeys")], &[("zz", 5), ("t", 50)]),
        (&[("order", "name")], &[("t", 50), ("zz", 5)]),
        (&[("kind", "7")], &[("t", 10)]),
        (&[("nip", "none")], &[("zz", 5)]),
        (&[("name", "Z")], &[("zz", 5)]),
        (&[("period", "30d")], &[("t", 30), ("zz", 5)]),
        (&[("name", "x')")], &[]),
    ] {
        let found = names(&all(choices).await);
        let found: Vec<(&str, u64)> = found.iter().map(|(name, n)| (name.as_str(), *n)).collect();
        assert_eq!(found, wanted, "{choices:?}");
    }
    let hashtags = rows(&usual.hashtags);
    assert_eq!(
        hashtags.len(),
        2,
        "the values of October are no values of now"
    );
    assert_eq!(
        (&hashtags[0]["value"], &hashtags[0]["pubkeys"]),
        (&json!("ferry"), &json!(4))
    );
    assert_eq!(rows(&usual.clients)[0]["value"], "Skiff");
    assert_eq!(rows(&usual.hosts_of_files)[0]["name"], "img.example");
    assert!(rows(&usual.other_protocols).is_empty());

    let t = q.tag("t", Asked::default(), 50, ANSWER).await.unwrap();
    assert_eq!(
        (t.events, t.share_of_all, t.tags_per_event),
        (Some(50), Some(0.25), Some(2.0))
    );
    let moved = t.in_30_days.unwrap();
    assert_eq!((moved.now, moved.before), (30.0, Some(24.0)));
    assert_eq!(
        (t.pubkeys_in_30_days, t.values_in_30_days),
        (Some(12), Some(6))
    );
    assert_eq!(rows(&t.values).len(), 2);
    let none = q.tag("gone", Asked::default(), 50, ANSWER).await.unwrap();
    assert_eq!((none.events, none.tags_per_event), (Some(0), None));
}

// Property: an answer says up to when it is counted: a day, or a time of the day that is not over; and a day that was closed
// before it stays a day. Source of truth: the rows of `counted` that are written here.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_day_is_counted_to_its_time() {
    let db = record().await;
    let q = anonymous(&db).await;
    let to = async |choices: &[(&'static str, &str)]| {
        let all = q.all_kinds(asked(choices), 50, ANSWER).await.unwrap();
        serde_json::to_value(all.counted_to).unwrap()
    };
    let day = |n: i32| Date::from_days(n.into());
    assert_eq!(to(&[]).await, json!(day(INS)));
    let until = (i64::from(INS) + 1) * 86_400 + 10 * 3_600 + 15 * 60;
    let sql = format!(
        "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, until, ended) VALUES \
         (9, {0}, 1, 0, NULL, 0, [(4, {1}), (7, {INS}), (9, {0})], toDateTime({until}), now64(3))",
        INS + 1,
        INS - 30
    );
    run(&db, &sql).await;
    assert_eq!(to(&[]).await, format!("{}T10:15:00Z", day(INS + 1)));
    let closed = day(INS).to_string();
    assert_eq!(to(&[("as_of", &closed)]).await, json!(closed));
}

// Property: a kind has the lengths, the words and the tags of its own events, and a kind without notes has no replies.
#[tokio::test(flavor = "multi_thread")]
async fn a_kind_says_what_its_events_are_like() {
    let db = record().await;
    let q = anonymous(&db).await;
    let one = async |kind: u16| q.one_kind(kind, Asked::default(), ANSWER).await.unwrap();
    let notes = one(1).await;
    assert_eq!(notes.pubkeys_in_30_days, Some(2));
    assert_eq!(
        rows(&notes.length),
        [
            json!({"from": 0, "to": 0, "events": 10}),
            json!({"from": 16, "to": 63, "events": 90})
        ]
    );
    assert_eq!(
        rows(&notes.replies),
        [
            json!({"name": "no_reply", "events": 70}),
            json!({"name": "reply", "events": 30})
        ]
    );
    assert_eq!(rows(&notes.tags)[0], json!({"tag": "t", "events": 40}));
    let reports = one(1984).await;
    assert_eq!(
        rows(&reports.reasons)[0],
        json!({"name": "spam", "events": 9})
    );
    assert!(rows(&reports.replies).is_empty());
}

async fn statistic(q: &Query, word: &'static str, choices: &[(&'static str, &str)]) -> One {
    q.statistic(word, asked(choices), ANSWER).await.unwrap()
}

fn form<'o>(one: &'o One, id: &str) -> &'o Form {
    one.blocks
        .iter()
        .find(|block| block.id == id)
        .unwrap()
        .form
        .as_ref()
        .unwrap()
}

fn lasts(over_time: &OverTime) -> Vec<Option<f64>> {
    let last = |values: &Vec<Option<f64>>| values[values.len() - 1];
    over_time
        .counts
        .iter()
        .map(|one| last(&one.values))
        .collect()
}

// Property: the pubkeys of a time are read from the count of that time and are never added up over kinds or days.
#[tokio::test(flavor = "multi_thread")]
async fn the_statistics_of_pubkeys_and_hours() {
    let db = record().await;
    let q = anonymous(&db).await;

    let active = statistic(&q, "active-pubkeys", &[]).await;
    let now = active.facts[0].now.as_ref().unwrap();
    assert_eq!((now.now, now.before), (5.0, Some(3.0)));
    assert_eq!(lasts(active.over_time.as_ref().unwrap()), [Some(5.0)]);
    let Form::Layers(layers) = form(&active, "new-and-back") else {
        panic!("no layers");
    };
    assert_eq!(layers.counts.len(), 3);
    let of_kind = statistic(&q, "active-pubkeys", &[("kind", "1")]).await;
    assert_eq!(of_kind.facts[0].now.as_ref().unwrap().now, 2.0);

    let most = statistic(&q, "most-active-pubkeys", &[]).await;
    let Form::Counts(_, first) = form(&most, "first") else {
        panic!("no counts");
    };
    let first = serde_json::to_value(first).unwrap();
    assert_eq!(first["rows"][0]["share_of_events"], 0.9);
    assert_eq!(
        first["rows"].as_array().unwrap().len(),
        1,
        "there are no first 10 among 5"
    );

    let returning = statistic(&q, "returning-pubkeys", &[]).await;
    assert_eq!(returning.facts[0].now.as_ref().unwrap().now, 0.25);
    let Form::Counts(_, days) = form(&returning, "first-to-last") else {
        panic!("no counts");
    };
    let days = serde_json::to_value(days).unwrap();
    assert_eq!(
        days["rows"],
        json!([{"from": 0, "to": 0, "pubkeys": 30}, {"from": 4, "to": 7, "pubkeys": 10}])
    );

    for (choices, monday, sunday) in [
        (&[][..], 10, 20),
        (&[("kind", "1")], 10, 0),
        (&[("weeks", "52")], 1, 2),
    ] {
        let hours = statistic(&q, "hours-of-the-week", choices).await;
        let Form::Hours(hours) = form(&hours, "hours") else {
            panic!("no hours");
        };
        assert_eq!(
            (hours.0.len(), hours.0[0], hours.0[167]),
            (168, monday, sunday),
            "{choices:?}"
        );
    }
    let wrong = q
        .statistic("hours-of-the-week", asked(&[("weeks", "3")]), ANSWER)
        .await;
    assert!(matches!(wrong, Err(ReadError::InvalidFilter { .. })));
    let list = serde_json::to_value(q.statistics(Asked::default(), ANSWER).await.unwrap()).unwrap();
    assert_eq!(list["hours"].as_array().unwrap().len(), 168);
}

/// What the night of 30 November counted of sets of relays is of one event in 16, and that of 31 October of all. Relay 0 has the last
/// few events of November together: it is no relay.
async fn sets(db: &TempDb) {
    for sql in [
        "INSERT INTO relays_for_most (month, place, relay_id, number, events) VALUES \
         (202610, 0, 1, 4, 600), (202610, 1, 2, 4, 400), (202611, 0, 2, 7, 9500), (202611, 1, 1, 7, 495), (202611, 2, 0, 7, 5)"
            .to_owned(),
        "INSERT INTO group_month (month, property, value, number, events, alone) VALUES \
         (202610, '', '', 4, 10000, 10000), (202610, 'company', 'Larkfield', 4, 6000, 2000), \
         (202611, '', '', 7, 10000, 10000), (202611, 'company', 'Larkfield', 7, 8000, 3000), \
         (202611, 'company', 'Seaworks', 7, 5000, 1000), (202611, 'software', 'strfry', 7, 300, 0)"
            .to_owned(),
        "INSERT INTO copies_apart (month, copies, number, events) VALUES (202611, 1, 7, 50), (202611, 4, 7, 10)"
            .to_owned(),
        "INSERT INTO events_on_lists (month, relay_id, number, events, found) VALUES \
         (202611, 0, 7, 2000, 1500), (202611, 1, 7, 1500, 600), (202611, 2, 7, 400, 100)"
            .to_owned(),
        "INSERT INTO relay_lists (month, relay_id, relays, number, pubkeys, writes) VALUES \
         (202611, 0, 2, 7, 30, 20), (202611, 0, 3, 7, 10, 10), (202611, 1, 0, 7, 25, 15), (202611, 2, 0, 7, 40, 30), \
         (202611, 4294967295, 0, 7, 5, 5)"
            .to_owned(),
        "INSERT INTO pubkey_followers (month, step, number, pubkeys, follows) VALUES \
         (202610, 12, 4, 50, 440), (202611, 0, 7, 100, 100), (202611, 12, 7, 3, 25), (202611, 13, 7, 7, 75)"
            .to_owned(),
        "INSERT INTO lost_30_days (month, relay_id, kind, why, number, copies) VALUES \
         (202610, 1, 1, 'any', 4, 900), (202611, 1, 1, 'any', 7, 20), (202611, 2, 7, 'any', 7, 5), \
         (202611, 1, 1, 'expired', 7, 4), (202611, 1, 1, 'found_again', 7, 2)"
            .to_owned(),
        format!(
            "INSERT INTO deletion_day (month, day, kind, relay_id, number, copies, held) VALUES \
             (202610, {0}, 1, 1, 7, 10, 4), (202610, {0}, 7, 2, 7, 6, 6)",
            INS - 30
        ),
        "INSERT INTO relay_others_month (relay_id, month, others, number, events) VALUES (1, 202611, 0, 7, 40), (2, 202611, 1, 7, 30)"
            .to_owned(),
    ] {
        run(db, &sql).await;
    }
    db.postgres()
        .batch_execute(
            "INSERT INTO relay_fact (relay_url_id, name, value, since, seen_at) VALUES \
             (1, 'network', '{\"asn\": 64501, \"company\": \"Larkfield\", \"cdn\": null}', now(), now()), \
             (2, 'network', '{\"asn\": 64502, \"company\": \"Seaworks\", \"cdn\": \"Hider\"}', now(), now()), \
             (1, 'document', '{\"doc\": {\"software\": \"https://example.com/a/Strfry.git\", \"version\": \"1.0\"}}', now(), now())",
        )
        .await
        .unwrap();
}

/// As the terminal prints its page.
fn printed(one: &One) -> String {
    let screen = Screen {
        width: 400,
        color: false,
        ascii: false,
        all: true,
    };
    text::page(&statistics::one(one), &screen, None).unwrap()
}

fn facts(one: &One) -> Vec<(Option<f64>, Option<f64>)> {
    let number = |one: &Measure| {
        (
            one.now.map(|now| now.now),
            one.now.and_then(|now| now.before),
        )
    };
    one.facts.iter().map(number).collect()
}

// Property: where the record begins after the first day of the last full month, the counts of sets of relays say why they have no
// number, on each page and in `/v1`, and no list of them is empty; with no such rule they give no reason. Source of truth:
// statistics.md (`relays_for_most`, `group_month`, `copies_apart`: of the last full month), and the rule that is written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_without_a_whole_month_says_so() {
    let db = record().await;
    let q = anonymous(&db).await;
    let why = "What is counted of sets of relays needs a whole month, and this installation keeps events from 12 Nov 2026 on.";
    for is_short in [false, true] {
        if is_short {
            let floors = Floors {
                events: 1_794_441_600,
                text: 0,
            };
            keep_rule::first(db.postgres(), &Keep::ALL, floors)
                .await
                .unwrap();
        }
        let reason = if is_short { json!(why) } else { json!(null) };
        for word in ["relays-for-most-events", "copies-per-event"] {
            let one = statistic(&q, word, &[]).await;
            let data = serde_json::to_value(&one).unwrap();
            assert_eq!(data["no_whole_month"], reason, "{word}");
            let list = if word == "copies-per-event" {
                "mirrors"
            } else {
                "in_order"
            };
            assert_eq!(data["blocks"][list], json!(null), "{word}");
            assert_eq!(printed(&one).contains(why), is_short, "{word}");
        }
        let all = q.statistics(Asked::default(), ANSWER).await.unwrap();
        let data = serde_json::to_value(&all).unwrap();
        assert_eq!(data["no_whole_month"], reason);
        let groups = q.groups(Asked::default(), 20, ANSWER).await.unwrap();
        let data = serde_json::to_value(&groups).unwrap();
        assert_eq!(
            (&data["no_whole_month"], &data["only_in_one"]),
            (&reason, &json!(null))
        );
    }
}

// Property: a number of a sample says that it is one; a sum of it is multiplied, a share is not, and a share of too few events is
// not said. Of a day on which all were counted nothing of this stands. Source of truth: statistics.md, "Few are all, many are
// a sample", and the rows that are written here.
#[tokio::test(flavor = "multi_thread")]
async fn the_statistics_of_sets_say_what_comes_from_a_sample() {
    let db = record().await;
    sets(&db).await;
    let q = anonymous(&db).await;

    let most = statistic(&q, "relays-for-most-events", &[]).await;
    assert_eq!(
        facts(&most),
        [
            (Some(1.0), Some(2.0)),
            (Some(1.0), Some(1.0)),
            (Some(2.0), Some(2.0))
        ]
    );
    let Form::Counts(_, order) = form(&most, "in-order") else {
        panic!("no counts");
    };
    assert_eq!(
        serde_json::to_value(order).unwrap(),
        json!({
            "total": 2, "sample": {"together": 16, "adds": 16}, "first": 1, "next": null,
            "rows": [
                {"relay": "wss://2.example", "together": 0.95, "adds": 0.95},
                {"relay": "wss://1.example", "together": 0.9995, "adds": 0.0495},
            ],
        })
    );
    let page = printed(&most);
    assert!(page.contains("from one event in 16"), "{page}");
    let then = statistic(&q, "relays-for-most-events", &[("as_of", "2026-10-31")]).await;
    assert_eq!(facts(&then)[0], (Some(2.0), None));
    let page = printed(&then);
    assert!(!page.contains("from one event in"), "{page}");

    let apart = statistic(&q, "copies-per-event", &[]).await;
    let Form::Counts(_, apart) = form(&apart, "mirrors") else {
        panic!("no counts");
    };
    let apart = serde_json::to_value(apart).unwrap();
    assert_eq!(
        (&apart["whole"], &apart["approximate"], &apart["rows"][0]),
        (
            &json!(960),
            &json!(true),
            &json!({"from": 1, "to": 1, "events": 800})
        )
    );

    let lists = statistic(&q, "relay-lists", &[]).await;
    let numbers: Vec<Option<f64>> = facts(&lists).into_iter().map(|one| one.0).collect();
    assert_eq!(numbers, [40.0, 2.25, 30.0, 5.0, 0.75].map(Some));
    assert_eq!(
        counts(&lists, "relays"),
        json!([
            {"relay": "wss://2.example", "pubkeys": 40, "for_writing": 30, "found_there": null},
            {"relay": "wss://1.example", "pubkeys": 25, "for_writing": 15, "found_there": 0.4},
        ])
    );
    let page = printed(&lists);
    assert!(page.contains("too few events to say"), "{page}");

    let groups = q.groups(Asked::default(), 20, ANSWER).await.unwrap();
    let only = serde_json::to_value(&groups.only_in_one).unwrap();
    assert_eq!(
        (&only["whole"], &only["rows"]),
        (
            &json!(160_000),
            &json!([{"name": "Larkfield", "events": 48_000}, {"name": "strfry", "events": 0}])
        )
    );
    let shares = |counts: &Option<Counts>| -> Vec<[Value; 3]> {
        let of = |row: &Value| ["name", "found", "only"].map(|key| row[key].clone());
        rows(counts).iter().map(of).collect()
    };
    let companies = shares(&groups.companies);
    assert!(
        companies.contains(&[json!("Larkfield"), json!(0.8), json!(0.3)]),
        "{companies:?}"
    );
    let of_larkfield = rows(&groups.companies);
    let of_larkfield = of_larkfield.iter().find(|row| row["name"] == "Larkfield");
    let months = of_larkfield.unwrap()["found_by_month"]["values"]
        .as_array()
        .unwrap();
    assert_eq!(
        months[months.len() - 3..],
        [json!(null), json!(0.6), json!(0.8)]
    );
    // the night did not know this group, so nothing is known of it, and never 0
    assert!(
        companies.contains(&[json!("Hider"), json!(null), json!(null)]),
        "{companies:?}"
    );
    assert_eq!(
        shares(&groups.software),
        [[json!("Strfry"), json!(0.03), json!(0.0)]]
    );

    let list = serde_json::to_value(q.statistics(Asked::default(), ANSWER).await.unwrap()).unwrap();
    let now = |word: &str| list["over_time"]["now"][word]["now"].clone();
    assert_eq!(
        [
            "relays-for-most-events",
            "groups-of-relays",
            "relay-lists",
            "followers",
            "no-longer-found"
        ]
        .map(now),
        [json!(1.0), json!(0.3), json!(40.0), json!(7.0), json!(25.0)]
    );
    assert_eq!(
        list["over_time"]["sample"],
        json!({"relays-for-most-events": 16, "groups-of-relays": 16})
    );
}

// Property: a copy that is gone counts once, whatever else is known of it; the copies that a request names are looked at 30 days
// later, and before that nothing is said but the day on which something will be. Source of truth: the rows that are written here.
#[tokio::test(flavor = "multi_thread")]
async fn the_statistics_of_losses_and_followers() {
    let db = record().await;
    sets(&db).await;
    let q = anonymous(&db).await;

    let followers = statistic(&q, "followers", &[]).await;
    assert_eq!(facts(&followers), [(Some(7.0), None), (Some(110.0), None)]);
    let then = statistic(&q, "followers", &[("as_of", "2026-10-31")]).await;
    assert_eq!(facts(&then), [(Some(0.0), None), (Some(50.0), None)]);

    let gone = statistic(&q, "no-longer-found", &[]).await;
    assert_eq!(facts(&gone)[..2], [(Some(25.0), None), (Some(2.0), None)]);
    assert_eq!(
        counts(&gone, "reasons")[0],
        json!({"name": "expired", "copies": 4})
    );
    assert_eq!(
        counts(&gone, "relays"),
        json!([{"relay": "wss://1.example", "copies": 20}, {"relay": "wss://2.example", "copies": 5}])
    );
    assert_eq!(counts(&gone, "by-kind")[1], json!({"kind": 7, "copies": 5}));

    let asked = statistic(&q, "deletion-requests", &[]).await;
    assert_eq!(facts(&asked)[3..], [(Some(16.0), None), (Some(10.0), None)]);
    assert_eq!(
        counts(&asked, "relays")[0],
        json!({"relay": "wss://1.example", "copies": 10, "still_found": 4, "share_still_found": 0.4})
    );
    let page = printed(&asked);
    assert!(page.contains("from 31 Oct 2026 on"), "{page}");
    let then = statistic(&q, "deletion-requests", &[("as_of", "2026-10-31")]).await;
    assert_eq!(facts(&then)[3..], [(None, None), (None, None)]);
    let page = printed(&then);
    assert!(page.contains("first on 1 Dec 2026"), "{page}");

    let url = canonical("wss://1.example").unwrap();
    let relay = q.one_relay(&url, &RelayAsked::default(), ANSWER).await;
    let relay = relay.unwrap();
    let events = relay.events.unwrap();
    assert_eq!(
        (
            relay.in_relay_lists,
            events.no_longer_found,
            events.found_again
        ),
        (Some(25), Some(20), Some(2))
    );
    assert_eq!(
        (relay.found.deletions_asked, relay.found.deletions_done),
        (Some(10), Some(6))
    );
    assert_eq!(
        rows(&relay.no_longer_found)[0],
        json!({"name": "expired", "copies": 4})
    );
}

fn counts(one: &One, id: &str) -> Value {
    let Form::Counts(_, counts) = form(one, id) else {
        panic!("no counts");
    };
    serde_json::to_value(counts).unwrap()["rows"].clone()
}

// Property: a delay is the one of the 30 days to one relay, never a sum over the first, the second and the fifth; the sats are
// all that the receipts state, as digits; and the most cited events are those of the last day, by the way that was chosen.
// Source of truth: the counts that are written here.
#[tokio::test(flavor = "multi_thread")]
async fn the_statistics_of_delays_zaps_and_citations() {
    let db = record().await;
    let q = anonymous(&db).await;
    let now = |one: &One, n: usize| one.facts[n].now.as_ref().map(|now| now.now);

    let delay = statistic(&q, "delay", &[]).await;
    assert_eq!(
        (now(&delay, 0), now(&delay, 1), now(&delay, 2)),
        (Some(1.0), Some(2.0), None)
    );
    let rows = counts(&delay, "to-first");
    assert_eq!(
        (&rows[1]["events"], &rows[6]["events"]),
        (&json!(3), &json!(1))
    );
    let months = &delay.over_time.as_ref().unwrap().counts[0].values;
    assert_eq!(months[months.len() - 2..], [Some(5.0), Some(1.0)]);
    let first = counts(&delay, "first-relays");
    assert_eq!(
        first[0],
        json!({"relay": "wss://1.example", "events": 3, "delay_s": 1.0})
    );
    assert_eq!(
        first[1],
        json!({"relay": "wss://2.example", "events": 1, "delay_s": null})
    );
    let of_kind = statistic(&q, "delay", &[("kind", "7")]).await;
    assert_eq!(now(&of_kind, 0), None, "half took more than a day");

    let zaps = statistic(&q, "zaps", &[]).await;
    let amounts = counts(&zaps, "amounts");
    assert_eq!(
        amounts[1],
        json!({"from": 1, "to": 21, "receipts": 3, "msat": "63000"})
    );
    assert_eq!(
        amounts[7]["msat"], "10500000000000000005",
        "more than 64 bits hold"
    );
    let services = counts(&zaps, "services");
    let stated: Vec<&Value> = services
        .as_array()
        .unwrap()
        .iter()
        .map(|one| &one["msat"])
        .collect();
    assert_eq!(stated, ["10500000000000000005", "63000", "500000"]);
    let months = counts(&zaps, "months");
    assert_eq!(
        (&months[0]["msat"], &months[1]["msat"]),
        (&json!("10500000000000563005"), &json!("400000"))
    );

    for (choices, ids, most) in [
        (&[][..], &["01", "02"][..], 40.0),
        (&[("cited_with", "replies")], &["02", "01"], 4.0),
        (&[("kind", "7")], &["02"], 5.0),
    ] {
        let cited = statistic(&q, "most-cited-events", choices).await;
        let Form::Events(list) = form(&cited, "events") else {
            panic!("no events");
        };
        let found: Vec<&str> = list.rows.iter().map(|row| &row.event.id[..2]).collect();
        assert_eq!(
            (found, now(&cited, 0)),
            (ids.to_vec(), Some(most)),
            "{choices:?}"
        );
    }
    let wrong = q
        .statistic(
            "most-cited-events",
            asked(&[("cited_with", "likes")]),
            ANSWER,
        )
        .await;
    assert!(matches!(wrong, Err(ReadError::InvalidFilter { .. })));
    let kind = q.one_kind(7, Asked::default(), ANSWER).await.unwrap();
    assert_eq!(kind.delay.unwrap().whole, Some(1));
}

// Property: words find the kinds and the hashtags with them in their name, whatever the case, and text of a stranger is no part of a
// statement.
#[tokio::test(flavor = "multi_thread")]
async fn words_find_the_names_that_have_them() {
    let db = record().await;
    let q = anonymous(&db).await;
    let found = q.search("HARB", ANSWER).await.unwrap();
    assert_eq!(
        rows(&found.hashtags),
        [json!({"tag": "t", "value": "harbor", "pubkeys": 3})]
    );
    assert!(rows(&found.kinds).is_empty());
    let found = q.search("follow list", ANSWER).await.unwrap();
    assert!(rows(&found.kinds).iter().any(|row| row["kind"] == 3));
    let found = q.search("x') OR (1 = 1", ANSWER).await.unwrap();
    assert!(rows(&found.hashtags).is_empty());
    assert!(
        found.pubkeys.is_none() && found.events.is_none(),
        "nobody looked there yet"
    );
}
