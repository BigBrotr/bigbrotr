//! `Held`, the `governor` row of collect for the tests of the commands that ask the go-ahead before each block
//! (compaction, `backup verify`, rebuild).

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::time::{Duration, SystemTime};

use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self as gov, Bulk, Disk, Live};
use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use futures_util::FutureExt as _;
use tokio::sync::{Mutex, oneshot, watch};

use super::within;

/// A fresh `governor` row at the disk guard `guard` with the go-ahead `bulk`.
pub(crate) fn at_guard(guard: Disk, bulk: Bulk) -> row::Governor {
    row::Governor {
        at: SystemTime::now(),
        history: row::History::Goes,
        history_since: SystemTime::now(),
        live: if guard == Disk::Collection {
            Live::Closed
        } else {
            Live::Reading
        },
        bulk,
        guard,
        parts: None,
        rejected: 0,
        disk_free: 1,
        stages: serde_json::json!({}),
    }
}

/// How often `Held::during` writes the row again. collect writes it at each tick (10 s), and a row older than 30 s is
/// no go-ahead (docs/spec/flow.md#governor): 1 s leaves a slow host 29 s between two writes.
const RENEW: Duration = Duration::from_secs(1);

/// The `governor` row of a test, held as collect holds it: under the collect lock of the test (with no session on it
/// `go_ahead` runs a tick and does not read the row), written at once, then again with a fresh `at` every `RENEW` while
/// a command runs (`during`), on a PostgreSQL session of its own, as collect's is. A row written once is no
/// go-ahead 30 s later, so a command that reads it before each block would read `pause` at a later block on a slow
/// host; a held row never ages. The renewal is collect's tick, not a wait: no test waits on a clock for it.
pub(crate) struct Held<'a> {
    pg: tokio_postgres::Client,
    /// The row is collect's while this lock is held. A test takes it once and keeps it to its end: a second take while
    /// the backend of a dropped lock still ends gives `CollectLocked`.
    _collect: &'a CollectLock,
    /// The guard and the go-ahead of the row. Each write holds the lock, so a renewal never writes the value from
    /// before a `set` over it.
    row: Mutex<(Disk, Bulk)>,
    /// Sent after each renewal: a test that needs a fresh row waits for the next one.
    renewed: watch::Sender<()>,
}

impl<'a> Held<'a> {
    /// Writes the row at `guard` with `bulk`.
    pub(crate) async fn new(
        db: &TempDb,
        collect: &'a CollectLock,
        guard: Disk,
        bulk: Bulk,
    ) -> Held<'a> {
        let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let held = Held {
            pg,
            _collect: collect,
            row: Mutex::new((guard, bulk)),
            renewed: watch::channel(()).0,
        };
        held.set(guard, bulk).await;
        held
    }

    /// Writes the row at `guard` with `bulk` before it returns; the renewals keep these.
    pub(crate) async fn set(&self, guard: Disk, bulk: Bulk) {
        let mut row = self.row.lock().await;
        *row = (guard, bulk);
        row::upsert(&self.pg, &at_guard(guard, bulk)).await.unwrap();
    }

    /// `work`, while the row is written again every `RENEW`. It returns when no renewal is in flight.
    pub(crate) async fn during<T>(&self, work: impl Future<Output = T>) -> T {
        let renew = async {
            loop {
                tokio::time::sleep(RENEW).await;
                let row = self.row.lock().await;
                row::upsert(&self.pg, &at_guard(row.0, row.1))
                    .await
                    .unwrap();
                drop(row);
                self.renewed.send_replace(());
            }
        };
        let out = tokio::select! {
            out = work => out,
            () = renew => unreachable!("the renewal has no end"),
        };
        // The end of `work` drops a renewal that can be sent and not yet answered: the connection still runs it, and
        // it would commit over a row that the test writes next. The session answers its statements in order, so when
        // this empty one is answered, that renewal has committed. A session that has ended fails the test here: the
        // row was not held to the end of `work`.
        if let Err(e) = self.pg.batch_execute("").await {
            panic!("the session of the held row: {e}");
        }
        out
    }
}

/// `work` while a held row gives bulk work the go-ahead (`may_start`, no disk guard).
pub(crate) async fn with_go_ahead<T>(
    db: &TempDb,
    collect: &CollectLock,
    work: impl Future<Output = T>,
) -> T {
    Held::new(db, collect, Disk::None, Bulk::MayStart)
        .await
        .during(work)
        .await
}

/// The backend of the session that holds the row.
async fn held_pid(held: &Held<'_>) -> i32 {
    held.pg
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0)
}

/// The backends of this database with the pid `pid`; with `lock`, only one that waits on a lock. `pg_locks` lists the
/// lock as long as the wait lasts; the wait event of `pg_stat_activity` is empty for an instant at each signal.
async fn backends(db: &TempDb, pid: i32, lock: bool) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid = $1 \
             AND (NOT $2 OR pid IN (SELECT pid FROM pg_locks WHERE NOT granted))",
            &[&pid, &lock],
        )
        .await
        .unwrap()
        .get(0)
}

// Property (race: a renewal in flight when the work ends; hostile: PostgreSQL answers that renewal late): `during`
// returns only after every renewal it sent has committed, so a row that the test writes next stays. A second session
// holds the row lock, and the work ends when the renewal of `Held` waits on it: then `during` has not returned. After
// the lock goes, the test writes a `may_start` row 31 s old, as `compact::waits_for_bulk` does, and the go-ahead is
// `pause`. Source of truth: `pg_locks` (the session of `Held` waits on a lock), the row lock taken here, the
// go-ahead rule of docs/spec/flow.md#governor (a row older than 30 s is none).
#[tokio::test]
async fn held_returns_after_its_last_renewal() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let held = Held::new(&db, &collect, Disk::None, Bulk::MayStart).await;
    let pid = held_pid(&held).await;
    let (lock, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    lock.batch_execute("BEGIN; SELECT 1 FROM governor WHERE id = 1 FOR UPDATE")
        .await
        .unwrap();
    let (end, mut ended) = oneshot::channel();
    let work = async {
        within("a renewal waits on the row lock", async {
            while backends(&db, pid, true).await == 0 {}
        })
        .await;
        end.send(()).unwrap();
    };
    let mut during = pin!(held.during(work));
    // `during` first: when the work has ended, it has had its turn to return.
    tokio::select! {
        biased;
        () = &mut during => panic!("`during` returned while its renewal waited on the row lock"),
        _ = &mut ended => {}
    }
    assert_eq!(backends(&db, pid, true).await, 1);
    lock.batch_execute("COMMIT").await.unwrap();
    within("`during` after the lock", during).await;
    let mut stale = at_guard(Disk::None, Bulk::MayStart);
    stale.at = SystemTime::now() - Duration::from_secs(31);
    row::upsert(db.postgres(), &stale).await.unwrap();
    assert_eq!(
        gov::go_ahead(db.store(), DiskFreeMin::Auto).await,
        Bulk::Pause
    );
}

// Property (hostile: the session of `Held` ends while the work runs): `during` fails the test, it never returns as if
// the row had been held to the end of the work. Source of truth: `pg_terminate_backend` called here, and
// `pg_stat_activity`, which no longer lists the session when the work ends.
#[tokio::test]
async fn held_session_ended_fails() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let held = Held::new(&db, &collect, Disk::None, Bulk::MayStart).await;
    let pid = held_pid(&held).await;
    let work = async {
        db.postgres()
            .execute("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap();
        within("the session of the held row ends", async {
            while backends(&db, pid, false).await == 1 {}
        })
        .await;
    };
    let out = AssertUnwindSafe(held.during(work)).catch_unwind().await;
    assert!(out.is_err(), "`during` returned after its session ended");
}
