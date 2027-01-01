//! The counts of 24 h and per network of `status census` (docs/spec/census.md#reading) at `T0`, on rows inserted here.

use bigbrotr_census::canary::Pools;
use bigbrotr_census::status::{self, Outward};
use bigbrotr_core::doc::Verdict;
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::url::canonical;
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::pg::rows::own_events::{self, OwnEvent, Publication, Try};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::world::{self, DAY, HOUR, T0};

/// The start of the 24 h: a row at it counts, one a millisecond before does not.
const EDGE: i64 = T0 - DAY;

/// The document of the census user at `T0`, as `--json` gives it.
async fn document(db: &TempDb, outward: &Outward) -> Value {
    document_of(db, outward, &Relays::Discovered).await
}

/// `document` of an installation that measures `relays`.
async fn document_of(db: &TempDb, outward: &Outward, relays: &Relays) -> Value {
    let store = db.store_as("census").await;
    db.census_measures(world::at(T0)).await;
    let networks = bigbrotr_core::url::Network::ALL;
    let read = store.census_status(relays, &networks, world::at(T0), false);
    let read = read.await.unwrap();
    let mut pools = Pools::new(&[], &[]);
    let beside = status::beside(&store, &read, &mut pools, (outward, relays), T0)
        .await
        .unwrap();
    serde_json::to_value(status::document(
        &read,
        &beside,
        true,
        Some(Verdict::ok()),
        T0,
    ))
    .unwrap()
}

async fn pg(db: &TempDb, sql: &str) {
    db.postgres().batch_execute(sql).await.unwrap();
}

/// The numbers of the one row of `sql`.
async fn numbers(db: &TempDb, sql: &str) -> Vec<i64> {
    let row = db.postgres().query_one(sql, &[]).await.unwrap();
    (0..row.len()).map(|i| row.get(i)).collect()
}

/// A time in ms as PostgreSQL text.
fn at(ms: i64) -> String {
    format!("(timestamptz 'epoch' + {ms} * interval '1 millisecond')")
}

/// A `relay` row on a host of its own.
fn relay(id: u32, url: &str, network: &str, state: &str, health: &str, discovered: i64) -> String {
    let when = at(discovered);
    let alias_of = if state == "alias" { "1" } else { "NULL" };
    format!(
        "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES ({id}, 'h{id}', '{network}'); \
         INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, alias_of, discovered_at, \
           discovered_source) OVERRIDING SYSTEM VALUE \
         VALUES ({id}, '{url}', 1, {id}, '{network}', '{state}', '{health}', {when}, {alias_of}, {when}, 'seed');"
    )
}

/// A `checks` row: type, relay, time, `method`, status and `ms`.
type Row = (&'static str, u32, i64, u8, &'static str, Option<u32>);

async fn checks(db: &TempDb, rows: &[Row]) {
    let rows: Vec<String> = rows
        .iter()
        .map(|(kind, relay, at, method, status, ms)| {
            let ms = ms.map_or("NULL".to_owned(), |ms| ms.to_string());
            format!(
                "('{kind}', {relay}, {relay}, fromUnixTimestamp64Milli({at}), 1, 1, {method}, '{status}', {ms})"
            )
        })
        .collect();
    let sql = format!(
        "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, ms) VALUES {}",
        rows.join(", ")
    );
    db.clickhouse().query(&sql).execute().await.unwrap();
}

// Property: one item per network that has relays, clearnet first: its `active` relays by health with the one that
// refuses this installation for 7 days as `unknown` and in `refusing`, its `dormant` relays, and the median `ms` of the
// `ok` census `open` rows of 24 h of these relays. Of an even number of rows it is the lower one of the middle, a
// measured value; a row at the edge of the 24 h counts, an older, failed, untimed or collect row, a `read`, and a row
// of an alias or of a blocked relay do not; with relays and no such row it is null. A network with only an alias has no
// item, and a database with no relay has no item at all. The counts of the items add up to those of the document.
// Source of truth: docs/spec/census.md#reading, the SQL of this test, and the medians worked out here by hand.
#[tokio::test]
async fn networks() {
    let db = TempDb::new().await;
    let off = Outward::default();
    assert_eq!(document(&db, &off).await["networks"], json!([]));

    let onion = "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";
    let i2p = format!("ws://{}.b32.i2p", "a".repeat(52));
    let mut sql = String::new();
    for (id, state, health) in [
        (1, "active", "up"),
        (2, "active", "up"),
        (3, "active", "up"),
        (4, "active", "down"),
        (5, "active", "unknown"),
        (6, "dormant", "unknown"),
        (7, "excluded", "unknown"),
        (8, "alias", "unknown"),
    ] {
        let url = format!("wss://r{id}.example.com");
        sql += &relay(id, &url, "clearnet", state, health, EDGE);
    }
    for (id, state, health) in [
        (11, "active", "up"),
        (12, "active", "up"),
        (13, "active", "up"),
        (14, "active", "down"),
        (15, "dormant", "unknown"),
        (16, "dormant", "unknown"),
    ] {
        sql += &relay(id, &format!("{onion}/{id}"), "tor", state, health, EDGE);
    }
    sql += &relay(21, &i2p, "i2p", "dormant", "unknown", EDGE);
    sql += &relay(31, "ws://x.loki", "loki", "alias", "unknown", EDGE);
    // 2 refuses for 8 days, 12 for 6.
    for (id, days) in [(2, 8), (12, 6)] {
        sql += &format!(
            "INSERT INTO relay_status (relay_url_id, at, socket, attempts, refused_since) \
             VALUES ({id}, {}, 'refused', 0, {});",
            at(T0),
            at(T0 - days * DAY)
        );
    }
    pg(&db, &sql).await;
    checks(
        &db,
        &[
            ("open", 1, EDGE, 1, "ok", Some(400)),
            ("open", 1, T0 - HOUR, 1, "ok", Some(100)),
            ("open", 3, T0 - HOUR, 1, "ok", Some(200)),
            ("open", 4, T0 - 23 * HOUR, 1, "ok", Some(300)),
            ("open", 1, EDGE - 1, 1, "ok", Some(1)),
            ("open", 1, T0 - 2 * HOUR, 1, "fail", Some(2)),
            ("open", 1, T0 - 3 * HOUR, 1, "ok", None),
            ("open", 1, T0 - 4 * HOUR, 128, "ok", Some(3)),
            ("read", 1, T0 - HOUR, 1, "ok", Some(4)),
            ("open", 7, T0 - HOUR, 1, "ok", Some(5)),
            ("open", 8, T0 - HOUR, 1, "ok", Some(6)),
            ("open", 11, T0 - HOUR, 1, "ok", Some(1_910)),
            ("open", 13, T0 - HOUR, 1, "ok", Some(3_000)),
            ("open", 14, T0 - HOUR, 1, "ok", Some(900)),
            ("open", 21, EDGE - 1, 1, "ok", Some(7)),
            ("open", 21, T0 - HOUR, 1, "fail", Some(8)),
        ],
    )
    .await;

    let doc = document(&db, &off).await;
    let mut want = Vec::new();
    for (network, p50) in [("clearnet", Some(200)), ("tor", Some(1_910)), ("i2p", None)] {
        let refuses = format!(
            "EXISTS (SELECT FROM relay_status s WHERE s.relay_url_id = r.id AND s.refused_since <= {})",
            at(T0 - 7 * DAY)
        );
        let active = |health: &str| {
            format!(
                "count(*) FILTER (WHERE state = 'active' AND CASE WHEN {refuses} THEN 'unknown' ELSE health END = '{health}')"
            )
        };
        let sql = format!(
            "SELECT {}, {}, {}, count(*) FILTER (WHERE state = 'active' AND {refuses}), \
               count(*) FILTER (WHERE state = 'dormant') FROM relay_url r WHERE network = '{network}'",
            active("up"),
            active("down"),
            active("unknown")
        );
        let n = numbers(&db, &sql).await;
        want.push(json!({
            "network": network, "up": n[0], "down": n[1], "unknown": n[2], "refusing": n[3], "dormant": n[4],
            "open_p50_ms": p50,
        }));
    }
    assert_eq!(doc["networks"], Value::Array(want));
    assert_eq!(
        doc["networks"][0],
        json!({
            "network": "clearnet", "up": 2, "down": 1, "unknown": 2, "refusing": 1, "dormant": 1,
            "open_p50_ms": 200,
        })
    );
    let sum = |key: &str| -> u64 {
        let items = doc["networks"].as_array().unwrap();
        items.iter().map(|n| n[key].as_u64().unwrap()).sum()
    };
    for (state, health, key) in [
        ("active", "up", "up"),
        ("active", "down", "down"),
        ("active", "unknown", "unknown"),
        ("dormant", "unknown", "dormant"),
    ] {
        let relays = doc["relays"].as_array().unwrap();
        let of: Vec<&Value> = relays
            .iter()
            .filter(|r| r["state"] == state && r["health"] == health)
            .collect();
        assert_eq!(of.len(), 1, "{doc}");
        assert_eq!(of[0]["relays"], sum(key), "{doc}");
    }
    assert_eq!(doc["active"]["refusing"], sum("refusing"));
}

// Property: over the 24 h before the read, `discovered` is the relays and the candidates first seen (not the
// placeholder of an import), `validated` the log rows with that reason, `aliases_found` the rows to `alias` of an
// alias test or a re-test, also when a later row undid one, never those of the operator; `went_down` the changes of
// health to `down` and `came_back` those from `down` to `up`: a relay that does both twice counts twice, one that was
// down since before comes back with no new `down`, a row that changes the round outcome of a relay already `down` is
// neither, nor is one that answers again after a failed round. A row at the edge counts, one before it does not. A database
// with no relay has zeros. `no_relay_30d` sums the URLs that became `expired` on the 30 UTC days up to the one of the
// read, over the networks, by reason, the most frequent first. Source of truth: docs/spec/census.md#reading, the SQL of
// this test (`lag` over the whole log), and the counts worked out here by hand.
#[tokio::test]
async fn last_24h() {
    let db = TempDb::new().await;
    let off = Outward::default();
    assert_eq!(
        document(&db, &off).await["last_24h"],
        json!({"discovered": 0, "validated": 0, "aliases_found": 0, "went_down": 0, "came_back": 0})
    );
    assert_eq!(document(&db, &off).await["no_relay_30d"], json!([]));

    let ago = |hours: i64| T0 - hours * HOUR;
    let mut sql = String::new();
    for (id, discovered) in [
        (1, ago(23)),
        (2, EDGE),
        (3, EDGE - 1),
        (4, ago(25)),
        (5, ago(25)),
        (6, ago(25)),
    ] {
        let url = format!("wss://r{id}.example.com");
        sql += &relay(id, &url, "clearnet", "active", "up", discovered);
    }
    sql += &format!(
        "INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
           discovered_source) OVERRIDING SYSTEM VALUE \
         VALUES (7, 'import:x', 1, NULL, 'import', 'dormant', 'unknown', {0}, {0}, 'import:7');",
        at(ago(1))
    );
    for (name, status, discovered) in [
        ("a", "waiting", ago(23)),
        ("b", "expired", ago(23)),
        ("c", "waiting", ago(25)),
    ] {
        sql += &format!(
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             VALUES ('wss://{name}.example.com', 'clearnet', {0}, 'seed', {0}, '{status}');",
            at(discovered)
        );
    }
    for (relay, at_ms, state, health, outcome, reason) in [
        (1, ago(24) + 1, "active", "unknown", "", "validated"),
        (1, ago(22), "active", "down", "failed", "round"),
        (1, ago(21), "active", "up", "answered", "round"),
        (1, ago(10), "active", "down", "failed", "round"),
        (1, ago(9), "active", "up", "answered", "round"),
        // Validated and down before the 24 h, back in them.
        (2, ago(30), "active", "unknown", "", "validated"),
        (2, EDGE - 1, "active", "down", "failed", "round"),
        (2, ago(20), "active", "up", "answered", "round"),
        (2, ago(4), "active", "up", "failed", "round"),
        (2, ago(3), "active", "up", "answered", "round"),
        // Down since before: only the outcome changes, then the state.
        (3, ago(30), "active", "down", "failed", "round"),
        (3, ago(5), "active", "down", "refused", "round"),
        (3, ago(4), "active", "down", "failed", "round"),
        (3, ago(2), "dormant", "unknown", "failed", "down-7d"),
        // The first row of the relay, at the edge.
        (4, EDGE, "active", "down", "failed", "round"),
        // Found, undone, found again; an alias of the operator, and one found before the 24 h.
        (5, ago(8), "alias", "unknown", "", "alias-test"),
        (5, ago(7), "active", "unknown", "", "alias-retest"),
        (5, ago(6), "alias", "unknown", "", "alias-retest"),
        (6, ago(25), "alias", "unknown", "", "alias-test"),
        (6, ago(3), "alias", "unknown", "", "operator"),
    ] {
        let alias_of = if state == "alias" { "1" } else { "NULL" };
        sql += &format!(
            "INSERT INTO relay_state_log (relay_url_id, at, to_state, health, round_outcome, alias_of, reason) \
             VALUES ({relay}, {}, '{state}', '{health}', nullif('{outcome}', ''), {alias_of}, '{reason}');",
            at(at_ms)
        );
    }
    for (days_ago, network, reason, urls) in [
        (0, "clearnet", "timeout", 2),
        (29, "tor", "timeout", 3),
        (3, "clearnet", "no-name", 7),
        (3, "clearnet", "http 404", 5),
        (30, "clearnet", "no-name", 100),
    ] {
        sql += &format!(
            "INSERT INTO candidate_day VALUES (({} AT TIME ZONE 'UTC')::date - {days_ago}, '{network}', '{reason}', \
               {urls});",
            at(T0)
        );
    }
    pg(&db, &sql).await;
    assert_eq!(
        document(&db, &off).await["no_relay_30d"],
        json!([
            {"reason": "no-name", "urls": 7},
            {"reason": "http 404", "urls": 5},
            {"reason": "timeout", "urls": 5},
        ])
    );

    let n = numbers(
        &db,
        &format!(
            "WITH log AS (SELECT *, lag(health) OVER (PARTITION BY relay_url_id ORDER BY at) AS was FROM relay_state_log) \
             SELECT (SELECT count(*) FROM (SELECT discovered_at FROM relay_url WHERE network <> 'import' \
                       UNION ALL SELECT discovered_at FROM candidate) AS d WHERE discovered_at >= {0}), \
               count(*) FILTER (WHERE reason = 'validated'), \
               count(*) FILTER (WHERE to_state = 'alias' AND reason LIKE 'alias-%'), \
               count(*) FILTER (WHERE health = 'down' AND coalesce(was, '') <> 'down'), \
               count(*) FILTER (WHERE health = 'up' AND was = 'down') FROM log WHERE at >= {0}",
            at(EDGE)
        ),
    )
    .await;
    assert_eq!(n, [4, 1, 2, 3, 3]);
    assert_eq!(
        document(&db, &off).await["last_24h"],
        json!({
            "discovered": n[0], "validated": n[1], "aliases_found": n[2], "went_down": n[3], "came_back": n[4],
        })
    );
}

// Property: each of the write probe and publication that is off says so and has no count, also with rows of a time
// when it was on; on, it has a count of each, 0 with no row. The probe counts the relays with a `write` row of 24 h
// and these rows by status, never a read-back. Publication counts the NIP-66 events kept now, of any age, their sends
// answered `OK true`, and those that wait: not one of an event past its end; and the same by relay, the one with the
// most refused sends first. An event that a newer one replaced and a 30166 that expired are in no count, nor are their
// acknowledged sends, nor the events of a NIP-85 service key. Source of truth: docs/spec/census.md#reading,
// docs/spec/nip66.md#own-events, the SQL of this test, and the counts worked out by hand.
#[tokio::test]
async fn probe_and_publish() {
    let db = TempDb::new().await;
    let on = |probe, publish| Outward {
        probe,
        publish,
        collects: true,
        ..Outward::default()
    };
    let no_probe = json!({
        "on": false, "relays_24h": null, "ok_24h": null, "fail_24h": null, "skip_24h": null, "unknown_24h": null,
    });
    let no_publish = json!({
        "on": false, "events": null, "acknowledged": null, "waiting": null, "not_announced": null, "relays": [],
    });
    let none = document(&db, &on(true, true)).await;
    assert_eq!(
        none["probe"],
        json!({
            "on": true, "relays_24h": 0, "ok_24h": 0, "fail_24h": 0, "skip_24h": 0, "unknown_24h": 0,
        })
    );
    assert_eq!(
        none["publish"],
        json!({
            "on": true, "events": 0, "acknowledged": 0, "waiting": 0, "not_announced": 0, "relays": [],
        })
    );

    checks(
        &db,
        &[
            ("write", 1, EDGE, 1, "ok", Some(80)),
            ("write", 1, T0 - HOUR, 1, "ok", Some(90)),
            ("write", 2, T0 - 2 * HOUR, 1, "ok", Some(70)),
            ("write", 2, T0 - HOUR, 1, "fail", Some(70)),
            ("write", 3, T0 - HOUR, 1, "skip", None),
            ("write", 4, T0 - HOUR, 1, "unknown", None),
            ("write", 5, EDGE - 1, 1, "ok", Some(60)),
            ("stored", 1, T0 - HOUR, 1, "ok", Some(50)),
            ("retained", 6, T0 - HOUR, 1, "ok", Some(50)),
        ],
    )
    .await;
    // The events by the functions that the census writes them with: each with its tries, `None` for none yet.
    let (identity, service, probe_key) = (1, 2, 3);
    let pg = db.postgres();
    let put = async |key: u8, addr: &str, n: u8, signed: i64, tries: &[Option<Try>]| {
        let e = OwnEvent {
            publication: match key == service {
                true => Publication::Nip85,
                false => Publication::Nip66,
            },
            pubkey: [key; 32],
            addr: addr.to_owned(),
            id: [n; 32],
            kind: addr.split(':').next().unwrap().parse().unwrap(),
            created_at: signed / 1_000,
            event: b"x".to_vec(),
            // The sends of a NIP-66 event give up 8 h after it, those of a NIP-85 event never.
            send_until: (key != service).then(|| world::at(signed + 8 * HOUR)),
        };
        let relays: Vec<String> = (0..tries.len())
            .map(|i| format!("wss://p{i}.example.com"))
            .collect();
        assert!(own_events::put(pg, &e, &relays).await.unwrap());
        for (relay, done) in relays.iter().zip(tries) {
            if let Some(done) = done {
                let tried =
                    own_events::tried(pg, &e.id, relay, "blocked: members only", *done).await;
                assert!(tried.unwrap());
            }
        }
    };
    let sent = |at| Some(Try::Sent(world::at(at)));
    let again = |at| Some(Try::Again(world::at(at)));
    // Kept for 30 days, its second send given up; and one whose sends give up at the read.
    let old = T0 - 30 * DAY;
    put(identity, "10166:", 1, old, &[sent(old), again(old)]).await;
    put(identity, "10002:", 2, T0 - 8 * HOUR, &[again(T0 - 1)]).await;
    // Replaced by the event of the next hour; and expired. Each had an acknowledged send.
    put(
        identity,
        "30166:a",
        3,
        T0 - 2 * HOUR,
        &[sent(T0 - 2 * HOUR), None],
    )
    .await;
    let tries = [sent(T0 - HOUR), None, again(T0 + HOUR)];
    put(identity, "30166:a", 4, T0 - HOUR, &tries).await;
    put(
        identity,
        "30166:b",
        5,
        T0 - 4 * HOUR,
        &[sent(T0 - 4 * HOUR), again(T0)],
    )
    .await;
    let before = (T0 - 3 * HOUR) / 1_000;
    let expired = own_events::expire(pg, 30_166, before).await;
    assert_eq!(expired.unwrap(), 1);
    // A NIP-85 publication, which no count holds, and the profile of the probe key, which is of NIP-66.
    put(service, "0:", 6, T0 - HOUR, &[sent(T0 - HOUR), None]).await;
    put(service, "30382:k", 7, T0 - HOUR, &[sent(T0 - HOUR), None]).await;
    put(probe_key, "0:", 8, T0 - HOUR, &[sent(T0 - HOUR), None]).await;

    let doc = document(&db, &on(false, false)).await;
    assert_eq!((&doc["probe"], &doc["publish"]), (&no_probe, &no_publish));

    let rows = async |what: &str| {
        let sql = format!(
            "SELECT {what} FROM checks WHERE type = 'write' AND at >= fromUnixTimestamp64Milli({EDGE})"
        );
        db.clickhouse()
            .query(&sql)
            .fetch_one::<u64>()
            .await
            .unwrap()
    };
    let probe = json!({
        "on": true, "relays_24h": rows("count(DISTINCT relay)").await,
        "ok_24h": rows("countIf(status = 'ok')").await, "fail_24h": rows("countIf(status = 'fail')").await,
        "skip_24h": rows("countIf(status = 'skip')").await, "unknown_24h": rows("countIf(status = 'unknown')").await,
    });
    assert_eq!(
        probe,
        json!({
            "on": true, "relays_24h": 4, "ok_24h": 3, "fail_24h": 1, "skip_24h": 1, "unknown_24h": 1,
        })
    );
    let doc = document(&db, &on(true, false)).await;
    assert_eq!((&doc["probe"], &doc["publish"]), (&probe, &no_publish));

    let n = numbers(
        &db,
        &format!(
            "SELECT (SELECT count(*) FROM own_events WHERE pubkey IN ({keys})), \
               count(*) FILTER (WHERE sent_at IS NOT NULL), \
               count(*) FILTER (WHERE sent_at IS NULL AND send_until > {}) \
             FROM own_event_send s JOIN own_events e ON e.id = s.event WHERE pubkey IN ({keys})",
            at(T0),
            keys = "decode(repeat('01', 32), 'hex'), decode(repeat('03', 32), 'hex')"
        ),
    )
    .await;
    assert_eq!(n, [4, 3, 3]);
    let of = |i: u8, [taken, refused, untried]: [u64; 3]| {
        let is_refused = refused > 0;
        json!({
            "relay": format!("wss://p{i}.example.com"), "taken": taken, "refused": refused, "untried": untried,
            "answer": is_refused.then_some("blocked: members only"),
            "next_try_ms": is_refused.then_some(T0 + HOUR),
        })
    };
    let relays = [of(2, [0, 1, 0]), of(0, [3, 0, 0]), of(1, [0, 0, 2])];
    let doc = document(&db, &on(false, true)).await;
    assert_eq!(
        (&doc["probe"], &doc["publish"]),
        (
            &no_probe,
            &json!({
                "on": true, "events": n[0], "acknowledged": n[1], "waiting": n[2], "not_announced": 0,
                "relays": relays,
            })
        )
    );
}

// status::census_not_announced. Property: on a host with 100 `active` relays, where a check comes less often than every
// 2 h, publication says nothing of the 68 to which collect holds no live socket; with collect stopped, and with every
// kind at `skip`, of none of the 100, whatever the rows say; a relay on a host of its own is announced each time. With a
// list, no relay outside it is announced, whatever its host.
// Source of truth: docs/spec/nip66.md#cadence and docs/spec/census.md#host-part, the rows of this test.
#[tokio::test]
async fn census_not_announced() {
    let db = TempDb::new().await;
    let when = at(T0 - DAY);
    pg(
        &db,
        &format!(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES (1, 'many.example', 'clearnet'); \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             SELECT i, 'wss://many.example/' || i, 1, 1, 'clearnet', 'active', 'up', {when}, {when}, 'seed' \
             FROM generate_series(1, 100) i; \
             INSERT INTO relay_status (relay_url_id, at, socket, attempts) \
             SELECT i, {when}, CASE WHEN i <= 32 THEN 'connected' ELSE 'revisit' END, 1 \
             FROM generate_series(1, 100) i;"
        ),
    )
    .await;
    let alone = relay(
        101,
        "wss://alone.example",
        "clearnet",
        "active",
        "up",
        T0 - DAY,
    );
    pg(&db, &alone).await;
    let outward = |collects| Outward {
        publish: true,
        collects,
        ..Outward::default()
    };
    let silent = async |collects| {
        let doc = document(&db, &outward(collects)).await;
        doc["publish"]["not_announced"].as_u64().unwrap()
    };
    assert_eq!(silent(true).await, 100, "no tick of collect");
    let tick = |at_ms: i64| {
        format!(
            "INSERT INTO governor (id, at, credit, cap, live, bulk, guard, delayed, rejected, disk_free, wanted, reason, \
               stages) \
             VALUES (1, {}, 0, 0, 'reading', 'may_start', 'none', 0, 0, 0, 0, '', '{{\"collect\": {{\"at_ms\": {at_ms}}}}}') \
             ON CONFLICT (id) DO UPDATE SET stages = EXCLUDED.stages",
            at(at_ms)
        )
    };
    pg(&db, &tick(T0 - 10_000)).await;
    assert_eq!(silent(true).await, 68);
    assert_eq!(silent(false).await, 100, "every kind at skip");
    pg(&db, &tick(T0 - 31_000)).await;
    assert_eq!(silent(true).await, 100, "collect stopped");
    let mine = Outward {
        own_hosts: OwnHosts::new(["many.example".to_owned()]),
        ..outward(true)
    };
    let doc = document(&db, &mine).await;
    assert_eq!(doc["publish"]["not_announced"], 0, "a host of the user");
    let list = Relays::List(vec![canonical("wss://many.example/7").unwrap()]);
    let doc = document_of(&db, &mine, &list).await;
    assert_eq!(
        doc["publish"]["not_announced"], 100,
        "one of the 101 is in the list"
    );
    assert!(document(&db, &Outward::default()).await["publish"]["not_announced"].is_null());
}
