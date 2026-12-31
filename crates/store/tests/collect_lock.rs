//! The collect lock and the session ids of collect (docs/spec/collect.md#role, #sessions) on the PostgreSQL of
//! compose.yaml. The holder of the lock is read in `pg_locks` with the SQL of this file, written from the PostgreSQL
//! manual ("Advisory locks": a bigint key is `classid`, the high half, and `objid`, the low half, with `objsubid` 1).
#![allow(clippy::unwrap_used, clippy::panic)]

// `seed` stays unused: the race draws no random input.
#[allow(dead_code)]
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{Access, KindPolicy, Level, Method, Received, SessionId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::chain::{Inputs, Item};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::doctor::{Args, Invariants, run_with};
use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{self, Manual, TempDb};
use bigbrotr_store::writer::{Ack, Change, Epoch, Lane, SessionMethod, SessionRow, Writer};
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

/// The writer of the live lane that `store` opens with `lock`, alone on the collect lock: the session of the bulk lane
/// has ended when it returns. So one backend holds the lock, and `holder` finds it.
async fn live_writer(db: &TempDb, store: &Store, lock: CollectLock) -> Writer {
    let writers = store.collect_writers(lock).await.unwrap();
    drop(writers.bulk);
    let holders = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                   AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid";
    within("the session of the bulk lane ends", async {
        while db
            .postgres()
            .query_one(holders, &[&KEY])
            .await
            .unwrap()
            .get::<_, i64>(0)
            > 1
        {}
    })
    .await;
    writers.live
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

/// A sealed epoch with this number and the 5 bodies of `synthetic(5)`, from one relay of the registry.
async fn bodies(db: &TempDb, number: u64) -> Epoch {
    let url = canonical("wss://relay.example.com").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let mut epoch = testkit::epoch(number);
    for a in copies(relay) {
        epoch.push(a, Seen::New);
    }
    testkit::seal(&mut epoch, 2_000, 1_000);
    epoch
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
    let mut w = live_writer(&db, db.store(), lock).await;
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
    let mut w = live_writer(&db, db.store(), lock).await;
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

/// The output of `wait`, or a panic that says `what` did not happen in 1,800 s: a lock that is not taken again fails
/// the test and does not hang it. With the dev disk stalled, the four tests of this file took 349 s together.
async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(1_800), wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in 1,800 s"))
}

/// `doctor --full` with `wait`: the bodies of the test are read whatever the day of the run is, and before `batch`.
fn every_day(wait: Duration) -> Args {
    Args {
        full: true,
        ..Args::waiting(wait)
    }
}

/// The epoch that doctor waits for, when collect holds the database and its wait is 0.
fn in_flight<T>(r: Result<T, Error>) -> Option<u64> {
    match r {
        Err(Error::EpochInFlight { epoch, waited_s: 0 }) => epoch.map(i64::cast_unsigned),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("doctor did not wait for the epoch in flight"),
    }
}

// Property: the backend that holds the collect lock ends while an epoch of collect is between its `events` and its
// `sightings` step. Once the writer sends the epoch again, a new backend holds the lock, and `doctor` waits for that
// epoch as before the end: it gives no count with a wait of 0, and with no bound it counts 0 after the epoch is
// acknowledged on the new backend. The lock and the writer are those of a store of the ClickHouse user `collect`,
// with the grants of the migrations. Source of truth: `pg_locks` and the `batch` rows, read with the SQL of this
// file; the 5 events of the epoch, held between the two steps by a constraint that no sighting meets; the write
// order of docs/spec/data.md#write-chain.
#[tokio::test]
async fn doctor_waits_for_the_epoch_of_a_lock_taken_again() {
    let db = TempDb::with_views().await;
    let collect = db.store_as("collect").await;
    let lock = collect.collect_lock().await.unwrap();
    let mut w = live_writer(&db, &collect, lock).await;
    w.commit(&empty(1)).await.unwrap();

    let live = BodyWriter::Collect(Lane::Live);
    let number = open_epoch::take(db.postgres(), live, 2).await.unwrap();
    let epoch = bodies(&db, number).await;
    let held = "ALTER TABLE sightings ADD CONSTRAINT held CHECK relay = 0";
    db.clickhouse().query(held).execute().await.unwrap();
    assert!(matches!(
        w.commit(&epoch).await,
        Err(Error::ClickHouse { .. })
    ));
    let first = holder(&db).await.unwrap();
    assert_eq!(
        in_flight(run_with(db.store(), every_day(Duration::ZERO)).await),
        Some(number)
    );

    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&first])
        .await
        .unwrap();
    // The chain sends the epoch again. A try can still go to the ended connection, where the journal row of the epoch
    // fails before any body (PostgreSQL); a later one opens a new one, which takes the lock before the first row, and
    // fails at `sightings` (ClickHouse).
    let again = within("the writer takes the lock again", async {
        loop {
            let tried = w.commit(&epoch).await;
            match holder(&db).await {
                Some(pid) if pid != first => {
                    assert!(matches!(tried, Err(Error::ClickHouse { .. })), "{tried:?}");
                    return pid;
                }
                _ => assert!(matches!(tried, Err(Error::Postgres { .. })), "{tried:?}"),
            }
        }
    })
    .await;
    assert_eq!(epochs(&db).await, 1);
    assert_eq!(
        in_flight(run_with(db.store(), every_day(Duration::ZERO)).await),
        Some(number)
    );

    // Doctor with no bound, stopped at its read of `open_epoch`, which comes after its first read of the record:
    // the test's connection holds the table until its COMMIT.
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE open_epoch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let reader = second(&db).await;
    let run = tokio::spawn(async move { run_with(&reader, every_day(Duration::MAX)).await });
    let stopped = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()";
    let doc = within(
        "doctor ends beside a collect that acknowledges its epochs",
        async {
            while db
                .postgres()
                .query_one(stopped, &[])
                .await
                .unwrap()
                .get::<_, i64>(0)
                == 0
            {
                assert!(!run.is_finished());
            }
            let release = "ALTER TABLE sightings DROP CONSTRAINT held";
            db.clickhouse().query(release).execute().await.unwrap();
            db.postgres().batch_execute("COMMIT").await.unwrap();
            // Collect lives on: the held epoch, then one with no row at each epoch length. Doctor's wait ends whichever
            // epoch was the newest at its `batch` read.
            w.commit(&epoch).await.unwrap();
            let mut next = 3;
            while !run.is_finished() {
                w.commit(&empty(next)).await.unwrap();
                next += 1;
            }
            run.await.unwrap().unwrap()
        },
    )
    .await;
    assert_eq!(doc.invariants.unwrap(), Invariants::default());
    assert_eq!(holder(&db).await, Some(again));
}

fn fenced<T>(r: Result<T, Error>) -> bool {
    match r {
        Err(e @ Error::CollectFenced) => {
            assert_eq!(e.exit_code(), 1);
            true
        }
        Err(e) => panic!("{e}"),
        Ok(_) => false,
    }
}

/// The result of `w.commit(epoch)` after the backend of the writer ended: the first try can still go to the ended
/// connection (a PostgreSQL error, as the chain sees it); the second opens a new one.
async fn commit_after_end(w: &mut Writer, epoch: &Epoch) -> Result<Ack, Error> {
    match w.commit(epoch).await {
        Err(Error::Postgres { .. }) => w.commit(epoch).await,
        r => r,
    }
}

/// Ends the backend that holds the collect lock, and returns once it is gone from `pg_stat_activity`.
async fn end_holder(db: &TempDb) {
    let pid = holder(db).await.unwrap();
    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();
    within("the ended backend leaves", async {
        while db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                &[&pid],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
            > 0
        {}
    })
    .await;
}

async fn events(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap()
}

async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM collect_fence", &[])
        .await
        .unwrap()
        .get(0)
}

// Property: a writer of collect whose backend ended while a prune replaced the fence token commits nothing more: the
// next epoch with bodies and the next block of session ids are `CollectFenced` (exit 1), and the `batch` rows, the
// sequence `session_id` and `events` are as before; the lock is free when the error returns, and a new take then holds
// it. Source of truth: `pg_locks`, `pg_stat_activity`, the `batch` rows and the sequence read with the SQL of this
// file, `count()` of `events`, docs/spec/collect.md#collect-fence.
#[tokio::test]
async fn new_fence_stops_the_writer() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut w = live_writer(&db, db.store(), lock).await;
    let mut ids = w.session_ids();
    ids.next().await.unwrap();
    w.commit(&empty(1)).await.unwrap();
    let epoch = bodies(&db, 2).await;

    end_holder(&db).await;
    db.store().fence_collect().await.unwrap();
    assert!(fenced(commit_after_end(&mut w, &epoch).await));
    assert_eq!(holder(&db).await, None);
    assert_eq!(epochs(&db).await, 1);
    assert_eq!(events(&db).await, 0);
    for _ in 1..1_000 {
        ids.next().await.unwrap();
    }
    assert!(fenced(ids.next().await));
    assert!(fenced(w.commit(&epoch).await));
    assert_eq!(sequence(&db).await, 1);
    assert_eq!(epochs(&db).await, 1);
    assert_eq!(events(&db).await, 0);
    assert_eq!(holder(&db).await, None);

    let _again = db.store().collect_lock().await.unwrap();
    assert!(holder(&db).await.is_some());
}

/// The order of the prune's two steps and the writer's commit in one round of `fence_or_lock_is_seen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    /// The prune replaces the token and reads the lock before the commit starts.
    FenceFirst,
    /// The commit is acknowledged before the prune starts.
    CommitFirst,
    /// Both at once.
    Race,
}

// Property (race): the prune replaces the token and then reads the collect lock, while a writer whose backend ended
// takes the lock again and commits: in no round does the prune read a free lock while the writer's commit is
// acknowledged. Two rounds in a fixed order show both answers (a fence first: `CollectFenced` and a free lock; a
// commit first: acknowledged and a held lock); then 200 rounds at once, each with a new writer, for the order
// property. Source of truth: `Store::collect_locked` (`pg_locks`), the answer of the commit,
// docs/spec/collect.md#collect-fence (one of the two sees the other).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fence_or_lock_is_seen() {
    let db = TempDb::new().await;
    let prune = second(&db).await;
    let (mut acked, mut stopped) = (0, 0);
    let rounds = [Order::FenceFirst, Order::CommitFirst]
        .into_iter()
        .chain(std::iter::repeat_n(Order::Race, 200));
    for (round, order) in (0_u64..).zip(rounds) {
        let lock = db.store().collect_lock().await.unwrap();
        let mut w = live_writer(&db, db.store(), lock).await;
        end_holder(&db).await;
        let epoch = empty(round + 1);
        let commit = async {
            // As the chain sends it again: a try on the ended connection, then one on a new session.
            loop {
                match w.commit(&epoch).await {
                    Err(Error::Postgres { .. } | Error::Timeout { .. }) => {}
                    r => return r,
                }
            }
        };
        let fence = async {
            prune.fence_collect().await.unwrap();
            prune.collect_locked().await.unwrap()
        };
        let (committed, locked) = within("the round ends", async {
            match order {
                Order::FenceFirst => {
                    let locked = fence.await;
                    (commit.await, locked)
                }
                Order::CommitFirst => {
                    let committed = commit.await;
                    (committed, fence.await)
                }
                Order::Race => tokio::join!(commit, fence),
            }
        })
        .await;
        match committed {
            Ok(_) => {
                assert!(
                    locked,
                    "round {round}: a free lock beside an acknowledged commit"
                );
                assert_ne!(order, Order::FenceFirst, "round {round}");
                acked += u32::from(order == Order::Race);
            }
            Err(Error::CollectFenced) => {
                assert_ne!(order, Order::CommitFirst, "round {round}");
                if order == Order::FenceFirst {
                    assert!(!locked, "round {round}: the lock of an ended backend");
                }
                stopped += u32::from(order == Order::Race);
            }
            Err(e) => panic!("round {round}: {e}"),
        }
        drop(w);
        // The next round takes the lock once this writer's session has released it.
        db.postgres()
            .execute("SELECT pg_advisory_lock($1)", &[&KEY])
            .await
            .unwrap();
        db.postgres()
            .execute("SELECT pg_advisory_unlock($1)", &[&KEY])
            .await
            .unwrap();
    }
    eprintln!("racing rounds: acknowledged {acked}, fenced {stopped}");
    assert_eq!(acked + stopped, 200);
}

// Property: a token replaced while the session of the writer lives costs it nothing: the next 3 epochs are
// acknowledged on the same backend, which keeps the lock. Source of truth: `pg_locks` and the `batch` rows.
#[tokio::test]
async fn new_fence_beside_a_live_session_is_no_stop() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut w = live_writer(&db, db.store(), lock).await;
    w.commit(&empty(1)).await.unwrap();
    let pid = holder(&db).await.unwrap();
    db.store().fence_collect().await.unwrap();
    for n in 2..=4 {
        w.commit(&empty(n)).await.unwrap();
    }
    assert_eq!(epochs(&db).await, 4);
    assert_eq!(holder(&db).await, Some(pid));
}

// Property: `chain::run` ends with `CollectFenced` at once on a fenced writer, with no retry: the error that a retry
// cannot clear. Source of truth: the end of the task within the hang guard; a chain that retried would wait forever,
// as every try is `CollectFenced` again. The `batch` rows show nothing acknowledged.
#[tokio::test]
async fn chain_ends_on_a_new_fence() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let w = live_writer(&db, db.store(), lock).await;
    end_holder(&db).await;
    db.store().fence_collect().await.unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let (acks, ack) = tokio::sync::watch::channel(None);
    drop(tx);
    let ended = within("the chain ends", Box::pin(testkit::one_lane(rx, w, acks))).await;
    assert!(fenced(ended));
    assert!(ack.borrow().is_none());
    assert_eq!(epochs(&db).await, 0);
}

// Property: the start of another collect fences an earlier writer that lost its session: its take writes a new
// token, so the earlier writer's next commit is `CollectFenced` and never meets the epochs of the other (no retry
// without end). Source of truth: `pg_locks`, the `batch` rows and the token read with SQL.
#[tokio::test]
async fn another_start_fences_the_writer() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut w = live_writer(&db, db.store(), lock).await;
    w.commit(&empty(1)).await.unwrap();
    let before = token(&db).await;
    end_holder(&db).await;
    let other = second(&db).await;
    let mut b = live_writer(&db, &other, other.collect_lock().await.unwrap()).await;
    assert_ne!(token(&db).await, before);
    b.commit(&empty(2)).await.unwrap();
    drop(b);
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&KEY])
        .await
        .unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&KEY])
        .await
        .unwrap();
    assert!(fenced(commit_after_end(&mut w, &empty(2)).await));
    assert_eq!(epochs(&db).await, 2);
    assert_eq!(holder(&db).await, None);
}

// Property (hostile): `collect_fence` with no row: the take is an error and no session keeps the lock; the replace of
// the prune is an error too, never a fence taken as written. Source of truth: `pg_locks`, the row deleted with SQL.
#[tokio::test]
async fn no_fence_row_is_no_lock() {
    let db = TempDb::new().await;
    db.postgres()
        .execute("DELETE FROM collect_fence", &[])
        .await
        .unwrap();
    let e = db.store().collect_lock().await.err().unwrap();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert!(e.to_string().contains("collect fence"), "{e}");
    assert_eq!(holder(&db).await, None);
    let e = db.store().fence_collect().await.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
}

// Property (restricted): a writer without the collect lock, as census opens it, reads no fence: after a new token and
// the end of its backend its next commit is acknowledged on a new session, and no session holds the collect lock.
// Source of truth: `pg_locks`, `pg_stat_activity` and the `batch` rows.
#[tokio::test]
async fn writer_without_the_lock_has_no_fence() {
    let db = TempDb::new().await;
    let mut w = db.writer().await;
    w.commit(&empty(1)).await.unwrap();
    db.store().fence_collect().await.unwrap();
    assert!(end_backends(&db).await >= 1);
    commit_after_end(&mut w, &empty(2)).await.unwrap();
    assert_eq!(epochs(&db).await, 2);
    assert_eq!(holder(&db).await, None);
}

/// The clean-stop mark, read with SQL (docs/spec/data.md#postgresql, `collect_stop`).
async fn clean(db: &TempDb) -> bool {
    db.postgres()
        .query_one("SELECT clean FROM collect_stop", &[])
        .await
        .unwrap()
        .get(0)
}

async fn set_clean(db: &TempDb, clean: bool) {
    db.postgres()
        .execute("UPDATE collect_stop SET clean = $1", &[&clean])
        .await
        .unwrap();
}

/// Returns once no session holds the collect lock: a blocking take of the test's connection, then its release.
async fn lock_free(db: &TempDb) {
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&KEY])
        .await
        .unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&KEY])
        .await
        .unwrap();
}

/// The permit of a copy that the test sends to the chain, from a pool of its own: the test counts no pool. The chain
/// shrinks it to the bytes of the rows, which are less than 1 MiB here.
fn permit() -> Permit {
    Pool::new(1 << 20, 0, 0)
        .try_take(PoolKind::Live, 1 << 20)
        .unwrap()
}

/// The copies of the 5 bodies of `synthetic(5)` that `relay` served, as the producer sends them to the chain.
fn copies(relay: bigbrotr_core::RelayId) -> Vec<bigbrotr_core::verify::Admitted> {
    let policy = KindPolicy::all(Level::Full);
    synthetic(5)
        .into_iter()
        .map(|e| {
            let raw = e.to_json();
            let len = u64::try_from(raw.len()).unwrap();
            let received = Received {
                relay,
                session: SessionId(1),
                method: Method::Req,
                access: bigbrotr_core::Access::Anon,
                raw: raw.into(),
                recv_ms: 1_000,
                permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
            };
            admit(&received, &policy, 1 << 20, |_| None).unwrap()
        })
        .collect()
}

/// A chain of collect on a writer, with a clock that only the test moves: an epoch is sealed only when the test sets
/// the clock to its deadline, or when the input closes.
struct Chain {
    tx: tokio::sync::mpsc::Sender<Item>,
    acks: tokio::sync::watch::Receiver<Option<Ack>>,
    clock: Manual,
    deadline: tokio::sync::watch::Receiver<Option<i64>>,
    task: tokio::task::JoinHandle<Result<(), Error>>,
}

impl Chain {
    fn start(w: Writer) -> Chain {
        let clock = Manual::new(1_000_000);
        let w = w.with_inputs(Inputs {
            clock: Arc::new(clock.clone()),
            ..Inputs::default()
        });
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let (acks_tx, acks) = tokio::sync::watch::channel(None);
        Chain {
            tx,
            acks,
            deadline: clock.deadline(),
            clock,
            task: tokio::spawn(testkit::one_lane(rx, w, acks_tx)),
        }
    }

    /// Seals the open epoch with every item sent: the clock goes to its deadline once the chain has taken each item,
    /// which it puts into the open epoch as it takes it.
    async fn seal(&mut self) {
        while self.tx.capacity() < self.tx.max_capacity() {
            tokio::task::yield_now().await;
        }
        let now = self.clock.now();
        let due = *self
            .deadline
            .wait_for(|d| d.is_some_and(|d| d > now))
            .await
            .unwrap();
        self.clock.set(due.unwrap());
    }

    /// The acknowledgement of the epoch that `seal` sealed last: the number of an epoch is at least its seal time.
    async fn acked(&mut self) {
        let sealed = u64::try_from(self.clock.now()).unwrap();
        within(
            "the epoch is acknowledged",
            self.acks.wait_for(|a| a.is_some_and(|a| a.epoch >= sealed)),
        )
        .await
        .unwrap();
    }

    /// Closes the input and returns the end of the run and the last epoch acknowledged.
    async fn close(self) -> (Result<(), Error>, Option<u64>) {
        drop(self.tx);
        let ended = within("the chain ends", self.task).await.unwrap();
        let last = self.acks.borrow().map(|a| a.epoch);
        (ended, last)
    }
}

/// `count(*)` and `max(epoch)` of `batch`: the epochs acknowledged.
async fn batch_epochs(db: &TempDb) -> (i64, Option<i64>) {
    let r = db
        .postgres()
        .query_one("SELECT count(*), max(epoch) FROM batch", &[])
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

// Property: the mark is true only between the normal end of a chain of collect and the first take of the next
// writer, and on a new database before the first take ever: false before the first epoch of a new writer (also after
// a clean stop), true once its input closed and its last epoch is in `batch` (and false while that epoch waits for its
// `batch` row after the input closed), false again when the next `collect_lock()` returns; `Store::collect_clean`
// reads the same.
// The writer runs one chain: a second `chain::run` of it does not compile (the doc test of `chain::run`). Source of
// truth: the row read with SQL, the `batch` rows against the acknowledgements, docs/spec/statistics.md#clean-stop.
#[tokio::test]
async fn clean_mark_follows_the_writer() {
    let db = TempDb::new().await;
    assert!(clean(&db).await, "collect never ran");
    for round in 1..=2_i64 {
        let lock = db.store().collect_lock().await.unwrap();
        assert!(!clean(&db).await, "round {round}: a new writer");
        assert!(!db.store().collect_clean().await.unwrap());
        let mut chain = Chain::start(live_writer(&db, db.store(), lock).await);
        chain.seal().await;
        chain.acked().await;
        assert!(!clean(&db).await, "round {round}: a live writer");
        // The last epoch waits at its `batch` row until the test's transaction ends: the input is closed, and the
        // mark stays false until that epoch is acknowledged.
        db.postgres()
            .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
            .await
            .unwrap();
        let Chain { tx, acks, task, .. } = chain;
        drop(tx);
        within("the last epoch waits for `batch`", async {
            while db
                .postgres()
                .query_one(
                    "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation \
                     WHERE c.relname = 'batch' AND NOT l.granted",
                    &[],
                )
                .await
                .unwrap()
                .get::<_, i64>(0)
                == 0
            {}
        })
        .await;
        assert!(
            !clean(&db).await,
            "round {round}: the last epoch not acknowledged"
        );
        db.postgres().batch_execute("COMMIT").await.unwrap();
        let ended = within("the chain ends", task).await.unwrap();
        let last = acks.borrow().map(|a| a.epoch);
        ended.unwrap();
        assert!(clean(&db).await, "round {round}: after the clean end");
        assert!(db.store().collect_clean().await.unwrap());
        let last = i64::try_from(last.unwrap()).unwrap();
        assert_eq!(
            batch_epochs(&db).await,
            (2 * round, Some(last)),
            "two epochs a round"
        );
        lock_free(&db).await;
    }
    let _lock = db.store().collect_lock().await.unwrap();
    assert!(!clean(&db).await, "the next take clears it");
}

// Property (fault injection): the backend of the writer ends between two epochs, and again inside an epoch between
// its `sightings` and `sessions` steps (INSERT on `sessions` revoked from the user `collect` until then): through each
// gap and each take again the mark stays false; once the input closes, it is true. Source of truth: the row read with
// SQL, `pg_terminate_backend`, `sightings` and `sessions` counted in ClickHouse, the `batch` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_session_keeps_the_mark_false() {
    let db = TempDb::new().await;
    set_clean(&db, true).await;
    let collect = db.store_as("collect").await;
    let relay = collect
        .relay_id(&canonical("wss://relay.example.com").unwrap(), "operator")
        .await
        .unwrap();
    let mut registry = prometheus_client::registry::Registry::default();
    let metrics = bigbrotr_store::metrics::register(&mut registry);
    // The `sessions` steps that the writer has run, failed or not: read in this process, with no request.
    let sessions_steps = || {
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        text.lines()
            .find_map(|l| {
                l.strip_prefix("bb_store_chain_seconds_count{lane=\"live\",step=\"sessions\"} ")?
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or_else(|| panic!("no sessions step: {text}"))
    };
    let w = live_writer(&db, &collect, collect.collect_lock().await.unwrap()).await;
    let mut chain = Chain::start(w.with_metrics(metrics));
    assert!(!clean(&db).await);
    chain.seal().await;
    chain.acked().await;
    end_holder(&db).await;
    assert!(!clean(&db).await, "between two epochs");
    chain.seal().await;
    chain.acked().await;
    assert!(holder(&db).await.is_some());
    assert!(!clean(&db).await, "after the take again");

    db.revoke_insert("sessions").await;
    for a in copies(relay) {
        chain
            .tx
            .send(Item::Copy(a, Seen::New, permit()))
            .await
            .unwrap();
    }
    chain
        .tx
        .send(Item::Session(
            SessionRow {
                id: SessionId(1),
                relay,
                access: Access::Anon,
                method: SessionMethod::Req,
                filter: "{}".to_owned(),
                t_from: 0,
                t_to: 1,
                started_ms: 1_000,
                ended_ms: 2_000,
                found: 5,
                missing: 0,
                remote_ids: 0,
                bytes: 0,
                messages: 0,
                pages: 1,
                rejected: Vec::new(),
                unserved: Vec::new(),
                tls: true,
                status: Status::Ok,
                compared: 0,
                missing_known: 0,
            },
            bigbrotr_store::writer::Stream::History,
            Change::Keep,
        ))
        .await
        .unwrap();
    let before = sessions_steps();
    chain.seal().await;
    // The `sessions` step of the epoch ran and was refused: its `sightings` step is done.
    within("the sessions step of the epoch is refused", async {
        while sessions_steps() == before {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let count = async |sql: &str| -> u64 { db.clickhouse().query(sql).fetch_one().await.unwrap() };
    assert_eq!(count("SELECT count() FROM sightings").await, 5);
    assert_eq!(count("SELECT count() FROM sessions").await, 0);
    end_holder(&db).await;
    assert!(!clean(&db).await, "inside the epoch");
    db.grant_insert("sessions").await;
    chain.acked().await;
    assert_eq!(count("SELECT count() FROM sessions").await, 1);
    assert!(!clean(&db).await, "after the epoch");
    let (ended, last) = chain.close().await;
    ended.unwrap();
    assert!(clean(&db).await);
    let last = i64::try_from(last.unwrap()).unwrap();
    assert_eq!(batch_epochs(&db).await, (4, Some(last)));
}

// Property (race): 50 rounds (`rounds::rounds`), each a writer that ends cleanly and then a new writer that commits
// one epoch with 5 sightings of a relay of its round, beside a task that counts those sightings and then reads the
// mark, in sequence until the commit returns: no read finds a row and then the mark true, and some reads find rows, so
// the reads reach the steps of the epoch. Each round also reads once before the new writer (the mark true, no row) and
// once after its commit (rows, the mark false), so both answers are seen in a fixed order. Source of truth:
// `sightings` counted in ClickHouse, the row read with SQL on a connection of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clean_mark_never_beside_a_row_of_the_next_writer() {
    let db = TempDb::new().await;
    let (reader, connection) = tokio_postgres::connect(&postgres_url(&db), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let reader = Arc::new(reader);
    let mut hits = 0_u64;
    for round in 0..rounds::rounds(50) {
        let lock = db.store().collect_lock().await.unwrap();
        let chain = Chain::start(live_writer(&db, db.store(), lock).await);
        chain.close().await.0.unwrap();
        lock_free(&db).await;
        let relay = db
            .store()
            .relay_id(
                &canonical(&format!("wss://r{round}.example.com")).unwrap(),
                "operator",
            )
            .await
            .unwrap();
        let read = {
            let (ch, pg) = (db.clickhouse().clone(), Arc::clone(&reader));
            move || {
                let (ch, pg) = (ch.clone(), Arc::clone(&pg));
                async move {
                    let rows: u64 = ch
                        .query("SELECT count() FROM sightings WHERE relay = ?")
                        .bind(relay.0)
                        .fetch_one()
                        .await
                        .unwrap();
                    let clean: bool = pg
                        .query_one("SELECT clean FROM collect_stop", &[])
                        .await
                        .unwrap()
                        .get(0);
                    (rows, clean)
                }
            }
        };
        assert_eq!(
            read().await,
            (0, true),
            "round {round}: before the new writer"
        );
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let beside = tokio::spawn({
            let (read, done) = (read.clone(), Arc::clone(&done));
            async move {
                // One task, reads in sequence: 3 tasks with about 25,000 requests on one client got `SendRequest`
                // errors, one task with as many in sequence none (measured on the ClickHouse of compose.yaml).
                let mut hits = 0_u64;
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    let (rows, clean) = read().await;
                    assert!(
                        rows == 0 || !clean,
                        "round {round}: {rows} rows and the mark true"
                    );
                    hits += u64::from(rows > 0);
                }
                hits
            }
        });
        let mut w = db
            .store()
            .collect_writers(db.store().collect_lock().await.unwrap())
            .await
            .unwrap()
            .live;
        let number = u64::try_from(batch_epochs(&db).await.1.unwrap()).unwrap() + 1;
        let mut epoch = testkit::epoch(number);
        for a in copies(relay) {
            epoch.push(a, Seen::New);
        }
        testkit::seal(&mut epoch, 2_000, 1_000);
        w.commit(&epoch).await.unwrap();
        done.store(true, std::sync::atomic::Ordering::Release);
        hits += beside.await.unwrap();
        assert_eq!(read().await, (5, false), "round {round}: after the commit");
        drop(w);
        lock_free(&db).await;
    }
    assert!(hits > 0, "no read saw a row of the new writer");
}

// Property (hostile): a trigger refuses every UPDATE of `collect_stop` after the first take of the writer: the chain
// acknowledges its epochs, then `chain::run` returns the error of the mark, and the mark stays false. Source of truth:
// the trigger of the test, the row read with SQL, the `batch` rows.
#[tokio::test]
async fn refused_mark_is_the_error_of_the_chain() {
    let db = TempDb::new().await;
    set_clean(&db, true).await;
    let mut chain =
        Chain::start(live_writer(&db, db.store(), db.store().collect_lock().await.unwrap()).await);
    assert!(!clean(&db).await);
    db.postgres()
        .batch_execute(
            "CREATE FUNCTION refuse_mark() RETURNS trigger LANGUAGE plpgsql AS \
             $$BEGIN RAISE EXCEPTION 'mark refused by the test'; END$$; \
             CREATE TRIGGER refuse_mark BEFORE UPDATE ON collect_stop FOR EACH ROW EXECUTE FUNCTION refuse_mark()",
        )
        .await
        .unwrap();
    chain.seal().await;
    chain.acked().await;
    let (ended, last) = chain.close().await;
    let e = ended.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert!(e.to_string().contains("set the clean-stop mark"), "{e}");
    assert!(!clean(&db).await);
    let last = i64::try_from(last.unwrap()).unwrap();
    assert_eq!(batch_epochs(&db).await, (2, Some(last)));
}

// Property (restricted): a writer without the collect lock (census, and a chain on such a writer) never writes the
// mark, true or false, also when its backend ends between two epochs; no session holds the collect lock. Source of
// truth: the row set and read with SQL, `pg_locks`.
#[tokio::test]
async fn writer_without_the_lock_keeps_the_mark() {
    let db = TempDb::new().await;
    for mark in [true, false] {
        set_clean(&db, mark).await;
        let mut census = db.census_writer().await;
        let n = u64::try_from(batch_epochs(&db).await.1.unwrap_or(0)).unwrap();
        census.commit(&empty(n + 1)).await.unwrap();
        assert!(end_backends(&db).await >= 1);
        commit_after_end(&mut census, &empty(n + 2)).await.unwrap();
        assert_eq!(clean(&db).await, mark);
        let mut chain = Chain::start(db.writer().await);
        chain.seal().await;
        chain.acked().await;
        chain.close().await.0.unwrap();
        assert_eq!(clean(&db).await, mark);
        assert_eq!(holder(&db).await, None);
    }
}

// Property (restricted): `collect_stop` with no row: the take is an error and no session keeps the lock, and
// `Store::collect_clean` is an error, never a mark. Source of truth: `pg_locks`, the row deleted with SQL.
#[tokio::test]
async fn no_mark_row_is_no_lock() {
    let db = TempDb::new().await;
    db.postgres()
        .execute("DELETE FROM collect_stop", &[])
        .await
        .unwrap();
    let e = db.store().collect_lock().await.err().unwrap();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert!(e.to_string().contains("clear the clean-stop mark"), "{e}");
    assert_eq!(holder(&db).await, None);
    assert!(db.store().collect_clean().await.is_err());
}

/// How many sessions of the test database hold the advisory lock `key`; `end` ends each of them.
async fn holders(db: &TempDb, key: i64, end: bool) -> i64 {
    let count = if end {
        "count(pg_terminate_backend(pid))"
    } else {
        "count(*)"
    };
    let sql = format!(
        "SELECT {count} FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
         AND (classid::bigint << 32) | objid::bigint = {key}"
    );
    db.postgres().query_one(&sql, &[]).await.unwrap().get(0)
}

// Property: when the session of one lane ends, that of the other keeps the collect lock: no second collect starts, the
// other lane goes on, and the lane takes its session again and writes. Source of truth: the lock keys of
// docs/spec/data.md#postgresql, `pg_locks`, a second store, and the `batch` rows by SQL.
#[tokio::test]
async fn one_lane_loses_its_session() {
    for (lane, key) in [(Lane::Live, b"bblalive"), (Lane::Bulk, b"bblabulk")] {
        let db = TempDb::new().await;
        let lock = db.store().collect_lock().await.unwrap();
        let mut w = db.store().collect_writers(lock).await.unwrap();
        w.live.commit(&empty(1)).await.unwrap();
        w.bulk.commit(&empty(2)).await.unwrap();
        assert_eq!(
            holders(&db, i64::from_be_bytes(*key), true).await,
            1,
            "{lane:?}"
        );
        let other = second(&db).await;
        let refused = other.collect_lock().await;
        assert!(matches!(refused, Err(Error::CollectLocked)), "{lane:?}");
        let (lost, beside) = match lane {
            Lane::Live => (&mut w.live, &mut w.bulk),
            Lane::Bulk => (&mut w.bulk, &mut w.live),
        };
        beside.commit(&empty(3)).await.unwrap();
        // A try on the ended session can fail; the next one opens a new session.
        if let Err(e) = lost.commit(&empty(4)).await {
            assert!(matches!(e, Error::Postgres { .. }), "{lane:?}: {e}");
            lost.commit(&empty(4)).await.unwrap();
        }
        assert_eq!(epochs(&db).await, 4, "{lane:?}");
    }
}

// Property (race): a lane that lost its session and reads the fence of another collect does not stop that collect: the
// other one opens its session of the same lane meanwhile and writes, and the first one ends as fenced. The test holds
// the table `collect_fence`, so both wait in that read. Source of truth: docs/spec/collect.md#collect-fence; the waits
// for the table in `pg_locks`, and the `batch` rows by SQL.
#[tokio::test]
async fn fenced_lane_stops_no_other_collect() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut first = db.store().collect_writers(lock).await.unwrap();
    first.live.commit(&empty(1)).await.unwrap();
    first.bulk.commit(&empty(2)).await.unwrap();
    assert_eq!(holders(&db, KEY, true).await, 2);
    within("the lock is free", async {
        while holders(&db, KEY, false).await > 0 {}
    })
    .await;
    let other = second(&db).await;
    let lock = other.collect_lock().await.unwrap();
    let pg = db.postgres();
    pg.batch_execute("BEGIN; LOCK TABLE collect_fence IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    // Another test database can have the same `oid` of the table.
    let waiting = async || -> i64 {
        let sql = "SELECT count(*) FROM pg_locks WHERE NOT granted AND relation = 'collect_fence'::regclass \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        pg.query_one(sql, &[]).await.unwrap().get(0)
    };
    let fenced = tokio::spawn(async move { first.bulk.commit(&empty(9)).await.map(drop) });
    within("the lane reads the fence", async {
        while waiting().await < 1 {}
    })
    .await;
    let goes_on = tokio::spawn(async move {
        let mut next = other.collect_writers(lock).await?;
        next.bulk.commit(&empty(10)).await.map(drop)
    });
    within("the other collect reads the fence, or ended", async {
        while !goes_on.is_finished() && waiting().await < 2 {}
    })
    .await;
    pg.batch_execute("COMMIT").await.unwrap();
    goes_on.await.unwrap().unwrap();
    let e = fenced.await.unwrap().unwrap_err();
    assert!(matches!(e, Error::CollectFenced), "{e}");
    assert_eq!(epochs(&db).await, 3);
}

// Property (race): a second collect that starts holds the lock of a lane for a moment, before it finds the collect lock
// held and ends. A lane that opens its session again just then waits for that lock and goes on, so the running collect
// does not end. Source of truth: the lane lock, which this test holds as such a start does, the waits for it in
// `pg_locks`, and the `batch` rows by SQL.
#[tokio::test]
async fn a_start_beside_a_lost_session_stops_no_lane() {
    for (lane, key) in [(Lane::Live, b"bblalive"), (Lane::Bulk, b"bblabulk")] {
        let key = i64::from_be_bytes(*key);
        let db = TempDb::new().await;
        let lock = db.store().collect_lock().await.unwrap();
        let mut w = db.store().collect_writers(lock).await.unwrap();
        w.live.commit(&empty(1)).await.unwrap();
        w.bulk.commit(&empty(2)).await.unwrap();
        assert_eq!(holders(&db, key, true).await, 1);
        let pg = db.postgres();
        let hold = format!("SELECT pg_advisory_lock({key})");
        within(
            "the start holds the lock of the lane",
            pg.execute(&hold, &[]),
        )
        .await
        .unwrap();
        let mut lost = match lane {
            Lane::Live => w.live,
            Lane::Bulk => w.bulk,
        };
        let goes_on = tokio::spawn(async move { commit_after_end(&mut lost, &empty(3)).await });
        within("the lane waits, or ended", async {
            let sql = format!(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                 AND (classid::bigint << 32) | objid::bigint = {key}"
            );
            let waits = async || -> i64 { pg.query_one(&sql, &[]).await.unwrap().get(0) };
            while !goes_on.is_finished() && waits().await < 1 {}
        })
        .await;
        pg.execute("SELECT pg_advisory_unlock_all()", &[])
            .await
            .unwrap();
        goes_on.await.unwrap().unwrap();
        assert_eq!(epochs(&db).await, 3, "{lane:?}");
    }
}

// Property: when both sessions end and another collect takes the lock, neither lane of the first one writes again, also
// after the second one is gone. Source of truth: the `batch` rows by SQL, docs/spec/collect.md#collect-fence.
#[tokio::test]
async fn both_lanes_stop_for_another_collect() {
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut w = db.store().collect_writers(lock).await.unwrap();
    w.live.commit(&empty(1)).await.unwrap();
    w.bulk.commit(&empty(2)).await.unwrap();
    assert_eq!(holders(&db, KEY, true).await, 2);
    within("the lock is free", async {
        while holders(&db, KEY, false).await > 0 {}
    })
    .await;
    let other = second(&db).await;
    let next = other
        .collect_writers(other.collect_lock().await.unwrap())
        .await
        .unwrap();
    for writer in [&mut w.live, &mut w.bulk] {
        assert!(writer.commit(&empty(9)).await.is_err());
    }
    drop(next);
    within("the lock is free again", async {
        while holders(&db, KEY, false).await > 0 {}
    })
    .await;
    for writer in [&mut w.live, &mut w.bulk] {
        assert!(writer.commit(&empty(9)).await.is_err());
    }
    assert_eq!(epochs(&db).await, 2);
}
