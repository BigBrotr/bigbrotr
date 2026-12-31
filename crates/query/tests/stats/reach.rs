//! `stats relay-reach` and the reach of a relay in its statistics (docs/spec/statistics.md#relay-reach).

use super::*;

/// A relay on Tor, known to the census alone.
const TOR: &str = "ws://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.onion";

/// The days of the relays: 2026-12-09 is 20796, and the first of 30 days up to it is 20767.
pub(super) async fn fill(db: &TempDb) {
    insert(
        db,
        "relay_reach",
        "relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms",
        &[
            // nine tenths of the measured time, in five checks, the least that a share needs
            "1, 20796, 60000, 0, 26400, 0, 2, [30, 10], [200]",
            "1, 20767, 30000, 10000, 40000, 6400, 3, [20, 40, 50], []",
            // before the window
            "1, 20766, 0, 86400, 0, 0, 9, [9000], [9000]",
            // an address of 1: its row of a day that 1 has too is not counted twice
            "4, 20796, 0, 86400, 0, 0, 9, [7000], [7000]",
            // one check too few
            "2, 20796, 40000, 40000, 6400, 0, 4, [500], [600]",
            // reached all the time that was measured, and never
            "3, 20790, 1000, 0, 85400, 0, 6, [70, 60], [90, 80]",
            "5, 20790, 0, 86400, 0, 0, 7, [], []",
            // not collected, and measured by the census as any other
            "6, 20790, 0, 0, 0, 86400, 8, [5], []",
        ],
    )
    .await;
    db.postgres()
        .batch_execute("INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')")
        .await
        .unwrap();
}

/// The census knows the Tor relay too.
async fn with_tor(db: &TempDb) {
    let relay = format!("7, '{TOR}', 'tor', 1, now64(3), 'test'");
    let columns = "id, url, network, host, discovered_at, discovered_source";
    insert(db, "relays", columns, &[&relay]).await;
    let columns =
        "relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms";
    let reach = "7, 20796, 43200, 43200, 0, 0, 24, [2100], [2900]";
    insert(db, "relay_reach", columns, &[reach]).await;
}

async fn census(db: &TempDb, state: &str) {
    let sql = format!("UPDATE role_status SET state = '{state}' WHERE role = 'census'");
    db.postgres().batch_execute(&sql).await.unwrap();
}

const SHARES: [&str; 3] = ["relay", "reachable_share", "checks"];

// Property: the share of a relay is its reachable time over its measured time in the ended days of the window, null
// with fewer checks than `min_checks` or with no measured time, and never 0 for it; the items go by the share, the
// largest first, then by relay, those with no share last; latency stands apart, each median with the number of its
// times; `days`, `min_checks`, `network` and `relay` change what the document says. Source of truth: the rows by hand.
#[tokio::test]
async fn relay_reach_document() {
    let db = world().await;
    db.make_views().await;
    with_tor(&db).await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "relay-reach").await;
    assert_eq!(doc["params"]["days"], 30);
    assert_eq!(doc["params"]["min_checks"], 5);
    let all = json!([
        [C, 1.0, 6],
        [B, 0.9, 5],
        [TOR, 0.5, 24],
        [OUTSIDE, 0.0, 7],
        [A, null, 4],
        [DORMANT, null, 8],
    ]);
    assert_eq!(items(&doc, &SHARES), all);
    assert_eq!(
        doc["items"][1],
        json!({
            "relay": B, "network": "clearnet", "as_of": "2026-12-09", "days": 30,
            "reachable_s": 90000, "unreachable_s": 10000, "unknown_s": 66400, "refused_s": 6400,
            "reachable_share": 0.9, "checks": 5,
            "open_p50_ms": 30, "open_values": 5, "read_p50_ms": 200, "read_values": 1,
        })
    );
    let cite = doc["cite"].as_str().unwrap();
    assert!(cite.contains(" 2026-11-10..2026-12-09"), "{cite}");

    // the view has the same share, of the start value of `min_checks`
    let view = "SELECT relay, reachable_share FROM bb.relay_reach(days = 30) ORDER BY relay";
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let view = db.clickhouse().query(&target.statement(view));
    let view: Vec<(String, Option<f64>)> = view.fetch_all().await.unwrap();
    assert_eq!(view.len(), 6);
    for (relay, share) in view {
        let of = items(&doc, &SHARES);
        let of = of.as_array().unwrap().iter().find(|i| i[0] == json!(relay));
        assert_eq!(of.unwrap()[1], json!(share), "{relay}");
    }

    let three = whole(&db, &q, "relay-reach --min-checks 3").await;
    assert_eq!(
        items(&three, &SHARES).as_array().unwrap()[2..4],
        [json!([TOR, 0.5, 24]), json!([A, 0.5, 4])],
        "two equal shares go by the URL of the relay"
    );
    let day = whole(&db, &q, "relay-reach --days 1 --min-checks 1").await;
    assert_eq!(
        items(&day, &["relay", "reachable_s", "reachable_share", "days"]),
        json!([[B, 60000, 1.0, 1], [TOR, 43200, 0.5, 1], [A, 40000, 0.5, 1]])
    );
    let tor = whole(&db, &q, "relay-reach --network tor").await;
    assert_eq!(items(&tor, &SHARES), json!([[TOR, 0.5, 24]]));
    assert_eq!(tor["params"]["network"], "tor");
    let i2p = whole(&db, &q, "relay-reach --network i2p").await;
    assert_eq!((&i2p["items"], &i2p["missing"]), (&json!([]), &json!({})));
    // an address of a relay asks for the relay
    let old = whole(&db, &q, "relay-reach --relay wss://old.example.com").await;
    assert_eq!(items(&old, &SHARES), json!([[B, 0.9, 5]]));

    // every relay of the registry that the census has no day of is left out, and says no 0
    let year = whole(&db, &q, "relay-reach --days 366").await;
    assert_eq!(
        items(&year, &["relay", "unreachable_s"])[2],
        json!([B, 96400])
    );
}

// Property: the statistics of a relay have the reach that its item of `relay-reach` with no other parameter has, of a
// relay that is not collected too; at an earlier insert day they say that it is not kept. Source of truth: the document
// of `relay-reach`.
#[tokio::test]
async fn reach_of_one_relay() {
    let db = world().await;
    with_tor(&db).await;
    let q = query(&db).await;
    let of_all = whole(&db, &q, "relay-reach").await;
    for item in of_all["items"].as_array().unwrap() {
        let relay = item["relay"].as_str().unwrap();
        let doc = whole(&db, &q, &format!("relay {relay}")).await;
        assert_eq!(&doc["reach"], item);
        assert_eq!(doc["missing"].get("reach"), None);
    }
    let before = whole(&db, &q, "relay wss://b.example.com --as-of 2026-12-08").await;
    assert_eq!(
        (&before["reach"], &before["missing"]["reach"]),
        (&Value::Null, &json!("not_kept_per_insert_day"))
    );
}

// Property: the statistics of a relay stand without its reach when the days of every relay do not fit what is left of the
// budget: `reach` is null with `over_budget`, and the other parts are those of an answer with room. Source of truth:
// docs/spec/api.md#res-stats; the rows written here.
#[tokio::test]
async fn reach_over_the_budget() {
    let db = world().await;
    let many = "INSERT INTO relay_reach SELECT 1000 + number % 10000, toDate(20767 + intDiv(number, 10000)), 1, 0, 0, 0, 1, \
                [], [] FROM numbers(300000)";
    run(&db, many).await;
    let q = query(&db).await;
    let ask = RelayAsk {
        url: url(B),
        range: Range::default(),
        as_of: None,
    };
    let of = async |budget| doc_of(stats::relay(&q, &ask, budget).await);
    let (mut with_room, small) = (of(ANSWER).await, of(common::budget(100_000)).await);
    assert_ne!(with_room["reach"], Value::Null);
    with_room["reach"] = Value::Null;
    with_room["missing"]["reach"] = json!("over_budget");
    assert_eq!(small, with_room);
}

// Property: the cut names the relay map that the read applied. The rows hold addresses and stay as they are when an
// address becomes an alias, but the numbers follow the new map, so the version in the cut does too. Source of truth:
// docs/spec/statistics.md#cut, "the same query with the same cut gives the same number"; the map written here.
#[tokio::test]
async fn reach_names_the_loaded_map() {
    let db = world().await;
    let q = query(&db).await;
    let before = whole(&db, &q, "relay-reach").await;
    assert_eq!(before["cut"]["canon"], 7);
    // relay 3 becomes an alias of relay 1
    insert(
        &db,
        "relay_canon",
        "relay, canonical, version, at, reason",
        &["3, 1, 8, now64(3), 'alias-test'"],
    )
    .await;
    let reload = format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name());
    run(&db, &reload).await;
    let after = whole(&db, &q, "relay-reach").await;
    let relays = |doc: &Value| items(doc, &["relay"]).as_array().unwrap().clone();
    assert!(relays(&before).contains(&json!([C])), "{before}");
    assert!(!relays(&after).contains(&json!([C])), "{after}");
    assert_eq!(after["cut"]["canon"], 8);
    assert!(
        after["cite"].as_str().unwrap().contains(" · map 8 · "),
        "{after}"
    );
}

// Property: an installation whose census does not run measures no reach: the document has no share and no 0, a null list
// with `not_measured`, also when an earlier census left days; the relay statistics and the list of the questions say the
// same. A census that has ended no day yet has no answer. Source of truth: docs/spec/web.md#states.
#[tokio::test]
async fn reach_without_a_census() {
    let db = world().await;
    let q = query(&db).await;
    census(&db, "stopped").await;
    let not = json!({"items": "not_measured"});
    let doc = whole(&db, &q, "relay-reach").await;
    assert_eq!((&doc["items"], &doc["missing"]), (&Value::Null, &not));
    // there is no list, so there is no page after it
    let one = ask(&db, &q, "relay-reach", page(1, None)).await.unwrap();
    assert_eq!((&one["items"], &one["next"]), (&Value::Null, &Value::Null));
    let relay = whole(&db, &q, "relay wss://b.example.com").await;
    assert_eq!(relay["reach"], Value::Null);
    assert_eq!(relay["missing"], json!({"reach": "not_measured"}));

    // it never ran: no day of it, and no job that writes one
    run(&db, "TRUNCATE TABLE relay_reach").await;
    run(
        &db,
        "ALTER TABLE derived_state DELETE WHERE tbl = 'relay_reach' SETTINGS mutations_sync = 2",
    )
    .await;
    db.postgres()
        .batch_execute("DELETE FROM role_status")
        .await
        .unwrap();
    let doc = whole(&db, &q, "relay-reach").await;
    assert_eq!((&doc["items"], &doc["missing"]), (&Value::Null, &not));

    db.postgres()
        .batch_execute("INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')")
        .await
        .unwrap();
    let (kind, _) = refused(ask(&db, &q, "relay-reach", WHOLE).await);
    assert_eq!(kind, "statistics-unavailable");
}
