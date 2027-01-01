//! One relay and all relays, from the rows of one small record: what the statements of `src/relay/rows.rs` find and leave out.
//! The decisions on those rows have their cases beside them.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use bigbrotr_core::doc::RelayState as Life;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relay::NoDocument;
use bigbrotr_pages::relays::Relays;
use bigbrotr_pages::shape::Counts;
use bigbrotr_pages::things::RelayState;
use bigbrotr_query::{By, CoverageFilter, Query, ReadError, RelayAsked};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use common::{ANSWER, anonymous, database, now, query, run};

const DAY: u64 = 86_400;
const DOCUMENT: &str = r#"{"name":"One","software":"https://x.example/strfry.git","version":"2","supported_nips":[1,11],"limitation":{"max_limit":500,"auth_required":false}}"#;
const BEFORE: &str = r#"{"name":"One","software":"https://x.example/strfry.git","version":"1"}"#;

fn url(url: &str) -> RelayUrl {
    canonical(url).unwrap()
}

/// So many seconds ago, for ClickHouse.
fn ago(seconds: u64) -> String {
    format!(
        "fromUnixTimestamp64Milli(toInt64({}))",
        (now() - seconds) * 1_000
    )
}

/// 1 answers and was read, 2 is another address of it, 3 is down, 4 is excluded, 5 has a secret path, and 6 was never checked;
/// one address waits after a try, and one before its first.
async fn record() -> TempDb {
    let db = database().await;
    let (secret, path) = ("wss://five.example", "0123456789abcdef0123456789abcdef");
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
               SELECT n, n || '.example', 'clearnet' FROM generate_series(1, 6) n; \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, health_until, state_at, alias_of, \
                                    alias_method, alias_at, discovered_at, discovered_source, secret_path) OVERRIDING SYSTEM VALUE \
             SELECT v.id, v.url, 1, v.id, 'clearnet', v.state, v.health, now() + interval '1 day', now() - interval '3 days', v.of, \
                    CASE WHEN v.of IS NOT NULL THEN 'live-v1' END, CASE WHEN v.of IS NOT NULL THEN now() - interval '2 days' END, \
                    now() - v.days * interval '1 day', 'event', v.id = 5 \
             FROM (VALUES (1, 'wss://tidewater.example', 'active', 'up', NULL::int, 100), \
                          (2, 'wss://tidewater.example/inbox', 'alias', 'unknown', 1, 50), \
                          (3, 'wss://tidewatr.example', 'active', 'down', NULL, 90), \
                          (4, 'wss://four.example', 'excluded', 'unknown', NULL, 90), \
                          (5, '{secret}/{path}', 'active', 'up', NULL, 90), \
                          (6, 'wss://six.example', 'active', 'unknown', NULL, 2)) v (id, url, state, health, of, days); \
             INSERT INTO role_status (role, at, state, since, fields) VALUES ('census', now(), 'running', now(), '{{}}'); \
             INSERT INTO relay_status (relay_url_id, at, socket, attempts) VALUES (1, now(), 'connected', 0); \
             INSERT INTO relay_standing (relay_url_id, state, since, until, answered_at, next_at) \
               SELECT v.id, v.state, now() - v.days * interval '1 day', now() + interval '1 day', now(), now() \
               FROM (VALUES (1, 'online', 9), (3, 'no_answer', 3), (5, 'online', 9)) v (id, state, days); \
             INSERT INTO governor (id, at, history, history_since, live, bulk, guard, rejected, disk_free, stages) \
               SELECT 1, now(), 'goes', now(), 'reading', 'may_start', 'none', 0, 0, jsonb_build_object('collect', \
                 jsonb_build_object('at_ms', s * 1000, 'since_ms', (s - 7500) * 1000)) FROM (SELECT extract(epoch FROM now())::bigint s); \
             INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason) \
               VALUES (3, now() - interval '4 days', 'active', 'active', 'up', 'answered', 'round'), \
                      (3, now() - interval '3 days', 'active', 'active', 'down', 'failed', 'round'); \
             INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status, last_reason) \
               VALUES ('wss://tidewaterr.example', 'clearnet', now(), 'event', now(), 'waiting', 'no-name'), \
                      ('wss://new.example', 'clearnet', now(), 'event', now(), 'waiting', NULL)"
        ))
        .await
        .unwrap();
    run(
        &db,
        &format!(
            "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) VALUES \
             (1, 'wss://tidewater.example', 'clearnet', 1, 1, 0, {0}, 'event'), \
             (2, 'wss://tidewater.example/inbox', 'clearnet', 1, 1, 0, {0}, 'event'), \
             (3, 'wss://tidewatr.example', 'clearnet', 3, 1, 0, {0}, 'event')",
            ago(90 * DAY)
        ),
    )
    .await;
    let alias = format!(
        "INSERT INTO relay_of_url VALUES (2, 1, 1, {}, 'live-v1')",
        ago(DAY)
    );
    run(&db, &alias).await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    )
    .await;
    facts(&db).await;
    connections(&db).await;
    readings(&db).await;
    db
}

/// What stays for days at 1, and the three documents that it had: the one before is too long for the history.
async fn facts(db: &TempDb) {
    let document = |body: &str| format!(r#"{{"doc":{body},"unread":{{}},"bytes":{}}}"#, body.len());
    let rows = [
        ("document", document(DOCUMENT)),
        (
            "certificate",
            r#"{"verify":"ok","issuer":"R3","not_after_ms":2000000000000}"#.to_owned(),
        ),
        (
            "network",
            r#"{"asn":64501,"company":"Larkfield","prefix":"192.0.2.0/24","cdn":null}"#.to_owned(),
        ),
        (
            "country",
            r#"{"country":"FI","lat":60.2,"lon":24.9}"#.to_owned(),
        ),
    ];
    for (name, value) in rows {
        let sql = format!(
            "INSERT INTO relay_fact (relay_url_id, name, value, since, seen_at) \
             VALUES (1, '{name}', '{value}', now() - interval '10 days', now() - interval '1 hour')"
        );
        db.postgres().batch_execute(&sql).await.unwrap();
    }
    // 3 was asked before it went, and gave no document
    let server = "INSERT INTO relay_fact (relay_url_id, name, value, since, seen_at) \
                  VALUES (3, 'server', '{\"server\":\"nginx\"}', now() - interval '10 days', now() - interval '4 days')";
    db.postgres().batch_execute(server).await.unwrap();
    let had = |days: u64, value: &str| format!("(1, 'document', {}, '{value}')", ago(days * DAY));
    let had = [
        had(10, &document(DOCUMENT)),
        had(20, &document(BEFORE)),
        had(30, r#"{"too_long":300000}"#),
    ];
    let sql = format!(
        "INSERT INTO relay_facts (relay_url_id, name, at, value) VALUES {}",
        had.join(", ")
    );
    run(db, &sql).await;
}

/// 1 answered but for two times, 3 gives no answer since three days. What was said holds for two days.
async fn connections(db: &TempDb) {
    // what it was opened for, what came; and the state that it makes, since when
    let row = |relay: u32,
               seconds: u64,
               [opened_for, got, why]: [&str; 3],
               (state, since): (&str, u64),
               ms: &str| {
        let at = ago(seconds);
        format!(
            "({relay}, {at}, '{opened_for}', '{got}', '{why}', '{state}', {}, {at} + toIntervalDay(2), {ms})",
            ago(since)
        )
    };
    let none = "NULL, NULL, NULL, NULL, NULL";
    let online = ("online", 200 * DAY);
    let one = |seconds, came, ms: &str| row(1, seconds, came, online, ms);
    let three = |seconds, got, why, state| row(3, seconds, ["check", got, why], state, none);
    let gone = ("no_answer", 3 * DAY);
    let rows = [
        one(60, ["live", "online", ""], "4, 30, 40, 26, 50"),
        one(
            7_260,
            ["reading", "silent", "no-answer"],
            "4, 30, 40, 226, NULL",
        ),
        one(14_460, ["check", "error", "HTTP 502"], none),
        one(9 * DAY, ["check", "online", ""], none),
        one(11 * DAY, ["check", "silent", "timeout"], none),
        one(20 * DAY, ["check", "online", ""], none),
        one(200 * DAY, ["check", "online", ""], none),
        three(5 * DAY, "online", "", ("online", 5 * DAY)),
        three(3 * DAY, "silent", "no-name", ("online", 5 * DAY)),
        three(3 * DAY - 90, "silent", "no-name", gone),
        three(DAY + 60, "silent", "no-name", gone),
        three(60, "silent", "no-name", gone),
    ];
    let sql = format!(
        "INSERT INTO relay_checks (relay_url_id, at, opened_for, answer, detail, state, since, until, dns_ms, tcp_ms, tls_ms, \
                                   upgrade_ms, answer_ms) VALUES {}",
        rows.join(", ")
    );
    run(db, &sql).await;
}

async fn readings(db: &TempDb) {
    run(
        db,
        &format!(
            "INSERT INTO config_log (at, levels) VALUES ({}, '{{\"default\":\"full\"}}')",
            ago(50 * DAY)
        ),
    )
    .await;
    let first = now() - 60 * DAY;
    let reading = |url: u32,
                   kind: &str,
                   started: u64,
                   back_to: u64,
                   outcome: &str,
                   reason: &str,
                   listed: &str| {
        let (from, to) = if kind == "live" {
            (0, 0)
        } else {
            (0, now() - DAY)
        };
        format!(
            "({url}, {}, '{kind}', [(0, 65535)], {from}, {to}, {back_to}, {}, '{outcome}', '{reason}', map('bad_sig', 2), {listed}, 3, {})",
            ago(started),
            ago(started - 10),
            (now() - started) / DAY
        )
    };
    let rows = [
        reading(
            1,
            "past",
            9_000,
            now() - 10 * DAY,
            "interrupted",
            "connection-lost",
            "NULL",
        ),
        // the other address of the relay counts with it
        reading(2, "past", 8_000, 0, "complete", "", "70"),
        reading(1, "live", 7_200, 0, "complete", "", "NULL"),
        reading(1, "live", 7_000, 0, "open", "", "NULL"),
        reading(3, "past", 6_000, now(), "refused", "blocked", "NULL"),
    ];
    let sql = format!(
        "INSERT INTO readings (relay_url_id, started_at, looks_at, kinds, created_from, created_to, read_back_to, ended_at, outcome, \
                               reason, events_rejected, listed, ids_not_given, insert_day) VALUES {}",
        rows.join(", ")
    );
    run(db, &sql).await;
    let copies = format!(
        "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, first, kind) VALUES \
         (5, unhex(repeat('01', 32)), 1, 0, 'req', (1, {0}, unhex(repeat('0a', 8))), 1), ({first}, unhex(repeat('02', 32)), 2, 0, 'req', (1, {0}, unhex(repeat('0a', 8))), 1)",
        ago(8_000)
    );
    run(db, &copies).await;
}

async fn all(q: &Query, asked: &[(&'static str, &str)], limit: u16) -> Relays {
    let asked = asked
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()));
    q.all_relays(Asked(asked.collect()), limit, ANSWER)
        .await
        .unwrap()
}

fn names(all: &Relays) -> Vec<&str> {
    all.relays
        .rows
        .iter()
        .map(|row| row.relay.as_str())
        .collect()
}

// `relay block` and `relay alias` ask of the address itself: another address of a relay is not answered by its relay.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_is_itself() {
    let db = record().await;
    let q = query(&db).await;
    let of = async |address: &str| q.address(&url(address), ANSWER).await.unwrap();
    let relay = of("wss://tidewater.example").await.unwrap();
    assert_eq!((relay.state, relay.alias_of), (Life::Active, None));
    assert!(relay.now.state == RelayState::Online && relay.is_connected);
    let other = of("wss://tidewater.example/inbox").await.unwrap();
    assert_eq!(other.state, Life::Alias);
    assert_eq!(other.alias_of.as_deref(), Some("wss://tidewater.example"));
    assert_ne!(other.relay_id, relay.relay_id);
    assert!(of("wss://nobody-named-it.example").await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_has_what_its_rows_say() {
    let db = record().await;
    let q = query(&db).await;
    let one =
        async |address: &str, asked: &RelayAsked| q.one_relay(&url(address), asked, ANSWER).await;
    let usual = RelayAsked::default();

    // by its other address too
    let r = one("wss://tidewater.example/inbox", &usual).await.unwrap();
    assert_eq!(r.url, "wss://tidewater.example");
    assert_eq!(r.now.state, RelayState::Online);
    let others: Vec<&str> = r
        .other_addresses
        .iter()
        .map(|other| other.url.as_str())
        .collect();
    assert_eq!(others, ["wss://tidewater.example/inbox"]);
    assert!(r.nearly_the_same.is_empty() && r.words.is_none());
    let host = r.host.as_ref().unwrap();
    assert_eq!(
        (host.company.as_deref(), host.as_number),
        (Some("Larkfield"), Some(64_501))
    );
    assert_eq!(host.country.as_deref(), Some("FI"));
    assert_eq!(r.opened_in_ms, Some(100), "the lower of two in the middle");
    let stated = r.stated.as_ref().unwrap();
    assert_eq!(
        (stated.name.as_deref(), stated.max_limit),
        (Some("One"), Some(500))
    );

    // the days: one with no check and the old one are left out
    let day = |ago: usize| r.days[89 - ago];
    assert_eq!(r.days.len(), 90);
    assert_eq!(
        [day(0), day(9), day(10), day(11), day(20), day(30)],
        [Some(true), Some(true), None, Some(false), Some(true), None]
    );

    let checks = r.checks.as_ref().unwrap();
    assert_eq!((checks.total, checks.next.as_deref()), (Some(7), None));
    let states: Vec<RelayState> = checks.rows.iter().map(|check| check.now).collect();
    assert_eq!(
        states[..3],
        [RelayState::Online, RelayState::NoAnswer, RelayState::Error]
    );
    assert_eq!(checks.rows[0].first_event_in_ms, Some(50));
    assert_eq!(checks.rows[0].steps.unwrap().tls_ms, 40);

    let versions = r.versions.as_ref().unwrap();
    let fields: Vec<&str> = versions
        .rows
        .iter()
        .map(|change| change.field.as_str())
        .collect();
    assert_eq!(
        fields,
        [
            "auth_required",
            "max_limit",
            "supported_nips",
            "version",
            "document"
        ]
    );
    let long = versions.rows.last().unwrap();
    assert_eq!(
        (long.before.as_str(), long.after.as_str()),
        ("293 KB, too long to keep", "3 fields")
    );

    let found = &r.found;
    assert_eq!(
        (found.negentropy, found.ids_listed, found.ids_not_given),
        (Some(1), Some(70), Some(12)),
        "3 of each of its four readings"
    );
    assert_eq!(found.not_valid.as_ref().unwrap().whole, Some(8));
    let certificate = found.certificate.as_ref().unwrap();
    assert_eq!(
        (certificate.verify.as_str(), certificate.until),
        ("ok", Some(2_000_000_000))
    );
    let back = r.read_back.as_ref().unwrap();
    assert!(back.is_first_event && back.live_since.is_some() && back.refused_at.is_none());
    // the same rows after a stop of collect: nobody hears the relay, and no time up to now counts as read
    let stop = "UPDATE governor SET stages = jsonb_set(stages, '{collect,stopped}', 'true')";
    db.postgres().batch_execute(stop).await.unwrap();
    let stopped = one("wss://tidewater.example", &usual).await.unwrap();
    assert_eq!(stopped.read_back.unwrap().live_since, None);
    assert!(
        back.to.unwrap() > now() - 61 * DAY,
        "an event dated before Nostr is no first event"
    );

    // the rows behind the first ones
    let asked = |after: Option<&str>| RelayAsked {
        chosen: Asked(
            after
                .map(|after| ("after", after.to_owned()))
                .into_iter()
                .collect(),
        ),
        limit: 2,
    };
    let first = one("wss://tidewater.example", &asked(None))
        .await
        .unwrap()
        .checks
        .unwrap();
    assert_eq!(
        (first.first, first.rows.len(), first.next.as_deref()),
        (1, 2, Some("checks-2"))
    );
    let second = one("wss://tidewater.example", &asked(Some("checks-2")))
        .await
        .unwrap();
    let second = second.checks.unwrap();
    assert_eq!(
        (second.first, second.rows.len(), second.next.as_deref()),
        (3, 2, Some("checks-4"))
    );
    let chosen = |name, value: &str| RelayAsked {
        chosen: Asked(vec![(name, value.to_owned())]),
        limit: 50,
    };
    for (name, value, types) in [
        ("type", "reading", &["reading"][..]),
        ("since", "3h", &["live", "reading"]),
        ("type", "live", &["live"]),
        (
            "until",
            "1h",
            &["reading", "check", "check", "check", "check", "check"],
        ),
        ("until", "2000-01-01", &[]),
    ] {
        let of = one("wss://tidewater.example", &chosen(name, value))
            .await
            .unwrap();
        let rows = of.checks.unwrap().rows;
        let found: Vec<&str> = rows.iter().map(|check| check.r#type).collect();
        assert_eq!(found, types, "{name}={value}");
    }
    let wrong = one("wss://tidewater.example", &asked(Some("events-2"))).await;
    assert!(matches!(wrong, Err(ReadError::InvalidFilter { .. })));

    let down = one("wss://tidewatr.example", &usual).await.unwrap();
    assert_eq!(down.now.state, RelayState::NoAnswer);
    let silent = now() - down.now.since.unwrap();
    assert!((3 * DAY..3 * DAY + 3_600).contains(&silent), "{silent}");
    assert_eq!(down.words.as_deref(), Some("host name not found"));
    assert_eq!(down.nearly_the_same, ["wss://tidewater.example"]);
    assert_eq!(down.no_document, Some(NoDocument::NoneCame));
    assert!(down.stated.is_none() && down.read_back.unwrap().refused_at.is_some());

    let excluded = one("wss://four.example", &usual).await.unwrap();
    assert!(excluded.excluded_since.is_some() && excluded.read_back.is_none());

    let never = one("wss://tidewaterr.example", &usual).await.unwrap();
    assert_eq!(
        (never.now.state, never.now.since),
        (RelayState::NoAnswer, None)
    );
    assert_eq!(never.nearly_the_same.len(), 2);
    let nobody = one("wss://nobody.example", &usual).await;
    assert!(matches!(nobody, Err(ReadError::NoRelay { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn all_relays_are_lines_in_an_order() {
    let db = record().await;
    let q = query(&db).await;
    let list = all(&q, &[], 50).await;
    assert_eq!(
        (list.known, list.online),
        (5, Some(2)),
        "an other address is no relay"
    );
    let row = list
        .relays
        .rows
        .iter()
        .find(|row| row.relay == "wss://tidewater.example");
    // no document of this one was ever read, which is not the same as one that states nothing
    let down = |row: &&bigbrotr_pages::relays::Row| row.relay == "wss://tidewatr.example";
    let down = list.relays.rows.iter().find(down).unwrap();
    assert_eq!(
        (down.stated.is_none(), down.no_document),
        (true, Some(NoDocument::NoneCame))
    );
    let row = row.unwrap();
    let stated = row.stated.as_ref().unwrap();
    assert_eq!(stated.software.as_deref(), Some("strfry 2"));
    assert_eq!(
        (stated.writes.as_deref(), stated.max_limit),
        (Some("open"), Some(500))
    );
    assert_eq!(row.country.as_deref(), Some("FI"));
    // three ended days, and those of the three newest checks
    let checked: BTreeSet<u64> = [60, 7_260, 14_460].map(|s| (now() - s) / DAY).into();
    assert_eq!(row.days.iter().flatten().count(), 3 + checked.len());
    assert_eq!(list.new.unwrap().total, Some(1));
    let tries = list.not_checked.unwrap();
    assert_eq!((tries.total, tries.whole), (Some(2), Some(2)));

    let first = all(&q, &[("order", "name")], 2).await;
    assert_eq!(first.relays.next.as_deref(), Some("relays-2"));
    let next = all(&q, &[("order", "name"), ("after", "relays-2")], 2).await;
    assert_eq!((next.relays.first, next.relays.total), (3, Some(5)));
    let both = [names(&first), names(&next)].concat();
    assert!(both.is_sorted() && both.len() == 4, "{both:?}");

    let silent = all(&q, &[("now", "no_answer")], 50).await;
    assert_eq!(
        (names(&silent), silent.known),
        (vec!["wss://tidewatr.example"], 5)
    );
}

// Property: the coverage of the relays of a state is that of the relays that stand so now.
// Source of truth: the standings and the readings that the record of this file writes.
#[tokio::test(flavor = "multi_thread")]
async fn the_coverage_takes_the_relays_of_a_state() {
    let db = record().await;
    let q = query(&db).await;
    for (state, relays) in [
        (
            vec![],
            json!(["wss://tidewater.example", "wss://tidewatr.example"]),
        ),
        (vec![RelayState::Online], json!(["wss://tidewater.example"])),
        (
            vec![RelayState::NoAnswer, RelayState::Error],
            json!(["wss://tidewatr.example"]),
        ),
        (vec![RelayState::Refuses], json!([])),
    ] {
        let words = format!("{state:?}");
        let filter = CoverageFilter {
            state,
            ..CoverageFilter::default()
        };
        let doc = q.coverage(By::Relay, &filter, 50, None, ANSWER).await;
        let doc = serde_json::to_value(doc.unwrap()).unwrap();
        let items = doc["items"].as_array().unwrap();
        let found: Vec<_> = items.iter().map(|item| item["relay"].clone()).collect();
        assert_eq!(json!(found), relays, "{words}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_path_is_not_shown_to_all() {
    let db = record().await;
    let secret = "wss://five.example/0123456789abcdef0123456789abcdef";
    assert!(url(secret).secret_path());
    let operator = all(&query(&db).await, &[("name", "five")], 50).await;
    assert_eq!(names(&operator), [secret]);
    let q = anonymous(&db).await;
    assert_eq!(
        names(&all(&q, &[("name", "five")], 50).await),
        ["wss://five.example/…"]
    );
    let found = q
        .one_relay(&url(secret), &RelayAsked::default(), ANSWER)
        .await;
    assert!(matches!(found, Err(ReadError::NoRelay { .. })));
}

/// Two nights, and a count that did not get to its end: of 1 and 5, in two months.
async fn counts(db: &TempDb) {
    let today = now() / DAY;
    for sql in [
        format!(
            "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, ended) VALUES \
             (7, {0}, 1, 0, NULL, 0, [(4, {1}), (7, {0})], now64(3)), (4, {1}, 1, 0, NULL, 0, [(4, {1})], now64(3))",
            today - 1,
            today - 9
        ),
        "INSERT INTO relay_others_month (relay_id, month, others, number, events) VALUES \
         (1, 202102, 0, 4, 4), (1, 202102, 3, 4, 6), (1, 202102, 3, 7, -1), (1, 202101, 200, 7, 2), \
         (5, 202102, 3, 4, 5), (5, 202102, 0, 7, 15), (1, 202102, 0, 8, 1000), (3, 202102, 1, 4, 1), (3, 202102, 1, 7, -1)"
            .to_owned(),
        "INSERT INTO relay_kind_month (relay_id, month, kind, number, events, held, open) VALUES \
         (1, 202102, 1, 4, 6, 6, 6), (1, 202101, 1, 7, 2, 2, 2), (1, 202102, 7, 4, 3, 3, 3), (5, 202102, 1, 4, 20, 20, 20), \
         (1, 202102, 9, 8, 50, 50, 50)"
            .to_owned(),
        // before the week two copies were lost, and in it three, one of which was found again
        "INSERT INTO relay_day (relay_id, versioned, month, day, number, events, held) VALUES \
         (1, false, 202102, 18660, 4, 10, 8), (1, false, 202102, 18660, 7, 0, -3), (1, false, 202102, 18661, 7, 1, 2), \
         (5, false, 202102, 18660, 7, 15, 15), (5, false, 202102, 18660, 8, 0, -9)"
            .to_owned(),
    ] {
        run(db, &sql).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_nights_counted_stands_at_its_relay() {
    let db = record().await;
    counts(&db).await;
    let q = query(&db).await;
    let one = async |address: &str| {
        let asked = RelayAsked::default();
        q.one_relay(&url(address), &asked, ANSWER).await.unwrap()
    };
    let r = one("wss://tidewater.example").await;
    let events = r.events.as_ref().unwrap();
    assert_eq!(
        (events.total, events.place, events.on_no_other_relay),
        (11, Some((2, 2)), Some(4)),
        "a count that did not end is no count, and a relay with no event has no place"
    );
    let json = |counts: &Option<Counts>| serde_json::to_value(counts).unwrap()["rows"].clone();
    assert_eq!(
        json(&r.kinds),
        serde_json::json!([{"kind": 1, "events": 8}, {"kind": 7, "events": 3}])
    );
    let copies = json(&r.copies);
    let copies = copies.as_array().unwrap().iter().map(|row| &row["events"]);
    assert_eq!(Vec::from_iter(copies), [4, 0, 5, 0, 0, 2]);
    let over_time = r.over_time.unwrap();
    assert_eq!(
        over_time.counts[0].values[..3],
        [Some(2.0), Some(9.0), None]
    );
    assert!(one("wss://tidewatr.example").await.events.is_none());

    let list = all(&q, &[], 50).await;
    assert_eq!(
        names(&list)[..2],
        [
            "wss://five.example/0123456789abcdef0123456789abcdef",
            "wss://tidewater.example"
        ],
        "the most events first"
    );
    assert_eq!(list.relays.rows[0].events, Some(20));
    assert_eq!(list.relays.rows[0].on_no_other_relay, Some(0.75));

    let week = q.changes(Asked::default(), 50, ANSWER).await.unwrap();
    assert_eq!(
        json(&week.no_longer_found),
        serde_json::json!([{"relay": "wss://tidewater.example", "copies": 2}])
    );
    let relays = |counts: &Option<Counts>| counts.as_ref().and_then(|all| all.total);
    assert_eq!(
        (
            relays(&week.new),
            relays(&week.no_answer),
            relays(&week.refuse_us),
            relays(&week.errors)
        ),
        (Some(1), Some(1), Some(0), Some(0))
    );
    let month = Asked(vec![("period", "month".to_owned())]);
    let month = q.changes(month, 50, ANSWER).await.unwrap();
    assert!(
        month.no_longer_found.is_none(),
        "no state is as old as a month"
    );
    // a past day stands as its counts and its checks say
    let day = |ago: i64| {
        let day = bigbrotr_core::time::Date::from_days(i64::try_from(now() / DAY).unwrap() - ago);
        Asked(vec![("as_of", day.to_string())])
    };
    let past = q.changes(day(1), 50, ANSWER).await.unwrap();
    assert_eq!(json(&past.no_longer_found), json(&week.no_longer_found));
    assert_eq!(
        (relays(&past.no_answer), relays(&past.refuse_us)),
        (Some(1), Some(0))
    );
    let unknown = q.changes(day(60), 50, ANSWER).await.unwrap();
    assert!(
        unknown.no_answer.is_none()
            && unknown.refuse_us.is_none()
            && unknown.online_again.is_none(),
        "no relay was checked then, and that is not none"
    );
    let before = q.changes(day(9), 50, ANSWER).await.unwrap();
    assert!(
        before.no_longer_found.is_none(),
        "the week before it was not counted"
    );
    for wrong in [day(-1), Asked(vec![("after", "new-50".to_owned())])] {
        let wrong = q.changes(wrong, 50, ANSWER).await;
        assert!(matches!(wrong, Err(ReadError::InvalidFilter { .. })));
    }
}
