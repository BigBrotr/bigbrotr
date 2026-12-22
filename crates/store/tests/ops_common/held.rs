//! `Held`, the `governor` row of collect for the tests of the commands that ask the go-ahead before each block
//! (compaction, `backup verify`, rebuild).

use std::future::Future;
use std::time::{Duration, SystemTime};

use bigbrotr_store::governor::{Bulk, Disk, Live};
use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use tokio::sync::{Mutex, watch};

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

/// The `governor` row of a test, held as collect holds it: under the collect lock of the test (with no session on it
/// `go_ahead` runs a tick and does not read the row), written at once, then again with a fresh `at` every `RENEW` while
/// a command runs (`during`), on a PostgreSQL session of its own, as collect's is. A row written once is no
/// go-ahead 30 s later, so a command that reads it before each block would read `pause` at a later block on a slow
/// host; a held row never ages. The renewal is collect's tick, not a wait: no test waits on a clock for it.
pub(crate) struct Held<'a> {
    pub(crate) pg: tokio_postgres::Client,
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

    /// The renewals from now on.
    pub(crate) fn renewed(&self) -> watch::Receiver<()> {
        self.renewed.subscribe()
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
