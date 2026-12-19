//! `prune --before` under the disk guards of the governor (docs/spec/flow.md#disk): the drop half of
//! `governor::prune_under_history_guard`. The rewriting forms of v0.5 add the other half. And `Held`, the `governor`
//! row of the tests of the commands that read the go-ahead before each block (compaction, `backup verify`).

use std::future::Future;
use std::time::{Duration, SystemTime};

use bigbrotr_store::governor::{self as gov, Bulk, Disk, Live};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use tokio::sync::{Mutex, watch};

use super::prune::{log, month, partitions, setup};
use bigbrotr_store::ops::prune::{self, History};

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

    /// `work`, while the row is written again every `RENEW`.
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
        tokio::select! {
            out = work => out,
            () = renew => unreachable!("the renewal has no end"),
        }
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
// once. Source of truth: docs/spec/flow.md#disk ("Dropping whole partitions ... runs under every guard, also the
// collection guard"), the governor rows written here, and `system.parts`, which lists a part until its files are gone.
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
}
