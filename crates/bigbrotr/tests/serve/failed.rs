//! A pass of the discovery that failed is said on every surface.

use std::time::SystemTime;

use bigbrotr_census::discover;
use bigbrotr_core::doc::FailedTable;
use bigbrotr_jobs::stats::failed::{self, Standing};
use bigbrotr_query::status::{EVALUATED, FAILED};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::one_count::{Surfaces, words};
use super::record::{self, DAY, R};

const MEMORY: &str = "there was not enough memory for it";

/// The next try of each failure here.
const NEXT_MS: i64 = 17 * 60_000 + 30_000;

/// What maintain writes at a tick: the failures as its jobs left them, each with its next try.
async fn tick(db: &TempDb) -> Vec<Standing> {
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let now = SystemTime::now();
    let standing = failed::standing(&coordination).await.unwrap();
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

/// The text of each surface that has the state of the whole installation.
fn texts(surfaces: &Surfaces) -> [(&'static str, String); 3] {
    [
        ("status", surfaces.run(&["status"]).1),
        ("doctor", surfaces.run(&["doctor"]).1),
        ("/status", words(&surfaces.served("/status"))),
    ]
}

/// Property: when a pass of the discovery cannot read an event, `status`, `doctor`, `/status` and `/v1/status` say so
/// with the reason, the day whose relays can be missing and the next try of the census, not of maintain. The next pass that reads it ends that. Source of truth: docs/spec/census.md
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
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, unhex(repeat('9b', 32)), {day} * 86400, unhex(repeat('07', 32)), unhex(repeat('00', 64)), \
               [['r', 'wss://named.example.com'], ['e', '', arrayStringConcat(arrayMap(i -> repeat('0123456789', 1000000), \
                 range(6)))]], '', 0, 'full', {day}"
        ),
    )
    .await;
    // both lanes of collect have an epoch of today, so yesterday is closed
    let today = now / DAY;
    let epochs = format!(
        "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) \
         VALUES ({today}, 'live', now(), {today}, 0, 1), (1000000 + {today}, 'bulk', now(), {today}, 0, 1)"
    );
    record::pg(&db, &epochs).await;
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
    assert!(pass(db.store()).await);
    assert_eq!(tick(&db).await, []);
    for (surface, text) in texts(&surfaces) {
        assert!(!text.contains("discovery failed"), "{surface}: {text}");
    }
}
