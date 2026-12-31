//! A statistic that failed is said on every surface (docs/spec/statistics.md#failed).

use std::collections::BTreeSet;
use std::time::SystemTime;

use bigbrotr_census::discover;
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

use super::common::role::wait_until;
use super::one_count::{Surfaces, words};
use super::record::{self, DAY, R};
use super::{page, states_matrix};

const MEMORY: &str = "there was not enough memory for it";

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
    states_matrix::beside_collect(db, Box::pin(work)).await;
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
/// made nothing says anything any more, and once maintain is stopped an answer keeps its numbers and names that role, and
/// no database that answers. A visitor with no token gets the same reason and no number of the host. Source of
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
    let surfaces = Surfaces::of(&db, "access = \"public\"").await;

    // a row of these two tables takes 160 MB while it is written, and nothing else here comes near the limit
    let ch = async |sql: &str| record::ch(&db, sql).await;
    let wide = "ADD CONSTRAINT wide CHECK length(range(toUInt64(20000000 + month % 1))) > 0";
    ch(&format!("ALTER TABLE overlap {wide}")).await;
    let wide = wide.replace("month", "kind");
    ch(&format!("ALTER TABLE kind_day {wide}")).await;
    let small = "max_threads = 2, max_untracked_memory = 0, max_memory_usage = 100000000";
    rebuilds(&db, &db.store_limited(small).await).await;
    let standing = tick(&db).await;
    let own: BTreeSet<&str> = (standing.iter())
        .filter(|f| f.table.waits_for.is_none())
        .map(|f| f.table.table.as_str())
        .collect();
    assert_eq!(own, BTreeSet::from(["kind_day", "overlap"]), "{standing:?}");
    for f in &standing {
        let (why, reason) = (f.table.why, f.table.reason.as_str());
        assert_eq!(
            (why, reason, f.job),
            (FailedWhy::Memory, MEMORY, "rebuilds")
        );
    }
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
    // a visitor reads the same, and nothing of the state of the installation
    let (_, _, visitor) = page(surfaces.addr, "/v1/stats/overlap", &[]);
    let visitor: Value = serde_json::from_str(&visitor).unwrap();
    assert_eq!(visitor["detail"], problem["detail"]);
    let (status, _, text) = page(surfaces.addr, "/v1/status", &[]);
    assert!(
        status >= 400 && !text.contains("overlap"),
        "{status} {text}"
    );
    let wait = problem["retry_after_s"].as_i64().unwrap();
    assert!((0..=NEXT_MS / 1000).contains(&wait), "{wait}");
    let shown = words(&surfaces.served("/stats/overlap"));
    assert!(
        shown.contains("could not be counted") && shown.contains("Overlap failed"),
        "{shown}"
    );
    let (exit, out, err) = surfaces.run(&["stats", "overlap"]);
    assert_eq!(exit, Some(1), "{out}{err}");
    assert!(
        err.contains("overlap failed: there was not enough memory for it"),
        "{err}"
    );
    let home = words(&surfaces.served("/"));
    assert!(home.contains("One of the first counts failed"), "{home}");

    // every row of the table breaks the constraint, and the engine quotes the row in its error
    ch("ALTER TABLE kind_day DROP CONSTRAINT wide").await;
    ch("ALTER TABLE overlap DROP CONSTRAINT wide").await;
    ch("ALTER TABLE overlap ADD CONSTRAINT none CHECK month = 0").await;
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
    // Its older months would stay, but this table has none yet, so the question waits with it.
    let groups = "/v1/stats/replication?count_by=content_groups";
    let problem: Value = serde_json::from_str(&surfaces.served(groups)).unwrap();
    let says =
        format!("replication_month waits for overlap, which failed: {reason}; 2 tries since ");
    assert!(
        problem["detail"].as_str().unwrap().contains(&says),
        "{problem}"
    );
    let events: Value = serde_json::from_str(&surfaces.served("/v1/stats/events")).unwrap();
    assert_eq!(events["failed"], Value::Null, "{events}");
    assert!(events["complete_to"].is_string());

    ch("ALTER TABLE overlap DROP CONSTRAINT none").await;
    rebuilds(&db, db.store()).await;
    assert_eq!(tick(&db).await, []);
    let is_whole = async |path: &'static str| {
        wait_until(path, &surfaces.role, || async {
            let doc: Value = serde_json::from_str(&surfaces.served(path)).unwrap();
            doc["failed"].is_null() && doc["complete_to"].is_string()
        })
        .await;
    };
    is_whole("/v1/stats/overlap").await;
    is_whole(groups).await;
    let numbers = |doc: &Value| (doc["items"].clone(), doc["complete_to"].clone());
    let before: Value = serde_json::from_str(&surfaces.served("/v1/stats/overlap")).unwrap();

    // a rebuild that fails leaves the numbers of the table that it was to replace
    ch("ALTER TABLE overlap ADD CONSTRAINT none CHECK month = 0").await;
    let queued = "INSERT INTO job (name, state) VALUES ('rebuild:overlap', 'queued')";
    record::pg(&db, queued).await;
    rebuilds(&db, db.store()).await;
    assert_eq!(tick(&db).await[0].table.table, "overlap");
    wait_until("the answer names the failure", &surfaces.role, || async {
        let doc: Value = serde_json::from_str(&surfaces.served("/v1/stats/overlap")).unwrap();
        doc["failed"]["table"] == "overlap" && numbers(&doc) == numbers(&before)
    })
    .await;
    let shown = words(&surfaces.served("/stats/overlap"));
    let says = format!("overlap failed: {reason}.");
    assert!(
        shown.contains("The last count of these numbers failed") && shown.contains(&says),
        "{shown}"
    );
    let (exit, out, err) = surfaces.run(&["stats", "overlap"]);
    assert_eq!(exit, Some(0), "{out}{err}");

    ch("ALTER TABLE overlap DROP CONSTRAINT none").await;
    rebuilds(&db, db.store()).await;
    assert_eq!(tick(&db).await, []);
    for (surface, text) in texts(&surfaces) {
        for says in ["overlap", "replication_month", "statistics failed"] {
            assert!(!text.contains(says), "{surface} says {says}: {text}");
        }
    }
    is_whole("/v1/stats/overlap").await;
    is_whole(groups).await;

    let stopped = "UPDATE role_status SET state = 'stopped' WHERE role = 'maintain'";
    record::pg(&db, stopped).await;
    wait_until("the answer names the role", &surfaces.role, || async {
        let doc: Value = serde_json::from_str(&surfaces.served("/v1/stats/overlap")).unwrap();
        doc["missing"]["failed"] == "not_measured" && doc["items"].is_array()
    })
    .await;
    let shown = words(&surfaces.served("/stats/overlap"));
    let (exit, out, err) = surfaces.run(&["stats", "overlap"]);
    assert_eq!(exit, Some(0), "{out}{err}");
    for (surface, text) in [("the page", shown), ("the command", format!("{out}{err}"))] {
        assert!(
            text.contains("aintain does not run") && !text.contains("PostgreSQL"),
            "{surface}: {text}"
        );
    }
}

/// Property: when a pass of the discovery cannot read an event, `status`, `doctor`, `/status` and `/v1/status` say so
/// with the reason, the day whose relays can be missing and the next try of the census, not of maintain, and no answer
/// of a statistic speaks of it. The next pass that reads it ends that. Source of truth: docs/spec/census.md
/// (read-left), the event of 60 MB and the statement of 40 MB, which this test sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_discovery_is_said_everywhere() {
    let db = record::database().await;
    let now = record::now_ms();
    let relays = [R::active(1, "wss://relay.example.com", 1, "up")];
    record::registry(&db, &relays, now).await;
    let day = now / DAY - 1;
    record::ch(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 1, unhex(repeat('9b', 32)), {day} * 86400, unhex(repeat('07', 32)), unhex(repeat('00', 64)), \
               [['r', 'wss://named.example.com'], ['e', '', arrayStringConcat(arrayMap(i -> repeat('0123456789', 1000000), \
                 range(6)))]], '', 0, 'full', {day}"
        ),
    )
    .await;
    states_matrix::day_ended(&db).await;
    let surfaces = Surfaces::of(&db, "access = \"public\"").await;
    let pass = async |store: &Store| {
        let mut queue = store.discovery().await.unwrap().unwrap();
        let read = discover::pass(store, Some(&mut queue), None, None, record::now_ms()).await;
        queue.close().await.unwrap();
        read.is_ok()
    };
    let small = "max_threads = 2, max_memory_usage = 40000000";
    assert!(!pass(&db.store_limited(small).await).await);
    let standing = tick(&db).await;
    let [failed] = standing.as_slice() else {
        panic!("{standing:?}");
    };
    assert_eq!(failed.table.table, "discovery");
    assert!(
        failed
            .table
            .next_ms
            .is_some_and(|next| next > now + DAY / 48)
    );
    let day = bigbrotr_store::calendar::date(u64::try_from(day).unwrap());
    let says = format!(
        "discovery failed: {MEMORY}; relays named in events that arrived on {day} can be missing"
    );
    for (surface, text) in texts(&surfaces) {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains(&says),
            "{surface} does not say {says}: {text}"
        );
    }
    let served: Value = serde_json::from_str(&surfaces.served("/v1/status")).unwrap();
    let of_maintain = &served["roles"]["maintain"]["failed"];
    assert_eq!(of_maintain[0]["table"], "discovery");
    // the index waits for any statistic, the question for its own table: neither waits for the discovery
    let index: Value = serde_json::from_str(&surfaces.served("/v1/stats")).unwrap();
    let wait = &index["first_count"];
    assert!(wait.is_object() && wait["failed"].is_null(), "{index}");
    let text = surfaces.served("/v1/stats/overlap");
    assert!(!text.contains("discovery failed"), "{text}");

    assert!(pass(db.store()).await);
    assert_eq!(tick(&db).await, []);
    for (surface, text) in texts(&surfaces) {
        assert!(!text.contains("discovery failed"), "{surface}: {text}");
    }
}
