//! `prune` under the disk guards of the governor (docs/spec/flow.md#disk), with collect running and stopped; and the
//! held `governor` row of the tests itself (`Held`).

use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::time::{Duration, SystemTime};

use bigbrotr_store::disk::{self, DiskFreeMin};
use bigbrotr_store::governor::{self as gov, Bulk, Disk};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use futures_util::FutureExt as _;
use tokio::sync::oneshot;

use super::held::{Held, at_guard};
use super::months::{month, setup};
use super::prune::{form_setup, log, partitions};
use super::within;
use bigbrotr_store::Error;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::prune::{self, Action, History, Poorer};

// Property: at the history guard (bulk work paused) and then at the collection guard (bulk work stopped), `prune
// --before` waits for no go-ahead: the drop runs, and no part of a dropped partition holds a row afterwards, active or
// waiting for removal, so the space is free at once. No session holds the collect lock, because the drop waits for a
// free one, so the go-ahead of a job here is a tick under the `disk_free_min` of the case. The rewrites of v0.5
// (`--kind 4 --to lean`, `--author`) are refused (exit 1) while the row of a running collect is at the collection
// guard, with no `prune_log` row. With collect stopped they run to `done` at the history guard of their own tick
// (smallest partition first: `room::tests::smallest_first`). Source of truth: docs/spec/flow.md#disk ("Dropping whole
// partitions ... runs under every guard, also the collection guard"; a rewrite "runs under the history guard, never
// under the collection guard"; the collection guard at 4/3 and the history guard at 5/3 of `disk_free_min`) against
// the free space of `system.disks` read here, the row of collect written here, and `system.parts`, which lists a part
// until its files are gone.
#[tokio::test]
async fn prune_under_history_guard() {
    let (db, _, _) = setup().await;
    let free = free_space(&db).await;
    // The free space is 3/2 of the first value, so between 4/3 and 5/3 of it, and under 4/3 of the second: each edge is
    // at least a tenth of the free space away, more than the tests on this host write meanwhile.
    for (guard, min, bulk, before, gone) in [
        (
            Disk::History,
            free / 3 * 2,
            Bulk::Pause,
            "2024-12",
            "202411",
        ),
        (Disk::Collection, free, Bulk::Stop, "2025-01", "202412"),
    ] {
        assert_eq!(
            gov::go_ahead(db.store(), DiskFreeMin::Bytes(min)).await,
            bulk,
            "{guard:?}"
        );
        let tick = row::read(db.postgres()).await.unwrap().unwrap();
        assert_eq!(tick.guard, guard, "{}", tick.reason);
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
    let rewrites = [TO_LEAN, Action::Author(events[0].pubkey)];
    let collect = db.store().collect_lock().await.unwrap();
    Held::new(&db, &collect, Disk::Collection, Bulk::Stop)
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
    // `--author` pauses collect, so it waits until the backend of this session has let the lock go.
    drop(collect);
    let refusal = DiskFreeMin::Bytes(free_space(&db).await / 3 * 2);
    disk::apply_engine_setting(db.store(), refusal)
        .await
        .unwrap();
    for action in rewrites {
        let name = action.name();
        let doc = prune::apply(db.store(), action, Some(&name), false)
            .await
            .unwrap();
        assert!(doc.ok && doc.id.is_some(), "{action:?}: {doc:?}");
        let tick = row::read(db.postgres()).await.unwrap().unwrap();
        assert_eq!(
            (tick.guard, tick.bulk),
            (Disk::History, Bulk::Pause),
            "{action:?}: {}",
            tick.reason
        );
    }
    let states: Vec<String> = log(&db).await.into_iter().map(|r| r.3).collect();
    assert_eq!(states, ["done", "done"]);
}

/// The free space of the smallest disk of the engine.
async fn free_space(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT min(free_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap()
}

/// `prune --kind 4 --to lean`.
const TO_LEAN: Action = Action::Kind {
    kind: 4,
    to: Some(Poorer::Lean),
    before: None,
    stores: bigbrotr_core::Level::Lean,
};

// Property (restricted: collect is stopped and the disk is under the collection guard; hostile: a fresh `may_start`
// row that no collect holds): a rewrite does not read that row, it asks a tick of its own, and that tick holds the
// collection guard. `--kind 4 --to lean` and `--author` are refused before they start (exit 1, no `prune_log` row);
// an `--author` whose disk fills after step 2 stops there (exit 1), its row stays `running` at step 2. The `governor`
// row is then the one of the tick: guard `collection`, `stop`, no `collect` key. The engine refusal is 9/10 of the free
// space, so the engine itself still takes inserts and only the guard (4/3 of it) stops the prune. Source of truth:
// docs/spec/flow.md#governor (with no session on the collect lock the job ticks itself; `prune` takes `disk_free_min`
// from the engine refusal), #disk (a rewrite runs "never under the collection guard"), docs/spec/data.md#prune
// ("Rewrites under a full disk"), and the free space of `system.disks` read here.
#[tokio::test]
async fn prune_alone_stops_at_the_collection_guard() {
    let (db, events) = form_setup().await;
    let author = Action::Author(events[0].pubkey);
    let refusal = DiskFreeMin::Bytes(free_space(&db).await / 10 * 9);
    let fill = async || {
        row::upsert(db.postgres(), &at_guard(Disk::None, Bulk::MayStart))
            .await
            .unwrap();
        disk::apply_engine_setting(db.store(), refusal)
            .await
            .unwrap();
    };
    let stopped = async |e: Error| {
        assert!(matches!(e, Error::PruneNoRoom { .. }), "{e}");
        assert_eq!(e.exit_code(), 1);
        let text = e.to_string();
        assert!(
            text.contains("the governor holds the collection guard"),
            "{text}"
        );
        let tick = row::read(db.postgres()).await.unwrap().unwrap();
        assert_eq!(
            (tick.guard, tick.bulk),
            (Disk::Collection, Bulk::Stop),
            "{}",
            tick.reason
        );
        assert!(tick.stages.get("collect").is_none(), "{}", tick.stages);
    };
    for action in [TO_LEAN, author] {
        fill().await;
        let e = prune::apply(db.store(), action, Some(&action.name()), false)
            .await
            .unwrap_err();
        stopped(e).await;
    }
    assert!(log(&db).await.is_empty());

    disk::apply_engine_setting(db.store(), DiskFreeMin::Bytes(0))
        .await
        .unwrap();
    let e = prune::apply_with(db.store(), author, Hooks::awaiting(2, fill()))
        .await
        .unwrap_err();
    stopped(e).await;
    let rows: Vec<(String, u8)> = log(&db).await.into_iter().map(|r| (r.3, r.4)).collect();
    assert_eq!(rows, [("running".to_owned(), 2)]);
}

/// The backend of the session that holds the row.
async fn held_pid(held: &Held<'_>) -> i32 {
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
