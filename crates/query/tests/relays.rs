//! One relay and all relays, from the rows of one small record: what the statements of `src/relay/rows.rs` find and leave out.
//! The decisions on those rows have their cases beside them.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_pages::filter::Asked;
use bigbrotr_pages::relays::Relays;
use bigbrotr_pages::things::RelayState;
use bigbrotr_query::{Query, ReadError, RelayAsked};
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, anonymous, database, now, query, run};

const DAY: u64 = 86_400;
const DOCUMENT: &str = r#"{"name":"One","software":"https://x.example/strfry.git","version":"2","supported_nips":[1,11],"limitation":{"max_limit":500,"auth_required":false}}"#;
const BEFORE: &str = r#"{"name":"One","software":"https://x.example/strfry.git","version":"1"}"#;
/// What the census keeps of `DOCUMENT`.
const FACTS: &str = r#"{"software":"https://x.example/strfry.git","version":"2","declared_nips":[1,11],"limitation":{"max_limit":500,"auth_required":false}}"#;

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
    checks(&db).await;
    readings(&db).await;
    db
}

async fn checks(db: &TempDb) {
    for (body, facts) in [(DOCUMENT, FACTS), (BEFORE, "")] {
        let sql = format!(
            "INSERT INTO docs (sha256, body, first_at, facts) VALUES (SHA256('{body}'), '{body}', now64(3), '{facts}')"
        );
        run(db, &sql).await;
    }
    // the newest check of 1 and two before; of its rows one is a skip, and one is of collect
    let check = |relay: u32,
                 kind: &str,
                 round: u32,
                 seconds: u64,
                 status: &str,
                 reason: &str,
                 ms: &str,
                 by: u8| {
        format!(
            "('{kind}', {relay}, {relay}, {}, {round}, 1, {by}, '{status}', '{reason}', {ms}, 4, 30, 40, 26, toIPv6('::ffff:192.0.2.1'), NULL, NULL, 0)",
            ago(seconds)
        )
    };
    let document = |relay: u32| {
        format!(
            "('nip11', {relay}, {relay}, {}, 9, 1, 1, 'ok', '', 5, NULL, NULL, NULL, NULL, NULL, SHA256('{DOCUMENT}'), NULL, 0)",
            ago(60)
        )
    };
    let certificate = format!(
        "('ssl', 1, 0, {}, 9, 1, 1, 'ok', '', 5, NULL, NULL, NULL, NULL, NULL, NULL, unhex(repeat('0c', 32)), 443)",
        ago(60)
    );
    let rows = [
        check(1, "open", 9, 60, "ok", "", "100", 1),
        check(1, "read", 9, 59, "ok", "", "50", 1),
        check(1, "open", 8, 7_260, "ok", "", "300", 1),
        check(1, "read", 8, 7_259, "fail", "timeout", "NULL", 1),
        check(1, "open", 7, 14_460, "fail", "http", "NULL", 1),
        check(1, "open", 6, 20_000, "skip", "disabled", "NULL", 1),
        check(1, "open", 0, 30, "ok", "", "1", 128),
        document(1),
        certificate,
        check(3, "open", 9, 60, "fail", "no-name", "NULL", 1),
    ];
    let sql = format!(
        "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, reason, ms, dns_ms, tcp_ms, tls_ms, \
                             upgrade_ms, ip, doc, cert, port) VALUES {}",
        rows.join(", ")
    );
    run(db, &sql).await;
    run(
        db,
        "INSERT INTO certs (fingerprint, not_after) VALUES (unhex(repeat('0c', 32)), toDateTime(2000000000))",
    )
    .await;
    run(
        db,
        "INSERT INTO ip_info (ip, edition, as_org, country, cdn) VALUES \
         (toIPv6('::ffff:192.0.2.1'), '2026-10', 'Before', 'FR', ''), (toIPv6('::ffff:192.0.2.1'), '2026-11', 'Larkfield', 'FI', '')",
    )
    .await;
    // ended days: answered, no answer, one that says nothing, and the document of each
    let today = now() / DAY;
    let day = |ago: u64, answered: u8, failed: u8, unknown: u8, body: &str, norm: u8| {
        format!(
            "(1, toDate({}), {}, {answered}, {failed}, {unknown}, SHA256('{body}'), toFixedString('{norm}', 32))",
            today - ago,
            answered + failed + unknown
        )
    };
    let days = [
        day(20, 12, 0, 0, BEFORE, 1),
        day(11, 0, 12, 0, BEFORE, 1),
        day(10, 0, 0, 12, DOCUMENT, 2),
        day(9, 1, 11, 0, DOCUMENT, 2),
        day(200, 0, 12, 0, BEFORE, 1),
    ];
    let sql = format!(
        "INSERT INTO relay_health_day (relay_url_id, day, rounds, answered, failed, unknown, doc, doc_norm) VALUES {}",
        days.join(", ")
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
        reading(1, "live", 7_000, 0, "complete", "", "NULL"),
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
    assert_eq!((r.now.state, r.now.since), (RelayState::Online, None));
    let others: Vec<&str> = r
        .other_addresses
        .iter()
        .map(|other| other.url.as_str())
        .collect();
    assert_eq!(others, ["wss://tidewater.example/inbox"]);
    assert!(r.nearly_the_same.is_empty() && r.words.is_none());
    assert_eq!(r.hosting_company.as_deref(), Some("Larkfield"));
    assert_eq!(r.country.as_deref(), Some("FI"));
    assert_eq!(r.opened_in_ms, Some(100), "the lower of two in the middle");
    let stated = r.stated.as_ref().unwrap();
    assert_eq!(
        (stated.name.as_deref(), stated.max_limit),
        (Some("One"), Some(500))
    );

    // the days: one with no word and the old one are left out; today is from the checks
    let day = |ago: usize| r.days[89 - ago];
    assert_eq!(r.days.len(), 90);
    assert_eq!(
        [day(0), day(9), day(10), day(11), day(20), day(30)],
        [Some(true), Some(true), None, Some(false), Some(true), None]
    );

    let checks = r.checks.as_ref().unwrap();
    assert_eq!((checks.total, checks.next.as_deref()), (3, None));
    let states: Vec<RelayState> = checks.rows.iter().map(|check| check.now).collect();
    assert_eq!(
        states,
        [
            RelayState::Online,
            RelayState::NoAnswer,
            RelayState::NoAnswer
        ]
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
        ["auth_required", "max_limit", "supported_nips", "version"]
    );

    let found = &r.found;
    assert_eq!(
        (found.negentropy, found.ids_listed, found.ids_not_given),
        (Some(1), Some(70), Some(9))
    );
    assert_eq!(found.not_valid.as_ref().unwrap().whole, Some(6));
    assert_eq!(found.certificate_until, Some(2_000_000_000));
    let back = r.read_back.as_ref().unwrap();
    assert!(back.is_first_event && back.live_since.is_some() && back.refused_at.is_none());
    assert!(
        back.to.unwrap() > now() - 61 * DAY,
        "an event dated before Nostr is no first event"
    );

    // the rows behind the first ones
    let asked = |after: Option<&str>| RelayAsked {
        after: after.map(str::to_owned),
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
    assert_eq!((second.first, second.rows.len(), second.next), (3, 1, None));
    let wrong = one("wss://tidewater.example", &asked(Some("events-2"))).await;
    assert!(matches!(wrong, Err(ReadError::InvalidFilter { .. })));

    let down = one("wss://tidewatr.example", &usual).await.unwrap();
    assert_eq!(down.now.state, RelayState::NoAnswer);
    let silent = now() - down.now.since.unwrap();
    assert!((3 * DAY..3 * DAY + 3_600).contains(&silent), "{silent}");
    assert_eq!(down.words.as_deref(), Some("host name not found"));
    assert_eq!(down.nearly_the_same, ["wss://tidewater.example"]);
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
        (5, 2),
        "an other address is no relay"
    );
    let row = list
        .relays
        .rows
        .iter()
        .find(|row| row.relay == "wss://tidewater.example");
    let row = row.unwrap();
    assert_eq!(row.software.as_deref(), Some("strfry 2"));
    assert_eq!(
        (row.writes.as_deref(), row.max_limit),
        (Some("open"), Some(500))
    );
    assert_eq!(row.country.as_deref(), Some("FI"));
    // three ended days, and those of the three newest checks
    let checked: BTreeSet<u64> = [60, 7_260, 14_460].map(|s| (now() - s) / DAY).into();
    assert_eq!(row.days.iter().flatten().count(), 3 + checked.len());
    assert_eq!(list.new.unwrap().total, 1);
    let tries = list.not_checked.unwrap();
    assert_eq!((tries.total, tries.whole), (2, Some(2)));

    let first = all(&q, &[("order", "name")], 2).await;
    assert_eq!(first.relays.next.as_deref(), Some("relays-2"));
    let next = all(&q, &[("order", "name"), ("after", "relays-2")], 2).await;
    assert_eq!((next.relays.first, next.relays.total), (3, 5));
    let both = [names(&first), names(&next)].concat();
    assert!(both.is_sorted() && both.len() == 4, "{both:?}");

    let silent = all(&q, &[("now", "no_answer")], 50).await;
    assert_eq!(
        (names(&silent), silent.known),
        (vec!["wss://tidewatr.example"], 5)
    );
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

#[tokio::test]
#[ignore = "a measure"]
async fn measure_near() {
    let db = record().await;
    db.postgres()
        .batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
               SELECT n, 'relay.' || left(md5(n::text), 8) || '.example', 'clearnet' FROM generate_series(101, 20100) n; \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, discovered_source) OVERRIDING SYSTEM VALUE \
               SELECT n, 'wss://relay.' || left(md5(n::text), 8) || '.example', 1, n, 'clearnet', 'active', 'down', now(), now(), 'event' \
               FROM generate_series(101, 20100) n; ANALYZE relay_url; ANALYZE host;",
        )
        .await
        .unwrap();
    for sql in [
        "SELECT url FROM relay_url WHERE starts_with(url, 'wss://relay.ab') AND length(url) BETWEEN 26 AND 30 AND state <> 'alias' AND host IS NOT NULL ORDER BY url COLLATE \"C\" LIMIT 2000",
        "SELECT url FROM relay_url WHERE starts_with(url, 'wss://relay.') AND length(url) BETWEEN 26 AND 30 AND state <> 'alias' AND host IS NOT NULL ORDER BY url COLLATE \"C\" LIMIT 2000",
        "SELECT id, url, coalesce(alias_at, discovered_at) FROM relay_url WHERE alias_of = 101 AND state = 'alias' ORDER BY id",
    ] {
        for _ in 0..2 {
            let plan = db
                .postgres()
                .query(&format!("EXPLAIN (ANALYZE, BUFFERS) {sql}"), &[])
                .await
                .unwrap();
            for row in plan {
                println!("{}", row.get::<_, String>(0));
            }
        }
    }
    let q = query(&db).await;
    let first: String = db
        .postgres()
        .query_one("SELECT url FROM relay_url WHERE id = 101", &[])
        .await
        .unwrap()
        .get(0);
    for _ in 0..4 {
        let at = std::time::Instant::now();
        let r = q
            .one_relay(&url(&first), &RelayAsked::default(), ANSWER)
            .await
            .unwrap();
        println!(
            "{first} {:?} near {}",
            at.elapsed(),
            r.nearly_the_same.len()
        );
        let at = std::time::Instant::now();
        q.one_relay(
            &url("wss://tidewater.example"),
            &RelayAsked::default(),
            ANSWER,
        )
        .await
        .unwrap();
        println!("one that answers {:?}", at.elapsed());
    }
}
