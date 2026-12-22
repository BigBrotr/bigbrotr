//! `prune --before` under the disk guards of the governor (docs/spec/flow.md#disk): the drop half of
//! `governor::prune_under_history_guard`. The rewriting forms of v0.5 add the other half. And `Held`, the `governor`
//! row of the tests of the commands that read the go-ahead before each block (compaction, `backup verify`).

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::time::{Duration, SystemTime};

use bigbrotr_store::governor::{self as gov, Bulk, Disk, Live};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use futures_util::FutureExt as _;
use tokio::sync::{Mutex, oneshot, watch};

use super::doctor::within;
use super::prune::{form_setup, log, month, partitions, setup};
use bigbrotr_store::Error;
use bigbrotr_store::ops::prune::{self, Action, History, Poorer};

/// A fresh `governor` row at the disk guard `guard` with the go-ahead `bulk`.
pub(crate) fn at_guard(guard: Disk, bulk: Bulk) -> row::Governor {
    row::Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        epoch_ms: 2_000,
        live: if guard == Disk::Collection {
            Live::Closed
        } else {
            Live::SoleClosed
        },
        bulk,
        guard,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 1,
        wanted: 0,
        reason: "test".to_owned(),
        stages: serde_json::json!({}),
    }
}

/// How often `Held::during` writes the row again. collect writes it at each tick (10 s), and a row older than 30 s is
/// no go-ahead (docs/spec/flow.md#governor): 1 s leaves a slow host 29 s between two writes.
const RENEW: Duration = Duration::from_secs(1);

/// The `governor` row of a test, held as collect holds it: written at once, then again with a fresh `at` every `RENEW`
/// while a command runs (`during`), on a PostgreSQL session of its own, as collect's is. A row written once is no
/// go-ahead 30 s later, so a command that reads it before each block would read `pause` at a later block on a slow
/// host; a held row never ages. The renewal is collect's tick, not a wait: no test waits on a clock for it.
pub(crate) struct Held {
    pg: tokio_postgres::Client,
    /// The guard and the go-ahead of the row. Each write holds the lock, so a renewal never writes the value from
    /// before a `set` over it.
    row: Mutex<(Disk, Bulk)>,
    /// Sent after each renewal: a test that needs a fresh row waits for the next one.
    renewed: watch::Sender<()>,
}

impl Held {
    /// Writes the row at `guard` with `bulk`.
    pub(crate) async fn new(db: &TempDb, guard: Disk, bulk: Bulk) -> Held {
        let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let held = Held {
            pg,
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

    /// The renewals from now on.
    pub(crate) fn renewed(&self) -> watch::Receiver<()> {
        self.renewed.subscribe()
    }
}

/// `work` while a held row gives bulk work the go-ahead (`may_start`, no disk guard).
pub(crate) async fn with_go_ahead<T>(db: &TempDb, work: impl Future<Output = T>) -> T {
    Held::new(db, Disk::None, Bulk::MayStart)
        .await
        .during(work)
        .await
}

// Property: with the `governor` row at the history guard (credit 0, bulk work paused) and then at the collection
// guard (every live subscription closed, bulk work stopped), `prune --before` waits for no go-ahead: the drop runs,
// and no part of a dropped partition holds a row afterwards, active or waiting for removal, so the space is free at
// once. The rewrites of v0.5 (`--kind 4 --to lean`, `--author`) are refused (exit 1) at the collection guard with no
// `prune_log` row, and run to `done` at the history guard (smallest partition first: `room::tests::smallest_first`).
// Source of truth: docs/spec/flow.md#disk ("Dropping whole partitions ... runs under every guard, also the collection
// guard"; a rewrite "runs under the history guard, never under the collection guard"), the governor rows written here,
// and `system.parts`, which lists a part until its files are gone.
#[tokio::test]
async fn prune_under_history_guard() {
    let (db, _, _) = setup().await;
    for (guard, bulk, before, gone) in [
        (Disk::History, Bulk::Pause, "2024-12", "202411"),
        (Disk::Collection, Bulk::Stop, "2025-01", "202412"),
    ] {
        let held = Held::new(&db, guard, bulk).await;
        let doc = held
            .during(async {
                assert_eq!(gov::go_ahead(db.store()).await, bulk);
                prune::before(
                    db.store(),
                    month(before),
                    History::LiveOnly,
                    Some(before),
                    false,
                )
                .await
                .unwrap()
            })
            .await;
        assert!(doc.bytes > 0, "{guard:?}");
        assert!(
            !partitions(&db).await.iter().any(|(_, p)| p == gone),
            "{guard:?}"
        );
        let left: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM system.parts WHERE database = currentDatabase() \
                 AND table IN ('events', 'sightings', 'samples') AND partition_id = ? AND rows > 0",
            )
            .bind(gone)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(left, 0, "{guard:?}: parts of {gone} still hold rows");
    }
    assert_eq!(log(&db).await.len(), 2);

    let (db, events) = form_setup().await;
    let rewrites = [
        Action::Kind {
            kind: 4,
            to: Some(Poorer::Lean),
            before: None,
            stores: bigbrotr_core::Level::Lean,
        },
        Action::Author(events[0].pubkey),
    ];
    Held::new(&db, Disk::Collection, Bulk::Stop)
        .await
        .during(async {
            for action in rewrites {
                let name = action.name();
                let e = prune::apply(db.store(), action, Some(&name), false)
                    .await
                    .unwrap_err();
                assert!(matches!(e, Error::PruneNoRoom { .. }), "{action:?}: {e}");
                assert_eq!(e.exit_code(), 1);
                assert!(e.to_string().contains("collection guard"), "{e}");
            }
        })
        .await;
    assert!(log(&db).await.is_empty());
    Held::new(&db, Disk::History, Bulk::Pause)
        .await
        .during(async {
            for action in rewrites {
                let name = action.name();
                let doc = prune::apply(db.store(), action, Some(&name), false)
                    .await
                    .unwrap();
                assert!(doc.ok && doc.id.is_some(), "{action:?}: {doc:?}");
            }
        })
        .await;
    let states: Vec<String> = log(&db).await.into_iter().map(|r| r.3).collect();
    assert_eq!(states, ["done", "done"]);
}

/// The backend of the session that holds the row.
async fn held_pid(held: &Held) -> i32 {
    held.pg
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0)
}

/// The backends of this database with the pid `pid`; with `lock`, only one that waits on a lock.
async fn backends(db: &TempDb, pid: i32, lock: bool) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid = $1 \
             AND (NOT $2 OR wait_event_type = 'Lock')",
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
// `pause`. Source of truth: `pg_stat_activity` (the session of `Held` waits on a lock), the row lock taken here, the
// go-ahead rule of docs/spec/flow.md#governor (a row older than 30 s is none).
#[tokio::test]
async fn held_returns_after_its_last_renewal() {
    let db = TempDb::new().await;
    let held = Held::new(&db, Disk::None, Bulk::MayStart).await;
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
    assert_eq!(gov::go_ahead(db.store()).await, Bulk::Pause);
}

// Property (hostile: the session of `Held` ends while the work runs): `during` fails the test, it never returns as if
// the row had been held to the end of the work. Source of truth: `pg_terminate_backend` called here, and
// `pg_stat_activity`, which no longer lists the session when the work ends.
#[tokio::test]
async fn held_session_ended_fails() {
    let db = TempDb::new().await;
    let held = Held::new(&db, Disk::None, Bulk::MayStart).await;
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
