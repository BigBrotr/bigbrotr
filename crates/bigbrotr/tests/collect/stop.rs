//! A stop whose engine is away.

use std::net::SocketAddr;
use std::process::Stdio;

use bigbrotr_core::Event;
use bigbrotr_replay::Rate;
use bigbrotr_store::Store;
use bigbrotr_store::client::RowStream;
use bigbrotr_store::testkit::TempDb;

use super::common::proxy::Proxy;
use super::common::role::{
    CLEAN_STOP, Collect, count, get, listening, live_open, replay, urls, wait_until,
};
use super::start::{ago, judged};
use super::{env, live_only};

/// The body rows of `e` and the relays that a sighting says gave it: the recovery after a restart may give a copy that
/// came live once more, which is a row of its own method.
async fn stored(db: &TempDb, e: &Event) -> (u64, u64) {
    let of = |what: &str| format!("SELECT {what} WHERE id = unhex('{}')", hex::encode(e.id.0));
    (
        count(db, &of("count() FROM events FINAL")).await,
        count(db, &of("count(DISTINCT relay) FROM sightings")).await,
    )
}

// stop::engine_away. Property: a SIGTERM while an epoch cannot be stored ends collect within the 30 s of a clean stop:
// exit 1, a log that says that the newest rows are not stored and that the next start asks for them again (each lane of
// the writer can have an epoch that waits, so it names no number), no line of a clean
// stop, and `status` reads `stopped`. The next start, with the engine back, stores the event of that epoch once. Race:
// the event comes while ClickHouse is away, so its epoch is sent again and again when the signal comes. Source of
// truth: docs/spec/collect.md#start-stop-crash, the record by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engine_away() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let urls = urls(&net);
    let mut env = env(&db, &urls);
    let url = env
        .iter_mut()
        .find(|(k, _)| *k == "BIGBROTR_CLICKHOUSE_URL");
    let url = &mut url.unwrap().1;
    let at = url.split_once('@').unwrap().1;
    let engine = at.split_once('/').unwrap().0.to_owned();
    let proxy = Proxy::to(engine.clone()).await;
    *url = url.replace(&engine, &proxy.addr.to_string());
    let events = ago(2, 5);

    let c = Collect::spawn(&env, &[], Stdio::null());
    live_open(&db, &c, 1).await;
    net.publish(0, events[0].clone());
    wait_until("the first event", &c, || async {
        stored(&db, &events[0]).await == (1, 1)
    })
    .await;
    proxy.set(false);
    net.publish(0, events[1].clone());
    wait_until("an epoch that is sent again", &c, || async {
        c.count("epoch not acknowledged") > 0
    })
    .await;
    let (status, log) = c.term_within(CLEAN_STOP).await;
    assert_eq!(status.code(), Some(1), "{log}");
    let said = "the newest rows are not stored, the next start asks for them again";
    assert!(log.contains(said), "{log}");
    assert!(!log.contains("the last epoch is acknowledged"), "{log}");
    assert_eq!(judged(&db, &urls).0, "stopped");
    assert_eq!(stored(&db, &events[1]).await, (0, 0));

    let c = live_only(&db, &urls);
    wait_until("the event of the lost epoch", &c, || async {
        stored(&db, &events[1]).await == (1, 1)
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    assert_eq!(stored(&db, &events[0]).await, (1, 1));
}

/// Two statements that run until they are dropped, on the login of `store`: they wait for their places as a role does.
async fn two_running(store: &Store) -> [RowStream<u64>; 2] {
    let sql = "SELECT number FROM numbers(1000000000000)";
    let mut held = [(); 2].map(|()| store.clickhouse().query(sql).fetch::<u64>());
    for rows in &mut held {
        rows.next().await.unwrap();
    }
    held
}

/// What collect counts as refused.
async fn refused(at: SocketAddr) -> u64 {
    let Some((200, body)) = get(at, "/metrics").await else {
        return 0;
    };
    let line = body
        .lines()
        .find_map(|l| l.strip_prefix("bb_store_statements_refused_total "));
    line.unwrap().parse().unwrap()
}

// stop::a_busy_engine_ends_no_collect. Property: a ClickHouse that runs as many statements as it takes ends no collect.
// At its start collect waits, counts the refusals and says since when in PostgreSQL; when places are free it goes on by
// itself, and an event that came in a second such time is stored once, after it. A SIGTERM in a third one ends the wait
// within the 30 s of a clean stop, exit 1, as with an engine that is away. Source of truth:
// docs/spec/deploy.md#places, docs/spec/collect.md#start-stop-crash; ClickHouse takes two statements of this user, and
// the test runs two; the record by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_engine_ends_no_collect() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let urls = urls(&net);
    let events = ago(3, 5);
    let user = db.user("collect");
    let sql = format!("ALTER USER {user} MODIFY SETTINGS max_concurrent_queries_for_user = 2");
    db.clickhouse().query(&sql).execute().await.unwrap();
    let beside = db.store_as("collect").await;

    let held = two_running(&beside).await;
    let c = live_only(&db, &urls);
    let at = listening(&c).await;
    wait_until("refusals at the start", &c, || async {
        refused(at).await > 3
    })
    .await;
    wait_until("the wait in PostgreSQL", &c, || async {
        let sql = "SELECT count(*) FROM statement_wait WHERE role = 'collect' AND since < at";
        let rows = db.postgres().query_one(sql, &[]).await.unwrap();
        rows.get::<_, i64>(0) == 1
    })
    .await;
    drop(held);
    live_open(&db, &c, 1).await;
    net.publish(0, events[0].clone());
    wait_until("the first event", &c, || async {
        stored(&db, &events[0]).await == (1, 1)
    })
    .await;

    let held = two_running(&beside).await;
    let before = refused(at).await;
    net.publish(0, events[1].clone());
    wait_until("refusals of a collect that runs", &c, || async {
        refused(at).await > before + 10
    })
    .await;
    assert_eq!(stored(&db, &events[1]).await, (0, 0));
    drop(held);
    wait_until("the second event", &c, || async {
        stored(&db, &events[1]).await == (1, 1)
    })
    .await;

    let _held = two_running(&beside).await;
    net.publish(0, events[2].clone());
    let before = refused(at).await;
    wait_until("refusals before the stop", &c, || async {
        refused(at).await > before + 10
    })
    .await;
    let (status, log) = c.term_within(CLEAN_STOP).await;
    assert_eq!(status.code(), Some(1), "{log}");
    let said = "the newest rows are not stored, the next start asks for them again";
    assert!(log.contains(said), "{log}");
    assert_eq!(stored(&db, &events[2]).await, (0, 0));
}
