//! What an installation says that it is and has (docs/spec/api.md#res-meta), and why a value is missing in it.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::doc::{
    AccessMode, CensusSurface, CollectionOf, CollectionRole, MetaDoc, MissingWord, Software,
};
use bigbrotr_core::url::canonical;
use bigbrotr_query::meta::{self, About};
use bigbrotr_query::missing::{Part, Reason, START_CENSUS, reason};
use bigbrotr_query::stats::{self, AuthorsAsk, EventsAsk, Paging};
use bigbrotr_query::{Budget, Collect, Query, Relays};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use common::{ANSWER, database, done, maintain_says, query, query_of, run, source};

const DAY: i64 = 86_400_000;
/// 2026-12-01 00:00 UTC.
const FIRST: i64 = 1_796_083_200_000;
const HASHES: [&str; 2] = [
    "e67d23e7820ce67d23e7820ce67d23e7820ce67d23e7820ce67d23e7820ce67d",
    "0123456789ab0123456789ab0123456789ab0123456789ab0123456789ab0123",
];

fn about() -> About {
    About {
        software: Software {
            version: "0.6.0".to_owned(),
            commit: Some("3f9c2ab".to_owned()),
        },
        access_mode: AccessMode::Private,
        contact: Some("mailto:ops@example.org".to_owned()),
        api: true,
        web: false,
        relay: false,
        geo: false,
        nip66: true,
        nip85: false,
        nip85_served: false,
        nip85_relays: false,
    }
}

async fn meta(q: &Query) -> MetaDoc {
    let limits = meta::limits(Budget::OPERATOR, Some(200), Some(4));
    q.meta(&about(), limits, ANSWER).await.unwrap()
}

/// A start of collect at `at`, in Unix ms.
async fn started(db: &TempDb, at: i64, hash: &str, provenance: &str, since: u64, levels: &str) {
    run(
        db,
        &format!(
            "INSERT INTO config_log (at, config_hash, provenance, levels, since, networks) VALUES \
             (fromUnixTimestamp64Milli({at}), unhex('{hash}'), '{provenance}', '{levels}', {since}, ['clearnet', 'tor'])"
        ),
    )
    .await;
}

async fn census(db: &TempDb, state: &str) {
    let sql = format!(
        "INSERT INTO role_status VALUES ('census', now(), '{state}', now(), '{{}}') \
         ON CONFLICT (role) DO UPDATE SET state = EXCLUDED.state"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
}

fn collects(runs: bool, relays: Relays) -> Collect {
    Collect {
        runs,
        relays,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
    }
}

// Property (`meta::fields_per_installation`): for a default, a census-only, a relay-list, a census-off and an
// imported-only installation the document has the roles, the scope, the surfaces, the periods, the span of the record
// and the import runs of that installation, with the limits of the caller, and no relay URL or host name. A start of
// collect that changes nothing begins no period, and the day before the first start has none. Source of truth: the
// rows written here, the counts of this test's own SQL, and docs/spec/api.md#res-meta.
#[tokio::test]
async fn fields_per_installation() {
    let db = database().await;
    let levels = r#"{"content_max":16384,"default":"full","encrypted":"lean"}"#;
    started(&db, FIRST, HASHES[0], "all", 0, levels).await;
    started(&db, FIRST + 60_000, HASHES[0], "all", 0, levels).await;
    let second = FIRST + 3 * DAY;
    started(
        &db,
        second,
        HASHES[1],
        "off",
        1_795_824_000,
        r#"{"default":"meta"}"#,
    )
    .await;
    started(
        &db,
        second + DAY,
        HASHES[1],
        "off",
        u64::MAX,
        r#"{"default":"meta"}"#,
    )
    .await;
    for sql in [
        "INSERT INTO seen_day (ins, month, events) VALUES (20789, 20758, 0), (20790, 20758, 4), (20791, 20758, 2)",
        "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) VALUES \
         (1, 202609, 'anon', 'req', 0, 100, [], 20791), (1, 202610, 'anon', 'req', 1, 100, [], 20791), \
         (2, 202612, 'anon', 'neg', 9, 100, [], 20791)",
        "INSERT INTO imports (id, job, source, format, started, ended) VALUES \
         (3, 1, 'export:staging', 'export', 1796083200, 1796083260), (7, 2, 'jsonl:v0l', 'jsonl', 1796169600, 1796256001)",
        "INSERT INTO imports (id, job, source, format, started, ended) VALUES \
         (3, 1, 'export:staging', 'export', 1796083200, 1796169599)",
    ] {
        run(&db, sql).await;
    }

    // a default installation, before its census has started
    let q = query(&db).await;
    let doc = meta(&q).await;
    assert_eq!(doc.collection.roles, [CollectionRole::Collect]);
    assert_eq!(doc.surfaces.census, CensusSurface::Off);
    census(&db, "running").await;
    let doc = meta(&q).await;
    let as_json = serde_json::to_value(&doc).unwrap();
    assert_eq!(
        as_json["collection"],
        json!({"roles": ["collect", "census"], "scope": "registry", "relays": null})
    );
    let period = |from: i64, to: Option<i64>, hash: &str, off: bool, since: &str, levels: Value| {
        json!({"from_ms": from, "to_ms": to, "config_hash": hash[..12], "provenance": if off { "off" } else { "all" },
               "since": since, "networks": ["clearnet", "tor"], "levels": levels})
    };
    let first = json!({"content_max": 16_384, "default": "full", "encrypted": "lean"});
    let later = json!({"default": "meta"});
    assert_eq!(
        as_json["collect"],
        json!([
            period(FIRST, Some(second), HASHES[0], false, "all", first),
            period(
                second,
                Some(second + DAY),
                HASHES[1],
                true,
                "2026-11-28",
                later.clone()
            ),
            period(second + DAY, None, HASHES[1], true, "none", later),
        ])
    );
    let (first, oldest, newest): (String, u32, u32) = db
        .clickhouse()
        .query(
            "SELECT toString(assumeNotNull(toDate((SELECT min(ins) FROM seen_day WHERE events > 0)))), min(month), max(month) \
             FROM coverage_month WHERE covered_s > 0",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        (first.as_str(), oldest, newest),
        ("2026-12-03", 202_610, 202_612)
    );
    let span = |complete_to: Value| json!({"first_insert_day": first, "complete_to": complete_to, "covered_months": ["2026-10", "2026-12"]});
    assert_eq!(as_json["record"], span(Value::Null), "no day is closed yet");
    assert_eq!(
        as_json["imports"],
        json!([{"import_id": 3, "name": "export:staging", "day": "2026-12-01"},
               {"import_id": 7, "name": "jsonl:v0l", "day": "2026-12-03"}])
    );
    assert_eq!(
        as_json["surfaces"],
        json!({"api": true, "web": false, "census": "full", "geo": false, "relay": false, "search": "disabled",
               "nip66": true, "nip85": "off", "rank": "no_seeds"})
    );
    assert_eq!(
        as_json["limits"],
        json!({"page": {"default": 100, "max": 500}, "ids": 1000, "body_bytes": 65536,
               "budget": {"max_rows_to_read": 200_000_000, "max_time_ms": 10_000},
               "quota": {"unit": "rows", "per_minute": 200, "requests_at_once": 4}})
    );
    assert_eq!(doc.source, source());
    assert_eq!(doc.identity.name, source().name);

    // the place of the newest round; one round with no place says nothing, and neither does one of a census that stopped
    assert_eq!(as_json["vantage"], Value::Null, "no round yet");
    let round = |n: u32, place: &str, asn: &str| {
        format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, families, vantage, vantage_asn) \
             VALUES ({n}, 1, now64(3) - 600 + {n}, now64(3) - 300 + {n}, 'ok', 'ok', 'v4v6', '{place}', {asn})"
        )
    };
    run(&db, &round(1, "u0", "24940")).await;
    let place = json!({"families": ["v4", "v6"], "geohash": "u0", "asn": 24940});
    let vantage = async || serde_json::to_value(meta(&q).await.vantage).unwrap();
    assert_eq!(vantage().await, place);
    census(&db, "stopped").await;
    assert_eq!(vantage().await, Value::Null);
    census(&db, "running").await;
    run(&db, &round(2, "", "NULL")).await;
    assert_eq!(vantage().await, Value::Null, "the file withholds it");

    // the last day of the table that is most behind, of those that have one; the job of a month holds nothing back
    for table in [
        "active_authors",
        "arrival_spread",
        "cited_day",
        "coverage_month",
        "current",
        "delay_first",
        "deletion",
        "id_checks",
        "kind_day",
        "relay_day",
        "relay_kind_month",
        "relay_lag",
        "relay_removal_month",
        "replication",
    ] {
        done(
            &db,
            table,
            if table == "current" { 20_790 } else { 20_791 },
            "ok",
        )
        .await;
    }
    let as_json = serde_json::to_value(meta(&q).await).unwrap();
    assert_eq!(as_json["record"], span(json!("2026-12-03")));
    assert_eq!(as_json["statistics"], json!({"complete_to": "2026-12-03"}));
    // the daily tables of the zaps wait for their first rebuild: they hide no day of the others, and hold the day back
    // once they have one
    done(&db, "zap_month", 0, "rebuilding").await;
    let as_json = serde_json::to_value(meta(&q).await).unwrap();
    assert_eq!(as_json["record"], span(json!("2026-12-03")));
    done(&db, "zap_month", 20_789, "ok").await;
    let as_json = serde_json::to_value(meta(&q).await).unwrap();
    assert_eq!(as_json["statistics"], json!({"complete_to": "2026-12-02"}));

    // the census alone, whose service was ended in another way than by its stop
    let q = query_of(&db, collects(false, Relays::Discovered)).await;
    let doc = meta(&q).await;
    assert_eq!(doc.collection.roles, [CollectionRole::Census]);

    // an empty list: the census runs and asks no relay
    let q = query_of(&db, collects(false, Relays::List(Vec::new()))).await;
    let doc = meta(&q).await;
    assert_eq!(
        (doc.collection.roles.as_slice(), doc.collection.relays),
        ([].as_slice(), Some(0))
    );

    let list = ["wss://a.example", "wss://b.example", "wss://c.example"];
    let list = list.iter().map(|url| canonical(url).unwrap()).collect();
    let q = query_of(&db, collects(true, Relays::List(list))).await;
    let doc = meta(&q).await;
    assert_eq!(
        (doc.collection.scope, doc.collection.relays),
        (CollectionOf::List, Some(3))
    );
    assert!(!serde_json::to_string(&doc).unwrap().contains("example\""));

    census(&db, "stopped").await;
    let doc = meta(&q).await;
    assert_eq!(doc.collection.roles, [CollectionRole::Collect]);
    assert_eq!(doc.surfaces.census, CensusSurface::Off);

    let q = query_of(&db, collects(false, Relays::Discovered)).await;
    let doc = meta(&q).await;
    assert_eq!(doc.collection.roles, []);
    assert_eq!(doc.imports.unwrap().len(), 2);
}

// Property (`meta::rank_and_nip85_values`): `surfaces.rank` has the word of the row of maintain, `unknown` as long as no
// row says one, and `no_seeds` without `[rank] seeds` whatever maintain wrote before; `surfaces.nip85` says
// where the assertions go, and is `off` when none is signed. Source of truth: docs/spec/api.md#res-meta.
#[tokio::test]
async fn rank_and_nip85_values() {
    let db = database().await;
    let none = query(&db).await;
    let seeded = query(&db).await.ranking(true);
    let limits = meta::limits(Budget::OPERATOR, None, None);
    let surfaces = async |q: &Query, about: &About| {
        let doc = q.meta(about, limits, ANSWER).await.unwrap();
        let doc = serde_json::to_value(doc.surfaces).unwrap();
        (doc["rank"].clone(), doc["nip85"].clone())
    };
    assert_eq!(surfaces(&none, &about()).await.0, "no_seeds");
    assert_eq!(surfaces(&seeded, &about()).await.0, "unknown");
    for (row, word) in [
        (Value::Null, "unknown"),
        (
            json!({"state": "no_converged_run", "in_force": null, "last": null, "over": null}),
            "no_converged_run",
        ),
        (
            json!({"state": "over_memory_bound", "in_force": null, "last": null,
                   "over": {"as_of": "2026-12-09", "nodes": 6, "edges": 9, "need_bytes": 180, "bound_bytes": 100}}),
            "over_memory_bound",
        ),
        (
            json!({"state": "computed_anew", "in_force": null, "last": null, "over": null, "due_ms": null}),
            "computed_anew",
        ),
        (
            json!({"state": "ready", "in_force": 412, "last": null, "over": null}),
            "ready",
        ),
    ] {
        maintain_says(&db, &row).await;
        assert_eq!(surfaces(&seeded, &about()).await.0, word);
        assert_eq!(surfaces(&none, &about()).await.0, "no_seeds", "{word}");
    }

    for (nip85, nip85_served, nip85_relays, word) in [
        (false, false, false, "off"),
        (false, true, true, "off"),
        (true, true, false, "served"),
        (true, false, true, "pushed"),
        (true, true, true, "served_and_pushed"),
    ] {
        let about = About {
            nip85,
            nip85_served,
            nip85_relays,
            ..about()
        };
        assert_eq!(surfaces(&seeded, &about).await.1, word);
    }
}

// Property (`meta::monitor_only_not_collected`): on an installation that runs only the census and never stored an
// event, a statistic is not collected, with the reason, and holds no number at all; it does not ask to wait for a job.
// With the census off a measure of the census says how to start it. Source of truth: docs/spec/web.md#states ("Monitor
// only", "Census off", "Imported data only").
#[tokio::test]
async fn monitor_only_not_collected() {
    let db = database().await;
    census(&db, "running").await;
    let q = query_of(&db, collects(false, Relays::Discovered)).await;
    let page = Paging {
        limit: 100,
        after: None,
    };
    let doc = stats::events(&q, &EventsAsk::default(), page, ANSWER).await;
    let doc = serde_json::to_value(doc.unwrap()).unwrap();
    assert_eq!(doc["items"], Value::Null, "{doc}");
    assert_eq!(doc["missing"], json!({"items": "not_collected"}));
    assert_eq!(doc["coverage"], json!([]));
    let ask = stats::DeletionsAsk::default();
    let doc = stats::deletions(&q, &ask, page, ANSWER).await;
    let doc = serde_json::to_value(doc.unwrap()).unwrap();
    assert_eq!(doc["targets"], Value::Null, "{doc}");
    let words =
        json!({"targets": "not_collected", "marked": "not_collected", "items": "not_collected"});
    assert_eq!(doc["missing"], words);
    let authors = stats::authors(&q, &AuthorsAsk::default(), page, ANSWER).await;
    let authors = serde_json::to_value(authors.unwrap()).unwrap();
    let words = json!({"one_time_keys": "not_collected", "items": "not_collected"});
    assert_eq!(authors["missing"], words, "{authors}");

    let words = |part, word, here| {
        let Reason { text, fix } = reason(word, part, &here);
        (text, fix)
    };
    let here = q.collection().await.unwrap();
    assert_eq!(
        words(Part::Record, MissingWord::NotCollected, here),
        ("this installation runs only the census".to_owned(), None)
    );
    census(&db, "stopped").await;
    let here = q.collection().await.unwrap();
    assert_eq!(
        words(Part::Record, MissingWord::NotCollected, here.clone()).0,
        "this installation holds imported data only"
    );
    assert_eq!(
        words(Part::Census, MissingWord::NotMeasured, here),
        ("the census does not run".to_owned(), Some(START_CENSUS))
    );
}
