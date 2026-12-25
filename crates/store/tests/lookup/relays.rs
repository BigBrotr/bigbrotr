//! `lookup::relay`, `lookup::relays`, `lookup::checks` and `lookup::sessions` as the user `reader`
//! (docs/spec/api.md#res-relays, docs/spec/api.md#res-relay): the registry from PostgreSQL, the census evidence of
//! `checks` judged by `core::relay_state`, the sessions of collect. Each expected value is stated from the rows that
//! the test writes (`world`) and the rule of the spec, or read by the test's own SQL, never from a lookup.

use std::collections::BTreeMap;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{
    CheckStatus, CheckType, Health, Missing, MissingWord, Network, RelayDoc, RelayItem, RelayState,
    RelaysDoc,
};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::relay_state::{CheckReason, Failing, Words};
use bigbrotr_core::session::Status as SessionStatus;
use bigbrotr_core::time::Time;
use bigbrotr_core::{Access, Method};
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{
    self, CheckFilter, Collect, LookupError, RelayFilter, Relays, Requires, Scope, SessionFilter,
    Sort,
};
use bigbrotr_store::pg::rows::candidate::Status as CandidateStatus;
use bigbrotr_store::pg::rows::relay_status::Socket;
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

use crate::fixture::{self, instant};
use crate::world::{
    self, Chk, DAY, HOUR, MIN, NOW, R, Ses, Status, candidates, ch, discovered, log, pg, registry,
    role, round_log, rounds, status, url,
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
                "INSERT INTO relay_status (relay, at, socket, attempts, day, conns_day, requests_day, served_today, \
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
            R::active(7, "wss://c.example", 4, "up").state("blocked"),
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
    let alias = lookup::relay(&store, &url("ws://a.example"), &collect, NOW)
        .await
        .unwrap();
    assert_eq!(
        (
            alias.state,
            alias.alias_of.as_deref(),
            alias.twin.as_deref()
        ),
        (
            RelayState::Alias,
            Some("wss://a.example"),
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
        [
            (want[0].addresses, want[0].cdn),
            (want[1].addresses, want[1].cdn)
        ]
    );
    // by hand: .1 and the CDN address .2 collected; .3 too in the known set
    assert_eq!(
        [
            (c.addresses.collected, c.addresses.collected_cdn),
            (c.addresses.known, c.addresses.known_cdn)
        ],
        [(1, 1), (2, 1)]
    );
    assert_eq!(list.matching, 4);
    // collect off: no relay is collected, so no relay is counted paused or refusing either
    let off = Collect {
        runs: false,
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let list = lookup::relays(&store, &off, &RelayFilter::default(), 100, None, NOW)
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
    assert_eq!(list.counts.addresses.collected, 0);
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
            R::active(3, "wss://c.example", 3, "up").state("blocked"),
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
        scope: Scope::Known,
        sort: Sort::LastCheckMs,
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
    assert_eq!((addresses.known, addresses.known_cdn), (1, 1));
    assert_eq!((addresses.collected, addresses.collected_cdn), (0, 1));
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
            Some(Words::Paused),
            Some(Words::Refuses),
            Some(Words::BotProtection)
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
    // a refusal never changes health; 403 with cf-mitigated for 7 days is checked once a day, 429 every 30 min
    assert_eq!(
        (cf.health, cf.state),
        (Some(Health::Up), RelayState::Active)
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
            scope: Scope::Known,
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
// counts the limited rounds of 24 h with the answer of the last. Source of truth: docs/spec/api.md#res-relay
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

/// A census check at `at` of a round stored `unknown`: the failed `open` stored `unknown`, the `read` that it skips.
fn unknown_round(relay: u32, host: u32, at: i64) -> [Chk; 2] {
    [
        Chk::census("open", relay, host, at, "unknown").reason("monitor"),
        Chk::census("read", relay, host, at, "skip").reason("dependency"),
    ]
}

/// A census check at `at` that the pause of the host skipped.
fn paused_round(relay: u32, host: u32, at: i64) -> [Chk; 2] {
    [
        Chk::census("open", relay, host, at, "skip").reason("monitor"),
        Chk::census("read", relay, host, at, "skip").reason("dependency"),
    ]
}

/// A failed connection of collect at `at`.
fn collect_failed(relay: u32, host: u32, at: i64) -> Chk {
    Chk::collect("open", relay, host, at, "fail").reason("timeout")
}

/// An `active` relay with a word of the census, and the word that the surfaces show for it at `NOW`.
struct Shown {
    what: &'static str,
    host: Option<u32>,
    health: &'static str,
    status: Status,
    rows: fn(u32, u32) -> Vec<Chk>,
    want: Health,
}

/// A case on a host of its own, with no status row of collect.
fn shown(
    what: &'static str,
    health: &'static str,
    rows: fn(u32, u32) -> Vec<Chk>,
    want: Health,
) -> Shown {
    Shown {
        what,
        host: None,
        health,
        status: Status::default(),
        rows,
        want,
    }
}

impl Shown {
    fn on(mut self, host: u32) -> Shown {
        self.host = Some(host);
        self
    }

    fn socket(mut self, socket: &'static str) -> Shown {
        self.status.socket = socket;
        self
    }

    /// The end of the pause of the host (`refused_until`).
    fn pause_end(mut self, at: i64) -> Shown {
        self.status.socket = "refused";
        self.status.refused_until = Some(at);
        self
    }
}

/// 3 times the interval of an answering relay on a host of at most 3 `active` relays, of a `down` relay and of a
/// relay in a pause: 30 min, 6 h and 24 h.
const FRESH: i64 = 90 * MIN;
const FRESH_DOWN: i64 = 18 * HOUR;
const FRESH_PAUSED: i64 = 72 * HOUR;
/// The slices stored `unknown`, and the time with no `rounds` row: the census stopped at its start and began again 2
/// min before its end, in the middle of a slice.
const UNKNOWN: [i64; 2] = [NOW - 2 * HOUR, NOW - 16 * HOUR];
const GAP: (i64, i64) = (NOW - 4 * HOUR, NOW - 3 * HOUR - 2 * MIN);

/// Every slice of 5 days as a round stored `ok`, but `UNKNOWN` and `GAP`.
async fn rounds_with_a_gap(db: &TempDb) {
    rounds(db, NOW - 5 * DAY, GAP.0, &UNKNOWN).await;
    rounds(db, NOW - 3 * HOUR, NOW, &UNKNOWN).await;
    world::ch(
        db,
        &format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects) \
             VALUES (1, 1, fromUnixTimestamp64Milli(toInt64({})), fromUnixTimestamp64Milli(toInt64({})), 'ok', 'ok', 1)",
            GAP.1,
            NOW - 3 * HOUR
        ),
    )
    .await;
}

/// The evidence of a relay and its age: exactly 3 intervals keep the word, 1 ms more does not.
fn evidence_cases() -> Vec<Shown> {
    use Health::{Down, Unknown, Up};
    vec![
        shown(
            "up at 3 x 30 min",
            "up",
            |r, h| answered(r, h, NOW - FRESH).into(),
            Up,
        ),
        shown(
            "up 1 ms later",
            "up",
            |r, h| answered(r, h, NOW - FRESH - 1).into(),
            Unknown,
        ),
        shown(
            "up by a failed check",
            "up",
            |r, h| vec![Chk::census("open", r, h, NOW - FRESH, "fail").reason("timeout")],
            Up,
        ),
        shown("no check", "up", |_, _| Vec::new(), Unknown),
        shown(
            "down at 3 x 6 h",
            "down",
            |r, h| answered(r, h, NOW - FRESH_DOWN).into(),
            Down,
        ),
        shown(
            "down 1 ms later",
            "down",
            |r, h| answered(r, h, NOW - FRESH_DOWN - 1).into(),
            Unknown,
        ),
        shown(
            "40 on the host, 3 x 7.5 h",
            "up",
            |r, h| answered(r, h, NOW - 1_350 * MIN).into(),
            Up,
        )
        .on(40),
        shown(
            "40 on the host, 1 ms later",
            "up",
            |r, h| answered(r, h, NOW - 1_350 * MIN - 1).into(),
            Unknown,
        )
        .on(40),
        // Above the 6 h of a `down` relay.
        shown(
            "down, 100 on the host, 3 x 19 h",
            "down",
            |r, h| answered(r, h, NOW - 57 * HOUR).into(),
            Down,
        )
        .on(100),
        shown(
            "down, 100 on the host, 1 ms later",
            "down",
            |r, h| answered(r, h, NOW - 57 * HOUR - 1).into(),
            Unknown,
        )
        .on(100),
        shown(
            "a round stored unknown renews nothing",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - FRESH - 1),
                    unknown_round(r, h, NOW - 10 * MIN),
                ]
                .concat()
            },
            Unknown,
        ),
        // collect on an answering relay: its connections are no evidence, the messages of its socket are
        shown(
            "up, connections of collect",
            "up",
            |r, h| {
                let mut rows = answered(r, h, NOW - FRESH - 1).to_vec();
                rows.push(Chk::collect("open", r, h, NOW - 6 * MIN, "ok"));
                rows.push(Chk::collect("read", r, h, NOW - 6 * MIN, "ok"));
                rows
            },
            Unknown,
        )
        .socket("connected"),
        shown(
            "up, live from its last message",
            "up",
            |r, h| vec![Chk::live(r, h, NOW - FRESH - 4 * MIN, NOW - FRESH)],
            Up,
        )
        .socket("connected"),
        shown(
            "up, live 1 ms later",
            "up",
            |r, h| vec![Chk::live(r, h, NOW - FRESH - 4 * MIN, NOW - FRESH - 1)],
            Unknown,
        )
        .socket("connected"),
        shown(
            "down, live from its last message",
            "down",
            |r, h| {
                vec![Chk::live(
                    r,
                    h,
                    NOW - FRESH_DOWN - 4 * MIN,
                    NOW - FRESH_DOWN,
                )]
            },
            Down,
        )
        .socket("connected"),
        shown(
            "live in a round stored unknown",
            "up",
            |r, h| {
                let mut rows = answered(r, h, NOW - 1_351 * MIN).to_vec();
                rows.push(Chk::live(r, h, UNKNOWN[0] - MIN, UNKNOWN[0]));
                rows
            },
            Unknown,
        )
        .on(40),
        // collect on a `down` relay, whatever its socket
        shown(
            "down, a failed open, socket probe",
            "down",
            |r, h| {
                let mut rows = answered(r, h, NOW - 19 * HOUR).to_vec();
                rows.push(collect_failed(r, h, NOW - HOUR));
                rows
            },
            Down,
        )
        .socket("probe"),
        shown(
            "down, a failed open, socket backoff",
            "down",
            |r, h| vec![collect_failed(r, h, NOW - FRESH_DOWN)],
            Down,
        )
        .socket("backoff"),
        shown(
            "down, a failed open 1 ms later",
            "down",
            |r, h| vec![collect_failed(r, h, NOW - FRESH_DOWN - 1)],
            Unknown,
        )
        .socket("backoff"),
        shown(
            "down, a read",
            "down",
            |r, h| vec![Chk::collect("read", r, h, NOW - HOUR, "ok")],
            Down,
        )
        .socket("connected"),
        shown(
            "down, a failed read",
            "down",
            |r, h| vec![Chk::collect("read", r, h, NOW - HOUR, "fail").reason("auth-required")],
            Down,
        )
        .socket("backoff"),
        shown(
            "down, an open with no read",
            "down",
            |r, h| {
                let mut rows = answered(r, h, NOW - 19 * HOUR).to_vec();
                rows.push(Chk::collect("open", r, h, NOW - HOUR, "ok"));
                rows
            },
            Unknown,
        )
        .socket("backoff"),
        shown(
            "down, a round stored unknown",
            "down",
            |r, h| {
                let mut rows = answered(r, h, NOW - 19 * HOUR).to_vec();
                // its first and its last millisecond
                rows.push(collect_failed(r, h, UNKNOWN[0]));
                rows.push(collect_failed(r, h, UNKNOWN[0] + world::SLICE - 1));
                rows
            },
            Unknown,
        )
        .socket("backoff"),
        shown(
            "down, the round after it",
            "down",
            |r, h| vec![collect_failed(r, h, UNKNOWN[0] + world::SLICE)],
            Down,
        )
        .socket("backoff"),
        shown(
            "down, no round",
            "down",
            |r, h| {
                let mut rows = answered(r, h, NOW - 19 * HOUR).to_vec();
                rows.push(collect_failed(r, h, GAP.0));
                rows.push(collect_failed(r, h, GAP.1 - 1));
                rows
            },
            Unknown,
        )
        .socket("backoff"),
        shown(
            "down, the first round after a stop",
            "down",
            |r, h| vec![collect_failed(r, h, GAP.1)],
            Down,
        )
        .socket("backoff"),
    ]
}

/// The 24 h class: the pause of the host, or its `skip` rows, are newer than the evidence and than the last contact.
fn pause_cases() -> Vec<Shown> {
    use Health::{Down, Unknown, Up};
    vec![
        shown(
            "a sibling of a host paused by a 429",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - 130 * MIN),
                    paused_round(r, h, NOW - 100 * MIN),
                    paused_round(r, h, NOW - 70 * MIN),
                ]
                .concat()
            },
            Up,
        )
        .pause_end(NOW + 5 * MIN),
        shown(
            "its own refused round was limited",
            "up",
            |r, h| {
                let at = NOW - 130 * MIN;
                let mut rows = refused_round(r, h, at, 429).to_vec();
                rows.push(Chk::live(r, h, at - MIN, at + MIN));
                rows
            },
            Up,
        )
        .pause_end(NOW + 2 * HOUR),
        shown(
            "a sibling under the 403 rule, live in each round",
            "up",
            |r, h| {
                let mut rows = answered(r, h, NOW - 4 * DAY).to_vec();
                let mut at = NOW - 4 * DAY;
                while at < NOW {
                    let stored_ok =
                        !UNKNOWN.contains(&at) && !(GAP.0..NOW - 3 * HOUR).contains(&at);
                    if stored_ok {
                        rows.push(Chk::live(r, h, at + 1_000, at + 200_000));
                    }
                    at += world::SLICE;
                }
                rows
            },
            Up,
        )
        .pause_end(NOW + 20 * HOUR),
        shown(
            "a sibling under the 403 rule, no socket, 3 x 24 h",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - FRESH_PAUSED),
                    paused_round(r, h, NOW - HOUR),
                ]
                .concat()
            },
            Up,
        )
        .pause_end(NOW + 20 * HOUR),
        shown(
            "a sibling under the 403 rule, no socket, 1 ms later",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - FRESH_PAUSED - 1),
                    paused_round(r, h, NOW - HOUR),
                ]
                .concat()
            },
            Unknown,
        )
        .pause_end(NOW + 20 * HOUR),
        shown(
            "the 403 rule ended: the skip row keeps the class",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - 2 * DAY),
                    paused_round(r, h, NOW - HOUR),
                ]
                .concat()
            },
            Up,
        ),
        shown(
            "down, the pause end alone",
            "down",
            |r, h| answered(r, h, NOW - FRESH_DOWN - 1).into(),
            Down,
        )
        .pause_end(NOW - 17 * HOUR - 1)
        .socket("backoff"),
        shown(
            "up, a connection of collect after the pause",
            "up",
            |r, h| {
                let mut rows = answered(r, h, NOW - 4 * HOUR).to_vec();
                rows.push(Chk::collect("open", r, h, NOW - HOUR, "ok"));
                rows.push(Chk::collect("read", r, h, NOW - HOUR, "ok"));
                rows
            },
            Up,
        )
        .pause_end(NOW - 90 * MIN),
        // no class: the host interval, or the 6 h of a `down` relay
        shown(
            "evidence after the pause end",
            "up",
            |r, h| answered(r, h, NOW - FRESH - 1).into(),
            Unknown,
        )
        .pause_end(NOW - 2 * HOUR),
        shown(
            "evidence at the pause end",
            "up",
            |r, h| answered(r, h, NOW - FRESH - 1).into(),
            Unknown,
        )
        .pause_end(NOW - FRESH - 1),
        shown(
            "evidence after the skip row",
            "up",
            |r, h| {
                [
                    paused_round(r, h, NOW - 3 * HOUR),
                    answered(r, h, NOW - FRESH - 1),
                ]
                .concat()
            },
            Unknown,
        ),
        shown(
            "an unknown round after the evidence, no pause",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - FRESH - 1),
                    unknown_round(r, h, NOW - HOUR),
                ]
                .concat()
            },
            Unknown,
        ),
        shown(
            "an unknown round after the pause",
            "up",
            |r, h| {
                [
                    answered(r, h, NOW - FRESH - 1),
                    paused_round(r, h, NOW - 80 * MIN),
                    unknown_round(r, h, NOW - 30 * MIN),
                ]
                .concat()
            },
            Unknown,
        )
        .pause_end(NOW - HOUR),
        shown(
            "a skip of another reason",
            "up",
            |r, h| {
                let mut rows = answered(r, h, NOW - FRESH - 1).to_vec();
                rows.push(
                    Chk::census("open", r, h, NOW - 10 * MIN, "skip").reason("not-applicable"),
                );
                rows
            },
            Unknown,
        ),
        shown(
            "down, live after the skip row",
            "down",
            |r, h| {
                let live = NOW - FRESH_DOWN - 1;
                let mut rows = [
                    answered(r, h, NOW - 30 * HOUR),
                    paused_round(r, h, NOW - 20 * HOUR),
                ]
                .concat();
                rows.push(Chk::live(r, h, live - MIN, live));
                rows
            },
            Unknown,
        )
        .socket("connected"),
        shown(
            "down, an outage after the pause",
            "down",
            |r, h| {
                vec![
                    collect_failed(r, h, NOW - FRESH_DOWN - 1),
                    collect_failed(r, h, UNKNOWN[1] + MIN),
                ]
            },
            Unknown,
        )
        .pause_end(NOW - 17 * HOUR)
        .socket("backoff"),
    ]
}

// Property: while the census runs, the list and the relay show the census word of an `active` relay up to 3 times its
// longest interval after its newest evidence, and `unknown` 1 ms later or with no evidence. Evidence: a census row
// `ok` or `fail`; a `live` row of collect at its last message; for a `down` relay, whatever its socket, a failed
// `open` or a `read` of collect; a row of collect only inside a round stored `ok` (`[started, finished)`). The longest
// interval: 30 min, stretched by the active relays of the host; 6 h for a `down` relay; 24 h while the end of the
// pause or a census `open` `skip` `monitor` row is newer than the evidence and than the last contact. `--health` reads
// the shown word. Source of truth: docs/spec/api.md#conventions (Relay words), with the times of each case by hand.
#[tokio::test]
async fn health_unknown_when_the_evidence_is_old() {
    let db = fixture::database().await;
    rounds_with_a_gap(&db).await;
    let mut cases = evidence_cases();
    cases.extend(pause_cases());
    let name = |id: u32, host: u32| format!("wss://h{host:04}.example/r{id:04}");
    let cases: Vec<(u32, u32, Shown)> = (1..)
        .zip(cases)
        .map(|(id, c)| (id, c.host.unwrap_or(id + 2_000), c))
        .collect();
    let mut relays: Vec<R> = cases
        .iter()
        .map(|(id, host, c)| R::active(*id, &name(*id, *host), *host, c.health))
        .collect();
    // hosts 40 and 100 hold as many active relays as their number says
    let mut id = 100;
    for host in [40, 100] {
        let has = cases.iter().filter(|c| c.1 == host).count();
        for _ in u32::try_from(has).unwrap()..host {
            relays.push(R::active(id, &name(id, host), host, "up"));
            id += 1;
        }
    }
    registry(&db, &relays).await;
    let mut rows = Vec::new();
    for (id, host, c) in &cases {
        if !c.status.socket.is_empty() {
            let s = Status {
                at: NOW - MIN,
                ..c.status.clone()
            };
            status(&db, *id, &s).await;
        }
        rows.extend((c.rows)(*id, *host));
    }
    world::checks(&db, &rows).await;
    let store = reader(&db).await;
    let collect = discovered();
    let words = |health: Vec<Health>| {
        let (store, collect) = (&store, &collect);
        async move {
            let filter = RelayFilter {
                scope: Scope::Known,
                health,
                ..RelayFilter::default()
            };
            let list = lookup::relays(store, collect, &filter, 2_000, None, NOW)
                .await
                .unwrap();
            let word = |i: RelayItem| (i.url, i.health.unwrap());
            list.items.into_iter().map(word).collect::<BTreeMap<_, _>>()
        }
    };
    let list = words(Vec::new()).await;
    for (id, host, c) in &cases {
        let u = name(*id, *host);
        assert_eq!(list[&u], c.want, "list: {}", c.what);
        let doc = lookup::relay(&store, &url(&u), &collect, NOW)
            .await
            .unwrap();
        assert_eq!(doc.health, Some(c.want), "show: {}", c.what);
    }
    let down: BTreeMap<String, Health> = cases
        .iter()
        .filter(|(_, _, c)| c.want == Health::Down)
        .map(|(id, host, _)| (name(*id, *host), Health::Down))
        .collect();
    assert_eq!(words(vec![Health::Down]).await, down);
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
        sort: Sort::Relay,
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
/// `up`, `down`, `unknown` in turn.
fn fifty() -> Vec<R> {
    (1..=50_u32)
        .map(|n| {
            let health = ["up", "down", "unknown"][usize::try_from(n % 3).unwrap()];
            let r = if n % 10 == 0 {
                R::active(n, &format!("ws://{ONION}/r{n:02}"), 100, health)
            } else {
                R::active(n, &format!("wss://r{n:02}.example"), n, health)
            };
            match n {
                _ if n % 11 == 0 => r.alias_of(1),
                _ if n % 7 == 0 => r.state("dormant"),
                _ if n % 13 == 0 => r.state("blocked"),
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
            &format!("SELECT r.url FROM relay r LEFT JOIN relay_status s ON s.relay = r.id WHERE {sql_where} ORDER BY r.url COLLATE \"C\""),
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
        let class = if r.id % 3 == 0 { "nip77" } else { "paged" };
        status(
            &db,
            r.id,
            &Status {
                socket: "connected",
                class: Some(class),
                at: NOW - MIN,
                ..Status::default()
            },
        )
        .await;
    }
    world::pg(
        &db,
        "UPDATE relay_status SET socket = 'backoff' WHERE relay % 5 = 0; \
         UPDATE relay_status SET auth_required = (relay % 4 = 0)",
    )
    .await;
    let rows = fifty_rows(&relays);
    world::checks(&db, &rows).await;
    let store = reader(&db).await;
    let collect = discovered();
    let known = |f: RelayFilter| RelayFilter {
        scope: Scope::Known,
        ..f
    };
    let auth = id_list(
        &db,
        &format!(
            "SELECT DISTINCT relay FROM checks WHERE type = 'read' AND auth_challenge = 1 \
             AND at >= fromUnixTimestamp64Milli({})",
            NOW - 30 * DAY
        ),
    )
    .await;
    let fresh_since = |age: i64| {
        format!(
            "SELECT relay FROM checks WHERE type IN ('open', 'read') AND status IN ('ok', 'fail') AND method < 128 \
             GROUP BY relay HAVING max(at) >= fromUnixTimestamp64Milli({})",
            NOW - age
        )
    };
    let fresh = id_list(&db, &fresh_since(90 * MIN)).await;
    let fresh_down = id_list(&db, &fresh_since(18 * HOUR)).await;
    let cases: Vec<(RelayFilter, Vec<String>)> = vec![
        (
            RelayFilter::default(),
            urls_of(&db, "r.state = 'active'").await,
        ),
        (known(RelayFilter::default()), urls_of(&db, "true").await),
        (
            known(RelayFilter {
                state: vec![RelayState::Dormant, RelayState::Blocked],
                ..RelayFilter::default()
            }),
            urls_of(&db, "r.state IN ('dormant', 'blocked')").await,
        ),
        // the shown health: a census word with a check older than 3 intervals is `unknown` (every host here has
        // under 30 active relays: 30 min; a `down` relay: 6 h)
        (
            RelayFilter {
                health: vec![Health::Up, Health::Down],
                ..RelayFilter::default()
            },
            urls_of(
                &db,
                &format!(
                    "r.state = 'active' AND ((r.health = 'up' AND r.id IN ({fresh})) \
                     OR (r.health = 'down' AND r.id IN ({fresh_down})))"
                ),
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
                &format!(
                    "r.state = 'active' AND (r.health = 'unknown' \
                     OR (r.health = 'up' AND r.id NOT IN ({fresh})) \
                     OR (r.health = 'down' AND r.id NOT IN ({fresh_down})))"
                ),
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
            urls_of(&db, "s.class = 'nip77'").await,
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
                requires: Some(Requires::Auth),
                ..RelayFilter::default()
            }),
            urls_of(&db, "s.auth_required").await,
        ),
        // no NIP-11 before v0.5: a declared NIP, a software and a payment match no relay
        (
            known(RelayFilter {
                requires: Some(Requires::Payment),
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
                sort: Sort::Relay,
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
        "SELECT relay, toInt64(assumeNotNull(quantileExactLow(0.5)(ms))) FROM checks WHERE type = 'open' AND status = 'ok' \
         AND method < 128 AND at >= fromUnixTimestamp64Milli({}) GROUP BY relay",
        NOW - DAY
    ))
    .await;
    let last = by_value(
        "SELECT relay, toInt64(toUnixTimestamp64Milli(max(at))) FROM checks WHERE type IN ('open', 'read') \
         AND status != 'skip' AND method < 128 GROUP BY relay"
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
            sort,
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
    assert_eq!(item(4).missing.0, Vec::new());
    let dormant = item(7);
    assert!(!dormant.collected);
    assert_eq!(dormant.missing.0.len(), 4);

    // collect off: no relay is collected
    let off = Collect {
        runs: false,
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let page = lookup::relays(&store, &off, &known(RelayFilter::default()), 500, None, NOW)
        .await
        .unwrap();
    assert_eq!(page.matching, 50);
    assert!(page.items.iter().all(|i| !i.collected));
    let (got, _) = walk(&store, &off, &RelayFilter::default(), 7).await;
    assert_eq!(got, Vec::<String>::new());
    // a list collects its active relays only: 3 is active, 7 dormant
    let listed = Collect {
        runs: true,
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
        sort: Sort::LastCheckMs,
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

// Property: the sessions page of an address lists its sessions, open ones with `ended_ms` null, by `started` newest
// first; `method`, `status`, `since` and `until` filter (a bound whose milliseconds pass `i64::MAX` is the end of
// time), the walk by cursor gives each once. `live` of the relay document counts its open live and history sessions
// and names the open live one; `received` sums the `found` of its closed `live` and `req` sessions (`last_24h`: ended in
// 24 h), the `neg` ones apart, and `rejected` over all closed sessions. Source of truth: docs/spec/api.md#res-relay
// (`live`, `received`, `-/sessions`), against the rows below.
#[tokio::test]
async fn sessions_page() {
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
    let mut req = Ses::closed(11, 1, "req", NOW - 2 * DAY, NOW - 2 * DAY + HOUR, 20);
    req.rejected = 2;
    let mut neg = Ses::closed(12, 1, "neg", NOW - DAY, NOW - 23 * HOUR, 30);
    neg.missing = 4;
    let all = [
        Ses::closed(10, 1, "live", NOW - 3 * DAY, NOW - 2 * DAY, 10),
        req,
        neg,
        Ses::open(13, 1, "live", NOW - 2 * HOUR),
        Ses::open(14, 1, "req", NOW - HOUR),
        Ses::closed(15, 1, "live", NOW - 20 * HOUR, NOW - 10 * HOUR, 5),
        Ses::closed(16, 2, "live", NOW - HOUR, NOW - MIN, 99),
    ];
    world::sessions(&db, &all).await;
    let store = reader(&db).await;
    let s = url("wss://s.example");
    let page = |filter: SessionFilter, limit, after: Option<String>| {
        let (store, s) = (&store, &s);
        async move {
            lookup::sessions(store, s, &filter, limit, after.as_deref(), NOW)
                .await
                .unwrap()
        }
    };
    let full = page(SessionFilter::default(), 100, None).await;
    assert_eq!(
        full.items.iter().map(|i| i.id).collect::<Vec<_>>(),
        [14, 13, 15, 12, 11, 10]
    );
    let open = &full.items[0];
    assert_eq!(
        (
            open.method,
            open.access,
            open.status,
            open.ended_ms,
            open.started_ms
        ),
        (
            Method::Req,
            Access::Anon,
            SessionStatus::Open,
            None,
            NOW - HOUR
        )
    );
    let n = full.items.iter().find(|i| i.id == 12).unwrap();
    assert_eq!(
        (n.ended_ms, n.found, n.missing, n.t_from, n.t_to),
        (Some(NOW - 23 * HOUR), 30, 4, 100, 200)
    );
    let ids = |p: bigbrotr_core::doc::SessionsDoc| p.items.iter().map(|i| i.id).collect::<Vec<_>>();
    assert_eq!(
        ids(page(
            SessionFilter {
                method: Some(Method::Live),
                ..SessionFilter::default()
            },
            100,
            None
        )
        .await),
        [13, 15, 10]
    );
    assert_eq!(
        ids(page(
            SessionFilter {
                status: Some(SessionStatus::Ok),
                ..SessionFilter::default()
            },
            100,
            None
        )
        .await),
        [15, 12, 11, 10]
    );
    let window = SessionFilter {
        since: instant(NOW - DAY),
        until: instant(NOW - 2 * HOUR),
        ..SessionFilter::default()
    };
    assert_eq!(ids(page(window, 100, None).await), [13, 15, 12]);
    // hostile bounds: a time past the range of i64 milliseconds is the end of time, never a time before 1970
    for (since, until, want) in [
        (Some(u64::MAX), None, &[][..]),
        (Some(FAR_MS + 1), None, &[]),
        (None, Some(u64::MAX), &[14, 13, 15, 12, 11, 10]),
        (None, Some(FAR_MS), &[14, 13, 15, 12, 11, 10]),
    ] {
        let filter = SessionFilter {
            since: since.map(Time::At),
            until: until.map(Time::At),
            ..SessionFilter::default()
        };
        assert_eq!(
            ids(page(filter, 100, None).await),
            want,
            "since {since:?} until {until:?}"
        );
    }
    let mut walked = Vec::new();
    let mut after = None;
    loop {
        let p = page(SessionFilter::default(), 4, after).await;
        walked.extend(p.items.iter().map(|i| i.id));
        after = p.next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(walked, [14, 13, 15, 12, 11, 10]);

    let doc = lookup::relay(&store, &s, &discovered(), NOW).await.unwrap();
    let live = doc.live.unwrap();
    assert_eq!(
        (
            live.socket.as_str(),
            live.sockets.live,
            live.sockets.history,
            live.session,
            live.since_ms
        ),
        ("connected", 1, 1, Some(13), Some(NOW - 2 * HOUR))
    );
    let c = &doc.received;
    assert_eq!(
        (
            c.last_24h,
            c.total,
            c.rejected,
            c.announced.last_24h,
            c.announced.total
        ),
        (5, 35, 2, 30, 30)
    );
    // a collected relay with no status row and no open session: the socket of a new row, no session
    let t = lookup::relay(&store, &url("wss://t.example"), &discovered(), NOW)
        .await
        .unwrap();
    let live = t.live.unwrap();
    assert_eq!(
        (
            live.socket.as_str(),
            live.sockets.live,
            live.session,
            live.since_ms
        ),
        ("probe", 0, None, None)
    );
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
        own_hosts: Default::default(),
        relays: Relays::List(vec![
            url("wss://big.example"),
            url("wss://down.example"),
            url("wss://new-down.example"),
        ]),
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
    let alerts: Vec<(&str, i64, &str)> = big
        .alerts
        .iter()
        .map(|a| (a.name.as_str(), a.since_ms, a.value.as_str()))
        .collect();
    assert_eq!(
        alerts,
        [
            (
                "SeenOnNoOtherHigh",
                NOW - 3 * HOUR,
                "seen on no other 31.0%"
            ),
            ("ListedRelayDown", NOW - 40 * MIN + 5 * MIN, "failing")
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
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let out = doc("wss://out.example", off.clone()).await;
    assert_eq!(pace(&out).map(|p| p.1), Some(1_800));
    assert!(out.alerts.is_empty() && out.live.is_none());
    // not listed: no ListedRelayDown
    let big = doc("wss://big.example", off).await;
    assert_eq!(pace(&big).map(|p| p.1), Some(5_400));
    assert_eq!(big.pace.as_ref().map(|p| p.host_ceiling_per_h), Some(50));
    assert_eq!(
        big.alerts
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["SeenOnNoOtherHigh"]
    );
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
            [doc.links.checks, doc.links.nip11, doc.links.sessions],
            ["checks", "nip11", "sessions"].map(|s| format!("{path}/-/{s}"))
        );
    }
}

// Property: `failing` counts the checks of an `up` relay from its first failed one of the last 24 h, the same in the list
// and in the document of the relay: an answered and a failed check count, a refused, a skipped and an `unknown` one do
// not; it is null with no failed check in 24 h, and for a relay that is not `up`. `down_since_ms` is the first failed
// round after the last answered one, whatever the health of the rounds between, and null for an `up` relay. Source of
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
    ] {
        round_log(&db, relay, NOW - ago, health, outcome).await;
    }
    let store = reader(&db).await;
    let list = lookup::relays(
        &store,
        &discovered(),
        &RelayFilter::default(),
        100,
        None,
        NOW,
    )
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
    ] {
        let item = list.items.iter().find(|i| i.url == r.url).unwrap();
        assert_eq!((item.failing, item.down_since_ms), (failing, down_since_ms));
        let doc = lookup::relay(&store, &url(&r.url), &discovered(), NOW)
            .await
            .unwrap();
        assert_eq!((doc.failing, doc.down_since_ms), (failing, down_since_ms));
    }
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
