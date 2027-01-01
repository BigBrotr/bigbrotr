//! `lookup::relay`, `lookup::relays`, `lookup::checks` and `lookup::readings` as the user `reader`
//! (docs/spec/api.md#res-relays, docs/spec/api.md#res-relay): the registry from PostgreSQL, the census evidence of
//! `checks` judged by `core::relay_state`, the readings of collect. Each expected value is stated from the rows that
//! the test writes (`world`) and the rule of the spec, or read by the test's own SQL, never from a lookup.

use std::collections::BTreeMap;
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{
    Asks, CheckStatus, CheckType, Health, Missing, MissingWord, Network, ReadingOutcome,
    ReadingsDoc, RelayDoc, RelayScope, RelayState, RelaysBy, RelaysDoc,
};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::reading::LooksAt;
use bigbrotr_core::relay_state::{self, CheckReason, Failing, NotAsked};
use bigbrotr_core::time::Time;
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::{
    self, CheckFilter, Collect, LookupError, ReadingFilter, RelayFilter, Relays, Scope, Sort,
};
use bigbrotr_store::pg::rows::candidate::Status as CandidateStatus;
use bigbrotr_store::pg::rows::health::Words;
use bigbrotr_store::pg::rows::relay_status::Socket;
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use crate::fixture::{self, Rd, instant};
use crate::world::{
    self, Chk, DAY, HOUR, MIN, NOW, R, Status, candidates, ch, discovered, log, pg, registry, role,
    round_log, rounds, status, url,
};

async fn reader(db: &TempDb) -> Store {
    db.store_as(&db.reader().await).await
}

fn ids(set: &[u32]) -> Vec<RelayId> {
    set.iter().copied().map(RelayId).collect()
}

// lookup::relay_asked. Property: `asked` holds each day counter of the status row of the relay when the row counts the
// UTC day of the read: `conns_day`, `requests_day`, `served_today` and each answer of `refusals_day`, an answer that
// this build does not know too; the bytes only when collect wrote the row on that day. It is null for a row that counts
// yesterday, for a relay with no row or no count, and for an alias whose row counts today. Read as `reader`. Race: the
// first millisecond of a day and the last one of it. Source of truth: docs/spec/api.md#res-relay (`asked`), the rows
// that this test writes by SQL.
#[tokio::test]
async fn relay_asked() {
    let db = fixture::database().await;
    let relays: Vec<R> = (1..=6)
        .map(|i| {
            let r = R::active(i, &format!("wss://asked-{i}.example"), i, "up");
            if i == 5 { r.alias_of(1) } else { r }
        })
        .collect();
    registry(&db, &relays).await;
    // `NOW` is 2026-12-10 00:00 UTC. Relay 4 has no row; collect wrote the row of relay 3 on the day before its count.
    let refusals = r#"'{"429": 2, "a word of later": 1}'"#;
    for (relay, at, day, refusals) in [
        (1, "2026-12-10 00:00:00+00", "'2026-12-10'", refusals),
        (2, "2026-12-09 23:59:59+00", "'2026-12-09'", "NULL"),
        (3, "2026-12-09 23:59:59+00", "'2026-12-10'", "NULL"),
        (5, "2026-12-10 00:00:00+00", "'2026-12-10'", "NULL"),
        (6, "2026-12-10 00:00:00+00", "NULL", "NULL"),
    ] {
        world::pg(
            &db,
            &format!(
                "INSERT INTO relay_status (relay_url_id, at, socket, attempts, day, conns_day, requests_day, served_today, \
                   refusals_day) \
                 VALUES ({relay}, '{at}', 'connected', 0, {day}, 31, 412, 17400000, {refusals})"
            ),
        )
        .await;
    }
    let store = reader(&db).await;
    let asked = async |relay: u32, now_ms: i64| {
        let url = url(&format!("wss://asked-{relay}.example"));
        let doc = lookup::relay(&store, &url, &discovered(), now_ms).await;
        serde_json::to_value(doc.unwrap()).unwrap()["asked"].clone()
    };
    let of_today = |bytes: u64, refusals: serde_json::Value| json!({ "day": "2026-12-10", "connections": 31, "requests": 412, "history_bytes": bytes, "refusals": refusals });
    let refused = json!({ "429": 2, "a word of later": 1 });
    for now_ms in [NOW, NOW + DAY - 1] {
        assert_eq!(
            asked(1, now_ms).await,
            of_today(17_400_000, refused.clone())
        );
    }
    assert_eq!(asked(3, NOW).await, of_today(0, json!({})));
    for (relay, now_ms) in [
        (1, NOW + DAY),
        (1, NOW - 1),
        (2, NOW),
        (4, NOW),
        (5, NOW),
        (6, NOW),
    ] {
        assert_eq!(
            asked(relay, now_ms).await,
            json!(null),
            "relay {relay} at {now_ms}"
        );
    }
}

/// `i64::MAX`, the last millisecond of a literal that ClickHouse reads as a time after 1970.
const FAR_MS: u64 = 9_223_372_036_854_775_807;

// Property: `twin` of wss://h is ws://h while ws://h is a relay of the registry that is not an alias; `twin` of
// wss://a is null when ws://a is an alias of it, and ws://a is then in `aliases` beside every other address that the
// relay map counts under wss://a; the alias address gives its own document with `alias_of` and no measurements. The
// counts of the list are the registry totals, and `counts.addresses` is `lookup::address_counts` of the collected and
// of the known relays. Read as `reader`; a URL outside the registry is `NoRelay`. Source of truth:
// docs/spec/api.md#res-relay (`aliases`, `twin`, `alias_of`) and #res-relays (`counts`); the addresses also stated
// from the rows below by hand.
#[tokio::test]
async fn relay_twin_and_counts() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://h.example", 1, "up"),
            R::active(2, "ws://h.example", 1, "up"),
            R::active(3, "wss://a.example", 2, "up"),
            R::active(4, "ws://a.example", 2, "up").alias_of(3),
            R::active(5, "wss://a.example/inbox", 2, "up").alias_of(3),
            R::active(6, "wss://b.example", 3, "up").state("dormant"),
            R::active(7, "wss://c.example", 4, "up").state("excluded"),
            R::active(8, "wss://d.example", 5, "up"),
        ],
    )
    .await;
    candidates(&db, &["wss://e.example", "wss://f.example"]).await;
    // one address for 1 and 2, a CDN address for 3, an address of its own for 6; 8 reached no address
    let open = |relay, host, at, ip: Option<&'static str>, cdn| Chk {
        ip,
        cdn,
        family: Some("v4"),
        ..Chk::census("open", relay, host, at, "ok").ms(100)
    };
    world::checks(
        &db,
        &[
            open(1, 1, NOW - HOUR, Some("::ffff:192.0.2.1"), ""),
            open(2, 1, NOW - HOUR, Some("::ffff:192.0.2.1"), ""),
            open(3, 2, NOW - HOUR, Some("::ffff:192.0.2.2"), "cloudflare"),
            open(6, 3, NOW - DAY, Some("::ffff:192.0.2.3"), ""),
            Chk {
                reason: "dns",
                ..Chk::census("open", 8, 5, NOW - HOUR, "fail")
            },
        ],
    )
    .await;
    pg(
        &db,
        &format!(
            "UPDATE relay_url SET alias_at = to_timestamp({}) WHERE id = 4",
            (NOW - DAY) / 1000
        ),
    )
    .await;
    // a run of refusals of 2 days on 2 and of 9 days on 3
    for (relay, days) in [(2, 2), (3, 9)] {
        status(
            &db,
            relay,
            &Status {
                socket: "refused",
                at: NOW - MIN,
                refused_since: Some(NOW - days * DAY),
                ..Status::default()
            },
        )
        .await;
    }
    let store = reader(&db).await;
    let collect = discovered();

    let h = lookup::relay(&store, &url("wss://h.example"), &collect, NOW)
        .await
        .unwrap();
    assert_eq!(h.twin.as_deref(), Some("ws://h.example"));
    assert_eq!(h.aliases, Vec::<String>::new());
    assert_eq!(h.links.checks, "/v1/relays/wss/h.example/-/checks", "{h:?}");
    let a = lookup::relay(&store, &url("wss://a.example"), &collect, NOW)
        .await
        .unwrap();
    assert_eq!(a.twin, None);
    assert_eq!(a.aliases, ["ws://a.example", "wss://a.example/inbox"]);
    assert_eq!((a.alias_of, a.alias_at_ms), (None, None));
    let alias = lookup::relay(&store, &url("ws://a.example"), &collect, NOW)
        .await
        .unwrap();
    assert_eq!(
        (
            alias.state,
            alias.alias_of.as_deref(),
            alias.alias_at_ms,
            alias.twin.as_deref()
        ),
        (
            RelayState::Alias,
            Some("wss://a.example"),
            Some((NOW - DAY) / 1000 * 1000),
            Some("wss://a.example")
        )
    );
    assert!(!alias.collected && alias.latest.open.is_none() && alias.pace.is_none());
    assert_eq!(alias.open_success.attempted, 0);
    assert_eq!(
        alias.missing.0,
        [
            ("live".to_owned(), MissingWord::NotCollected),
            ("collection".to_owned(), MissingWord::NotCollected)
        ]
    );
    let got = lookup::relay(&store, &url("wss://nowhere.example"), &collect, NOW).await;
    assert!(matches!(got, Err(LookupError::NoRelay)), "{got:?}");

    let list = lookup::relays(&store, &collect, &RelayFilter::default(), 100, None, NOW)
        .await
        .unwrap();
    let c = &list.counts;
    // collected: the active relays 1, 2, 3, 8; known: every row
    assert_eq!(
        (
            c.collected,
            c.known,
            c.paused,
            c.refusing,
            c.candidates,
            c.aliases
        ),
        (4, 8, 1, 1, 2, 2)
    );
    let want = lookup::address_counts(
        &store,
        &[ids(&[1, 2, 3, 8]), ids(&(1..=8).collect::<Vec<_>>())],
    )
    .await
    .unwrap();
    assert_eq!(
        [
            (c.addresses.collected, c.addresses.collected_cdn),
            (c.addresses.known, c.addresses.known_cdn)
        ],
        [0, 1].map(|i: usize| (want[i].map(|n| n.addresses), want[i].map(|n| n.cdn)))
    );
    // by hand: .1 and the CDN address .2 collected; .3 too in the known set
    assert_eq!(
        [
            (c.addresses.collected, c.addresses.collected_cdn),
            (c.addresses.known, c.addresses.known_cdn)
        ],
        [(Some(1), Some(1)), (Some(2), Some(1))]
    );
    assert_eq!(list.matching, 4);
    // collect off: no relay is collected, so no relay is counted paused or refusing either
    let off = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let every = lookup::relays(&store, &off, &RelayFilter::default(), 100, None, NOW).await;
    let every = every.unwrap();
    // a list that names no scope holds every relay then
    assert_eq!(
        (every.scope, every.matching),
        (Scope::Known, every.counts.known)
    );
    let read = RelayFilter {
        scope: Some(Scope::Collected),
        ..RelayFilter::default()
    };
    let list = lookup::relays(&store, &off, &read, 100, None, NOW)
        .await
        .unwrap();
    assert_eq!(
        (
            list.matching,
            list.counts.collected,
            list.counts.paused,
            list.counts.refusing
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(list.counts.addresses.collected, Some(0));
}

// Property: an item of the list shows the census checks of the last 30 days: the check at the first millisecond of the
// window gives `last_check_ms`, `last_check_reason`, `cdn` and an address; one 1 ms older gives none of them, sorts as
// a relay with no check, and is still the `latest` of the relay's own document; an old check never stands beside a
// newer one. Source of truth: docs/spec/api.md#res-relays (`last_check_ms`, `counts.addresses`), against the rows below.
#[tokio::test]
async fn relay_list_shows_thirty_days() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://a.example", 1, "up"),
            R::active(2, "wss://b.example", 2, "up"),
            R::active(3, "wss://c.example", 3, "up").state("excluded"),
            R::active(4, "wss://d.example", 4, "up").state("dormant"),
        ],
    )
    .await;
    let failed = |relay, at, ip, cdn| Chk {
        ip: Some(ip),
        cdn,
        family: Some("v4"),
        ..Chk::census("open", relay, relay, at, "fail").reason("timeout")
    };
    world::checks(
        &db,
        &[
            failed(1, NOW - 30 * DAY, "::ffff:192.0.2.1", "cloudflare"),
            failed(2, NOW - 30 * DAY - 1, "::ffff:192.0.2.2", "cloudflare"),
            failed(3, NOW - 90 * DAY, "::ffff:192.0.2.3", ""),
            failed(4, NOW - 90 * DAY, "::ffff:192.0.2.4", "fastly"),
            failed(4, NOW - DAY, "::ffff:192.0.2.5", ""),
        ],
    )
    .await;
    let store = reader(&db).await;
    let filter = RelayFilter {
        scope: Some(Scope::Known),
        sort: Some(Sort::LastCheckMs),
        ..RelayFilter::default()
    };
    let list = lookup::relays(&store, &discovered(), &filter, 100, None, NOW)
        .await
        .unwrap();
    let got: Vec<_> = list
        .items
        .iter()
        .map(|i| {
            (
                i.url.as_str(),
                i.last_check_ms,
                i.last_check_reason.as_deref(),
                i.cdn.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("wss://d.example", Some(NOW - DAY), Some("timeout"), None),
            (
                "wss://a.example",
                Some(NOW - 30 * DAY),
                Some("timeout"),
                Some("cloudflare")
            ),
            ("wss://b.example", None, None, None),
            ("wss://c.example", None, None, None),
        ]
    );
    let addresses = list.counts.addresses;
    assert_eq!((addresses.known, addresses.known_cdn), (Some(1), Some(1)));
    let collected = (addresses.collected, addresses.collected_cdn);
    assert_eq!(collected, (Some(0), Some(1)));
    for (u, at) in [
        ("wss://b.example", NOW - 30 * DAY - 1),
        ("wss://c.example", NOW - 90 * DAY),
    ] {
        let doc = lookup::relay(&store, &url(u), &discovered(), NOW)
            .await
            .unwrap();
        assert_eq!(doc.latest.open.map(|o| o.at_ms), Some(at), "{u}");
    }
}

/// A refused `open` of the census at `at`: HTTP `http` on the upgrade, then the `read` that it skips.
fn refused_round(relay: u32, host: u32, at: i64, http: u16) -> [Chk; 2] {
    [
        Chk::census("open", relay, host, at, "fail").http(http),
        Chk::census("read", relay, host, at, "skip").reason("dependency"),
    ]
}

/// An answered check of the census at `at`: `open` and `read` ok.
fn answered(relay: u32, host: u32, at: i64) -> [Chk; 2] {
    [
        Chk::census("open", relay, host, at, "ok").ms(100),
        Chk {
            events: Some(1),
            ..Chk::census("read", relay, host, at, "ok").ms(150)
        },
    ]
}

/// The refused answers of docs/spec/census.md#refused among `rows`: HTTP 401, 402, 403, 429 or 451 on the
/// upgrade, 503 with `Retry-After`, or a `read` closed `rate-limited`.
fn is_refused(c: &Chk) -> bool {
    match (c.kind, c.status, c.reason, c.http) {
        ("open", "fail", "http", Some(401 | 402 | 403 | 429 | 451)) => true,
        ("open", "fail", "http", Some(503)) => c.retry_after.is_some(),
        ("read", "fail", "rate-limited", _) => true,
        _ => false,
    }
}

// Property: the words of a run of refused rounds are the one rule of docs/spec/census.md#refusals over the run that
// the census wrote (`relay_status.refused_since`) and the answers of its rows: 6 days of 429 give `paused`, 8 days of
// 429 `refuses`, 8 days of HTTP 403 with `cf-mitigated` `bot_protection`, and that relay is checked once a day
// (`pace.base_interval_s` 86400); a `dormant` relay gives the `state_reason` of its newest change of state,
// `refused-30d`. `refused.count` counts the refused answers of 7 days of both writers: a 503 with no `Retry-After` is
// no refusal, a `read` closed `rate-limited` is one; `answer` is the newest with its headers, and `paused_until_ms`
// only a pause still in force. Source of truth: docs/spec/api.md#res-relay (`refused`, `pace`, `state_reason`) and
// docs/spec/census.md#refused, against the rows below.
#[tokio::test]
async fn refusal_words() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://p.example", 1, "up"),
            R::active(2, "wss://q.example", 2, "up"),
            R::active(3, "wss://cf.example", 3, "up"),
            R::active(4, "wss://dorm.example", 4, "up").state("dormant"),
        ],
    )
    .await;
    rounds(&db, NOW - 15 * DAY, NOW, &[]).await;
    let mut rows = Vec::new();
    for (relay, days, http) in [(1, 6, 429), (2, 8, 429), (3, 8, 403)] {
        let since = NOW - days * DAY;
        rows.extend(answered(relay, relay, since - HOUR));
        let mut at = since;
        while at < NOW - HOUR {
            let mut round = refused_round(relay, relay, at, http);
            if http == 403 {
                round[0].cf_mitigated = Some("challenge");
                round[0].server = Some("cloudflare");
            } else {
                round[0].retry_after = Some("600");
                round[0].server = Some("nginx");
            }
            rows.extend(round);
            at += 12 * HOUR;
        }
        status(
            &db,
            relay,
            &Status {
                socket: "refused",
                at: NOW - MIN,
                refused_since: Some(since),
                // a pause still in force on 1 only
                refused_until: Some(if relay == 1 {
                    NOW + 10 * MIN
                } else {
                    NOW - HOUR
                }),
                ..Status::default()
            },
        )
        .await;
    }
    // on 1, two hours before its last refusal: a 503 with no Retry-After (no refusal), and a read of collect closed
    // `rate-limited` (a refusal of the other writer)
    let last_1 = rows
        .iter()
        .filter(|c| c.relay == 1 && is_refused(c))
        .map(|c| c.at)
        .max()
        .unwrap();
    rows.push(Chk::census("open", 1, 1, last_1 - 2 * HOUR, "fail").http(503));
    rows.push(Chk::collect("open", 1, 1, last_1 - 3 * HOUR, "ok"));
    rows.push(Chk::collect("read", 1, 1, last_1 - 3 * HOUR, "fail").reason("rate-limited"));
    world::checks(&db, &rows).await;
    log(
        &db,
        4,
        NOW - 40 * DAY,
        (None, "active"),
        Some("unknown"),
        "validated",
    )
    .await;
    log(
        &db,
        4,
        NOW - 2 * DAY,
        (Some("active"), "dormant"),
        Some("unknown"),
        "refused-30d",
    )
    .await;
    // a later row that changes no state: the reason stays the one of the change
    log(
        &db,
        4,
        NOW - DAY,
        (Some("dormant"), "dormant"),
        Some("unknown"),
        "round",
    )
    .await;
    let store = reader(&db).await;
    let collect = discovered();
    let doc = |u: &'static str| {
        let (store, collect) = (&store, &collect);
        async move { lookup::relay(store, &url(u), collect, NOW).await.unwrap() }
    };

    let p = doc("wss://p.example").await;
    let q = doc("wss://q.example").await;
    let cf = doc("wss://cf.example").await;
    assert_eq!(
        [p.refused.words, q.refused.words, cf.refused.words],
        [
            Some(relay_state::Words::Paused),
            Some(relay_state::Words::Refuses),
            Some(relay_state::Words::BotProtection)
        ]
    );
    assert_eq!(
        [p.refused.since_ms, q.refused.since_ms, cf.refused.since_ms],
        [
            Some(NOW - 6 * DAY),
            Some(NOW - 8 * DAY),
            Some(NOW - 8 * DAY)
        ]
    );
    assert_eq!(
        [p.refused.paused_until_ms, q.refused.paused_until_ms],
        [Some(NOW + 10 * MIN), None]
    );
    for (doc, relay) in [(&p, 1), (&q, 2), (&cf, 3)] {
        let refused: Vec<&Chk> = rows
            .iter()
            .filter(|c| c.relay == relay && is_refused(c) && c.at >= NOW - 7 * DAY)
            .collect();
        assert_eq!(world::n(refused.len()), doc.refused.count, "relay {relay}");
        assert_eq!(doc.refused.last_ms, refused.iter().map(|c| c.at).max());
    }
    let answer = cf.refused.answer.as_ref().unwrap();
    assert_eq!(
        (
            answer.http_status,
            answer.cf_mitigated.as_deref(),
            answer.server.as_deref(),
            answer.retry_after.as_deref()
        ),
        (Some(403), Some("challenge"), Some("cloudflare"), None)
    );
    let answer = p.refused.answer.as_ref().unwrap();
    assert_eq!(
        (
            answer.http_status,
            answer.retry_after.as_deref(),
            answer.server.as_deref()
        ),
        (Some(429), Some("600"), Some("nginx"))
    );
    // the words of a refusal of 7 days stand in the place of the health; 403 with cf-mitigated for 7 days is checked
    // once a day, 429 every 30 min
    assert_eq!(
        [(p.health, p.state), (cf.health, cf.state)],
        [
            (Some(Health::Up), RelayState::Active),
            (Some(Health::Unknown), RelayState::Active)
        ]
    );
    let pace = |d: &bigbrotr_core::doc::RelayDoc| {
        let p = d.pace.as_ref().unwrap();
        (p.base_interval_s, p.interval_s, p.stretched)
    };
    assert_eq!(pace(&cf), (86_400, 86_400, false));
    assert_eq!(pace(&q), (1_800, 1_800, false));

    let dorm = doc("wss://dorm.example").await;
    assert_eq!(
        (
            dorm.state,
            dorm.state_reason.as_str(),
            dorm.refused.words,
            pace(&dorm)
        ),
        (
            RelayState::Dormant,
            "refused-30d",
            None,
            (86_400, 86_400, false)
        )
    );
    let list = lookup::relays(
        &store,
        &collect,
        &RelayFilter {
            scope: Some(Scope::Known),
            ..RelayFilter::default()
        },
        100,
        None,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!((list.counts.paused, list.counts.refusing), (1, 2));
    let reason = |u: &str| {
        list.items
            .iter()
            .find(|i| i.url == u)
            .map(|i| i.state_reason.clone())
            .unwrap()
    };
    assert_eq!(reason("wss://dorm.example"), "refused-30d");
    assert_eq!(reason("wss://p.example"), "");
}

// Property: `open_success` counts the census rounds of 7 days by the outcome that `relay_state::judge` gives them
// with the rows of both writers: a round whose fresh census `open` failed while a collect `live` row overlapped its
// slice is `limited`, so is a 503 with no `Retry-After` while a socket to the host was open within 7 days of an
// answered round; a round of a slice stored `unknown` is `unknown`; a refused upgrade is `refused`. A round of
// collect alone, a slice answered only by a `live` row, a skipped check and a round older than 7 days are no census
// round. With no failed round the four counts add up to `attempted`; the failed rounds are the rest of it. `limited`
// counts the limited ones of the last 24 h with the answer of the last. Source of truth: docs/spec/api.md#res-relay
// (`open_success`, `limited`) and docs/spec/census.md#health-evidence, against the rows below.
#[tokio::test]
async fn open_success_counts() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://o.example", 1, "up"),
            R::active(2, "wss://f.example", 2, "up"),
        ],
    )
    .await;
    let unknown_at = NOW - 3 * DAY + MIN;
    rounds(&db, NOW - 15 * DAY, NOW, &[unknown_at]).await;
    let mut rows = Vec::new();
    // answered: 8 days ago (outside the window), 6 and 5 days ago
    for at in [NOW - 8 * DAY, NOW - 6 * DAY, NOW - 5 * DAY] {
        rows.extend(answered(1, 1, at + MIN));
    }
    // limited by the 503 rule, 4 days ago: a socket to the host was open, the relay answered a day before
    let mut b = refused_round(1, 1, NOW - 4 * DAY + MIN, 503);
    b[0].host_sockets = 2;
    rows.extend(b);
    // unknown: an answered check in a slice stored unknown
    rows.extend(answered(1, 1, unknown_at));
    // refused, 2 days ago
    rows.extend(refused_round(1, 1, NOW - 2 * DAY + MIN, 429));
    // skipped by a pause, a day ago: no round
    rows.push(Chk::census("open", 1, 1, NOW - DAY + MIN, "skip").reason("monitor"));
    rows.push(Chk::census("read", 1, 1, NOW - DAY + MIN, "skip").reason("monitor"));
    // collect alone, 20 h ago: three failed connections in one slice, a round of collect
    for k in 0..3 {
        rows.push(
            Chk::collect("open", 1, 1, NOW - 20 * HOUR + MIN + k * 10_000, "fail")
                .reason("timeout"),
        );
    }
    // limited, 10 h ago: the census open timed out while the live socket got answers
    let e = NOW - 10 * HOUR + MIN;
    rows.push(Chk::census("open", 1, 1, e, "fail").reason("timeout"));
    rows.push(Chk::census("read", 1, 1, e, "skip").reason("dependency"));
    rows.push(Chk::live(1, 1, NOW - 10 * HOUR, NOW - 10 * HOUR + 4 * MIN));
    // limited too, 8 h ago, but a round of collect alone: its new connection failed while its live socket got answers
    let c = NOW - 8 * HOUR;
    rows.push(Chk::collect("open", 1, 1, c + MIN, "fail").reason("timeout"));
    rows.push(Chk::live(1, 1, c, c + 4 * MIN));
    // a slice answered by the live socket alone, 5 h ago
    rows.push(Chk::live(1, 1, NOW - 5 * HOUR, NOW - 5 * HOUR + 4 * MIN));
    // relay 2: answered 3 days ago (outside the unknown slice), then two failed rounds
    rows.extend(answered(2, 2, NOW - 3 * DAY + 30 * MIN));
    for at in [NOW - 2 * DAY + MIN, NOW - DAY + MIN] {
        rows.push(Chk::census("open", 2, 2, at, "fail").reason("timeout"));
        rows.push(Chk::census("read", 2, 2, at, "skip").reason("dependency"));
    }
    world::checks(&db, &rows).await;
    let store = reader(&db).await;
    let doc = lookup::relay(&store, &url("wss://o.example"), &discovered(), NOW)
        .await
        .unwrap();
    let s = &doc.open_success;
    // answered 6 and 5 days ago, limited 4 days and 10 h ago, unknown, refused
    assert_eq!(
        (s.attempted, s.ok, s.limited, s.unknown, s.refused),
        (6, 2, 2, 1, 1)
    );
    assert_eq!(s.ok + s.limited + s.unknown + s.refused, s.attempted);
    // one of the two of the week: both counts are of the rounds of the census
    assert_eq!(doc.limited.count, 1);
    let answer = doc.limited.answer.as_ref().unwrap();
    assert_eq!(
        (
            answer.reason,
            answer.http_status,
            answer.retry_after.as_deref()
        ),
        (CheckReason::Timeout, None, None)
    );
    // the latest census open that ran: the one of 10 h ago
    assert_eq!(
        doc.latest.open.as_ref().map(|o| (o.at_ms, o.status)),
        Some((e, CheckStatus::Fail))
    );
    let f = lookup::relay(&store, &url("wss://f.example"), &discovered(), NOW)
        .await
        .unwrap()
        .open_success;
    assert_eq!(
        (f.attempted, f.ok, f.limited, f.unknown, f.refused),
        (3, 1, 0, 0, 0)
    );
    // the failed rounds: the rest of attempted
    assert_eq!(f.attempted - (f.ok + f.limited + f.unknown + f.refused), 2);
}

// lookup::the_word_holds_until_its_time. Property: the list, the relay, the filter `--health`, the counts by health,
// the count of `status` and that of `status census` show one word for an `active` relay: the word of the census up to
// `health_until`, and `unknown` 1 ms later, with no `health_until` (a relay that only collect has reached), and for a
// relay that has refused for 7 days, which is counted in `refusing` too. `up`, `down` and `unknown` add up to all of
// them. A relay outside the list of `[collect] relays` has no word and is in no part, and a relay of another state is
// in none. Source of truth: docs/spec/census.md#health-word, with the word of each case by hand.
#[tokio::test]
async fn the_word_holds_until_its_time() {
    use Health::{Down, Unknown, Up};
    let db = fixture::database().await;
    let week = NOW - 7 * DAY;
    let now = UNIX_EPOCH + Duration::from_millis(NOW.unsigned_abs());
    let cases = [
        ("wss://a.example", "up", Some(NOW), None, Up),
        ("wss://b.example", "up", Some(NOW - 1), None, Unknown),
        ("wss://c.example", "down", Some(NOW), None, Down),
        ("wss://d.example", "down", Some(NOW - 1), None, Unknown),
        ("wss://e.example", "unknown", None, None, Unknown),
        ("wss://f.example", "up", None, None, Unknown),
        ("wss://g.example", "up", Some(NOW), Some(week), Unknown),
        ("wss://h.example", "up", Some(NOW), Some(week + 1), Up),
    ];
    let mut relays: Vec<R> = (1..)
        .zip(cases)
        .map(|(id, (url, health, until, ..))| R::active(id, url, id, health).until(until))
        .collect();
    relays.push(R::active(90, "wss://dormant.example", 90, "unknown").state("dormant"));
    relays.push(R::active(91, "wss://alias.example", 91, "unknown").alias_of(1));
    registry(&db, &relays).await;
    for (id, (.., since, _)) in (1..).zip(cases) {
        let s = Status {
            socket: "refused",
            at: NOW - MIN,
            refused_since: since,
            ..Status::default()
        };
        status(&db, id, &s).await;
    }
    let (store, census) = (reader(&db).await, db.store_as("census").await);
    let words = Coordination::connect(&db.postgres_url()).await.unwrap();
    // Every relay, and a list that leaves out one `up`, one `down` and one that refuses.
    let listed = ["wss://a.example", "wss://b.example", "wss://f.example"].map(url);
    for (relays, parts) in [
        (Relays::Discovered, [2, 1, 5, 1]),
        (Relays::List(listed.to_vec()), [1, 0, 2, 0]),
    ] {
        let in_list = |u: &str| match &relays {
            Relays::Discovered => true,
            Relays::List(list) => list.contains(&url(u)),
        };
        let collect = Collect {
            runs: true,
            relays: relays.clone(),
            networks: bigbrotr_core::url::Network::ALL.to_vec(),
            own_hosts: Default::default(),
        };
        let all = RelayFilter {
            scope: Some(Scope::Known),
            state: vec![RelayState::Active],
            ..RelayFilter::default()
        };
        let list = lookup::relays(&store, &collect, &all, 100, None, NOW).await;
        let list = list.unwrap().items;
        let list: BTreeMap<_, _> = list.into_iter().map(|i| (i.url, i.health)).collect();
        for (u, .., want) in cases {
            let want = in_list(u).then_some(want);
            assert_eq!(list[u], want, "list: {u}");
            let doc = lookup::relay(&store, &url(u), &collect, NOW).await;
            assert_eq!(doc.unwrap().health, want, "show: {u}");
        }
        for (word, n) in [Up, Down, Unknown].into_iter().zip(parts) {
            let filter = RelayFilter {
                health: vec![word],
                ..all.clone()
            };
            let found = lookup::relays(&store, &collect, &filter, 100, None, NOW).await;
            assert_eq!(found.unwrap().matching, n, "--health {word:?}");
        }
        let every = RelayFilter::default();
        let by = lookup::relay_counts(&store, &collect, &every, RelaysBy::Health, NOW).await;
        let by = by.unwrap();
        let part = |word: &str| {
            let item = by.items.iter().find(|i| i.value.as_deref() == Some(word));
            item.map_or(0, |i| i.relays)
        };
        let [up, down, unknown, refusing] = parts;
        assert_eq!(["up", "down", "unknown"].map(part), [up, down, unknown]);
        assert_eq!(by.total, up + down + unknown);
        let found = words
            .relay_words(&relays, &bigbrotr_core::url::Network::ALL, now)
            .await
            .unwrap();
        let want = Words {
            up,
            down,
            unknown,
            refusing,
        };
        assert_eq!(found, Some(want));
        let found = census
            .census_status(&relays, &bigbrotr_core::url::Network::ALL, now, false)
            .await
            .unwrap();
        let of = |word| {
            let of = found.relays.iter().filter(move |c| c.health == Some(word));
            of.filter(|c| c.state == RelayState::Active)
        };
        let sum = |word| of(word).map(|c| c.relays).sum::<u64>();
        assert_eq!([Up, Down, Unknown].map(sum), [up, down, unknown]);
        // Also with those that the census does not measure.
        let refuse = found.relays.iter().map(|c| c.refusing).sum::<u64>();
        assert_eq!(refuse, refusing);
    }
    // A census that is late has no current word, and one that stopped measures nothing.
    for (at, state, want) in [
        (NOW - 30_001, "running", Some([0, 0, 8])),
        (NOW, "stopped", None),
    ] {
        role(&db, "census", at, state).await;
        let found = words
            .relay_words(&Relays::Discovered, &bigbrotr_core::url::Network::ALL, now)
            .await;
        let found = found.unwrap().map(|w| [w.up, w.down, w.unknown]);
        assert_eq!(found, want, "{state}");
    }
}

// Property: every `active` relay reads `unknown` when the census is late at the caller's `now_ms`, a heartbeat more than
// 30 s old, and has no health, `not_measured`, when there is no census: no status row, or a row `stopped`; a row of
// another role is none of it, and an `idle` census runs.
// The list and the relay agree. Hostile: a row whose `fields` are no object, which `role_status::list` refuses, keeps
// the word. Restricted: a PostgreSQL role with no right on `role_status` gets the error, never the stored word. A race
// has no window: the word and the heartbeat come from one statement. Source of truth: docs/spec/api.md#conventions
// (Relay words: no row, `stopped`, older than 3 ticks, 30 s).
#[tokio::test]
async fn no_health_without_a_census() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://up.example", 1, "up"),
            R::active(2, "wss://down.example", 2, "down"),
        ],
    )
    .await;
    let rows = [
        answered(1, 1, NOW - MIN),
        refused_round(2, 2, NOW - MIN, 500),
    ]
    .concat();
    world::checks(&db, &rows).await;
    let collect = discovered();
    let filter = RelayFilter {
        sort: Some(Sort::Relay),
        ..RelayFilter::default()
    };
    // the words of wss://down and wss://up in the list, then in the show
    let read = |store: Store| {
        let (collect, filter) = (&collect, &filter);
        async move {
            let list = lookup::relays(&store, collect, filter, 10, None, NOW).await;
            let mut shown = Vec::new();
            for u in ["wss://down.example", "wss://up.example"] {
                shown.push(lookup::relay(&store, &url(u), collect, NOW).await);
            }
            (list, shown)
        }
    };
    let words = |(list, shown): (
        Result<RelaysDoc, LookupError>,
        Vec<Result<RelayDoc, LookupError>>,
    )| {
        let measured = |health: Option<Health>, missing: &Missing| {
            let word = missing.0.iter().find(|(path, _)| path == "health");
            let word = word.map(|(_, word)| *word);
            assert_eq!(word, health.is_none().then_some(MissingWord::NotMeasured));
            health
        };
        let list = list.unwrap().items;
        let list: Vec<_> = list
            .iter()
            .map(|i| measured(i.health, &i.missing))
            .collect();
        let shown = shown.into_iter().map(Result::unwrap);
        let shown: Vec<_> = shown.map(|d| measured(d.health, &d.missing)).collect();
        assert_eq!(list, shown);
        list
    };
    let stored = [Some(Health::Down), Some(Health::Up)];
    let (late, none) = ([Some(Health::Unknown); 2], [None; 2]);
    for (at, state, want) in [
        (NOW, "running", stored),
        (NOW - 30_000, "running", stored),
        (NOW - 30_001, "running", late),
        (NOW - 30_000, "idle", stored),
        (NOW, "stopped", none),
    ] {
        role(&db, "census", at, state).await;
        assert_eq!(words(read(reader(&db).await).await), want, "{state} {at}");
    }
    world::pg(&db, "DELETE FROM role_status").await;
    role(&db, "maintain", NOW, "running").await;
    assert_eq!(words(read(reader(&db).await).await), none, "no row");

    role(&db, "census", NOW, "running").await;
    world::pg(
        &db,
        "ALTER TABLE role_status DROP CONSTRAINT role_status_fields_check; \
         UPDATE role_status SET fields = '[7]'",
    )
    .await;
    assert_eq!(words(read(reader(&db).await).await), stored, "fields");

    // a login of this database that is no superuser and reads every table but `role_status`
    world::pg(
        &db,
        &format!(
            "GRANT SELECT ON ALL TABLES IN SCHEMA public TO pg_monitor; \
             REVOKE SELECT ON role_status FROM pg_monitor; \
             ALTER DATABASE {} SET role = 'pg_monitor'",
            db.name()
        ),
    )
    .await;
    let (list, shown) = read(reader(&db).await).await;
    let denied = |e: Option<LookupError>| format!("{e:?}").contains("permission denied");
    assert!(denied(list.err()), "list");
    for doc in shown {
        assert!(denied(doc.err()), "show");
    }
    world::pg(&db, "GRANT SELECT ON role_status TO pg_monitor").await;
    assert_eq!(words(read(reader(&db).await).await), stored, "granted");
}

// Property: the candidate queue pages in byte order of the URL (`-` before letters, which a locale order would not
// keep), each row with its source and validation state as written; `matching` is the whole queue on every page, and
// the last page has no `next`. An empty queue gives no row, `matching` 0 and no `next`. Race: a candidate that enters
// between two pages after the cursor comes on a later page, one before it on none, and `matching` counts both from
// then on. Hostile: a cursor of the relay list is `Cursor`, a cut one and text that is no cursor `NoCursor`. Source of
// truth: the test's own SQL over `candidate`, and docs/spec/api.md#pagination.
#[tokio::test]
async fn candidates_page() {
    let db = fixture::database().await;
    let store = reader(&db).await;
    let empty = lookup::candidates(&store, 3, None).await.unwrap();
    assert_eq!(
        (empty.items.len(), empty.matching, empty.next),
        (0, 0, None)
    );
    world::pg(
        &db,
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, \
           next_attempt_at, last_reason, status) VALUES \
         ('wss://ab.example', 'clearnet', to_timestamp(1796000000), 'event', to_timestamp(1796000100), 0, \
           to_timestamp(1796000200), NULL, 'waiting'), \
         ('wss://a-c.example', 'clearnet', to_timestamp(1796000000), 'seed', to_timestamp(1796000000), 3, NULL, \
           'timeout', 'expired'), \
         ('wss://m.example', 'clearnet', to_timestamp(1796000000), 'operator', to_timestamp(1796000000), 1, \
           to_timestamp(1796003600), 'dns', 'waiting'), \
         ('ws://z.example', 'clearnet', to_timestamp(1796000000), 'directory', to_timestamp(1796000000), 0, NULL, \
           NULL, 'waiting')",
    )
    .await;
    candidates(
        &db,
        &["wss://b.example", "wss://c.example", "wss://d.example"],
    )
    .await;
    let want: Vec<String> = db
        .postgres()
        .query("SELECT url FROM candidate ORDER BY url COLLATE \"C\"", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(want.len(), 7);
    let mut got = Vec::new();
    let mut matching = Vec::new();
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        let page = lookup::candidates(&store, 3, after.as_deref())
            .await
            .unwrap();
        assert!(page.items.len() <= 3);
        got.extend(page.items.iter().map(|c| c.url.clone()));
        matching.push(page.matching);
        pages += 1;
        if pages == 1 {
            // one after the cursor, one before it
            world::pg(
                &db,
                "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
                 VALUES ('wss://zz.example', 'clearnet', now(), 'event', now(), 'waiting'), \
                        ('wss://a-a.example', 'clearnet', now(), 'event', now(), 'waiting')",
            )
            .await;
        }
        match page.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    let mut want_after: Vec<String> = want.clone();
    want_after.push("wss://zz.example".to_owned());
    assert_eq!(got, want_after);
    assert_eq!(matching, [7, 9, 9]);
    let first = lookup::candidates(&store, 9, None).await.unwrap();
    assert_eq!(first.next, None);
    assert_eq!(first.items.len(), 9);
    let ac = first
        .items
        .iter()
        .find(|c| c.url == "wss://a-c.example")
        .unwrap();
    assert_eq!(
        (
            ac.source.as_str(),
            ac.status,
            ac.attempts,
            ac.next_attempt_ms,
            ac.last_reason.as_deref()
        ),
        ("seed", CandidateStatus::Expired, 3, None, Some("timeout"))
    );
    let m = first
        .items
        .iter()
        .find(|c| c.url == "wss://m.example")
        .unwrap();
    assert_eq!(
        (
            m.source.as_str(),
            m.status,
            m.attempts,
            m.next_attempt_ms,
            m.last_reason.as_deref()
        ),
        (
            "operator",
            CandidateStatus::Waiting,
            1,
            Some(1_796_003_600_000),
            Some("dns")
        )
    );
    let ab = first
        .items
        .iter()
        .find(|c| c.url == "wss://ab.example")
        .unwrap();
    assert_eq!(
        (ab.network, ab.discovered_ms, ab.last_mentioned_ms),
        (Network::Clearnet, 1_796_000_000_000, 1_796_000_100_000)
    );
    // hostile cursors: one of another page (its filter hash), a cut one, text
    let page_cursor = lookup::candidates(&store, 1, None)
        .await
        .unwrap()
        .next
        .unwrap();
    let of_another = "eyJrIjoid3NzOi8vYWIuZXhhbXBsZSIsImYiOiIwMDAwMDAwMDAwMDAwMDAwIn0";
    let got = lookup::candidates(&store, 3, Some(of_another)).await;
    assert!(matches!(got, Err(LookupError::Cursor)), "{got:?}");
    for c in [&page_cursor[1..], "not a cursor"] {
        let got = lookup::candidates(&store, 3, Some(c)).await;
        assert!(matches!(got, Err(LookupError::NoCursor)), "{c}: {got:?}");
    }
}

const ONION: &str = "2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";

/// The 50 relays of the list: clearnet `wss://rNN.example` on a host each, every tenth a tor relay on one onion host;
/// every 7th `dormant`, every 11th an alias of 1, every 13th `blocked`, the others `active` with the health
/// `up`, `down`, `unknown` in turn. The word of every fifth has no time.
fn fifty() -> Vec<R> {
    (1..=50_u32)
        .map(|n| {
            let health = ["up", "down", "unknown"][usize::try_from(n % 3).unwrap()];
            let r = if n % 10 == 0 {
                R::active(n, &format!("ws://{ONION}/r{n:02}"), 100, health)
            } else {
                R::active(n, &format!("wss://r{n:02}.example"), n, health)
            };
            let r = r.until((n % 5 != 4).then_some(NOW + HOUR));
            match n {
                _ if n % 11 == 0 => r.alias_of(1),
                _ if n % 7 == 0 => r.state("dormant"),
                _ if n % 13 == 0 => r.state("excluded"),
                _ => r,
            }
        })
        .collect()
}

/// The census and collect rows of the list: three answered checks in 24 h for most relays (their `ms` differ), one
/// answered check of 2 days ago for every fifth, a failed newest check for every eighth, an AUTH challenge for every
/// sixth (of collect for every twelfth), and on relay 2 the `skip` checks of a refusal pause after its last check.
fn fifty_rows(relays: &[R]) -> Vec<Chk> {
    let mut rows = Vec::new();
    for r in relays.iter().filter(|r| r.state != "alias") {
        let (n, h) = (r.id, r.host);
        if n % 5 == 4 {
            rows.extend(answered(n, h, NOW - 2 * DAY));
        } else {
            for k in 1..=3_u32 {
                let at = NOW - i64::from(k) * HOUR;
                let mut a = answered(n, h, at);
                a[0].ms = Some((n * 37) % 500 + 50 + k * 10);
                a[1].ms = Some((n * 53) % 700 + 80 + k * 5);
                rows.extend(a);
            }
        }
        if n % 8 == 1 {
            rows.push(Chk::census("open", n, h, NOW - 30 * MIN, "fail").reason("timeout"));
            rows.push(Chk::census("read", n, h, NOW - 30 * MIN, "skip").reason("dependency"));
        }
        if n % 6 == 0 {
            let at = NOW - 2 * HOUR + MIN;
            let mut read = if n % 12 == 0 {
                Chk::collect("read", n, h, at, "fail").reason("auth-required")
            } else {
                Chk::census("read", n, h, at, "fail").reason("auth-required")
            };
            read.auth = 1;
            rows.push(read);
        }
    }
    for at in [NOW - 20 * MIN, NOW - 10 * MIN] {
        rows.push(Chk::census("open", 2, 2, at, "skip").reason("monitor"));
        rows.push(Chk::census("read", 2, 2, at, "skip").reason("monitor"));
    }
    rows
}

// Property: the list and the document of a relay say the same when the rows of `checks` come one by one, the newest
// first, and each a second time, as after a lost answer of the engine. Source of truth: docs/spec/data.md#check-day, and
// the answers on the same rows inserted once.
#[tokio::test]
async fn checks_in_any_order_and_twice() {
    let relays = fifty();
    let mut rows = fifty_rows(&relays);
    // a relay that is up, with one failed check among its answers
    rows.push(Chk::census("open", 3, 3, NOW - 90 * MIN, "fail").reason("timeout"));
    rows.push(Chk::census("read", 3, 3, NOW - 90 * MIN, "skip").reason("dependency"));
    let filter = RelayFilter {
        scope: Some(Scope::Known),
        ..RelayFilter::default()
    };
    let mut said = Vec::new();
    for is_mixed in [false, true] {
        let db = fixture::database().await;
        registry(&db, &relays).await;
        if is_mixed {
            let mut late = rows.clone();
            late.sort_by_key(|c| std::cmp::Reverse(c.at));
            for some in late.chunks(rows.len().div_ceil(8)) {
                world::checks(&db, some).await;
            }
            ch(&db, "INSERT INTO checks SELECT * FROM checks").await;
        } else {
            world::checks(&db, &rows).await;
        }
        let store = reader(&db).await;
        let list = lookup::relays(&store, &discovered(), &filter, 100, None, NOW).await;
        let items = list.unwrap().items;
        assert_eq!(items.len(), 50);
        assert!(items.iter().any(|i| i.open_p50_ms.is_some()));
        assert!(items.iter().any(|i| i.failing.is_some()));
        let one = lookup::relay(&store, &url("wss://r06.example"), &discovered(), NOW).await;
        let one = one.unwrap();
        said.push((items, one.access, one.tested_nips, one.latency));
    }
    assert_eq!(said[0], said[1]);
}

/// Every URL of `filter`, page by page with `limit`, and `matching` of each page.
async fn walk(
    store: &Store,
    collect: &Collect,
    filter: &RelayFilter,
    limit: usize,
) -> (Vec<String>, Vec<u64>) {
    let (mut urls, mut matching, mut after) = (Vec::new(), Vec::new(), None::<String>);
    loop {
        let page = lookup::relays(store, collect, filter, limit, after.as_deref(), NOW)
            .await
            .unwrap();
        assert!(page.items.len() <= limit);
        urls.extend(page.items.iter().map(|i| i.url.clone()));
        matching.push(page.matching);
        match page.next {
            Some(n) => after = Some(n),
            None => return (urls, matching),
        }
    }
}

/// The URLs of the relays `ids` in byte order of the URL, by the registry in PostgreSQL.
async fn urls_of(db: &TempDb, sql_where: &str) -> Vec<String> {
    db.postgres()
        .query(
            &format!("SELECT r.url FROM relay_url r LEFT JOIN relay_status s ON s.relay_url_id = r.id WHERE {sql_where} ORDER BY r.url COLLATE \"C\""),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The ids of a ClickHouse query of one `UInt32` column, as an SQL list.
async fn id_list(db: &TempDb, sql: &str) -> String {
    let ids: Vec<u32> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    if ids.is_empty() {
        "NULL".to_owned()
    } else {
        ids.join(", ")
    }
}

// Property: every filter and every sort of the list gives the rows of the test's own SQL over the registry and the
// checks, in that order, page by page, and `matching` is their number on every page. With collect off no relay is
// collected; a list in `[collect] relays` collects only its `active` relays. A relay in a refusal pause, whose checks
// are `skip`, keeps the `last_check_ms` of its last check before the pause. `socket` reads the status row of collect
// (none: `probe`), `requires auth` its `auth_required`. Hostile input: a `q` of SQL quotes matches no URL and is no
// error; a socket set with a repeated word is the set; a cursor of another sort is `Cursor`. Source of truth:
// docs/spec/api.md#res-relays (filters, `matching`, `collected`, `last_check_ms`, `open_p50_ms`), docs/spec/cli.md
// (`relay list --socket`), as SQL below.
#[tokio::test]
async fn relay_list_filters() {
    let db = fixture::database().await;
    let relays = fifty();
    registry(&db, &relays).await;
    for r in relays.iter().filter(|r| r.id % 3 != 2) {
        status(
            &db,
            r.id,
            &Status {
                socket: "connected",
                at: NOW - MIN,
                ..Status::default()
            },
        )
        .await;
    }
    world::pg(
        &db,
        "UPDATE relay_status SET socket = 'backoff' WHERE relay_url_id % 5 = 0; \
         UPDATE relay_status SET auth_required = (relay_url_id % 4 = 0)",
    )
    .await;
    let rows = fifty_rows(&relays);
    world::checks(&db, &rows).await;
    // a relay that compares ids is one that listed them in 30 days: not one that refused, nor one of before
    let listed = |rd: Rd| Rd {
        listed: Some(0),
        ..rd
    };
    let compared = |r: &R| match r.id % 6 {
        0 => listed(Rd::ok(r.id, 0, 1, NOW - DAY)),
        3 => listed(Rd::ok(r.id, 0, 1, NOW - DAY))
            .cut(1, "interrupted", "program-stopped")
            .received(1),
        1 => Rd::ok(r.id, 0, 1, NOW - DAY).cut(1, "refused", "error"),
        _ => listed(Rd::ok(r.id, 0, 1, NOW - 31 * DAY)),
    };
    let all: Vec<Rd> = relays.iter().map(compared).collect();
    fixture::readings(&db, &all).await;
    let store = reader(&db).await;
    let collect = discovered();
    let known = |f: RelayFilter| RelayFilter {
        scope: Some(Scope::Known),
        ..f
    };
    let auth = id_list(
        &db,
        &format!(
            "SELECT DISTINCT relay_url_id FROM checks WHERE type = 'read' AND auth_challenge = 1 \
             AND at >= fromUnixTimestamp64Milli({})",
            NOW - 30 * DAY
        ),
    )
    .await;
    let cases: Vec<(RelayFilter, Vec<String>)> = vec![
        (
            RelayFilter::default(),
            urls_of(&db, "r.state = 'active'").await,
        ),
        (known(RelayFilter::default()), urls_of(&db, "true").await),
        (
            known(RelayFilter {
                state: vec![RelayState::Dormant, RelayState::Excluded],
                ..RelayFilter::default()
            }),
            urls_of(&db, "r.state IN ('dormant', 'excluded')").await,
        ),
        // the shown health: the time of the word of every fifth relay is over
        (
            RelayFilter {
                health: vec![Health::Up, Health::Down],
                ..RelayFilter::default()
            },
            urls_of(
                &db,
                "r.state = 'active' AND r.health <> 'unknown' AND r.id % 5 <> 4",
            )
            .await,
        ),
        (
            RelayFilter {
                health: vec![Health::Unknown],
                ..RelayFilter::default()
            },
            urls_of(
                &db,
                "r.state = 'active' AND (r.health = 'unknown' OR r.id % 5 = 4)",
            )
            .await,
        ),
        (
            known(RelayFilter {
                network: vec![Network::Tor],
                ..RelayFilter::default()
            }),
            urls_of(&db, "r.network = 'tor'").await,
        ),
        (
            known(RelayFilter {
                nip: Some(42),
                ..RelayFilter::default()
            }),
            urls_of(&db, &format!("r.id IN ({auth})")).await,
        ),
        (
            known(RelayFilter {
                nip: Some(77),
                ..RelayFilter::default()
            }),
            urls_of(&db, "r.id % 3 = 0").await,
        ),
        // a collected relay with no status row is `probe`, the state it starts in; one that collect never asked has none
        (
            known(RelayFilter {
                socket: vec![Socket::Probe, Socket::Backoff, Socket::Probe],
                ..RelayFilter::default()
            }),
            urls_of(
                &db,
                "s.socket IN ('probe', 'backoff') OR (s.socket IS NULL AND r.state = 'active')",
            )
            .await,
        ),
        (
            RelayFilter {
                socket: vec![Socket::Connected],
                ..RelayFilter::default()
            },
            urls_of(&db, "r.state = 'active' AND s.socket = 'connected'").await,
        ),
        (
            known(RelayFilter {
                socket: vec![Socket::Refused, Socket::Revisit],
                ..RelayFilter::default()
            }),
            Vec::new(),
        ),
        (
            known(RelayFilter {
                requires: Some(Asks::Auth),
                ..RelayFilter::default()
            }),
            urls_of(&db, "s.auth_required").await,
        ),
        // no relay has a NIP-11 document here: a declared NIP, a software and a payment match none
        (
            known(RelayFilter {
                requires: Some(Asks::Payment),
                ..RelayFilter::default()
            }),
            Vec::new(),
        ),
        (
            known(RelayFilter {
                nip: Some(1),
                ..RelayFilter::default()
            }),
            Vec::new(),
        ),
        (
            known(RelayFilter {
                software: Some("strfry".to_owned()),
                ..RelayFilter::default()
            }),
            Vec::new(),
        ),
        (
            known(RelayFilter {
                q: Some("R1".to_owned()),
                ..RelayFilter::default()
            }),
            // the relay with `r1` in its path alone is not one of them
            urls_of(
                &db,
                "r.host IN (SELECT id FROM host WHERE name ILIKE '%r1%')",
            )
            .await,
        ),
        (
            known(RelayFilter {
                q: Some("%' OR 1=1 --".to_owned()),
                ..RelayFilter::default()
            }),
            Vec::new(),
        ),
        (
            RelayFilter {
                sort: Some(Sort::Relay),
                ..RelayFilter::default()
            },
            urls_of(&db, "r.state = 'active'").await,
        ),
    ];
    // one page of each filter, and the walk by pages of 7 of the two widest
    for (i, (filter, want)) in cases.iter().enumerate() {
        let limits: &[usize] = if i < 2 { &[500, 7] } else { &[500] };
        for limit in limits {
            let (got, matching) = walk(&store, &collect, filter, *limit).await;
            assert_eq!(&got, want, "{filter:?} by {limit}");
            assert!(
                matching.iter().all(|m| *m == world::n(want.len())),
                "{filter:?}: {matching:?}"
            );
        }
    }

    // the sorts with a value: the test's own medians and newest checks, then the relays with none by URL
    let by_value = |sql: String| {
        let db = &db;
        async move {
            let rows: Vec<(u32, i64)> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
            rows
        }
    };
    let p50 = by_value(format!(
        "SELECT relay_url_id, toInt64(assumeNotNull(quantileExactLow(0.5)(ms))) FROM checks WHERE type = 'open' AND status = 'ok' \
         AND written_by < 128 AND at >= fromUnixTimestamp64Milli({}) GROUP BY relay_url_id",
        NOW - DAY
    ))
    .await;
    let last = by_value(
        "SELECT relay_url_id, toInt64(toUnixTimestamp64Milli(max(at))) FROM checks WHERE type IN ('open', 'read') \
         AND status != 'skip' AND written_by < 128 GROUP BY relay_url_id"
            .to_owned(),
    )
    .await;
    let all: Vec<(u32, String)> = relays.iter().map(|r| (r.id, r.url.clone())).collect();
    let order = |values: &[(u32, i64)], lowest_first: bool| {
        let mut v: Vec<(Option<i64>, String)> = all
            .iter()
            .map(|(id, url)| (values.iter().find(|x| x.0 == *id).map(|x| x.1), url.clone()))
            .collect();
        v.sort_by(|a, b| match (a.0, b.0) {
            (Some(x), Some(y)) if lowest_first => x.cmp(&y).then(a.1.cmp(&b.1)),
            (Some(x), Some(y)) => y.cmp(&x).then(a.1.cmp(&b.1)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.1.cmp(&b.1),
        });
        v.into_iter().map(|x| x.1).collect::<Vec<_>>()
    };
    for (sort, want) in [
        (Sort::OpenP50Ms, order(&p50, true)),
        (Sort::LastCheckMs, order(&last, false)),
    ] {
        let filter = known(RelayFilter {
            sort: Some(sort),
            ..RelayFilter::default()
        });
        let (got, _) = walk(&store, &collect, &filter, 7).await;
        assert_eq!(got, want, "{sort:?}");
    }
    let page = lookup::relays(
        &store,
        &collect,
        &known(RelayFilter::default()),
        500,
        None,
        NOW,
    )
    .await
    .unwrap();
    let item = |id: u32| {
        let u = &relays[usize::try_from(id - 1).unwrap()].url;
        page.items.iter().find(|i| &i.url == u).unwrap()
    };
    // relay 2 in a refusal pause: its last check is the one of an hour ago, before the skipped ones
    assert_eq!(
        (item(2).last_check_ms, item(2).last_check_reason.as_deref()),
        (Some(NOW - HOUR), None)
    );
    assert_eq!(
        (item(9).last_check_ms, item(9).last_check_reason.as_deref()),
        (Some(NOW - 30 * MIN), Some("timeout"))
    );
    assert_eq!(item(4).open_p50_ms, None);
    // the write probe is off
    let not_tested = ("writes".to_owned(), MissingWord::NotTested);
    assert_eq!(item(4).missing.0, [not_tested]);
    let dormant = item(7);
    assert!(!dormant.collected);
    let words = dormant.missing.0.iter().map(|(_, word)| *word);
    let not_collected = words.filter(|w| *w == MissingWord::NotCollected);
    assert_eq!(not_collected.count(), 4);

    // collect off: no relay is collected
    let off = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let page = lookup::relays(&store, &off, &known(RelayFilter::default()), 500, None, NOW)
        .await
        .unwrap();
    assert_eq!(page.matching, 50);
    assert!(page.items.iter().all(|i| !i.collected));
    let read = RelayFilter {
        scope: Some(Scope::Collected),
        ..RelayFilter::default()
    };
    let (got, _) = walk(&store, &off, &read, 7).await;
    assert_eq!(got, Vec::<String>::new());
    let (got, _) = walk(&store, &off, &RelayFilter::default(), 7).await;
    assert_eq!(got.len(), 50);
    // a list collects its active relays only: 3 is active, 7 dormant
    let listed = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::List(vec![url("wss://r03.example"), url("wss://r07.example")]),
    };
    let (got, _) = walk(&store, &listed, &RelayFilter::default(), 7).await;
    assert_eq!(got, ["wss://r03.example"]);

    // a cursor binds its filter: the next of one sort is no cursor of another
    let next = lookup::relays(&store, &collect, &RelayFilter::default(), 3, None, NOW)
        .await
        .unwrap()
        .next
        .unwrap();
    let other = RelayFilter {
        sort: Some(Sort::LastCheckMs),
        ..RelayFilter::default()
    };
    let got = lookup::relays(&store, &collect, &other, 3, Some(&next), NOW).await;
    assert!(matches!(got, Err(LookupError::Cursor)), "{got:?}");
    // the form of docs/spec/api.md#pagination: the key of the third item (no events_30d before v0.4, then the URL),
    // and the hash of the canonical JSON of the filter with its defaults
    let third = &urls_of(&db, "r.state = 'active'").await[2];
    let f = hex::encode(
        &blake3::hash(b"{\"scope\":\"collected\",\"sort\":\"events_30d\"}").as_bytes()[..8],
    );
    assert_eq!(
        next,
        crate::b64_bits(format!("{{\"k\":[null,\"{third}\"],\"f\":\"{f}\"}}").as_bytes())
    );
}

/// The cursor of docs/spec/api.md#pagination for the key `k` (JSON) of a page of the relay `relay` with no filter.
fn cursor_of(relay: &str, k: &str) -> String {
    let f =
        hex::encode(&blake3::hash(format!("{{\"relay\":\"{relay}\"}}").as_bytes()).as_bytes()[..8]);
    crate::b64_bits(format!("{{\"k\":{k},\"f\":\"{f}\"}}").as_bytes())
}

// Property: the checks page of a relay lists its rows of both writers and the rows of its host, never a `live` row
// nor a row of another relay, newest first. An `open` item carries `phases_ms` (a phase not reached is null, never
// 0), `family`, `ip` and `cdn`; a `read` item carries `events`; on a row of another type they are null. `type`,
// `since` and `until` (seconds, both included) filter, and the walk by cursor gives every row once, also when a newer
// row arrives between two pages (the race). Hostile input: a cursor whose key carries SQL text, with the hash of the
// page, and a cursor of another relay, are `Cursor`; a `since` or `until` whose milliseconds pass `i64::MAX` is the
// end of time (no row after it, every row before it). Source of truth: docs/spec/api.md#res-relay (`-/checks`) and
// #pagination, against the rows below.
#[tokio::test]
async fn checks_page() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://k.example", 1, "up"),
            R::active(2, "wss://k.example/other", 1, "up"),
            R::active(3, "wss://z.example", 3, "up"),
        ],
    )
    .await;
    let (t1, t2, t3, t4, t5) = (
        NOW - HOUR,
        NOW - 2 * HOUR,
        NOW - 3 * HOUR,
        NOW - 3 * HOUR - 30 * MIN,
        NOW - 4 * HOUR,
    );
    let rows = vec![
        Chk {
            phases: [Some(18), Some(61), Some(72), Some(54)],
            family: Some("v4"),
            ip: Some("::ffff:192.0.2.9"),
            cdn: "cloudflare",
            ..Chk::census("open", 1, 1, t1, "ok").ms(187)
        },
        Chk {
            events: Some(4),
            ..Chk::census("read", 1, 1, t1, "ok").ms(243)
        },
        Chk {
            phases: [Some(12), None, None, None],
            reason_text: "no TCP connect in 10 s",
            ..Chk::census("open", 1, 1, t2, "fail").reason("timeout")
        },
        Chk::census("read", 1, 1, t2, "skip").reason("dependency"),
        Chk {
            phases: [None, Some(30), Some(40), Some(20)],
            family: Some("v6"),
            ip: Some("2a01:4f8::1"),
            ..Chk::collect("open", 1, 1, t3, "ok").ms(90)
        },
        Chk {
            events: Some(7),
            ..Chk::collect("read", 1, 1, t3, "ok")
        },
        Chk::live(1, 1, t4, t4 + MIN),
        Chk {
            relay: 0,
            ..Chk::census("dns", 0, 1, t5, "ok")
        },
        Chk::census("open", 2, 1, t1, "ok"),
        Chk::census("open", 3, 3, t1, "ok"),
    ];
    world::checks(&db, &rows).await;
    let store = reader(&db).await;
    let k = url("wss://k.example");
    let page = |filter: CheckFilter, limit, after: Option<String>| {
        let (store, k) = (&store, &k);
        async move { lookup::checks(store, k, &filter, limit, after.as_deref(), NOW).await }
    };
    let all = page(CheckFilter::default(), 100, None).await.unwrap();
    assert_eq!(
        (all.relay.as_str(), all.plan.as_str(), all.next.as_deref()),
        ("wss://k.example", "checks", None)
    );
    let seen: Vec<(CheckType, i64)> = all.items.iter().map(|i| (i.kind, i.at_ms)).collect();
    assert_eq!(
        seen,
        [
            (CheckType::Open, t1),
            (CheckType::Read, t1),
            (CheckType::Open, t2),
            (CheckType::Read, t2),
            (CheckType::Open, t3),
            (CheckType::Read, t3),
            (CheckType::Dns, t5)
        ]
    );
    let [o1, r1, o2, r2, o3, r3, dns] = &all.items[..] else {
        panic!("{:?}", all.items)
    };
    let phases = |i: &bigbrotr_core::doc::CheckItem| {
        let p = i.phases_ms.as_ref().unwrap();
        [p.dns, p.tcp, p.tls, p.upgrade]
    };
    assert_eq!(phases(o1), [Some(18), Some(61), Some(72), Some(54)]);
    assert_eq!(phases(o2), [Some(12), None, None, None]);
    assert_eq!(phases(o3), [None, Some(30), Some(40), Some(20)]);
    assert_eq!(
        (
            o1.family.as_deref(),
            o1.ip.as_deref(),
            o1.cdn.as_deref(),
            o1.ms,
            o1.events
        ),
        (
            Some("v4"),
            Some("192.0.2.9"),
            Some("cloudflare"),
            Some(187),
            None
        )
    );
    assert_eq!(
        (
            o3.family.as_deref(),
            o3.ip.as_deref(),
            o3.cdn.as_deref(),
            o3.round
        ),
        (Some("v6"), Some("2a01:4f8::1"), None, 0)
    );
    assert_eq!(
        (o2.reason.as_deref(), o2.reason_text.as_deref(), o2.ms),
        (Some("timeout"), Some("no TCP connect in 10 s"), None)
    );
    assert_eq!((r1.events, r2.events, r3.events), (Some(4), None, Some(7)));
    for i in [r1, r2, r3, dns] {
        assert_eq!(
            (
                i.phases_ms.as_ref(),
                i.family.as_ref(),
                i.ip.as_ref(),
                i.cdn.as_ref()
            ),
            (None, None, None, None)
        );
    }
    assert_eq!(
        (dns.events, r2.status, r2.reason.as_deref()),
        (None, CheckStatus::Skip, Some("dependency"))
    );

    let opens = page(
        CheckFilter {
            kind: Some(CheckType::Open),
            ..CheckFilter::default()
        },
        100,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        opens.items.iter().map(|i| i.at_ms).collect::<Vec<_>>(),
        [t1, t2, t3]
    );
    let window = CheckFilter {
        since: instant(t2),
        until: instant(t1),
        ..CheckFilter::default()
    };
    let inside = page(window, 100, None).await.unwrap();
    assert_eq!(
        inside.items.iter().map(|i| i.at_ms).collect::<Vec<_>>(),
        [t1, t1, t2, t2]
    );
    // both ends are included to the millisecond, and a millisecond inside them drops the row
    let inner = CheckFilter {
        since: instant(t2 + 1),
        until: instant(t1 - 1),
        ..CheckFilter::default()
    };
    assert!(page(inner, 100, None).await.unwrap().items.is_empty());
    // hostile bounds: a time past the range of i64 milliseconds is the end of time, never a time before 1970
    for (since, until, want) in [
        (Some(u64::MAX), None, &[][..]),
        (Some(FAR_MS + 1), None, &[]),
        (None, Some(u64::MAX), &seen[..]),
        (None, Some(FAR_MS), &seen[..]),
        (Some(0), Some(u64::MAX), &seen[..]),
    ] {
        let filter = CheckFilter {
            since: since.map(Time::At),
            until: until.map(Time::At),
            ..CheckFilter::default()
        };
        let got = page(filter, 100, None).await.unwrap();
        let got: Vec<(CheckType, i64)> = got.items.iter().map(|i| (i.kind, i.at_ms)).collect();
        assert_eq!(got, want, "since {since:?} until {until:?}");
    }

    // the walk by pages of 2, with a newer row written after the first page: each older row once, in order
    let first = page(CheckFilter::default(), 2, None).await.unwrap();
    world::checks(&db, &[Chk::census("open", 1, 1, NOW - MIN, "ok")]).await;
    let mut walked: Vec<(CheckType, i64)> = first.items.iter().map(|i| (i.kind, i.at_ms)).collect();
    let mut after = first.next;
    while let Some(c) = after {
        let p = page(CheckFilter::default(), 2, Some(c)).await.unwrap();
        walked.extend(p.items.iter().map(|i| (i.kind, i.at_ms)));
        after = p.next;
    }
    assert_eq!(walked, seen);

    // hostile cursors: SQL in the key with the right hash, a key of another form, another relay's cursor
    let open_t1 = format!("[{t1},\"open\",1,1,\"::ffff:192.0.2.9\"]");
    for c in [
        cursor_of(
            "wss://k.example",
            &format!("[{t1},\"open' OR 1=1 --\",1,1,\"::\"]"),
        ),
        cursor_of(
            "wss://k.example",
            &format!("[{t1},\"open\",1,1,\"::') OR 1=1 --\"]"),
        ),
        cursor_of("wss://k.example", "[\"x\"]"),
        cursor_of("wss://k.example/other", &open_t1),
    ] {
        let got = page(CheckFilter::default(), 2, Some(c.clone())).await;
        assert!(matches!(got, Err(LookupError::Cursor)), "{c}: {got:?}");
    }
    let got = page(
        CheckFilter::default(),
        2,
        Some(cursor_of("wss://k.example", &open_t1)),
    )
    .await;
    assert_eq!(
        got.unwrap()
            .items
            .iter()
            .map(|i| (i.kind, i.at_ms))
            .collect::<Vec<_>>(),
        [(CheckType::Read, t1), (CheckType::Open, t2)]
    );
    let got = lookup::checks(
        &store,
        &url("wss://nowhere.example"),
        &CheckFilter::default(),
        2,
        None,
        NOW,
    )
    .await;
    assert!(matches!(got, Err(LookupError::NoRelay)), "{got:?}");
}

// Property: the readings page of an address lists its readings, by `started` newest first and then by method; `method`,
// `outcome`, `since` and `until` filter (a bound whose milliseconds pass `i64::MAX` is the end of time), the walk by cursor
// gives each once. The document of the relay says since when it is heard, and sums what its readings received, rejected and
// were not served. A live reading has no window of `created_at`. Source of truth: docs/spec/api.md#res-relay (`live`,
// `received`, `-/readings`), against the rows below.
#[tokio::test]
async fn readings_page() {
    let db = fixture::database().await;
    registry(
        &db,
        &[
            R::active(1, "wss://s.example", 1, "up"),
            R::active(2, "wss://t.example", 2, "up"),
        ],
    )
    .await;
    status(
        &db,
        1,
        &Status {
            socket: "connected",
            at: NOW - MIN,
            ..Status::default()
        },
    )
    .await;
    let mut req = Rd::ok(1, 100, 200, NOW - 2 * DAY + HOUR).received(20);
    req.rejected = 2;
    let mut neg =
        Rd::ok(1, 100, 200, NOW - 23 * HOUR)
            .received(30)
            .cut(150, "refused", "auth-required");
    (neg.unserved, neg.compared, neg.kinds) = (4, 300, vec![(1, 1), (6, 7)]);
    neg.listed = Some(0);
    let all = [
        Rd::live(1, NOW - 3 * DAY, NOW - 2 * DAY).received(10),
        req,
        neg,
        Rd::live(1, NOW - 20 * HOUR, NOW - 10 * HOUR).received(5),
        Rd::live(1, NOW - 2 * HOUR, NOW - MIN),
        // live and the past in one millisecond
        Rd::ok(1, 0, 100, NOW - HOUR),
        Rd::live(2, NOW - HOUR, NOW - MIN).received(99),
    ];
    fixture::readings(&db, &all).await;
    let store = reader(&db).await;
    let s = url("wss://s.example");
    let page = |filter: ReadingFilter, limit, after: Option<String>| {
        let (store, s) = (&store, &s);
        async move {
            lookup::readings(store, s, &filter, limit, after.as_deref(), NOW)
                .await
                .unwrap()
        }
    };
    let whole = |looks_at, ago: i64| (looks_at, NOW - ago);
    let every = [
        whole(LooksAt::Live, 2 * HOUR),
        whole(LooksAt::Past, 2 * HOUR),
        whole(LooksAt::Live, 20 * HOUR),
        whole(LooksAt::Past, DAY),
        whole(LooksAt::Past, 2 * DAY),
        whole(LooksAt::Live, 3 * DAY),
    ];
    let of = |p: &ReadingsDoc| -> Vec<(LooksAt, i64)> {
        p.items.iter().map(|i| (i.looks_at, i.started_ms)).collect()
    };
    let full = page(ReadingFilter::default(), 100, None).await;
    let mut got = of(&full);
    // in one millisecond the order is only that of the walk
    got.sort_by_key(|&(m, at)| (-at, every.iter().position(|e| *e == (m, at))));
    assert_eq!(got, every);
    let refused = full.items.iter().find(|i| i.unserved > 0).unwrap();
    assert_eq!(
        serde_json::to_value(refused).unwrap(),
        json!({ "looks_at": "past", "listed": 0, "access": "anon", "kinds": [[1, 1], [6, 7]], "t_from": 100, "t_to": 200, "reached": 150,
                "unread": [], "started_ms": NOW - DAY, "ended_ms": NOW - 23 * HOUR, "outcome": "refused",
                "reason": "auth-required", "received": 30, "compared": 300, "unserved": 4 })
    );
    let live = full
        .items
        .iter()
        .find(|i| i.looks_at == LooksAt::Live)
        .unwrap();
    assert_eq!((live.t_from, live.t_to, live.reached), (None, None, None));
    assert_eq!(
        (live.outcome, &live.reason),
        (ReadingOutcome::Complete, &None)
    );

    let picked = async |filter: ReadingFilter| of(&page(filter, 100, None).await);
    let of_live = ReadingFilter {
        looks_at: Some(LooksAt::Live),
        ..ReadingFilter::default()
    };
    assert_eq!(picked(of_live).await, [every[0], every[2], every[5]]);
    let of_refused = ReadingFilter {
        outcome: Some(ReadingOutcome::Refused),
        ..ReadingFilter::default()
    };
    assert_eq!(picked(of_refused).await, [every[3]]);
    let window = ReadingFilter {
        since: instant(NOW - DAY),
        until: instant(NOW - 3 * HOUR),
        ..ReadingFilter::default()
    };
    assert_eq!(picked(window).await, [every[2], every[3]]);
    // hostile bounds: a time past the range of i64 milliseconds is the end of time, never a time before 1970
    for (since, until, n) in [
        (Some(u64::MAX), None, 0),
        (Some(FAR_MS + 1), None, 0),
        (None, Some(u64::MAX), every.len()),
        (None, Some(FAR_MS), every.len()),
    ] {
        let filter = ReadingFilter {
            since: since.map(Time::At),
            until: until.map(Time::At),
            ..ReadingFilter::default()
        };
        let got = picked(filter).await;
        assert_eq!(got.len(), n, "since {since:?} until {until:?}");
    }
    for limit in 1..=4 {
        let (mut walked, mut after) = (Vec::new(), None);
        loop {
            let p = page(ReadingFilter::default(), limit, after).await;
            walked.extend(of(&p));
            after = p.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(walked, of(&full), "{limit} a page");
    }

    let doc = lookup::relay(&store, &s, &discovered(), NOW).await.unwrap();
    let live = doc.live.unwrap();
    assert_eq!(
        (live.socket.as_str(), live.since_ms),
        ("connected", Some(NOW - 2 * HOUR))
    );
    let c = &doc.received;
    assert_eq!(
        (c.last_24h, c.total, c.rejected, c.unserved),
        (35, 65, 2, 4)
    );
    // a relay whose socket is not connected is not heard, whatever its last reading was
    let t = lookup::relay(&store, &url("wss://t.example"), &discovered(), NOW)
        .await
        .unwrap();
    let live = t.live.unwrap();
    assert_eq!((live.socket.as_str(), live.since_ms), ("probe", None));
}

// Property: `pace` is the interval of the census `open` + `read` check of docs/spec/census.md#host-part: 30 min for an
// answering relay, or the interval of its host (40 active relays: 7.5 h beside a collect, 90 min without; `stretched`),
// with the part of the census; 2 h while a `live` row is in each round since the last check, and 30 min again after a
// round with none; for a `down` relay the larger of 900 and `core::retry::failure` of its run of failed connections of
// both writers since its last answer, or the interval of its host; `null` for a relay outside `[collect] relays`.
// On a host of the user (docs/spec/collect.md#own-hosts) the interval is that of a relay alone, whatever their number.
// `alerts`: `SeenOnNoOtherHigh` above a share of 25%, `ListedRelayDown` for a listed relay with no answer for 5 min
// since a failed round. Source of truth: docs/spec/api.md#res-relay (`pace`, `alerts`), docs/spec/flow.md#alerts, the rows below.
#[tokio::test]
async fn relay_pace_and_alerts() {
    let db = fixture::database().await;
    let mut relays = vec![
        R::active(1, "wss://big.example", 1, "up"),
        R::active(2, "wss://down.example", 2, "down"),
        R::active(3, "wss://new-down.example", 3, "down"),
        R::active(4, "wss://out.example", 4, "up"),
        R::active(50, "wss://live.example", 5, "up"),
        R::active(51, "wss://cut.example", 6, "up"),
    ];
    // 39 more active relays on the host of 1, the last one `down`
    relays.extend((5..43).map(|n| R::active(n, &format!("wss://big.example/p{n}"), 1, "up")));
    relays.push(R::active(43, "wss://big.example/p43", 1, "down"));
    registry(&db, &relays).await;
    status(
        &db,
        1,
        &Status {
            socket: "connected",
            at: NOW - 3 * HOUR,
            seen_on_no_other: Some(0.31),
            ..Status::default()
        },
    )
    .await;
    for (ago, outcome) in [
        (2 * DAY, "failed"),
        (DAY, "answered"),
        (40 * MIN, "failed"),
        (20 * MIN, "unknown"),
        (10 * MIN, "failed"),
    ] {
        round_log(&db, 1, NOW - ago, "up", outcome).await;
    }
    // 2: answered 4 h ago, then failed connections of both writers from 2 h 30 to 1 h ago
    let mut rows = answered(2, 2, NOW - 4 * HOUR).to_vec();
    for at in [NOW - 150 * MIN, NOW - 2 * HOUR] {
        rows.push(Chk::census("open", 2, 2, at, "fail").reason("timeout"));
        rows.push(Chk::census("read", 2, 2, at, "skip").reason("dependency"));
    }
    rows.push(Chk::collect("open", 2, 2, NOW - HOUR, "fail").reason("port-closed"));
    // 50 and 51: checked 70 min ago; the socket of 51 delivered nothing in the last round
    let slice = 5 * MIN;
    let now = NOW.div_euclid(slice) * slice;
    rounds(&db, now - 3 * HOUR, now, &[]).await;
    for (relay, host, last) in [(50, 5, 1), (51, 6, 2)] {
        rows.extend(answered(relay, host, now - 70 * MIN));
        for k in last..=36 {
            let from = now - k * slice;
            rows.push(Chk::live(relay, host, from, from + 4 * MIN));
        }
    }
    world::checks(&db, &rows).await;
    let store = reader(&db).await;
    let listed = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::List(
            [
                url("wss://big.example"),
                url("wss://down.example"),
                url("wss://new-down.example"),
            ]
            .into_iter()
            .chain((0..10).map(|n| url(&format!("wss://quiet{n}.example"))))
            .collect(),
        ),
    };
    let doc = |u: &'static str, collect: Collect| {
        let store = &store;
        async move { lookup::relay(store, &url(u), &collect, NOW).await.unwrap() }
    };
    let pace = |d: &bigbrotr_core::doc::RelayDoc| {
        d.pace.as_ref().map(|p| {
            (
                p.base_interval_s,
                p.interval_s,
                p.stretched,
                p.host_active_relays,
                p.host.clone(),
            )
        })
    };
    let big = doc("wss://big.example", listed.clone()).await;
    assert_eq!(
        pace(&big),
        Some((1_800, 27_000, true, 40, "big.example".to_owned()))
    );
    assert_eq!(big.pace.as_ref().map(|p| p.host_ceiling_per_h), Some(10));
    let own = Collect {
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: OwnHosts::new(["big.example".to_owned()]),
        ..listed.clone()
    };
    let big_own = doc("wss://big.example", own).await;
    assert_eq!(
        pace(&big_own),
        Some((1_800, 1_800, false, 40, "big.example".to_owned()))
    );
    let held = doc("wss://big.example/p43", discovered()).await;
    assert_eq!(pace(&held).map(|p| (p.0, p.1)), Some((900, 27_000)));
    let live = doc("wss://live.example", discovered()).await;
    assert_eq!(
        pace(&live).map(|p| (p.0, p.1, p.2)),
        Some((7_200, 7_200, false))
    );
    let cut = doc("wss://cut.example", discovered()).await;
    assert_eq!(pace(&cut).map(|p| p.0), Some(1_800));
    let alerts: Vec<(&str, Option<i64>, &str)> = big
        .alerts
        .iter()
        .map(|a| (a.name.as_str(), a.since_ms, a.value.as_str()))
        .collect();
    assert_eq!(
        alerts,
        [
            ("SeenOnNoOtherHigh", None, "seen on no other 31.0%"),
            ("ListedRelayDown", Some(NOW - 40 * MIN + 5 * MIN), "failing")
        ]
    );
    // three failures over 1 h 30: the hourly step of the ladder
    let down = doc("wss://down.example", listed.clone()).await;
    assert_eq!(
        pace(&down),
        Some((3_600, 3_600, false, 1, "down.example".to_owned()))
    );
    assert!(down.alerts.is_empty(), "no log row: no start of the run");
    // no failed connection: the floor of 900
    let fresh = doc("wss://new-down.example", listed.clone()).await;
    assert_eq!(pace(&fresh).map(|p| p.0), Some(900));
    // outside the list: no census check, no pace; with "discovered" and collect off the census still measures it
    assert_eq!(pace(&doc("wss://out.example", listed.clone()).await), None);
    let off = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let out = doc("wss://out.example", off.clone()).await;
    assert_eq!(pace(&out).map(|p| p.1), Some(1_800));
    assert!(out.alerts.is_empty() && out.live.is_none());
    // not listed: no ListedRelayDown
    let read = doc("wss://big.example", discovered()).await;
    let names: Vec<&str> = read.alerts.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["SeenOnNoOtherHigh"]);
    // collect does not run: its last share says nothing of now
    let big = doc("wss://big.example", off).await;
    assert_eq!(pace(&big).map(|p| p.1), Some(5_400));
    assert_eq!(big.pace.as_ref().map(|p| p.host_ceiling_per_h), Some(50));
    assert!(big.alerts.is_empty(), "{:?}", big.alerts);
}

// Property: the links of the documents follow the relay path of docs/spec/api.md#relay-path: the canonical URL
// after `scheme://` with `%` written `%25`, then the brackets of an IPv6 host `%5B` and `%5D`, then a path segment
// that is exactly `-` written `%2D`. Hostile input: the six relays of the spec's test, whose paths look like
// sub-resources or like substitutions. Source of truth: the table of docs/spec/api.md#relay-path.
#[tokio::test]
async fn relay_links_follow_the_relay_path() {
    let db = fixture::database().await;
    let cases = [
        ("wss://example.com", "/v1/relays/wss/example.com"),
        (
            "wss://example.com/checks",
            "/v1/relays/wss/example.com/checks",
        ),
        (
            "wss://example.com/-/checks",
            "/v1/relays/wss/example.com/%2D/checks",
        ),
        ("wss://example.com/%2D", "/v1/relays/wss/example.com/%252D"),
        ("wss://example.com/%5B", "/v1/relays/wss/example.com/%255B"),
        (
            "ws://[2606:4700:4700::1111]:7777/nostr",
            "/v1/relays/ws/%5B2606:4700:4700::1111%5D:7777/nostr",
        ),
    ];
    let relays: Vec<R> = (1..)
        .zip(&cases)
        .map(|(n, (u, _))| R::active(n, url(u).as_str(), if n == 6 { 2 } else { 1 }, "up"))
        .collect();
    registry(&db, &relays).await;
    let store = reader(&db).await;
    let page = lookup::relays(
        &store,
        &discovered(),
        &RelayFilter::default(),
        100,
        None,
        NOW,
    )
    .await
    .unwrap();
    for (u, path) in cases {
        let item = page
            .items
            .iter()
            .find(|i| i.url == url(u).as_str())
            .unwrap();
        assert_eq!(item.links.as_ref().unwrap().self_, path, "{u}");
        let doc = lookup::relay(&store, &url(u), &discovered(), NOW)
            .await
            .unwrap();
        assert_eq!(
            [doc.links.checks, doc.links.nip11, doc.links.readings],
            ["checks", "nip11", "readings"].map(|s| format!("{path}/-/{s}"))
        );
    }
}

// Property (#2749): a relay whose network is not in `[collect] networks` is not collected, has no health, whatever an old
// round said, and has the one word `network_off`, in the list, in the counts and in its document; with the network on it
// is a relay as any other. A dormant relay that an import brought has `imported` until a failed round, and one that the
// census took down has none. Source of truth: docs/spec/api.md#res-relays, the rows below.
#[tokio::test]
async fn relays_that_nothing_asks() {
    let db = fixture::database().await;
    let onion = format!("ws://{}.onion", "a".repeat(56));
    let relays = [
        R::active(1, "wss://up.example", 1, "up"),
        R::active(2, &onion, 2, "up"),
        R::active(3, "wss://brought.example", 3, "unknown").state("dormant"),
        R::active(4, "wss://failed.example", 4, "unknown").state("dormant"),
        R::active(5, "wss://asleep.example", 5, "unknown").state("dormant"),
    ];
    registry(&db, &relays).await;
    for (relay, reason) in [(3, "import:1"), (4, "import:1"), (5, "down-7d")] {
        let sql = format!(
            "INSERT INTO relay_state_log (relay_url_id, at, to_state, reason) VALUES ({relay}, to_timestamp({}), 'dormant', '{reason}')",
            (NOW - 9 * DAY) / 1000
        );
        pg(&db, &sql).await;
    }
    for relay in [4, 5] {
        round_log(&db, relay, NOW - DAY, "down", "failed").await;
    }
    let store = reader(&db).await;
    let (on, off) = (
        discovered(),
        Collect {
            networks: vec![bigbrotr_core::url::Network::Clearnet],
            ..discovered()
        },
    );
    let every = RelayFilter {
        scope: Some(RelayScope::Known),
        ..RelayFilter::default()
    };
    let live = RelayFilter::default();
    for (collect, of_onion) in [
        (&on, (true, Some(Health::Up), None)),
        (&off, (false, None, Some(NotAsked::NetworkOff))),
    ] {
        let list = lookup::relays(&store, collect, &every, 100, None, NOW).await;
        let list = list.unwrap();
        assert_eq!(list.counts.collected, 1 + u64::from(of_onion.0));
        let want = [
            (&*relays[0].url, (true, Some(Health::Up), None)),
            (&*onion, of_onion),
            (
                "wss://brought.example",
                (false, None, Some(NotAsked::Imported)),
            ),
            ("wss://failed.example", (false, None, None)),
            ("wss://asleep.example", (false, None, None)),
        ];
        for (relay, want) in want {
            let item = list.items.iter().find(|i| i.url == relay).unwrap();
            let doc = lookup::relay(&store, &url(relay), collect, NOW)
                .await
                .unwrap();
            assert_eq!(
                (item.collected, item.not_asked),
                (want.0, want.2),
                "{relay}"
            );
            assert_eq!((doc.collected, doc.not_asked), (want.0, want.2), "{relay}");
            assert_eq!(item.health, doc.health, "{relay}");
            // a check that never comes has no interval
            assert_eq!(
                doc.pace.is_none(),
                want.2 == Some(NotAsked::NetworkOff),
                "{relay}"
            );
            if want.1.is_some() || want.2 == Some(NotAsked::NetworkOff) {
                assert_eq!(item.health, want.1, "{relay}");
            }
        }
        let up = lookup::relay_counts(&store, collect, &live, RelaysBy::Health, NOW);
        assert_eq!(up.await.unwrap().total, 1 + u64::from(of_onion.0));
    }
}

// Property: `failing` counts the checks of an `up` relay from its first failed one of the last 24 h, the same in the list
// and in the document of the relay: an answered and a failed check count, a refused, a skipped and an `unknown` one do
// not; it is null with no failed check in 24 h, and for a relay that is not `up`. `down_since_ms` is the first failed
// round after the last answered one, whatever the health of the rounds between, of a `down` and of a `dormant` relay, and
// null for an `up` one; a `relay unblock` ends what was before it, so it is null until the next failed round. Source of
// truth: docs/spec/census.md#failing, docs/spec/api.md#res-relays (`down_since_ms`), the rows below.
#[tokio::test]
async fn failed_checks_and_silence() {
    let db = fixture::database().await;
    let up = |id, name: &str| R::active(id, &format!("wss://{name}.example"), id, "up");
    let relays = [
        up(1, "some"),
        up(2, "none"),
        up(3, "old"),
        R::active(4, "wss://down.example", 4, "down"),
        R::active(5, "wss://asleep.example", 5, "unknown").state("dormant"),
    ];
    registry(&db, &relays).await;
    rounds(&db, NOW - 2 * DAY, NOW, &[]).await;
    let failed = |relay: u32, at: i64| {
        [
            Chk::census("open", relay, relay, at, "fail").reason("timeout"),
            Chk::census("read", relay, relay, at, "skip").reason("dependency"),
        ]
    };
    let mut rows = Vec::new();
    for relay in 1..=4 {
        rows.extend(answered(relay, relay, NOW - 20 * HOUR));
        rows.extend(answered(relay, relay, NOW - 2 * HOUR));
    }
    rows.extend(failed(1, NOW - 9 * HOUR));
    rows.extend(refused_round(1, 1, NOW - 8 * HOUR, 429));
    rows.push(Chk::census("open", 1, 1, NOW - 7 * HOUR, "unknown").reason("monitor"));
    // The connection opened, and no answer came to the `REQ`.
    rows.push(Chk::census("open", 1, 1, NOW - 6 * HOUR, "ok").ms(100));
    rows.push(Chk::census("read", 1, 1, NOW - 6 * HOUR, "fail").reason("timeout"));
    rows.extend(answered(1, 1, NOW - 20 * MIN));
    rows.extend(answered(2, 2, NOW - 20 * MIN));
    rows.extend(failed(3, NOW - DAY - MIN));
    rows.extend(answered(3, 3, NOW - 20 * MIN));
    for ago in [90, 60, 30] {
        rows.extend(failed(4, NOW - ago * MIN));
    }
    world::checks(&db, &rows).await;
    for (relay, ago, health, outcome) in [
        (1, 9 * HOUR, "up", "failed"),
        (1, 8 * HOUR, "up", "answered"),
        (4, 9 * HOUR, "down", "failed"),
        (4, 2 * HOUR, "up", "answered"),
        (4, 90 * MIN, "up", "failed"),
        (4, 60 * MIN, "up", "unknown"),
        (4, 30 * MIN, "down", "failed"),
        (5, 9 * HOUR, "up", "answered"),
        (5, 7 * HOUR, "down", "failed"),
        (5, 5 * HOUR, "down", "failed"),
    ] {
        round_log(&db, relay, NOW - ago, health, outcome).await;
    }
    let store = reader(&db).await;
    let every = RelayFilter {
        scope: Some(RelayScope::Known),
        ..RelayFilter::default()
    };
    let list = lookup::relays(&store, &discovered(), &every, 100, None, NOW)
        .await
        .unwrap();
    let some = Failing {
        failed: 2,
        checks: 4,
        since_ms: NOW - 9 * HOUR,
    };
    for (r, failing, down_since_ms) in [
        (&relays[0], Some(some), None),
        (&relays[1], None, None),
        (&relays[2], None, None),
        (&relays[3], None, Some(NOW - 90 * MIN)),
        (&relays[4], None, Some(NOW - 7 * HOUR)),
    ] {
        let item = list.items.iter().find(|i| i.url == r.url).unwrap();
        assert_eq!((item.failing, item.down_since_ms), (failing, down_since_ms));
        let doc = lookup::relay(&store, &url(&r.url), &discovered(), NOW)
            .await
            .unwrap();
        assert_eq!((doc.failing, doc.down_since_ms), (failing, down_since_ms));
    }

    // A user takes relay 5 back 3 h before now, and a check of it fails 1 h later.
    let silent = async || {
        let doc = lookup::relay(&store, &url(&relays[4].url), &discovered(), NOW).await;
        doc.unwrap().down_since_ms
    };
    let sql = format!(
        "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, reason) \
         VALUES (5, to_timestamp({}), 'excluded', 'dormant', 'unknown', 'relay-unblock')",
        (NOW - 3 * HOUR) / 1_000
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    assert_eq!(silent().await, None);
    round_log(&db, 5, NOW - 2 * HOUR, "unknown", "failed").await;
    assert_eq!(silent().await, Some(NOW - 2 * HOUR));
}

// Property: `seen_up_by` of a `down` relay counts the keys other than those of this installation whose event of kind
// 30166 with the URL of the relay in its `d` tag, with or without the `/` of an empty path, is of the last 24 h, each
// key once; an older event, one of a clock that is far ahead, another kind, another tag and another relay do not count;
// with none it is 0, and null for a relay that is not `down`. Source of truth: docs/spec/census.md#seen-by, the rows below.
#[tokio::test]
async fn monitors_that_see_it_up() {
    let db = fixture::database().await;
    let down = |id, name: &str| R::active(id, &format!("wss://{name}.example"), id, "down");
    let relays = [
        down(1, "seen"),
        down(2, "unseen"),
        R::active(3, "wss://up.example", 3, "up"),
    ];
    registry(&db, &relays).await;
    rounds(&db, NOW - DAY, NOW, &[]).await;
    let mut rows = Vec::new();
    for relay in 1..=3 {
        rows.extend(answered(relay, relay, NOW - 20 * MIN));
    }
    world::checks(&db, &rows).await;
    let store = reader(&db).await;
    let count = async |name: &str| {
        let u = url(&format!("wss://{name}.example"));
        let doc = lookup::relay(&store, &u, &discovered(), NOW).await.unwrap();
        doc.seen_up_by
    };
    assert_eq!(count("seen").await, Some(0));

    let now_s = NOW / 1_000;
    let day_s = DAY / 1_000;
    let (seen, up) = ("wss://seen.example", "wss://up.example");
    let tags: Vec<String> = [
        ("d", seen, now_s - 60, 30_166, "aaaa"),
        ("d", seen, now_s - 3_700, 30_166, "aaaa"),
        ("d", "wss://seen.example/", now_s - day_s, 30_166, "bbbb"),
        ("d", seen, now_s + 900, 30_166, "cccc"),
        ("d", seen, now_s - 60, 30_166, "OWN1"),
        ("d", seen, now_s - day_s - 1, 30_166, "dddd"),
        ("d", seen, now_s + 901, 30_166, "eeee"),
        ("d", seen, now_s - 60, 30_078, "ffff"),
        ("r", seen, now_s - 60, 30_166, "gggg"),
        ("d", "wss://seen.example/path", now_s - 60, 30_166, "hhhh"),
        ("d", up, now_s - 60, 30_166, "aaaa"),
    ]
    .iter()
    .map(|(tag, value, at, kind, key)| {
        format!("('{tag}', '{value}', {at}, {kind}, '{key}', 'id04')")
    })
    .collect();
    ch(
        &db,
        &format!(
            "INSERT INTO tags (name, value, created_at, kind, pk4, id4) VALUES {}",
            tags.join(", ")
        ),
    )
    .await;
    pg(
        &db,
        "INSERT INTO own_events (publication, pubkey, addr, id, kind, created_at, event) \
         VALUES ('nip66', convert_to('OWN1' || repeat('x', 28), 'UTF8'), '30166:wss://seen.example/', '\\x01', 30166, 1, \
           '\\x7b7d')",
    )
    .await;
    assert_eq!(count("seen").await, Some(3));
    assert_eq!(count("unseen").await, Some(0));
    assert_eq!(count("up").await, None);
}
