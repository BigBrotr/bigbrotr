//! The names of the vocabulary in the documents that `lookup` fills (docs/spec/README.md#vocabulary): what
//! `bigbrotr event <id> --json` and `bigbrotr relay show <url> --json` print, key by key, against the test's own SQL
//! on the rows that it writes.

use bigbrotr_core::EventId;
use bigbrotr_core::nip19::Input;
use bigbrotr_store::lookup;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::fixture::{self, Ev, Rec, Sg, Ss, hex_of};
use crate::world::{self, Chk, DAY, HOUR, MIN, NOW, R, Ses, Status, discovered, registry, url};

/// `session`, a NIP-77 one whose lists held `remote_ids` ids.
fn listed(session: Ses, remote_ids: u64) -> Ses {
    Ses {
        remote_ids,
        ..session
    }
}

/// One row of numbers read as the administrator. A subquery is Nullable to the engine; a `NULL` would come back as
/// 2^64 - 1, which is no count of the fixture.
async fn numbers(db: &TempDb, select: &str) -> Vec<u64> {
    db.clickhouse()
        .query_raw(&format!(
            "SELECT arrayMap(x -> ifNull(toUInt64(x), toUInt64(-1)), [{select}])"
        ))
        .fetch_one::<Vec<u64>>()
        .await
        .unwrap_or_else(|e| panic!("{select}: {e}"))
}

// Property: the event document and the relay document print the names of the vocabulary with the values of the record:
// `insert_day`, the marks, the presence words with `gone` and `gone_by_cause`, which hold `null` and never 0 while no
// audit runs (v0.5), `received` with its `last_24h` and its `open_sessions`, the medians `open_p50_ms` and
// `read_p50_ms`, `last` of each span, the socket word of the row, and the tokens of `missing`; no name of before is in
// either text. The replaced version of a coordinate carries its mark, and the current one does not; a relay with no
// session has counts of 0 and a relay that is not collected `null` with `not_collected`.
// Source of truth: docs/spec/README.md#vocabulary for the names, and the SQL below on the rows of the fixture.
#[tokio::test]
async fn documents_with_vocabulary_names() {
    let db = fixture::database().await;
    db.make_views().await;
    let relays: Vec<R> = (1..=5u32)
        .map(|n| R::active(n, &format!("wss://n{n}.example"), n, "up"))
        .chain([R::active(6, "wss://n6.example", 6, "up").state("dormant")])
        .collect();
    registry(&db, &relays).await;

    // Two versions of one coordinate: the older is replaced. Relay 1 served it live, 2 announced it, an ok session of 3
    // covered its time without it, a session of 4 asked another time.
    let author = hex_of(3, 1);
    let created = u64::try_from(NOW / 1000 - 9 * 86_400).unwrap();
    let version = |n: u64, at: u64| {
        let mut e = Ev::new(&hex_of(4, n), &author, 30_023, at);
        e.tags = vec![vec!["d".to_owned(), "names".to_owned()]];
        // stored on the day of its first sighting: a version dated days after it is not the current one
        e.ins = u16::try_from(at / 86_400).unwrap() + 1;
        e
    };
    let (old, new) = (version(1, created), version(2, created + 60));
    let seen = NOW - 8 * DAY;
    let rec = Rec {
        events: vec![old.clone(), new.clone()],
        sightings: vec![
            Sg::of(&old, 1, "live", seen),
            Sg::of(&old, 2, "neg", seen + HOUR),
            Sg::of(&new, 1, "live", seen + HOUR),
        ],
        sessions: vec![
            Ss::ok(1, 1, "req", created - 10, created + 100, seen),
            Ss::ok(2, 2, "neg", created - 10, created + 100, seen),
            Ss::ok(3, 3, "req", created - 10, created + 100, seen),
            Ss::ok(4, 4, "req", created - 200, created - 100, seen),
        ],
        ..Rec::default()
    };
    rec.write(&db).await;
    let store = db.store_as(&db.reader().await).await;

    let event = |id: &str| {
        let id = hex::decode(id).unwrap().try_into().unwrap();
        let store = &store;
        async move {
            let found = lookup::event(store, &Input::Event(EventId(id)), Some(NOW), NOW)
                .await
                .unwrap();
            serde_json::to_value(found.doc).unwrap()
        }
    };
    let doc = event(&old.id).await;
    let day: String = db
        .clickhouse()
        .query_raw(&format!(
            "SELECT toString(any(toDate32(ins))) FROM events WHERE id = unhex('{}')",
            old.id
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(doc["insert_day"], day);
    assert_eq!(
        doc["marks"],
        json!({ "deletion_requested": null, "expired": null, "vanish_requested": null, "replaced": true })
    );
    assert_eq!(event(&new.id).await["marks"]["replaced"], false);
    let of = format!("id = unhex('{}')", old.id);
    let words = numbers(
        &db,
        &format!(
            "(SELECT uniqExact(relay) FROM sessions WHERE started < fromUnixTimestamp64Milli({NOW})), \
             (SELECT uniqExactIf(relay, method = 'live') FROM sightings WHERE {of}), \
             (SELECT uniqExactIf(relay, method = 'neg') FROM sightings WHERE {of}), \
             (SELECT uniqExact(relay) FROM sessions WHERE status = 'ok' AND t_from <= {created} AND t_to > {created} \
                AND relay NOT IN (SELECT relay FROM sightings WHERE {of}))"
        ),
    )
    .await;
    let [relays_at, served, announced, silent] = words[..] else {
        panic!("{words:?}")
    };
    assert_eq!((relays_at, served, announced, silent), (4, 1, 1, 1));
    // The silence of a relay proves the absence of the version of now, and says nothing of the replaced one.
    let of_new = &event(&new.id).await["presence"];
    assert_eq!(
        (&of_new["served"], &of_new["absent"]),
        (&json!(1), &json!(2))
    );
    let unknown = relays_at - served - announced;
    assert_eq!(
        doc["presence"],
        json!({ "at_ms": NOW, "relays": relays_at, "served": served, "announced": announced, "absent": 0,
            "gone": 0, "unknown": unknown,
            "gone_by_cause": { "retention": 0, "superseded": 0, "deleted": 0, "expired": 0, "unexplained": 0 },
            "unknown_by_reason": { "not_asked": unknown - silent, "refused": 0, "not_provable": silent, "restricted_kind": 0,
                "removed": 0 } })
    );
    assert_eq!(doc["missing"], json!({}));

    // Relay 5: what it sent in its sessions, and its census checks of the last 24 h.
    let mut rejected = Ses::closed(11, 5, "req", NOW - 3 * DAY, NOW - 2 * DAY, 20);
    rejected.rejected = 3;
    world::sessions(
        &db,
        &[
            Ses::closed(10, 5, "live", NOW - 20 * HOUR, NOW - 10 * HOUR, 5),
            rejected,
            listed(
                Ses::closed(12, 5, "neg", NOW - 5 * HOUR, NOW - 4 * HOUR, 30),
                300,
            ),
            listed(
                Ses::closed(13, 5, "neg", NOW - 3 * DAY, NOW - 2 * DAY, 7),
                70,
            ),
            Ses::open(14, 5, "live", NOW - 2 * HOUR),
        ],
    )
    .await;
    world::status(
        &db,
        5,
        &Status {
            socket: "connected",
            at: NOW - MIN,
            ..Status::default()
        },
    )
    .await;
    world::rounds(&db, NOW - 8 * DAY, NOW, &[]).await;
    let mut checks = Vec::new();
    for (hours, ms) in [(30, 900), (20, 100), (10, 140), (5, 120)] {
        let at = NOW - hours * HOUR + MIN;
        checks.push(Chk::census("open", 5, 5, at, "ok").ms(ms));
        checks.push(Chk::census("read", 5, 5, at, "ok").ms(ms + 40));
    }
    world::checks(&db, &checks).await;
    let relay = |n: u32| {
        let store = &store;
        async move {
            let address = url(&format!("wss://n{n}.example"));
            let doc = lookup::relay(store, &address, &discovered(), NOW)
                .await
                .unwrap();
            serde_json::to_value(doc).unwrap()
        }
    };
    let doc = relay(5).await;
    let day = format!("ended >= fromUnixTimestamp64Milli({})", NOW - DAY);
    let sums = numbers(
        &db,
        &["last", "total", "rejected", "announced", "all_announced"]
            .map(|part| {
                let (value, filter) = match part {
                    "last" => ("found", day.clone()),
                    "total" => ("found", "1".to_owned()),
                    "rejected" => ("rejected['kind']", "1".to_owned()),
                    "announced" => ("remote_ids", format!("method = 'neg' AND {day}")),
                    _ => ("remote_ids", "method = 'neg'".to_owned()),
                };
                format!(
                    "(SELECT sum({value}) FROM sessions WHERE relay = 5 AND status != 'open' AND {filter})"
                )
            })
            .join(", "),
    )
    .await;
    assert_eq!(sums, [35, 62, 3, 300, 370]);
    let open = "(SELECT uniqExact(id) FROM sessions WHERE relay = 5 AND status = 'open')";
    let open = numbers(&db, open).await;
    assert_eq!(open, [1]);
    assert_eq!(
        doc["received"],
        json!({ "last_24h": sums[0], "total": sums[1], "rejected": sums[2],
            "announced": { "last_24h": sums[3], "total": sums[4] }, "open_sessions": open[0] })
    );
    let medians = numbers(
        &db,
        &["open", "read"]
            .map(|kind| {
                format!(
                    "(SELECT quantileExact(0.5)(ms) FROM checks WHERE relay = 5 AND type = '{kind}' \
                       AND at >= fromUnixTimestamp64Milli({}))",
                    NOW - DAY
                )
            })
            .join(", "),
    )
    .await;
    assert_eq!(medians, [120, 160]);
    let latency = &doc["latency"];
    assert_eq!(
        (
            &latency["last"],
            &latency["open_p50_ms"],
            &latency["read_p50_ms"]
        ),
        (&json!("24h"), &json!(medians[0]), &json!(medians[1]))
    );
    assert_eq!(doc["live"]["socket"], "connected");
    for (part, last) in [
        ("refused", "7d"),
        ("limited", "24h"),
        ("open_success", "7d"),
    ] {
        assert_eq!(doc[part]["last"], last, "{part}");
    }

    // A relay that nothing was received from: counts of 0. One that is not collected: null, and the token of why.
    assert_eq!(
        relay(1).await["received"]["announced"],
        json!({ "last_24h": 0, "total": 0 })
    );
    let dormant = relay(6).await;
    assert_eq!(
        (&dormant["live"], &dormant["collection"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(
        dormant["missing"],
        json!({ "live": "not_collected", "collection": "not_collected", "access": "not_measured", "writes": "not_tested" })
    );
}
