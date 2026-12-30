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
            // its walks found more gone in a month that no audit reached: none of the ids of the share
            "1, 202611, 202608, 20787, 0, 0, 0, 0, 2000, 0, 0",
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
// it; a relay with no audit has its counts and no share, and one with neither says `not_audited`. A month with a day on
// which the requests to delete did not come has no number of `deleted`, and the other months keep theirs. Source of
// truth: the sums of `fill` by hand, docs/spec/statistics.md#relay-removal-month and #not-known, and the view
// `bb.relay_removal_month`.
#[tokio::test]
async fn removals_by_month() {
    let db = world().await;
    let q = query(&db).await;
    let doc = whole(&db, &q, "relay wss://old.example.com").await;
    let november = json!(["2026-11", 40, 3, 1, 1, 2004, 1, 1500, 4.0 / 1500.0]);
    let december = json!(["2026-12", 0, 0, 0, 0, 3, 2, 990, 3.0 / 990.0]);
    assert_eq!(
        rows(&doc["removals"], &REMOVED),
        json!([november, december.clone()])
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
    assert_eq!(doc["missing"]["removals.deleted"], Value::Null);

    // 2026-11-20 and the day after
    for (day, levels) in [
        (20_777, r#"{"default":"full","5":"skip"}"#),
        (20_778, r#"{"default":"full"}"#),
    ] {
        let start = format!("{}, 'all', '{levels}', 0", day * DAY);
        insert(
            &db,
            "config_log",
            "at, provenance, levels, since",
            &[&start],
        )
        .await;
    }
    let old = whole(&db, &q, "relay wss://old.example.com").await;
    let november = json!(["2026-11", 40, 3, null, 1, 2_004, 1, 1500, 4.0 / 1500.0]);
    assert_eq!(
        rows(&old["removals"], &REMOVED),
        json!([november, december.clone()])
    );
    assert_eq!(old["missing"]["removals.deleted"], "not_collected");
    let of_december = whole(&db, &q, "relay wss://old.example.com --month 2026-12").await;
    assert_eq!(rows(&of_december["removals"], &REMOVED), json!([december]));
    assert_eq!(of_december["missing"]["removals.deleted"], Value::Null);

    // a request that is here without its tags is as unknown on each day after it
    for (hour, levels) in [
        (1, r#"{"default":"full","62":"meta"}"#),
        (2, r#"{"default":"full"}"#),
    ] {
        let start = format!("{}, 'all', '{levels}', 0", 20_778 * DAY + hour * 3_600);
        insert(
            &db,
            "config_log",
            "at, provenance, levels, since",
            &[&start],
        )
        .await;
    }
    let of_december = whole(&db, &q, "relay wss://old.example.com --month 2026-12").await;
    let want = json!([["2026-12", 0, 0, null, 0, 3, 2, 990, 3.0 / 990.0]]);
    assert_eq!(rows(&of_december["removals"], &REMOVED), want);
    assert_eq!(of_december["missing"]["removals.deleted"], "not_measured");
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

// Property: the arrival delay counts a copy by the relay list of its author, so where no list has its tags here a relay
// with no bucket has no number and the word, never an empty list; the buckets that are known stand. Source of truth:
// docs/spec/statistics.md#not-known, and the rows of `fill` by hand: relay B has buckets, relay C has none.
#[tokio::test]
async fn delays_need_the_relay_lists() {
    let db = world().await;
    let lists = |level| KindPolicy::new(&[(Selector::Kind(Kind(10_002)), level)], Level::Full);
    for (level, of_none, word) in [
        (Level::Full, json!([]), Value::Null),
        (Level::Skip, Value::Null, json!("not_collected")),
        (Level::Meta, Value::Null, json!("not_measured")),
    ] {
        let q = query_storing(&db, lists(level).unwrap()).await;
        let doc = whole(&db, &q, &format!("relay {C}")).await;
        assert_eq!(doc["arrival_delay"], of_none, "{level:?}");
        assert_eq!(doc["missing"]["arrival_delay"], word, "{level:?}");
        let doc = whole(&db, &q, &format!("relay {B}")).await;
        assert!(!doc["arrival_delay"].as_array().unwrap().is_empty());
        assert_eq!(doc["missing"]["arrival_delay"], Value::Null);
    }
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
