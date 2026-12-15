//! The collect lock and the session ids of collect (docs/spec/collect.md#role, #sessions) on the PostgreSQL of
//! compose.yaml. The holder of the lock is read in `pg_locks` with the SQL of this file, written from the PostgreSQL
//! manual ("Advisory locks": a bigint key is `classid`, the high half, and `objid`, the low half, with `objsubid` 1).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashSet;
use std::time::Duration;

use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::testkit::TempDb;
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

/// A connection to the database of `BB_TEST_POSTGRES`, not the test's.
async fn admin(db: &TempDb) -> tokio_postgres::Client {
    let url = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    assert!(!url.ends_with(db.name()));
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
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

fn locked(r: Result<CollectLock, Error>) -> bool {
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

/// The lock has not ended: `lost` is not ready.
async fn still_held(lock: &mut CollectLock) {
    tokio::select! {
        biased;
        cause = lock.lost() => panic!("the lock is lost: {cause}"),
        () = std::future::ready(()) => {}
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

// Property: every backend of the database ended, three times, while ids are drawn: each time the lock is held again
// by a new backend, the block of ids that ends after it comes through that backend, and no id repeats. 3,001 ids:
// four blocks, three of them taken after an end. A second store is refused at the end, and the lock was never lost.
// Source of truth: `pg_locks`, the sequence `session_id` (the value n gives the ids 1000 n to 1000 n + 999,
// docs/spec/collect.md#sessions), the ids drawn.
#[tokio::test]
async fn lock_taken_again_after_every_backend_ends() {
    let db = TempDb::new().await;
    let mut lock = db.store().collect_lock().await.unwrap();
    let mut ids = lock.ids();
    let mut seen = HashSet::new();
    assert!(seen.insert(ids.next().await.unwrap().0));
    for round in 1..=3 {
        let before = holder(&db).await.unwrap();
        // The store of the test is its own connection: the one ended is the lock's.
        assert_eq!(end_backends(&db).await, 1);
        // The 999 ids left in the block come from RAM; the 1,000th needs a block, after the end.
        for _ in 0..1_000 {
            assert!(seen.insert(ids.next().await.unwrap().0));
        }
        let after = holder(&db).await.unwrap();
        assert_ne!(after, before, "round {round}");
        assert_eq!(sequence(&db).await, round + 1);
        still_held(&mut lock).await;
    }
    assert_eq!(seen.len(), 3_001);
    let first = seen.iter().min().copied().unwrap();
    assert_eq!(first, 1_000);
    assert_eq!(seen.iter().max().copied().unwrap(), 4 * 1_000);
    assert!(locked(second(&db).await.collect_lock().await));
}

// Property: a second process that tries the lock in the gap between the end of the holder's connection and the take
// again: exactly one holds it. When the second wins, the first one's lock is lost with `CollectLocked` (collect exits
// 1) and it takes no block of ids after that; when the first wins, the second is refused. Source of truth:
// `pg_locks`, `pg_try_advisory_lock` on a connection of the test opened before the end, the sequence `session_id`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn race_in_the_gap_leaves_one_holder() {
    let db = TempDb::new().await;
    let mut lock = db.store().collect_lock().await.unwrap();
    let mut ids = lock.ids();
    ids.next().await.unwrap();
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
    // The rival asks until it holds the lock or a new backend of the first one does.
    let rival_won = loop {
        let got: bool = rival
            .query_one("SELECT pg_try_advisory_lock($1)", &[&KEY])
            .await
            .unwrap()
            .get(0);
        if got {
            break true;
        }
        if holder(&db)
            .await
            .is_some_and(|p| p != old && p != rival_pid)
        {
            break false;
        }
    };
    if rival_won {
        let cause = lock.lost().await;
        assert!(matches!(cause, Error::CollectLocked), "{cause}");
        assert_eq!(cause.exit_code(), 1);
        assert_eq!(holder(&db).await, Some(rival_pid));
        // The ids left in the block come from RAM; no new block is taken without the lock.
        for _ in 1..1_000 {
            ids.next().await.unwrap();
        }
        assert!(matches!(ids.next().await, Err(Error::CollectLocked)));
        assert_eq!(sequence(&db).await, 1);
    } else {
        let now = holder(&db).await.unwrap();
        assert!(now != old && now != rival_pid);
        still_held(&mut lock).await;
        let got: bool = rival
            .query_one("SELECT pg_try_advisory_lock($1)", &[&KEY])
            .await
            .unwrap()
            .get(0);
        assert!(!got);
    }
}

// Property: a lock that cannot be taken again ends: with no connection to the database for 60 s, `lost` gives the
// PostgreSQL error (exit 1, not `CollectLocked`) and the ids end with an error, so neither waits without end. The
// tokio clock is paused after the setup: the 60 s pass without a wait. Source of truth: docs/spec/collect.md#role
// (60 s), `ALLOW_CONNECTIONS false` of the PostgreSQL manual (no new connection to the database).
#[tokio::test]
async fn lock_not_taken_again_in_60_s_is_lost() {
    let db = TempDb::new().await;
    let mut lock = db.store().collect_lock().await.unwrap();
    let mut ids = lock.ids();
    ids.next().await.unwrap();
    // On a connection to the admin database: PostgreSQL refuses it on the database itself.
    let admin = admin(&db).await;
    let name = db.name();
    admin
        .batch_execute(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false"))
        .await
        .unwrap();
    tokio::time::pause();
    let first = tokio::time::Instant::now();
    end_backends(&db).await;
    let cause = lock.lost().await;
    let waited = first.elapsed();
    admin
        .batch_execute(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true"))
        .await
        .unwrap();
    assert!(matches!(cause, Error::Postgres { .. }), "{cause}");
    assert_eq!(cause.exit_code(), 1);
    assert!(waited >= Duration::from_secs(60), "{waited:?}");
    assert!(waited < Duration::from_secs(62), "{waited:?}");
    for _ in 1..1_000 {
        ids.next().await.unwrap();
    }
    assert!(ids.next().await.is_err());
    assert_eq!(holder(&db).await, None);
}
