//! `prune --before` under the disk guards of the governor (docs/spec/flow.md#disk): the drop half of
//! `governor::prune_under_history_guard`. The rewriting forms of v0.5 add the other half.

use std::time::SystemTime;

use bigbrotr_store::governor::{self as gov, Bulk, Disk, Live};
use bigbrotr_store::pg::rows::governor as row;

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
        row::upsert(db.postgres(), &at_guard(guard, bulk))
            .await
            .unwrap();
        assert_eq!(gov::go_ahead(db.store()).await, bulk);
        let doc = prune::before(
            db.store(),
            month(before),
            History::LiveOnly,
            Some(before),
            false,
        )
        .await
        .unwrap();
        assert!(doc.bytes > 0, "{guard:?}");
        assert!(
            !partitions(&db).await.iter().any(|(_, p)| p == gone),
            "{guard:?}"
        );
        let held: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM system.parts WHERE database = currentDatabase() \
                 AND table IN ('events', 'sightings', 'samples') AND partition_id = ? AND rows > 0",
            )
            .bind(gone)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(held, 0, "{guard:?}: parts of {gone} still hold rows");
    }
    assert_eq!(log(&db).await.len(), 2);
}
