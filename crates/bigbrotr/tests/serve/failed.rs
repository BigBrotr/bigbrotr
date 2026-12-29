//! A statistic that failed is said on every surface (docs/spec/statistics.md#failed).

use std::collections::BTreeSet;
use std::time::SystemTime;

use bigbrotr_core::doc::{FailedTable, FailedWhy};
use bigbrotr_jobs::stats::failed::{self, Standing};
use bigbrotr_jobs::stats::rebuild;
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_query::status::{EVALUATED, FAILED};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::one_count::{Surfaces, words};
use super::record::{self, DAY, R};
use super::{page, states_matrix};

/// The next try of each failure here.
const NEXT_MS: i64 = 17 * 60_000 + 30_000;

/// What maintain writes at a tick: the failures as its jobs left them, each with its next try.
async fn tick(db: &TempDb) -> Vec<Standing> {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let now = SystemTime::now();
    let standing = failed::standing(&coordination, now).await.unwrap();
    let next_ms = record::now_ms() + NEXT_MS;
    let failed: Vec<FailedTable> = (standing.iter())
        .map(|failed| FailedTable {
            next_ms: Some(next_ms),
            ..failed.table.clone()
        })
        .collect();
    let fields = json!({ FAILED: failed, EVALUATED: record::now_ms(), "next": [
        { "job": "rebuilds", "at_ms": next_ms }, { "job": "compaction", "at_ms": next_ms + 72_000_000 } ] });
    let row = RoleStatus {
        role: Role::Maintain,
        at: now,
        state: State::Idle,
        since: now,
        fields: fields.as_object().unwrap().clone(),
    };
    coordination.upsert_role_status(&row).await.unwrap();
    standing
}

/// The rebuilds of maintain on `store`, until none is left or one fails.
async fn rebuilds(db: &TempDb, store: &Store) {
    let url = db.postgres_url();
    let job = Job {
        store,
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let _collect = db.store().collect_lock().await.unwrap();
    super::conformance::tick(db).await;
    let work = async {
        while let Ok(Some(report)) = rebuild::trigger(job, SystemTime::now(), 1_000_000).await {
            if !report.failed.is_empty() {
                break;
            }
        }
    };
    states_matrix::beside_collect(db, work).await;
}

/// The text of each surface that has the state of the whole installation.
fn texts(surfaces: &Surfaces) -> [(&'static str, String); 3] {
    [
        ("status", surfaces.run(&["status"]).1),
        ("doctor", surfaces.run(&["doctor"]).1),
        ("/status", words(&surfaces.served("/status"))),
    ]
}

/// Property: on a new installation whose first count needs more memory than the jobs may have, `status`, `doctor`,
/// `/status`, `/v1/status`, the answer of a statistic and its page name the failure, its reason, since when and the next
/// try, and none of them says that the statistic is being counted. When the memory is there and one table fails on
/// another error, that one alone is named, by the name of the error and never by the row that the engine quotes; a table
/// that reads it waits for it, and its answer has its other numbers; the other statistics say nothing. When that one is
/// made nothing says anything any more. A visitor with no token gets the same reason and no number of the host. Source of
/// truth: docs/spec/statistics.md#failed; the limit, and the constraint that no row meets, which this test sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_statistic_is_said_everywhere() {
    let db = record::database().await;
    let now = record::now_ms();
    let relays = [
        R::active(1, "wss://relay.example.com", 1, "up"),
        R::active(3, "wss://other.example.com", 3, "up"),
    ];
    record::registry(&db, &relays, now).await;
    for n in 11..15_u64 {
        let at = now - (31 + i64::try_from(n).unwrap() - 11) * DAY;
        let e = record::Ev {
            id: record::hex_of(1, n),
            pubkey: record::hex_of(2, n % 2 + 1),
            kind: 1,
            created_at: u64::try_from(at / 1000).unwrap(),
            tags: Vec::new(),
            content: format!("note {n}"),
        };
        record::event(&db, &e).await;
        for relay in [1, 3] {
            record::sighting(&db, &e, relay, at + 400).await;
        }
    }
    states_matrix::day_ended(&db).await;
    let surfaces = Surfaces::new(&db).await;

    let small = "max_threads = 2, max_untracked_memory = 0, max_memory_usage = 12000000";
    rebuilds(&db, &db.store_limited(small).await).await;
    let standing = tick(&db).await;
    let whys: BTreeSet<&str> = (standing.iter()).map(|f| f.table.reason.as_str()).collect();
    assert_eq!(whys, BTreeSet::from(["there was not enough memory for it"]));
    assert!(
        standing.iter().any(|f| f.table.table == "overlap"),
        "{standing:?}"
    );
    assert!(standing.iter().all(|f| f.job == "rebuilds"), "{standing:?}");
    for (surface, text) in texts(&surfaces) {
        for says in ["failed: there was not enough memory for it", "try since "] {
            assert!(text.contains(says), "{surface} does not say {says}: {text}");
        }
    }
    let (status, _, text) = page(surfaces.addr, "/v1/stats/overlap", &[&surfaces.bearer()]);
    assert_eq!(status, 503, "{text}");
    let problem: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(problem["title"], "The count of this statistic failed");
    let detail = problem["detail"].as_str().unwrap();
    assert!(
        detail.contains("overlap failed: there was not enough memory for it; 1 try since "),
        "{detail}"
    );
    assert!(
        detail.contains("; the next try is at ") && !detail.contains("counted now"),
        "{detail}"
    );
    let wait = problem["retry_after_s"].as_i64().unwrap();
    assert!((0..=NEXT_MS / 1000).contains(&wait), "{wait}");
    let shown = words(&surfaces.served("/stats/overlap"));
    assert!(
        shown.contains("failed: the count is tried again") && shown.contains("overlap failed"),
        "{shown}"
    );
    let (exit, out, err) = surfaces.run(&["stats", "overlap"]);
    assert_eq!(exit, Some(1), "{out}{err}");
    assert!(
        err.contains("overlap failed: there was not enough memory for it"),
        "{err}"
    );
    let home = words(&surfaces.served("/"));
    assert!(home.contains("The first count failed"), "{home}");

    // every row of the table breaks the constraint, and the engine quotes the row in its error
    record::ch(
        &db,
        "ALTER TABLE overlap ADD CONSTRAINT none CHECK events = 0 AND month = 0",
    )
    .await;
    rebuilds(&db, db.store()).await;
    let standing = tick(&db).await;
    let tables: Vec<(&str, Option<&str>)> = (standing.iter())
        .map(|f| (f.table.table.as_str(), f.table.waits_for.as_deref()))
        .collect();
    assert_eq!(
        tables,
        [("overlap", None), ("replication_month", Some("overlap"))]
    );
    let cause = &standing[0].table;
    let reason = "ClickHouse refused a statement (VIOLATED_CONSTRAINT, code 469)";
    assert_eq!(
        (cause.why, cause.reason.as_str()),
        (FailedWhy::Other, reason)
    );
    assert_eq!(standing[1].table.reason, cause.reason);
    for (surface, text) in texts(&surfaces) {
        let said = text.contains(&format!("overlap failed: {reason}"))
            && text.contains("replication_month");
        assert!(said, "{surface}: {text}");
        assert!(!text.contains("enough memory"), "{surface}: {text}");
    }
    let served: Value = serde_json::from_str(&surfaces.served("/v1/status")).unwrap();
    let maintain = &served["roles"]["maintain"]["failed"];
    assert_eq!(maintain[0]["table"], "overlap");
    assert_eq!(maintain[1]["waits_for"], "overlap");
    let replication: Value =
        serde_json::from_str(&surfaces.served("/v1/stats/replication")).unwrap();
    assert_eq!(
        replication["failed"]["table"], "replication_month",
        "{replication}"
    );
    assert_eq!(replication["failed"]["waits_for"], "overlap");
    let shown = words(&surfaces.served("/stats/replication"));
    let says = format!("replication_month waits for overlap, which failed: {reason}.");
    assert!(
        shown.contains("The last count of these numbers failed") && shown.contains(&says),
        "{shown}"
    );
    let events: Value = serde_json::from_str(&surfaces.served("/v1/stats/events")).unwrap();
    assert_eq!(events["failed"], Value::Null, "{events}");
    assert!(events["complete_to"].is_string());

    record::ch(&db, "ALTER TABLE overlap DROP CONSTRAINT none").await;
    rebuilds(&db, db.store()).await;
    assert_eq!(tick(&db).await, []);
    for (surface, text) in texts(&surfaces) {
        for says in ["overlap", "replication_month", "statistics failed"] {
            assert!(!text.contains(says), "{surface} says {says}: {text}");
        }
    }
    // the look at the state of the tables is 10 s old at most
    let (paths, mut answer) = (["overlap", "replication"], Value::Null);
    for path in paths {
        for _ in 0..60 {
            answer = serde_json::from_str(&surfaces.served(&format!("/v1/stats/{path}"))).unwrap();
            if answer["failed"].is_null() && answer["complete_to"].is_string() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        assert_eq!(answer["failed"], Value::Null, "{answer}");
        assert!(answer["complete_to"].is_string(), "{answer}");
    }
}
