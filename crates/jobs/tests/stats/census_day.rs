//! `relay_census_day` (docs/spec/statistics.md#relay-census-day).

use std::fmt::Write as _;

use bigbrotr_jobs::stats::health;
use bigbrotr_jobs::stats::rebuild;

use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

const NAME: &str = "relay_census_day";
/// The start of the round of the day `D`, Unix seconds.
const AT: u64 = T + 43_200;
/// The stated key of two relays, and that of one.
const TWO: &str = "abababababababababababababababababababababababababababababababab";
const ALONE: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

/// The columns of `checks` that a fixture sets beside its type, relay, time and status.
#[derive(Clone, Copy, Default)]
struct Check<'a> {
    kind: &'a str,
    host: u32,
    relay: u32,
    at: u64,
    status: &'a str,
    reason: &'a str,
    ip: &'a str,
    cdn: &'a str,
    v4: &'a str,
    v6: &'a str,
    port: u16,
    verify: &'a str,
    /// A byte that names the document, the certificate or the probe event of the row.
    of: u8,
    challenge: u8,
}

fn check<'a>(kind: &'a str, relay: u32, status: &'a str, reason: &'a str) -> Check<'a> {
    Check {
        kind,
        host: relay,
        relay,
        at: AT,
        status,
        reason,
        ..Check::default()
    }
}

/// An `ok` open to `ip` with the outcomes of the two families, and the `net` and `geo` rows of the address, each of the
/// edition `2026-11` of its database: it was looked up 40 days before, when it was new.
fn open<'a>(relay: u32, ip: &'a str, cdn: &'a str, (v4, v6): (&'a str, &'a str)) -> [Check<'a>; 3] {
    let of = |kind, relay| Check {
        host: 1,
        at: AT - 40 * DAY,
        ip,
        ..check(kind, relay, "ok", "")
    };
    let open = Check {
        host: relay,
        at: AT,
        cdn,
        v4,
        v6,
        ..of("open", relay)
    };
    [open, of("net", 0), of("geo", 0)]
}

async fn checks(rig: &Rig, rows: &[Check<'_>]) {
    let mut sql = "INSERT INTO checks (type, host, relay, at, round, method, status, reason, ip, cdn, tcp_v6, port, \
                   verify, ip_edition, doc, cert, probe_event, tcp_v4, auth_challenge) VALUES"
        .to_owned();
    let null = |has: bool, text: String| if has { text } else { "NULL".to_owned() };
    for c in rows {
        let byte = format!("repeat(char({}), 32)", c.of);
        let probe = ["write", "stored", "retained"].contains(&c.kind);
        let _ = write!(
            sql,
            " ('{}', {}, {}, {}, 1, 1, '{}', '{}', {}, '{}', '{}', {}, '{}', {}, {}, {}, {}, '{}', {}),",
            c.kind,
            c.host,
            c.relay,
            c.at,
            c.status,
            c.reason,
            null(!c.ip.is_empty(), format!("'{}'", c.ip)),
            c.cdn,
            c.v6,
            c.port,
            c.verify,
            null(
                ["net", "geo"].contains(&c.kind),
                format!("'{} 2026-11'", c.kind),
            ),
            null(c.kind == "nip11" && c.of > 0, byte.clone()),
            null(c.kind == "ssl", byte.clone()),
            null(probe, byte),
            c.v4,
            c.challenge,
        );
    }
    rig.ch(sql.trim_end_matches(',')).await;
}

/// A document that states `facts` and the key `key`, named by the byte `of`.
async fn document(rig: &Rig, of: u8, key: &str, facts: &str) {
    rig.ch(&format!(
        "INSERT INTO docs (sha256, body, facts, rule_version) \
         VALUES (repeat(char({of}), 32), '{{\"pubkey\":\"{key}\"}}', '{facts}', 1)"
    ))
    .await;
}

/// The round `round` of the census, five minutes from `at` on.
async fn round(rig: &Rig, round: u32, at: u64) {
    rig.ch(&format!(
        "INSERT INTO rounds (round, monitor, started, finished, canary, status) \
         VALUES ({round}, 1, {at}, {at} + 300, 'ok', 'ok')"
    ))
    .await;
}

/// The step of the health and then the day job, as maintain runs them, with the checkpoint of the day before.
async fn run(rig: &Rig) {
    health::run(rig.job(), after(D)).await.unwrap().unwrap();
    rig.checkpoint(NAME, D - 1, "ok").await;
    let report = rig.run(D).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

/// The rows of `scope` and the dims `dims`, all of them for none: dim, value, relays, counted, the addresses and those in
/// the CDN ranges.
async fn rows(rig: &Rig, scope: &str, dims: &[&str]) -> Vec<String> {
    let of_dims = if dims.is_empty() {
        String::new()
    } else {
        format!("AND dim IN ('{}')", dims.join("', '"))
    };
    rig.read(&format!(
        "SELECT dim, value, relays, counted, addresses, addresses_cdn FROM relay_census_day FINAL \
         WHERE scope = '{scope}' {of_dims} ORDER BY dim, value"
    ))
    .await
}

/// The relays beside 1 (`wss`), 2 (`wss`), the alias 3 of 1 and the pseudo relay 4: 5 is a Tor relay, 6 one behind a CDN,
/// 7 one with no document, 8 a `dormant` one and 9 one that answers on IPv6 alone, by its address and a port.
async fn eight(rig: &Rig) {
    rig.ch(
        "INSERT INTO relays (id, url, network, host, discovered_source) VALUES \
         (5, 'ws://five.onion', 'tor', 5, 'nip66'), (6, 'wss://six.example:8443/x', 'clearnet', 6, 'nip66'), \
         (7, 'wss://seven.example', 'clearnet', 7, 'lists'), (8, 'wss://eight.example', 'clearnet', 8, 'lists'), \
         (9, 'wss://[2001:db8::9]:444', 'clearnet', 9, 'lists')",
    )
    .await;
    let log: Vec<String> = [1, 2, 3, 5, 6, 7, 8, 9]
        .map(|relay| {
            let state = match relay {
                3 => "alias",
                8 => "dormant",
                _ => "active",
            };
            format!("({relay}, {T}, '', '{state}', 'up', '', 0, 'x', 0)")
        })
        .to_vec();
    rig.ch(&format!(
        "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, alias_of, reason, round) \
         VALUES {}",
        log.join(", ")
    ))
    .await;
    rig.ch("INSERT INTO ip_info (ip, edition, asn, country) VALUES \
         ('::ffff:192.0.2.1', 'net 2026-11', 100, ''), ('::ffff:192.0.2.1', 'geo 2026-11', NULL, 'DE'), \
         ('::ffff:192.0.2.1', 'net 2026-12', 999, ''), ('::ffff:192.0.2.1', 'geo 2026-12', NULL, 'XX'), \
         ('::ffff:192.0.2.6', 'net 2026-11', 300, ''), ('::ffff:192.0.2.6', 'geo 2026-11', NULL, 'US'), \
         ('2001:db8::9', 'net 2026-11', 100, ''), ('2001:db8::9', 'geo 2026-11', NULL, 'FR')")
        .await;
    rig.ch(
        "INSERT INTO certs (fingerprint, issuer_org, issuer_cn) VALUES \
            (repeat(char(1), 32), 'An issuer', 'R1'), (repeat(char(2), 32), '', 'R2')",
    )
    .await;
    round(rig, 1, AT).await;
    round(rig, 2, T + DAY).await;
}

// Property: every row of both scopes over eight relays: two names of software, a Tor relay, one on a CDN address in no
// country, one with no document, an alias that is counted in its canonical relay alone, two with no source, a `dormant` one that is in no row
// of the health, and one reached over IPv6 alone. The AS and the country are those of the edition of the check; the
// newest check that ran wins over one that was skipped; a handshake counts for the relays of its port, that of an IPv6
// host too; a check of 8 days ago and one of the next day are in no row, but the place of an address is that of its last
// look-up, however old; a relay whose IPv6 this host could not try is not counted; a second run writes the same rows. Source
// of truth: the rows written here, counted by hand.
#[tokio::test]
async fn relay_census_day_equals_direct() {
    let rig = Rig::new().await;
    eight(&rig).await;
    document(&rig, 1, TWO, r#"{"software":"strfry","version":"1.0"}"#).await;
    document(&rig, 2, ALONE, r#"{"software":"khatru"}"#).await;
    let nip11 = |relay, of| Check {
        of,
        ..check("nip11", relay, "ok", "")
    };
    let ssl = |host, port, verify, of| Check {
        host,
        port,
        verify,
        of,
        ..check("ssl", 0, "ok", "")
    };
    let mut rows_of = vec![
        nip11(1, 1),
        nip11(2, 2),
        nip11(5, 1),
        nip11(6, 1),
        nip11(9, 2),
        check("nip11", 7, "fail", "http"),
        ssl(1, 443, "ok", 1),
        ssl(6, 8443, "expired", 2),
        ssl(6, 443, "ok", 1),
        ssl(9, 444, "ok", 1),
        Check {
            v4: "timeout",
            v6: "timeout",
            ..check("open", 8, "fail", "timeout")
        },
        check("open", 5, "ok", ""),
        // No evidence: a check that did not run, and one with a fault of the census.
        Check {
            at: AT + 60,
            ..check("read", 1, "skip", "monitor")
        },
        Check {
            at: AT + 60,
            ..check("read", 2, "unknown", "monitor")
        },
        check("read", 7, "fail", "timeout"),
        // In no row: too old, and of the next day.
        Check {
            at: T - 8 * DAY,
            ..check("write", 1, "ok", "")
        },
        Check {
            at: T + DAY,
            ..check("write", 2, "ok", "")
        },
    ];
    rows_of.extend([1, 2, 5, 6, 9].map(|relay| check("read", relay, "ok", "")));
    // 1 has no address of IPv6, and to that of 2 this host has no route.
    rows_of.extend(open(1, "::ffff:192.0.2.1", "", ("ok", "")));
    rows_of.extend(open(2, "::ffff:192.0.2.1", "", ("ok", "monitor")));
    rows_of.extend(open(3, "2001:db8::9", "", ("", "ok")));
    rows_of.extend(open(6, "::ffff:192.0.2.6", "edge", ("ok", "ok")));
    rows_of.extend(open(9, "2001:db8::9", "", ("port-closed", "ok")));
    checks(&rig, &rows_of).await;
    run(&rig).await;

    // The relays 7 and 8 did not answer, and only the rows of `ends` count one of them.
    let same = [
        "asn 100 3 4 2 0".to_owned(),
        "asn 300 1 4 0 1".to_owned(),
        "cdn edge 1 4 0 1".to_owned(),
        "country DE 2 4 1 0".to_owned(),
        "country FR 1 4 1 0".to_owned(),
        "country cdn 1 4 0 1".to_owned(),
        format!("operator {TWO} 3 5 1 1"),
        format!("operator {ALONE} 2 5 2 0"),
        "operator_relays 2 1 2 2 0".to_owned(),
        "operator_relays 3 1 2 1 1".to_owned(),
        "retention_declared no 5 5 2 1".to_owned(),
        "software khatru 2 5 2 0".to_owned(),
        "software strfry 3 5 1 1".to_owned(),
        "tls_issuer An issuer 2 3 2 0".to_owned(),
        "tls_issuer R2 1 3 0 1".to_owned(),
        "tls_verify expired 1 3 0 1".to_owned(),
        "tls_verify ok 2 3 2 0".to_owned(),
        "version strfry 1.0 3 5 1 1".to_owned(),
    ];
    let known = [
        "all  7 7 2 1",
        "health up 6 6 2 1",
        "ipv6 no 2 4 1 0",
        "ipv6 yes 2 4 1 1",
        "network clearnet 6 7 2 1",
        "network tor 1 7 0 0",
        "nip_tested 11 5 6 2 1",
        "read ok 5 6 2 1",
        "read timeout 1 6 0 0",
        "source lists 3 7 1 0",
        "source nip66 2 7 0 1",
        "state active 6 7 2 1",
        "state dormant 1 7 0 0",
    ];
    let answered = [
        "all  5 5 2 1",
        "health up 5 5 2 1",
        "ipv6 no 1 3 1 0",
        "ipv6 yes 2 3 1 1",
        "network clearnet 4 5 2 1",
        "network tor 1 5 0 0",
        "nip_tested 11 5 5 2 1",
        "read ok 5 5 2 1",
        "source lists 1 5 1 0",
        "source nip66 2 5 0 1",
        "state active 5 5 2 1",
    ];
    for (scope, ends) in [("known", &known[..]), ("answered", &answered[..])] {
        let mut expected = same.to_vec();
        expected.extend(ends.iter().map(|&row| row.to_owned()));
        expected.sort();
        let mut found = rows(&rig, scope, &[]).await;
        found.sort();
        assert_eq!(found, expected, "{scope}");
    }
    let whole = "SELECT * FROM relay_census_day FINAL ORDER BY scope, dim, value";
    let first = rig.read(whole).await;
    run(&rig).await;
    assert_eq!(rig.read(whole).await, first);
}

// Property: what a relay states and what a check measured are never one row: a relay whose document says that it needs
// no `AUTH` and whose `read` failed with `auth-required` is in no row of `requires`, in the row of that reason of `read`
// and in the row 42 of `nip_tested`. The write of the probe and its read-back are two values, and the second is that of the
// newest event with an answer a day later, not of the event of today: an event that is `missing` at once and found later
// says so, and one of which the later read gave no answer is known by its first read alone. Source of truth: docs/spec/statistics.md#relay-census-day, docs/spec/census.md#write-probe.
#[tokio::test]
async fn declared_and_measured_apart() {
    let rig = Rig::new().await;
    eight(&rig).await;
    document(
        &rig,
        1,
        ALONE,
        r#"{"limitation":{"auth_required":false,"payment_required":true,"min_pow_difficulty":0}}"#,
    )
    .await;
    let probe = |kind, relay, status, reason| Check {
        of: 7,
        ..check(kind, relay, status, reason)
    };
    let before = |kind, relay, status, reason| Check {
        at: AT - DAY,
        ..probe(kind, relay, status, reason)
    };
    checks(
        &rig,
        &[
            Check {
                of: 1,
                ..check("nip11", 1, "ok", "")
            },
            Check {
                challenge: 1,
                ..check("read", 1, "fail", "auth-required")
            },
            probe("write", 1, "ok", "after-auth"),
            before("stored", 1, "fail", "missing"),
            probe("retained", 1, "ok", ""),
            probe("write", 2, "ok", ""),
            before("stored", 2, "ok", ""),
            probe("retained", 2, "ok", ""),
            Check {
                of: 8,
                ..probe("stored", 2, "fail", "missing")
            },
            probe("write", 5, "ok", ""),
            before("stored", 5, "ok", ""),
            probe("retained", 5, "fail", "replaced"),
            probe("write", 6, "ok", ""),
            probe("stored", 6, "fail", "missing"),
            probe("write", 7, "fail", "pow"),
            probe("write", 9, "ok", ""),
            before("stored", 9, "ok", ""),
            probe("retained", 9, "fail", "missing"),
        ],
    )
    .await;
    run(&rig).await;
    assert_eq!(
        rows(&rig, "known", &["requires", "read", "write", "nip_tested"]).await,
        [
            "nip_tested 11 1 1 0 0",
            "nip_tested 42 1 1 0 0",
            "read auth-required 1 1 0 0",
            "requires payment 1 1 0 0",
            "write not readable yet 1 6 0 0",
            "write ok 4 6 0 0",
            "write ok after-auth 1 6 0 0",
            "write pow 1 6 0 0",
            "write stored 1 6 0 0",
            "write stored, gone after 24 h 1 6 0 0",
            "write stored, kept 24 h 1 6 0 0",
            "write stored, readable late 1 6 0 0",
        ]
    );
}

// Property: a relay that declares ten NIPs is in ten rows, each over the relays with a document, and once in `all`; a
// document with no software is in that denominator and in no row of `software`, and a long name is cut at 64 characters; a key that two relays state has a row, a
// key of one relay none of its own. The headline `relays_answered` is the row `all` of the relays that answered. Source
// of truth: the documents written here.
#[tokio::test]
async fn multi_valued() {
    let rig = Rig::new().await;
    eight(&rig).await;
    document(
        &rig,
        1,
        TWO,
        r#"{"software":"strfry","declared_nips":[1,2,4,9,11,22,28,40,70,77]}"#,
    )
    .await;
    document(&rig, 2, TWO, r#"{"declared_nips":[1]}"#).await;
    document(
        &rig,
        3,
        ALONE,
        &format!(
            r#"{{"software":"{}","declared_nips":[],"retention":[{{"time":3600}}]}}"#,
            "é".repeat(300)
        ),
    )
    .await;
    let mut of: Vec<Check<'_>> = [(1, 1), (2, 2), (6, 3)]
        .map(|(relay, of)| Check {
            of,
            ..check("nip11", relay, "ok", "")
        })
        .to_vec();
    of.extend(open(1, "::ffff:192.0.2.1", "", ("ok", "")));
    of.push(check("read", 1, "ok", ""));
    checks(&rig, &of).await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    run(&rig).await;

    let nips = rows(&rig, "known", &["nip_declared"]).await;
    assert_eq!(nips.len(), 10, "{nips:?}");
    assert_eq!(nips[0], "nip_declared 1 2 3 1 0");
    assert!(
        nips[1..].iter().all(|row| row.ends_with(" 1 3 1 0")),
        "{nips:?}"
    );
    assert_eq!(
        rows(
            &rig,
            "known",
            &[
                "all",
                "operator",
                "operator_relays",
                "retention_declared",
                "software"
            ]
        )
        .await,
        [
            "all  7 7 1 0".to_owned(),
            "operator  1 3 0 0".to_owned(),
            format!("operator {TWO} 2 3 1 0"),
            "operator_relays 1 1 2 0 0".to_owned(),
            "operator_relays 2 1 2 1 0".to_owned(),
            "retention_declared no 2 3 1 0".to_owned(),
            "retention_declared yes 1 3 0 0".to_owned(),
            "software strfry 1 3 1 0".to_owned(),
            format!("software {} 1 3 0 0", "é".repeat(64)),
        ]
    );
    let headline = "SELECT toString(start), value FROM headline_log WHERE name = 'relays_answered'";
    assert_eq!(rig.read(headline).await, ["2026-12-09 1"]);
}

// Property: the step of a day waits for the round that ran at its end, as the health of the day does, and then writes it
// once; a day on which no relay answered has the row `all` of the relays that answered, with 0. The rebuild is asked for
// once the health has a day, not before. Source of truth: docs/spec/statistics.md#reach-cut and #relay-census-day.
#[tokio::test]
async fn day_after_its_round() {
    let rig = Rig::new().await;
    round(&rig, 1, AT).await;
    let answered = "SELECT day, relays, counted FROM relay_census_day FINAL WHERE scope = 'answered' AND dim = 'all'";
    let trigger = async || rebuild::trigger(rig.job(), after(D), ONE).await.unwrap();
    assert!(
        trigger().await.is_none(),
        "the day has not ended for the census"
    );
    assert_eq!(
        health::run(rig.job(), after(D - 1)).await.unwrap(),
        Some(vec![])
    );

    round(&rig, 2, T + DAY - 100).await;
    let built: Vec<_> = trigger()
        .await
        .unwrap()
        .ended
        .iter()
        .map(|t| t.table)
        .collect();
    assert_eq!(built, ["relay_reach"], "the health had no day");
    let done = "SELECT done_ins FROM derived_state FINAL WHERE tbl = 'relay_health_day'";
    assert_eq!(
        rig.read(done).await,
        [D.to_string()],
        "the rebuild counted it"
    );
    let built: Vec<_> = trigger()
        .await
        .unwrap()
        .ended
        .iter()
        .map(|t| t.table)
        .collect();
    assert_eq!(built, [NAME]);
    let row = ["2026-12-09 0 0"];
    assert_eq!(rig.read(answered).await, row);
    rig.checkpoint(NAME, D - 1, "ok").await;
    assert_eq!(rig.run(D).await.days.len(), 1);
    assert_eq!(rig.read(answered).await, row);
    assert!(rig.run(D).await.days.is_empty());
}
