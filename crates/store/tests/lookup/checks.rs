//! The facts of every census check type in `latest` of `lookup::relay` and in the items of `lookup::checks`, the
//! alerts that they give and the health days (docs/spec/api.md#res-relay, docs/spec/census.md#check-result), read as
//! `reader`. The rows go in through the census
//! writer, `certs` and `ip_info` by SQL; each expected value is stated from the rows of the test or read by its own SQL.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, CheckType, ChecksDoc, Latest, Network};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::time::{Axis, End, Time, parse};
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, CheckFilter, Collect, LookupError, Relays, SessionFilter};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{
    CensusEpoch, CheckKind, CheckRow, HostCopy, RelayCopy, Round, Verify,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::fixture;
use crate::schema::validate;
use crate::world::{
    Chk, DAY, HOUR, MIN, NOW, R, Ses, Status, ch, checks, discovered, registry, round_log,
    sessions, status, url,
};

/// The one host of these tests, its relay on port 443 and its relay on port 8443.
const HOST: u32 = 1;
const PLAIN: &str = "wss://h.example";
const OTHER_PORT: &str = "wss://h.example:8443";
const FIRST: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const SECOND: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const EDITION: &str = "2026-12";
/// The certificates of these tests, by the byte that fills their fingerprint.
const CERT: u8 = 0xaa;
const NEXT_CERT: u8 = 0xbb;

async fn database() -> (TempDb, Store) {
    let db = fixture::database().await;
    let relays = [
        R::active(1, PLAIN, HOST, "up"),
        R::active(2, OTHER_PORT, HOST, "up"),
    ];
    registry(&db, &relays).await;
    let store = db.store_as(&db.reader().await).await;
    (db, store)
}

/// A census row of `kind` that ended `ok` at `at`: of relay `relay`, or of the host (`relay` 0).
fn row(kind: CheckKind, relay: u32, at: i64) -> CheckRow {
    let mut c = CheckRow::new(kind, HOST, relay, at, CheckStatus::Ok);
    c.method = 1;
    c
}

fn not_ok(c: CheckRow, status: CheckStatus, reason: CheckReason) -> CheckRow {
    CheckRow {
        status,
        reason: Some(reason),
        ..c
    }
}

fn on(c: CheckRow, ip: Ipv4Addr) -> CheckRow {
    CheckRow {
        ip: Some(ip.to_ipv6_mapped()),
        ..c
    }
}

/// A lookup of `ip` in the address database `EDITION`.
fn placed(kind: CheckKind, at: i64, ip: Ipv4Addr) -> CheckRow {
    CheckRow {
        ip_edition: Some(EDITION.to_owned()),
        ..on(row(kind, 0, at), ip)
    }
}

fn handshake(at: i64, port: u16, cert: u8, verify: Verify) -> CheckRow {
    let c = CheckRow {
        port,
        cert: Some([cert; 32]),
        verify: Some(verify),
        ..row(CheckKind::Ssl, 0, at)
    };
    match verify {
        Verify::Ok => c,
        _ => not_ok(c, CheckStatus::Fail, CheckReason::Tls),
    }
}

fn probe(kind: CheckKind, at: i64, event: u8) -> CheckRow {
    CheckRow {
        ms: Some(31),
        probe_event: Some([event; 32]),
        ..row(kind, 1, at)
    }
}

/// Writes `rows` as one epoch of the census, with the copies of the host and of its two relays.
async fn census(db: &TempDb, rows: Vec<CheckRow>) {
    let mut e = CensusEpoch::new();
    let round = Round::open(7, 1);
    e.push_host_copy(HostCopy {
        id: HOST,
        name: "h.example".to_owned(),
        network: Network::Clearnet,
    })
    .unwrap();
    for (id, url) in [(1, PLAIN), (2, OTHER_PORT)] {
        e.push_relay_copy(RelayCopy {
            id: RelayId(id),
            url: url.to_owned(),
            network: Network::Clearnet,
            host: HOST,
            norm_version: 1,
            secret_path: false,
            discovered_at_ms: NOW - 40 * DAY - i64::from(id),
            discovered_source: "seed".to_owned(),
        })
        .unwrap();
    }
    for c in rows {
        e.push_check(&round, c).unwrap();
    }
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
}

async fn certificate(db: &TempDb, fingerprint: u8, org: &str, cn: &str, not_after_s: i64) {
    ch(
        db,
        &format!(
            "INSERT INTO certs (fingerprint, der, issuer_org, issuer_cn, not_after) \
             VALUES (unhex('{}'), 'der', '{org}', '{cn}', toDateTime({not_after_s}))",
            hex::encode([fingerprint; 32])
        ),
    )
    .await;
}

async fn address(db: &TempDb, ip: Ipv4Addr, asn: u32, org: &str, country: &str, cdn: &str) {
    ch(
        db,
        &format!(
            "INSERT INTO ip_info (ip, edition, asn, as_org, prefix, country, cdn) \
             VALUES (toIPv6('{ip}'), '{EDITION}', {asn}, '{org}', '192.0.2.0/24', '{country}', '{cdn}')"
        ),
    )
    .await;
}

async fn latest(store: &Store, relay: &str) -> Latest {
    lookup::relay(store, &url(relay), &discovered(), NOW)
        .await
        .unwrap()
        .latest
}

async fn page(store: &Store, relay: &str, kind: Option<CheckType>, limit: usize) -> Vec<ChecksDoc> {
    let filter = CheckFilter {
        kind,
        ..CheckFilter::default()
    };
    let mut out: Vec<ChecksDoc> = Vec::new();
    loop {
        let after = out.last().and_then(|p| p.next.clone());
        if !out.is_empty() && after.is_none() {
            return out;
        }
        out.push(
            lookup::checks(store, &url(relay), &filter, limit, after.as_deref(), NOW)
                .await
                .unwrap(),
        );
    }
}

fn written(text: &str) -> Option<Time> {
    Some(parse(text, Axis::Clock, End::First).unwrap())
}

// Property: a walk of the checks or the sessions of a relay whose window is a span has the window of page 1 on every
// page, also when a page is asked hours later: the row that has left the window of that hour is on its page, and each
// row of the window comes once. The cursor holds for the span as written, never for another span or for the instants
// that it meant. Source of truth: docs/spec/api.md#pagination ("All pages of a walk have one window"), and the times
// written here.
#[tokio::test]
async fn one_window_of_a_span() {
    let (db, store) = database().await;
    db.make_views().await;
    let hours = [1, 3, 5, 23, 25];
    let rows: Vec<Chk> = hours
        .iter()
        .map(|h| Chk::collect("open", 1, HOST, NOW - h * HOUR - MIN, "ok"))
        .collect();
    checks(&db, &rows).await;
    let all: Vec<Ses> = (0u64..)
        .zip(hours)
        .map(|(id, h)| Ses::open(10 + id, 1, "req", NOW - h * HOUR - MIN))
        .collect();
    sessions(&db, &all).await;
    let relay = url(PLAIN);

    let whole = [Some("24h"), None];
    for ([since, until], want) in [
        (whole, &[1, 3, 5, 23][..]),
        ([Some("24h"), Some("2h")], &[3, 5, 23]),
        ([None, Some("4h")], &[5, 23, 25]),
    ] {
        let check = CheckFilter {
            kind: None,
            since: since.and_then(written),
            until: until.and_then(written),
        };
        let session = SessionFilter {
            since: check.since,
            until: check.until,
            ..SessionFilter::default()
        };
        let (mut got, mut after) = ([Vec::new(), Vec::new()], [None::<String>, None]);
        // every page is asked two hours after the one before it
        for page in 0..want.len() {
            let now = NOW + i64::try_from(page).unwrap() * 2 * HOUR;
            let of_check = lookup::checks(&store, &relay, &check, 1, after[0].as_deref(), now)
                .await
                .unwrap();
            let of_session =
                lookup::sessions(&store, &relay, &session, 1, after[1].as_deref(), now)
                    .await
                    .unwrap();
            got[0].extend(of_check.items.iter().map(|i| (NOW - MIN - i.at_ms) / HOUR));
            got[1].extend(
                of_session
                    .items
                    .iter()
                    .map(|i| (NOW - MIN - i.started_ms) / HOUR),
            );
            after = [of_check.next, of_session.next];
        }
        assert_eq!(got, [want, want], "{since:?} {until:?}");
        assert_eq!(after, [None, None], "{since:?} {until:?}");
    }

    let of = |since: Option<Time>, until: Option<Time>| CheckFilter {
        kind: None,
        since,
        until,
    };
    let day = of(written("24h"), None);
    let next = lookup::checks(&store, &relay, &day, 1, None, NOW).await;
    let next = next.unwrap().next.unwrap();
    let instant = Some(Time::At(u64::try_from(NOW - DAY).unwrap()));
    for other in [
        of(written("23h"), None),
        // the same length, written in another way
        of(written("1d"), None),
        of(instant, None),
        of(None, written("24h")),
        of(written("24h"), written("1h")),
        CheckFilter::default(),
    ] {
        let got = lookup::checks(&store, &relay, &other, 1, Some(&next), NOW).await;
        assert!(
            matches!(got, Err(LookupError::Cursor)),
            "{other:?}: {got:?}"
        );
    }
}

/// The newest row of each type by the SQL of this test: every column that a document shows, as stored.
#[derive(clickhouse::Row, Deserialize)]
struct Own {
    kind: String,
    at_ms: i64,
    status: String,
    reason: String,
    ms: Option<u32>,
    events: Option<u32>,
    ip: String,
    http_status: Option<u16>,
    server: Option<String>,
    a: Vec<String>,
    aaaa: Vec<String>,
    verify: String,
    not_after: u32,
    issuer_org: String,
    asn: Option<u32>,
    as_org: String,
    prefix: String,
    country: String,
    probe_event: String,
    probe_age_s: Option<u32>,
    conformance: Vec<String>,
    rule_version: u8,
}

/// The newest census rows that ran, by type: those of relay `relay`, and those of the host with the port `port`, or
/// about the address `ip`.
async fn own(db: &TempDb, relay: u32, port: u16, ip: Ipv4Addr) -> BTreeMap<String, Own> {
    let rows: Vec<Own> = db
        .clickhouse()
        .query(&format!(
            "SELECT toString(c.type) AS kind, toUnixTimestamp64Milli(c.at) AS at_ms, toString(c.status) AS status, \
               toString(c.reason) AS reason, c.ms AS ms, c.events AS events, toString(assumeNotNull(used)) AS ip, \
               c.http_status AS http_status, CAST(c.server AS Nullable(String)) AS server, \
               arrayMap(x -> toString(x), c.a) AS a, arrayMap(x -> toString(x), c.aaaa) AS aaaa, \
               toString(c.verify) AS verify, toUnixTimestamp(certs.not_after) AS not_after, \
               CAST(certs.issuer_org AS String) AS issuer_org, ip_info.asn AS asn, \
               CAST(ip_info.as_org AS String) AS as_org, ip_info.prefix AS prefix, \
               toString(ip_info.country) AS country, lower(hex(assumeNotNull(c.probe_event))) AS probe_event, \
               c.probe_age_s AS probe_age_s, \
               arrayMap(x -> CAST(x AS String), c.conformance) AS conformance, c.rule_version AS rule_version \
             FROM (SELECT * EXCEPT (ip), ip AS used, row_number() OVER (PARTITION BY type ORDER BY at DESC) AS n FROM checks \
                   WHERE method < 128 AND status IN ('ok', 'fail', 'unknown') \
                     AND multiIf(type = 'ssl', port = {port}, type = 'dns', relay = 0, \
                                 type IN ('net', 'geo'), ip = toIPv6('{ip}'), relay = {relay})) AS c \
             LEFT JOIN certs ON certs.fingerprint = c.cert \
             LEFT JOIN ip_info ON ip_info.ip = c.used AND ip_info.edition = c.ip_edition \
             WHERE n = 1"
        ))
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter().map(|r| (r.kind.clone(), r)).collect()
}

/// The entry of `latest` that docs/spec/api.md#res-relay gives the row `o`.
fn entry(o: &Own) -> Value {
    let facts = match o.kind.as_str() {
        "read" => json!({ "ms": o.ms, "events": o.events }),
        "write" | "stored" | "retained" => json!({
            "ms": o.ms, "probe_event": o.probe_event, "probe_age_s": o.probe_age_s,
        }),
        "nip11" => json!({
            "software": null, "version": null, "declared_nips": null, "limitation": null, "retention": null,
            "conformance_errors": o.conformance, "rule_version": o.rule_version,
        }),
        "http" => json!({ "http_status": o.http_status, "server": o.server }),
        "dns" => json!({ "a": o.a, "aaaa": o.aaaa }),
        "ssl" => json!({
            "verify": o.verify, "not_after_ms": i64::from(o.not_after) * 1000, "issuer": o.issuer_org,
        }),
        "net" => json!({
            "ip": v4(&o.ip), "asn": o.asn, "as_org": o.as_org, "prefix": o.prefix, "edge": false,
        }),
        "geo" => json!({ "ip": v4(&o.ip), "country": o.country, "cdn": null }),
        other => panic!("{other}"),
    };
    let mut out = Map::new();
    out.insert("at_ms".to_owned(), o.at_ms.into());
    out.insert("status".to_owned(), o.status.as_str().into());
    if !o.reason.is_empty() {
        out.insert("reason".to_owned(), o.reason.as_str().into());
    }
    out.extend(facts.as_object().unwrap().clone());
    out.into()
}

/// A mapped address in the form of the documents.
fn v4(mapped: &str) -> String {
    let ip: Ipv6Addr = mapped.parse().unwrap();
    ip.to_ipv4_mapped().unwrap().to_string()
}

// Property: each entry of `latest` is the newest census row that ran of its type and of its level: the relay (its own
// rows, not those of another relay of the host), the host (`dns`), the host and the port of the URL (`ssl`), the
// address that the newest `open` of the relay reached (`net`, `geo`), with the facts of its `certs` or `ip_info` row.
// A newer `skip`, a newer row of collect, a newer `ssl` of the other port and a newer lookup of another address of the
// host change nothing, and an installation whose collect does not run gives the same. Source of truth: the own SQL of the test, by a window over the rows; `open` by hand.
#[tokio::test]
async fn latest_every_type() {
    let (db, store) = database().await;
    db.make_views().await;
    certificate(&db, CERT, "Example CA", "E1", 1_801_180_799).await;
    certificate(&db, NEXT_CERT, "Other CA", "O1", 1_809_000_000).await;
    address(&db, FIRST, 64500, "First Net", "DE", "").await;
    address(&db, SECOND, 64501, "Second Net", "FR", "").await;
    let (old, new) = (NOW - 7 * HOUR, NOW - HOUR);
    let mut rows = Vec::new();
    for (at, n) in [(old, 1u8), (new, 2)] {
        let ip = if n == 1 { SECOND } else { FIRST };
        rows.extend([
            on(row(CheckKind::Open, 1, at), ip),
            on(row(CheckKind::Open, 2, at), SECOND),
            CheckRow {
                ms: Some(200 + u32::from(n)),
                events: Some(u32::from(n)),
                ..row(CheckKind::Read, 1, at)
            },
            CheckRow {
                events: Some(9),
                ..row(CheckKind::Read, 2, at + 1)
            },
            probe(CheckKind::Write, at, n),
            probe(CheckKind::Stored, at + 5, n),
            CheckRow {
                probe_age_s: Some(3600),
                ..probe(CheckKind::Retained, at - 5, n)
            },
            CheckRow {
                conformance: vec!["cors".to_owned(), format!("rule-{n}")],
                rule_version: 1,
                ..row(CheckKind::Nip11, 1, at)
            },
            CheckRow {
                http_status: Some(101),
                server: Some(format!("nginx/{n}")),
                ..row(CheckKind::Http, 1, at)
            },
            CheckRow {
                a: vec![Ipv4Addr::new(192, 0, 2, n), Ipv4Addr::new(192, 0, 2, 9)],
                aaaa: vec!["2001:db8::1".parse().unwrap()],
                ..row(CheckKind::Dns, 0, at)
            },
            handshake(at, 443, CERT, Verify::Ok),
            handshake(at + 1, 8443, NEXT_CERT, Verify::Expired),
            placed(CheckKind::Net, at, FIRST),
            placed(CheckKind::Net, at + 1, SECOND),
            placed(CheckKind::Geo, at, FIRST),
            placed(CheckKind::Geo, at + 1, SECOND),
        ]);
    }
    for kind in [
        CheckKind::Write,
        CheckKind::Nip11,
        CheckKind::Http,
        CheckKind::Dns,
    ] {
        let relay = u32::from(kind != CheckKind::Dns);
        rows.push(not_ok(
            row(kind, relay, NOW - MIN),
            CheckStatus::Skip,
            CheckReason::Monitor,
        ));
    }
    census(&db, rows).await;
    checks(&db, &[Chk::collect("open", 1, HOST, NOW - MIN, "ok").ms(3)]).await;

    for (relay, id, port, ip) in [(PLAIN, 1, 443, FIRST), (OTHER_PORT, 2, 8443, SECOND)] {
        let shown = latest(&store, relay).await;
        let monitor_only = Collect {
            runs: false,
            networks: bigbrotr_core::url::Network::ALL.to_vec(),
            own_hosts: Default::default(),
            relays: Relays::List(vec![url(PLAIN), url(OTHER_PORT)]),
        };
        let alone = lookup::relay(&store, &url(relay), &monitor_only, NOW).await;
        assert_eq!(
            alone.unwrap().latest,
            shown,
            "{relay}: collect does not run"
        );
        let mut got = serde_json::to_value(shown).unwrap();
        let mut own = own(&db, id, port, ip).await;
        let open = own.remove("open").unwrap();
        assert_eq!(
            (&got["open"]["at_ms"], &got["open"]["ip"], v4(&open.ip)),
            (&json!(open.at_ms), &json!(ip), ip.to_string()),
            "{relay}"
        );
        let probe = got["write"].take();
        for (key, kind) in [
            ("accepted", "write"),
            ("stored", "stored"),
            ("retained", "retained"),
        ] {
            let want = own.remove(kind).map_or(Value::Null, |o| entry(&o));
            assert_eq!(
                probe.get(key).unwrap_or(&Value::Null),
                &want,
                "{relay} {key}"
            );
        }
        assert_eq!(own.len(), if id == 1 { 7 } else { 5 }, "{relay}");
        for kind in ["read", "nip11", "http", "dns", "ssl", "net", "geo"] {
            let want = own.get(kind).map_or(Value::Null, entry);
            assert_eq!(got[kind], want, "{relay} {kind}");
        }
    }
}

// Property: an item of the checks page has the fields of its check type with the values of its row, and every other
// field is there and `null`; the page is valid under the schema of `bigbrotr.checks/1`; control characters of a
// `Server` header are given as stored; a certificate whose issuer states no organisation has the common name.
// Source of truth: docs/spec/api.md#res-relay (the fields of each type), the values from the rows below.
#[tokio::test]
async fn checks_every_type() {
    let (db, store) = database().await;
    certificate(&db, CERT, "", "Example Root", 1_801_180_799).await;
    address(&db, FIRST, 64500, "First Net", "DE", "").await;
    let at = NOW - HOUR;
    let event = |n: u8| Value::from(hex::encode([n; 32]));
    census(
        &db,
        vec![
            CheckRow {
                ms: Some(187),
                dns_ms: Some(18),
                ..on(row(CheckKind::Open, 1, at), FIRST)
            },
            CheckRow {
                events: Some(1),
                ..row(CheckKind::Read, 1, at)
            },
            probe(CheckKind::Write, at, 1),
            probe(CheckKind::Stored, at, 1),
            CheckRow {
                probe_age_s: Some(86_000),
                ..probe(CheckKind::Retained, at, 2)
            },
            CheckRow {
                conformance: vec!["cors".to_owned()],
                rule_version: 1,
                ..row(CheckKind::Nip11, 1, at)
            },
            CheckRow {
                http_status: Some(101),
                server: Some("nginx\u{1b}[31m\u{0}".to_owned()),
                ..row(CheckKind::Http, 1, at)
            },
            CheckRow {
                a: vec![FIRST],
                ..row(CheckKind::Dns, 0, at)
            },
            handshake(at, 443, CERT, Verify::SelfSigned),
            placed(CheckKind::Net, at, FIRST),
            placed(CheckKind::Geo, at, FIRST),
        ],
    )
    .await;
    let want: BTreeMap<&str, Value> = BTreeMap::from([
        (
            "open",
            json!({ "ms": 187, "ip": "192.0.2.1",
                    "phases_ms": { "dns": 18, "tcp": null, "tls": null, "upgrade": null } }),
        ),
        ("read", json!({ "events": 1 })),
        ("write", json!({ "ms": 31, "probe_event": event(1) })),
        ("stored", json!({ "ms": 31, "probe_event": event(1) })),
        (
            "retained",
            json!({ "ms": 31, "probe_event": event(2), "probe_age_s": 86_000 }),
        ),
        (
            "nip11",
            json!({ "conformance_errors": ["cors"], "rule_version": 1 }),
        ),
        (
            "http",
            json!({ "http_status": 101, "server": "nginx\u{1b}[31m\u{0}" }),
        ),
        ("dns", json!({ "a": ["192.0.2.1"], "aaaa": [] })),
        (
            "ssl",
            json!({ "status": "fail", "reason": "tls", "verify": "self-signed",
                    "not_after_ms": 1_801_180_799_000_i64, "issuer": "Example Root" }),
        ),
        (
            "net",
            json!({ "ip": "192.0.2.1", "asn": 64500, "as_org": "First Net", "prefix": "192.0.2.0/24", "edge": false }),
        ),
        ("geo", json!({ "ip": "192.0.2.1", "country": "DE" })),
    ]);
    let docs = page(&store, PLAIN, None, 100).await;
    let [doc] = docs.as_slice() else {
        panic!("{} pages", docs.len());
    };
    let doc = serde_json::to_value(doc).unwrap();
    let schema = schemars::schema_for!(ChecksDoc).to_value();
    let mut errors = Vec::new();
    validate(&schema, &schema, &doc, "checks", &mut errors);
    assert_eq!(errors, Vec::<String>::new());
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), want.len());
    let fields: Vec<&String> = schema["$defs"]["CheckItem"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !["reason", "reason_text"].contains(&k.as_str()))
        .collect();
    for item in items {
        let kind = item["type"].as_str().unwrap();
        let mut full: Map<String, Value> =
            fields.iter().map(|k| ((*k).clone(), Value::Null)).collect();
        let whole = json!({ "type": kind, "round": 7, "status": "ok", "at_ms": at });
        full.extend(whole.as_object().unwrap().clone());
        full.extend(want[kind].as_object().unwrap().clone());
        assert_eq!(item, &Value::from(full), "{kind}");
    }
}

// Property: a check that did not run never takes the place of the last one that ran: with the newest `open` failed
// before it reached an address and its `http` a `skip` `dependency`, and with a paused host (each check a `skip`
// `monitor`), `latest` keeps the rows of before, the place of the last address reached included. A probe that is off and
// a lookup with no database give `write` and `net` `null`. An address in the CDN ranges has no country, a provider and
// `edge` true. A row whose certificate or address data is not stored has `null` for those facts, never 0 or false. A
// `write` `ok` keeps the reason `after-auth`.
// Source of truth: docs/spec/api.md#res-relay and docs/spec/census.md#geo, the values from the rows below.
#[tokio::test]
async fn latest_skips_and_cdn() {
    let (db, store) = database().await;
    db.make_views().await;
    address(&db, FIRST, 64500, "Edge Net", "US", "cloudflare").await;
    let (old, failed, paused) = (NOW - 5 * HOUR, NOW - 3 * HOUR, NOW - HOUR);
    let skip = |c, reason| not_ok(c, CheckStatus::Skip, reason);
    census(
        &db,
        vec![
            on(row(CheckKind::Open, 1, old), FIRST),
            CheckRow {
                http_status: Some(101),
                server: Some("nginx".to_owned()),
                ..row(CheckKind::Http, 1, old)
            },
            handshake(old, 443, CERT, Verify::Ok),
            placed(CheckKind::Geo, old, FIRST),
            skip(
                on(row(CheckKind::Net, 0, old), FIRST),
                CheckReason::NoDatabase,
            ),
            not_ok(
                row(CheckKind::Open, 1, failed),
                CheckStatus::Fail,
                CheckReason::Timeout,
            ),
            skip(row(CheckKind::Http, 1, failed), CheckReason::Dependency),
        ],
    )
    .await;
    let before = latest(&store, PLAIN).await;
    let open = before.open.as_ref().unwrap();
    assert_eq!((open.at_ms, open.ip.as_deref()), (failed, None));
    let http = before.http.as_ref().unwrap();
    assert_eq!((http.at_ms, http.server.as_deref()), (old, Some("nginx")));
    assert_eq!((&before.write, &before.net), (&None, &None));
    let geo = before.geo.as_ref().unwrap();
    assert_eq!(
        (geo.at_ms, geo.country.as_deref(), geo.cdn.as_deref()),
        (old, None, Some("cloudflare"))
    );
    let ssl = before.ssl.as_ref().unwrap();
    assert_eq!(
        (ssl.verify.as_deref(), ssl.not_after_ms, &ssl.issuer),
        (Some("ok"), None, &None)
    );

    let mut pause: Vec<CheckRow> = [
        (CheckKind::Open, 1),
        (CheckKind::Read, 1),
        (CheckKind::Http, 1),
        (CheckKind::Nip11, 1),
        (CheckKind::Dns, 0),
        (CheckKind::Geo, 0),
    ]
    .into_iter()
    .map(|(kind, relay)| skip(row(kind, relay, paused), CheckReason::Monitor))
    .collect();
    pause.push(CheckRow {
        port: 443,
        ..skip(row(CheckKind::Ssl, 0, paused), CheckReason::Monitor)
    });
    census(&db, pause).await;
    assert_eq!(latest(&store, PLAIN).await, before);

    let mut answered = probe(CheckKind::Write, paused, 1);
    answered.reason = Some(CheckReason::AfterAuth);
    let mut elsewhere = placed(CheckKind::Net, paused, SECOND);
    elsewhere.at_ms += 2;
    census(
        &db,
        vec![
            answered,
            on(row(CheckKind::Open, 1, paused + 1), SECOND),
            placed(CheckKind::Net, paused, FIRST),
            elsewhere,
        ],
    )
    .await;
    let after = latest(&store, PLAIN).await;
    let write = after.write.unwrap();
    assert_eq!((&write.stored, &write.retained), (&None, &None));
    let accepted = write.accepted.unwrap();
    assert_eq!(
        (accepted.status, accepted.reason.as_deref()),
        (CheckStatus::Ok, Some("after-auth"))
    );
    // the address of the newest open is not in `ip_info`, and `geo` has not looked it up
    let net = after.net.unwrap();
    assert_eq!(net.ip.as_deref(), Some("192.0.2.2"));
    assert_eq!(
        (net.asn, net.as_org, net.prefix, net.edge),
        (None, None, None, None)
    );
    assert_eq!(after.geo, None);
    let net = page(&store, PLAIN, Some(CheckType::Net), 100).await;
    let edges: Vec<_> = net
        .iter()
        .flat_map(|p| &p.items)
        .map(|i| (i.ip.as_deref(), i.asn, i.edge, i.status))
        .collect();
    assert_eq!(
        edges,
        [
            (Some("192.0.2.2"), None, None, CheckStatus::Ok),
            (Some("192.0.2.1"), Some(64500), Some(true), CheckStatus::Ok),
            (Some("192.0.2.1"), None, None, CheckStatus::Skip),
        ]
    );
}

// Property: a walk of the checks gives each row once, also when a page ends between two lookups of one instant that
// differ only in their address, and when each row is there four times (docs/spec/data.md#equal-rows): each page but the
// last is full, and two checks that differ in one value alone stay two. It shows of the `ssl` rows of the host only those
// of the port of the URL. Source of truth: the rows below, in the order of the spec (newest first, one instant by address).
#[tokio::test]
async fn checks_walk_by_address_and_port() {
    let (db, store) = database().await;
    let at = NOW - HOUR;
    let third = Ipv4Addr::new(192, 0, 2, 3);
    census(
        &db,
        vec![
            placed(CheckKind::Net, at, third),
            placed(CheckKind::Net, at, FIRST),
            placed(CheckKind::Net, at, SECOND),
            handshake(at, 443, CERT, Verify::Ok),
            handshake(at, 8443, CERT, Verify::Expired),
        ],
    )
    .await;
    let net = [Some("192.0.2.1"), Some("192.0.2.2"), Some("192.0.2.3")];
    for times in [1, 4] {
        for limit in [1, 2, 3, 4, 100] {
            for (relay, verify) in [(PLAIN, "ok"), (OTHER_PORT, "expired")] {
                let of = format!("{relay} {limit} {times}");
                let pages = page(&store, relay, None, limit).await;
                assert_eq!(pages.len(), 4_usize.div_ceil(limit), "{of}");
                let items: Vec<_> = pages.iter().flat_map(|p| &p.items).collect();
                let (ssl, nets) = items.split_last().unwrap();
                assert_eq!(ssl.verify.as_deref(), Some(verify), "{of}");
                let ips: Vec<_> = nets.iter().map(|i| i.ip.as_deref()).collect();
                assert_eq!(ips, net, "{of}");
            }
        }
        for _ in 0..2 * (4 - times) / 3 {
            ch(&db, "INSERT INTO checks SELECT * FROM checks").await;
        }
    }
    let slower = CheckRow {
        ms: Some(4_321),
        ..placed(CheckKind::Net, at, FIRST)
    };
    census(&db, vec![slower]).await;
    assert_eq!(page(&store, PLAIN, None, 100).await[0].items.len(), 5);
}

/// The alert facts of `relay`, as name, `since_ms` and `value`.
async fn alerts(store: &Store, relay: &str, collect: &Collect) -> Vec<(String, i64, String)> {
    let doc = lookup::relay(store, &url(relay), collect, NOW)
        .await
        .unwrap();
    doc.alerts
        .into_iter()
        .map(|a| (a.name, a.since_ms, a.value))
        .collect()
}

// Property: `CertificateExpiring` is there while the certificate of `latest.ssl` ends in less than 14 days, an expired
// one included: not at exactly 14 days, since 14 days before the end, with the day of the end; it comes after the
// alert rules whose subject is the relay. Source of truth: docs/spec/census.md#reading, the times below.
#[tokio::test]
async fn certificate_expiring() {
    let (db, store) = database().await;
    db.make_views().await;
    let status_row = Status {
        socket: "connected",
        at: NOW - 3 * HOUR,
        seen_on_no_other: Some(0.31),
        ..Status::default()
    };
    status(&db, 1, &status_row).await;
    round_log(&db, 1, NOW - 2 * DAY, "up", "answered").await;
    round_log(&db, 1, NOW - HOUR, "up", "failed").await;
    let listed = Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::List(
            std::iter::once(url(PLAIN))
                .chain((0..9).map(|n| url(&format!("wss://quiet{n}.example"))))
                .collect(),
        ),
    };
    let rules = [
        (
            "SeenOnNoOtherHigh",
            NOW - 3 * HOUR,
            "seen on no other 31.0%",
        ),
        ("ListedRelayDown", NOW - 55 * MIN, "failing"),
    ];
    // NOW is 2026-12-10 00:00 UTC
    for (n, ends, value) in [
        (1u8, NOW + 14 * DAY, None),
        (2, NOW + 13 * DAY, Some("2026-12-23")),
        (3, NOW - 2 * DAY, Some("2026-12-08")),
    ] {
        certificate(&db, n, "Example CA", "E1", ends / 1000).await;
        let verify = if n == 3 {
            Verify::SelfSigned
        } else {
            Verify::Ok
        };
        census(
            &db,
            vec![handshake(NOW - DAY + i64::from(n), 443, n, verify)],
        )
        .await;
        let mut want: Vec<(String, i64, String)> = rules
            .iter()
            .map(|(name, since, value)| ((*name).to_owned(), *since, (*value).to_owned()))
            .collect();
        want.extend(value.map(|day| {
            let since = ends - 14 * DAY;
            ("CertificateExpiring".to_owned(), since, day.to_owned())
        }));
        assert_eq!(alerts(&store, PLAIN, &listed).await, want, "{ends}");
    }
}

/// The `nip11` rows of one relay: the age of each in hours and its hash without the volatile fields (`-`: a failed
/// check); and the age of the row that `Nip11Changed` names.
type Changes = (&'static str, &'static [(i64, char)], Option<i64>);

// Property: `Nip11Changed` names the newest `nip11` row whose document differs, by its hash without the volatile fields,
// from the document before it, while that row is less than 24 h old; a check with no document is no change, nor is the
// first document. Source of truth: docs/spec/census.md#reading, the sequences below.
#[tokio::test]
async fn nip11_changed() {
    let db = fixture::database().await;
    db.make_views().await;
    let cases: [Changes; 8] = [
        (
            "one change",
            &[(9, 'A'), (6, 'A'), (3, 'B'), (2, 'B')],
            Some(3),
        ),
        ("a day ago", &[(30, 'A'), (24, 'B')], None),
        ("two changes", &[(30, 'A'), (20, 'B'), (3, 'C')], Some(3)),
        ("back", &[(9, 'A'), (6, 'B'), (3, 'A')], Some(3)),
        ("one document", &[(3, 'A')], None),
        (
            "volatile fields",
            &[(4, 'A'), (3, 'A'), (2, 'A'), (1, 'A')],
            None,
        ),
        (
            "a failed check between",
            &[(9, 'A'), (6, '-'), (3, 'B'), (2, '-')],
            Some(3),
        ),
        ("no document", &[(3, '-'), (2, '-')], None),
    ];
    let relays: Vec<R> = (1..=8)
        .map(|n| R::active(n, &format!("wss://n{n}.example"), n, "up"))
        .collect();
    registry(&db, &relays).await;
    // each row has a body of its own
    let doc = |relay: u32, age: i64| format!("{:064x}", i64::from(relay) * 1000 + age);
    let mut rows = Vec::new();
    for (relay, (_, sequence, _)) in (1u32..).zip(&cases) {
        for (age, norm) in *sequence {
            let (status, doc, norm) = match norm {
                '-' => ("'fail', 'http'", "NULL".to_owned(), "NULL".to_owned()),
                c => (
                    "'ok', ''",
                    format!("unhex('{}')", doc(relay, *age)),
                    format!("unhex('{}')", hex::encode([u8::try_from(*c).unwrap(); 32])),
                ),
            };
            rows.push(format!(
                "('nip11', {relay}, {relay}, fromUnixTimestamp64Milli({}), 1, 1, 1, {status}, {doc}, {norm})",
                NOW - age * HOUR
            ));
        }
    }
    ch(
        &db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, doc, doc_norm) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    let store = db.store_as(&db.reader().await).await;
    for (relay, (what, _, changed)) in (1u32..).zip(cases) {
        let want: Vec<(String, i64, String)> = changed
            .map(|age| ("Nip11Changed".to_owned(), NOW - age * HOUR, doc(relay, age)))
            .into_iter()
            .collect();
        let got = alerts(&store, &format!("wss://n{relay}.example"), &discovered()).await;
        assert_eq!(got, want, "{what}");
    }
}

// Property: `health_days` has one item per stored day of the 30 UTC days before the day of the read, in day order,
// with the numbers of its row; a day with no row is absent, and the day of the read is never there. A relay with no row
// has `[]`, an alias `null`. A row whose outcomes do not add up to its rounds is the problem of the lookup.
// Source of truth: docs/spec/api.md#res-relay (`health_days`), the own SQL of the test on the table.
#[tokio::test]
async fn health_days() {
    let db = fixture::database().await;
    db.make_views().await;
    registry(
        &db,
        &[
            R::active(1, "wss://h.example", 1, "up"),
            R::active(2, "wss://new.example", 2, "up"),
            R::active(3, "wss://bad.example", 3, "up"),
            R::active(4, "ws://h.example", 1, "up").alias_of(1),
        ],
    )
    .await;
    let missing = [7, 19];
    let mut rows: Vec<String> = (0..36)
        .filter(|ago| !missing.contains(ago))
        .map(|ago| {
            let p50 = if ago == 3 {
                "NULL".to_owned()
            } else {
                (180 + ago).to_string()
            };
            format!(
                "(1, toDate('2026-12-10') - {ago}, {}, {}, 2, 3, 4, 5, {p50}, {p50})",
                214 + ago,
                200 + ago
            )
        })
        .collect();
    rows.push("(3, toDate('2026-12-09'), 288, 287, 0, 0, 0, 0, NULL, NULL)".to_owned());
    ch(
        &db,
        &format!(
            "INSERT INTO relay_health_day (relay, day, rounds, answered, limited, failed, refused, unknown, \
               open_p50_ms, read_p50_ms) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    let store = db.store_as(&db.reader().await).await;
    let days = |u: &'static str| {
        let store = &store;
        async move {
            let doc = lookup::relay(store, &url(u), &discovered(), NOW).await?;
            Ok::<_, LookupError>(doc.health_days)
        }
    };
    let got = days("wss://h.example").await.unwrap().unwrap();
    assert_eq!(got.len(), 28);
    assert_eq!(
        (got[0].day.as_str(), got[27].day.as_str()),
        ("2026-11-10", "2026-12-09")
    );
    let own: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT toJSONString(map('day', toString(day), 'n', concat_ws(',', rounds, answered, limited, failed, \
               refused, unknown, ifNull(toString(open_p50_ms), 'null'), ifNull(toString(read_p50_ms), 'null')))) \
             FROM relay_health_day WHERE relay = 1 AND dateDiff('day', day, toDate('2026-12-10')) BETWEEN 1 AND 30 \
             ORDER BY day",
        )
        .fetch_all()
        .await
        .unwrap();
    let shown: Vec<String> = got
        .iter()
        .map(|d| {
            let ms = |v: Option<u64>| v.map_or("null".to_owned(), |v| v.to_string());
            let counts = [
                d.rounds, d.answered, d.limited, d.failed, d.refused, d.unknown,
            ];
            let counts: Vec<String> = counts.iter().map(u32::to_string).collect();
            let n = format!(
                "{},{},{}",
                counts.join(","),
                ms(d.open_p50_ms),
                ms(d.read_p50_ms)
            );
            format!(r#"{{"day":"{}","n":"{n}"}}"#, d.day)
        })
        .collect();
    assert_eq!(shown, own);
    assert_eq!(days("wss://new.example").await.unwrap(), Some(Vec::new()));
    assert_eq!(days("ws://h.example").await.unwrap(), None);
    let bad = days("wss://bad.example").await;
    assert!(
        matches!(&bad, Err(LookupError::Row { view: "bb.relay_health_day", detail }) if detail.contains("2026-12-09")),
        "{bad:?}"
    );
}
