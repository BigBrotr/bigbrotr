//! The collect lock and the session ids of collect (docs/spec/collect.md#role, #sessions) on the PostgreSQL of
//! compose.yaml. The holder of the lock is read in `pg_locks` with the SQL of this file, written from the PostgreSQL
//! manual ("Advisory locks": a bigint key is `classid`, the high half, and `objid`, the low half, with `objsubid` 1).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashSet;

use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Epoch;
use bigbrotr_store::{Error, Store};

/// "bbcollec", as docs/spec/collect.md#role writes it.
const KEY: i64 = 0x6262636f6c6c6563;

/// The pid of the backend that holds the collect lock of the test database, if one does.
async fn holder(db: &TempDb) -> Option<i32> {
    db.postgres()
        .query_opt(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid",
            &[&KEY],
        )
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// Ends every backend of the test database but the test's own: the connections of every store and lock of it.
async fn end_backends(db: &TempDb) -> usize {
    db.postgres()
        .query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap()
        .len()
}

fn postgres_url(db: &TempDb) -> String {
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name())
}

/// A second store on the test pair: another process.
async fn second(db: &TempDb) -> Store {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    Store::connect(
        &format!("{}/{}", ch.trim_end_matches('/'), db.name()),
        &postgres_url(db),
    )
    .await
    .unwrap()
}

fn locked<T>(r: Result<T, Error>) -> bool {
    match r {
        Err(e @ Error::CollectLocked) => {
            assert_eq!(
                (e.exit_code(), e.to_string().as_str()),
                (1, "another collect holds this database")
            );
            true
        }
        Err(e) => panic!("{e}"),
        Ok(_) => false,
    }
}

async fn sequence(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM session_id",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

async fn epochs(db: &TempDb) -> i64 {
    db.postgres()
        .query_one("SELECT count(*) FROM batch", &[])
        .await
        .unwrap()
        .get(0)
}

/// An empty epoch with this number, sealed now: the chain commits one each epoch length.
fn empty(number: u64) -> Epoch {
    let mut e = testkit::epoch(number);
    testkit::seal(&mut e, 1_000, 0);
    e
}

// Property: the collect lock admits one holder per database, also two takes in one process; the second gets exit 1
// and the message of collect.md#role, and a dropped lock is free. Source of truth: `pg_locks`, a blocking
// `pg_advisory_lock` of the test's own connection, and docs/spec/collect.md#role.
#[tokio::test]
async fn collect_lock_is_exclusive() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    assert!(holder(&db).await.is_some());
    let other = second(&db).await;
    assert!(locked(other.collect_lock().await));
    assert!(locked(db.store().collect_lock().await));
    drop(lock);
    // Returns once the connection of the dropped lock has released it: no wait on a clock.
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&KEY])
        .await
        .unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&KEY])
        .await
        .unwrap();
    let _taken = other.collect_lock().await.unwrap();
}

// Property: every backend of the database ended, three times: each time the next request of the writer of collect
// opens a new connection that holds the lock again, the epoch commits on it, and the block of session ids that ends
// after it comes through it. 3,001 ids: four blocks, three of them taken after an end; no id repeats. A second
// store is refused at the end. Source of truth: `pg_locks`, the `batch` rows, the sequence `session_id` (the value n
// gives the ids 1000 n to 1000 n + 999, docs/spec/collect.md#sessions), the ids drawn.
#[tokio::test]
async fn lock_taken_again_after_every_backend_ends() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut w = db.store().collect_writer(lock).await.unwrap();
    let mut ids = w.session_ids();
    let mut seen = HashSet::new();
    assert!(seen.insert(ids.next().await.unwrap().0));
    for round in 1..=3_i64 {
        let before = holder(&db).await.unwrap();
        // The store of the test is its own connection: the one ended is the writer's.
        assert_eq!(end_backends(&db).await, 1);
        // The client can learn of the end only from the epoch transaction: then the epoch is sent again, as the chain
        // does, on a new connection.
        let epoch = empty(round.unsigned_abs());
        if let Err(e) = w.commit(&epoch).await {
            assert!(matches!(e, Error::Postgres { .. }), "{e}");
            w.commit(&epoch).await.unwrap();
        }
        let after = holder(&db).await.unwrap();
        assert_ne!(after, before, "round {round}");
        assert_eq!(epochs(&db).await, round);
        // The 999 ids left in the block come from RAM; the 1,000th needs a block, on the new connection.
        for _ in 0..1_000 {
            assert!(seen.insert(ids.next().await.unwrap().0));
        }
        assert_eq!(holder(&db).await, Some(after), "round {round}");
        assert_eq!(sequence(&db).await, round + 1);
    }
    assert_eq!(seen.len(), 3_001);
    assert_eq!(seen.iter().min().copied().unwrap(), 1_000);
    assert_eq!(seen.iter().max().copied().unwrap(), 4 * 1_000);
    assert!(locked(second(&db).await.collect_lock().await));
}

// Property: another process takes the collect lock after the connection of the writer of collect ended: the writer
// commits no epoch and takes no block of session ids after that, each with `CollectLocked` (collect exits 1); the
// other process keeps the lock. Source of truth: `pg_locks`, `pg_try_advisory_lock` on a connection of the test opened
// before the end, the `batch` rows, the sequence `session_id`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_holder_stops_the_writer() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut w = db.store().collect_writer(lock).await.unwrap();
    let mut ids = w.session_ids();
    ids.next().await.unwrap();
    w.commit(&empty(1)).await.unwrap();
    let old = holder(&db).await.unwrap();
    let (rival, connection) = tokio_postgres::connect(&postgres_url(&db), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let rival_pid: i32 = rival
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&old])
        .await
        .unwrap();
    // The writer opens no connection by itself: the rival takes the lock once the ended backend has released it.
    while !rival
        .query_one("SELECT pg_try_advisory_lock($1)", &[&KEY])
        .await
        .unwrap()
        .get::<_, bool>(0)
    {}
    // The first try can still go to the ended connection; the second opens a new one.
    let epoch = empty(2);
    let refused = match w.commit(&epoch).await {
        Err(Error::Postgres { .. }) => w.commit(&epoch).await,
        r => r,
    };
    assert!(locked(refused));
    assert_eq!(epochs(&db).await, 1);
    // The ids left in the block come from RAM; no new block is taken without the lock.
    for _ in 1..1_000 {
        ids.next().await.unwrap();
    }
    assert!(locked(ids.next().await));
    assert_eq!(sequence(&db).await, 1);
    assert_eq!(holder(&db).await, Some(rival_pid));
}
