//! What the audits and the live arrivals give the statistics: the removals and the arrival delay of a relay, the relays
//! that still held an event at their last audit, and the delay of the first arrivals, bucket by bucket
//! (docs/spec/statistics.md#relay-removal-month, #relay-lag, #replication-month, #delay-first).

use super::*;

pub(super) async fn fill(db: &TempDb) {
    insert(
        db,
        "relay_lag",
        "relay, month, b, ins, n",
        &[
            "1, 202611, 0, 20793, 5",
            "1, 202611, 0, 20796, 2",
            "1, 202611, 10, 20794, 4",
            "1, 202612, 3, 20795, 6",
            "2, 202611, 1, 20793, 9",
            // a day that the job has not closed
            "1, 202611, 2, 20798, 50",
        ],
    )
    .await;
    insert(
        db,
        "relay_removal_month",
        "relay, month, w_month, ins, retention, superseded, deleted, expired, unexplained, back, audited",
        &[
            // two passes over 2026-10 in November: the larger one counts
            "1, 202611, 202610, 20780, 0, 2, 1, 0, 3, 1, 900",
            "1, 202611, 202610, 20787, 0, 1, 0, 0, 1, 0, 1000",
            "1, 202611, 202609, 20787, 40, 0, 0, 1, 0, 0, 500",
            "1, 202612, 202610, 20794, 0, 0, 0, 0, 2, 2, 990",
            "1, 202612, 202610, 20796, 0, 0, 0, 0, 1, 0, 980",
            // a relay with no audit, whose walks found two known ids gone
            "3, 202612, 202611, 20795, 0, 0, 1, 0, 1, 0, 0",
            "1, 202612, 202610, 20798, 0, 0, 0, 0, 70, 0, 9000",
        ],
    )
    .await;
    insert(
        db,
        "replication_month",
        "month, kind, count_by, k, n, as_of",
        &[
            "202611, 1, 'held_at_last_audit', 0, 3, 20796",
            "202611, 1, 'held_at_last_audit', 2, 20, 20796",
            "202611, 7, 'held_at_last_audit', 1, 4, 20796",
        ],
    )
    .await;
}

const REMOVED: [&str; 9] = [
    "month",
    "retention",
    "superseded",
    "deleted",
    "expired",
    "unexplained",
    "back",
    "audited",
    "unexplained_share",
];

// Property: the removals of a relay have a month for each month of its audits, with the causes added up, and `audited`
// is the largest pass over each month of `created_at`, the share is of these ids; an earlier cut has the audits up to
// it; a relay with no audit has its counts and no share, and one with neither says `not_audited`. Source of truth: the
// sums of `fill` by hand, docs/spec/statistics.md#relay-removal-month, and the view `bb.relay_removal_month`.
#[tokio::test]
async fn removals_by_month() {
    let db = world().await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "relay wss://old.example.com").await;
    let november = json!(["2026-11", 40, 3, 1, 1, 4, 1, 1500, 4.0 / 1500.0]);
    let december = json!(["2026-12", 0, 0, 0, 0, 3, 2, 990, 3.0 / 990.0]);
    assert_eq!(
        rows(&doc["removals"], &REMOVED),
        json!([november, december])
    );
    let of_view = async |url: &str| {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Month {
            month: String,
            counts: Vec<u64>,
            share: Option<f64>,
        }
        let sql = format!(
            "SELECT formatDateTime(month, '%Y-%m') AS month, \
                    [retention, superseded, deleted, expired, unexplained, back, audited] AS counts, \
                    unexplained_share AS share \
             FROM bb_relay_removal_month WHERE relay = '{url}' ORDER BY month"
        );
        let months: Vec<Month> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
        let of = |m: Month| {
            let mut row = vec![json!(m.month)];
            row.extend(m.counts.iter().map(|n| json!(n)));
            row.push(json!(m.share));
            row
        };
        json!(months.into_iter().map(of).collect::<Vec<_>>())
    };
    assert_eq!(rows(&doc["removals"], &REMOVED), of_view(B).await);

    let earlier = whole(
        &db,
        &q,
        "relay wss://b.example.com --month 2026-12 --as-of 2026-12-08",
    )
    .await;
    assert_eq!(
        rows(&earlier["removals"], &REMOVED),
        json!([["2026-12", 0, 0, 0, 0, 2, 2, 990, 2.0 / 990.0]])
    );
    let walked = whole(&db, &q, "relay wss://c.example.com").await;
    let counts = json!([["2026-12", 0, 0, 1, 0, 1, 0, 0, null]]);
    assert_eq!(rows(&walked["removals"], &REMOVED), counts);
    assert_eq!(of_view(C).await, counts);
    let never = whole(&db, &q, "relay wss://a.example.com").await;
    assert_eq!(
        (&never["removals"], &never["missing"]["removals"]),
        (&Value::Null, &json!("not_audited"))
    );
}

// Property (`query::delay_buckets`): the buckets of each month and kind of `stats delay` are the rows of
// `bb.delay_first`, with an arrival before `created_at` as `null` to 0, they add up to `events_live`, and a gift wrap
// has no item; the buckets of the arrival delay of a relay are the rows of `bb.relay_lag`, in milliseconds. Source of
// truth: the two views, and the first bucket of each by hand.
#[tokio::test]
async fn delay_buckets() {
    let db = world().await;
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n, bytes",
        &["20785, 1059, 20793, 3, 1"],
    )
    .await;
    let q = query(&db).await;
    type Bucket = (String, u16, Option<u64>, u64, String, u64);
    let of_view: Vec<Bucket> = db
        .clickhouse()
        .query(
            "SELECT formatDateTime(month, '%Y-%m'), kind, from_s, to_s, toString(late), events FROM bb_delay_first \
             ORDER BY month, kind, to_s, late",
        )
        .fetch_all()
        .await
        .unwrap();
    let doc = whole(&db, &q, "delay").await;
    let mut found = 0;
    for item in doc["items"].as_array().unwrap() {
        assert_ne!(item["kind"], 1059);
        let of = of_view
            .iter()
            .filter(|row| item["month"] == row.0 && item["kind"] == row.1);
        let of: Vec<Value> = of
            .map(|(_, _, from, to, late, events)| json!([from, to, late, events]))
            .collect();
        let buckets = rows(&item["buckets"], &["from_s", "to_s", "late", "events"]);
        assert_eq!(buckets, json!(of), "{item}");
        let sum: u64 = of.iter().map(|b| b[3].as_u64().unwrap()).sum();
        assert_eq!(item["events_live"], sum);
        found += of.len();
    }
    assert_eq!(found, of_view.len());
    let mut items = doc["items"].as_array().unwrap().iter();
    let november = items.find(|i| i["month"] == "2026-11" && i["kind"] == 1);
    assert_eq!(
        november.unwrap()["buckets"][0],
        json!({"from_s": null, "to_s": 0, "late": "no", "events": 1})
    );

    let bounds = ["month", "from_ms", "to_ms", "events"];
    for (relay, first) in [
        (B, json!(["2026-11", 0, 1, 7])),
        (A, json!(["2026-11", 1, 2, 9])),
    ] {
        let doc = whole(&db, &q, &format!("relay {relay}")).await;
        let delays = rows(&doc["arrival_delay"], &bounds);
        assert_eq!(delays[0], first);
        type Lag = (String, u64, u64, u64);
        let sql = format!(
            "SELECT formatDateTime(month, '%Y-%m'), from_ms, to_ms, events FROM bb_relay_lag WHERE relay = '{relay}' \
             ORDER BY month, to_ms"
        );
        let lags: Vec<Lag> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
        assert_eq!(delays, json!(lags), "{relay}");
    }
    let doc = whole(&db, &q, "relay wss://b.example.com --as-of 2026-12-06").await;
    assert_eq!(
        rows(&doc["arrival_delay"], &bounds),
        json!([["2026-11", 0, 1, 5]])
    );
}

// Property: `count_by=held_at_last_audit` counts the relays that no removal takes out, from its own rows of the month's
// run: an event that every relay removed is in the bucket 0. Source of truth: the rows by hand.
#[tokio::test]
async fn held_at_last_audit() {
    let db = world().await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "replication --count-by held_at_last_audit").await;
    assert_eq!(doc["count_by"], "held_at_last_audit");
    let of = [
        "month",
        "kind",
        "as_of",
        "events",
        "relays_mean",
        "relays_p50",
        "relays_p90",
        "one_relay_share",
    ];
    assert_eq!(
        items(&doc, &of),
        json!([
            ["2026-11", 1, "2026-12-09", 100, 1.17, 1, 2, 0.77],
            ["2026-11", 7, "2026-12-09", 4, 1.0, 1, 1, 1.0]
        ])
    );
    let buckets = rows(&doc["items"][0]["buckets"], &["relays_min", "events"]);
    assert_eq!(buckets, json!([[0, 3], [1, 77], [2, 20]]));
    let first = ask(
        &db,
        &q,
        "replication --count-by held_at_last_audit",
        page(1, None),
    );
    let first = first.await.unwrap();
    let next = first["next"].as_str().unwrap();
    // the cursor of one count is not that of another one
    let other = ask(
        &db,
        &q,
        "replication --count-by content_groups",
        page(1, Some(next)),
    );
    let (kind, _) = refused(other.await);
    assert_eq!(kind, "cursor-filter-mismatch");
}
