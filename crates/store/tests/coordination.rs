//! `Coordination`: the status rows read from PostgreSQL alone (docs/spec/flow.md#status, DECISIONS.md "The status
//! rows").
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::pin::pin;
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::relay_status::{self, Socket, Tick};
use bigbrotr_store::testkit::{self, TempDb};
use serde_json::json;

fn t(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

/// The governor row of version `v`: its time and the `at_ms` of its `collect` part are `v`, so a read names the write.
fn gov(v: u64) -> Governor {
    Governor {
        at: t(v),
        credit: 1 << 30,
        cap: 1 << 31,
        epoch_ms: 2000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(12.0),
        m: Some(0.25),
        l: Some(0.1),
        delayed: 0,
        rejected: 0,
        disk_free: 1 << 40,
        wanted: 3,
        reason: "start".to_owned(),
        stages: json!({"transfer": {"day": 20800}, "store": {"record_bytes": 7}, "collect": {"at_ms": v}}),
    }
}

/// Polls `f` `n` times, then drops it: a read cancelled in flight.
async fn cancel_after<F: Future>(f: F, n: usize) {
    let mut f = pin!(f);
    for _ in 0..n {
        let polled = std::future::poll_fn(|cx| Poll::Ready(f.as_mut().poll(cx).is_ready())).await;
        if polled {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// The `batch` rows of collect by SQL, the highest epoch first.
async fn batches(db: &TempDb) -> Vec<Batch> {
    db.postgres()
        .query(
            "SELECT epoch, w, ins, rows, chain_ms FROM batch WHERE writer = 'collect' ORDER BY epoch DESC",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| Batch {
            epoch: r.get(0),
            w: r.get(1),
            ins: r.get(2),
            rows: r.get(3),
            chain_ms: r.get(4),
        })
        .collect()
}

/// The highest `w` of collect by SQL, in Unix milliseconds.
async fn max_w(db: &TempDb) -> Option<i64> {
    db.postgres()
        .query_one(
            "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = 'collect'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

// Property: `Coordination::connect` takes a PostgreSQL URL alone and gives each read equal to the read through the
// store's connection: the governor row, every relay status row with its URL and the row of one URL, the newest epochs
// of collect, W and the marked days; W stays the highest `w` by SQL. The ClickHouse database is dropped first, so no
// read can need it. A read cancelled in flight, after each number of polls, leaves the connection whole for the next
// read; a read while the governor row is written again and again gives one whole row each time, never older than the
// last read. A URL that is not one is a usage error; a database that does not exist an engine error. Source of
// truth: the rows written here, read by SQL and by the row functions on the store's connection.
#[tokio::test]
async fn reads_equal_store() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let mut relays = Vec::new();
    for i in 0..3 {
        let url = canonical(&format!("wss://status{i}.example.com")).unwrap();
        relays.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    let key = |i: usize| i32::try_from(relays[i].0).unwrap();
    let ticks = [
        Tick {
            socket: Socket::Connected,
            attempts: 2,
            invalid: Some(json!({"bad_sig": 1})),
            ..Tick::new(key(0))
        },
        Tick::new(key(1)),
    ];
    relay_status::upsert_changed(pg, t(1_000), &ticks)
        .await
        .unwrap();
    row::upsert(pg, &gov(1)).await.unwrap();
    marked_day::mark(pg, Locator::Tags, 20_796, t(2_000))
        .await
        .unwrap();
    let mut w = db.writer().await;
    for (n, w_ms) in [(1, 5_000), (2, 9_000)] {
        let mut e = testkit::epoch(n);
        testkit::seal(&mut e, 10_000, w_ms);
        w.commit(&e).await.unwrap();
    }
    drop(w);
    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();

    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let check = || async {
        assert_eq!(c.governor().await.unwrap(), row::read(pg).await.unwrap());
        let listed = c.relay_statuses().await.unwrap();
        assert_eq!(listed, relay_status::list(pg).await.unwrap());
        assert_eq!(listed.len(), 2);
        for (i, l) in listed.iter().enumerate() {
            let read = relay_status::read(pg, key(i)).await.unwrap().unwrap();
            assert_eq!(l.row, read);
            assert_eq!(l.url, format!("wss://status{i}.example.com"));
            assert_eq!(c.relay_status(&l.url).await.unwrap(), Some(read));
        }
        assert_eq!(
            c.relay_status("wss://status2.example.com").await.unwrap(),
            None
        );
        assert_eq!(
            c.relay_status("wss://nowhere.example.com").await.unwrap(),
            None
        );
        assert_eq!(c.epochs(10).await.unwrap(), batches(&db).await);
        assert_eq!(c.w_ms().await.unwrap(), db.store().w_ms().await.unwrap());
        assert_eq!(c.w_ms().await.unwrap(), max_w(&db).await);
        assert_eq!(
            c.marked_days().await.unwrap(),
            marked_day::list(pg).await.unwrap()
        );
    };
    check().await;
    assert_eq!(c.w_ms().await.unwrap(), Some(9_000));
    assert_eq!(c.epochs(10).await.unwrap().len(), 2);

    // Cancelled reads, each after 1 to 5 polls.
    for n in 1..=5 {
        cancel_after(c.relay_statuses(), n).await;
        cancel_after(c.governor(), n).await;
        cancel_after(c.epochs(10), n).await;
        check().await;
    }

    // The governor row written again and again on the store's connection while `Coordination` reads it.
    let versions = 50;
    let done = std::cell::Cell::new(false);
    let write = async {
        for v in 2..=versions {
            row::upsert(pg, &gov(v)).await.unwrap();
        }
        done.set(true);
    };
    let read = async {
        let mut seen = Vec::new();
        while !done.get() {
            let r = c.governor().await.unwrap().unwrap();
            let v = r.stages["collect"]["at_ms"].as_u64().unwrap();
            assert_eq!(r, gov(v), "one whole row");
            seen.push(v);
            tokio::task::yield_now().await;
        }
        seen
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(c.governor().await.unwrap(), Some(gov(versions)));

    let e = Coordination::connect("http://user:password@clickhouse.invalid:8123/db")
        .await
        .err()
        .unwrap();
    assert!(matches!(e, Error::Url { .. }) && e.exit_code() == 2, "{e}");
    let gone = db.postgres_url().replace(db.name(), "t_0_no_such_database");
    let e = Coordination::connect(&gone).await.err().unwrap();
    assert!(
        matches!(e, Error::Postgres { .. }) && e.exit_code() == 1,
        "{e}"
    );
}

// Property: the newest epochs of collect come by epoch, the highest first, not by `w`: after a restart whose first
// epoch has W 0, `epochs(2)` gives that epoch, then the one before it, and W stays the highest `w`. `epochs(0)` gives
// none, a count above the rows gives them all, and a `batch` row of another writer is never one. Hostile rows: an
// epoch with every number at an end of its type and `w` in year 9999, then a higher epoch with `w` before 1970, read
// as stored. Source of truth: the rows by SQL and the rule of `pg::w_ms` ("the first epoch after a restart is sealed
// with W 0", docs/spec/collect.md, W).
#[tokio::test]
async fn epochs_newest_first() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert_eq!(c.epochs(2).await.unwrap(), []);
    assert_eq!(c.w_ms().await.unwrap(), None);
    let commit = |n: u64, w_ms: i64| {
        let db = &db;
        async move {
            let mut e = testkit::epoch(n);
            testkit::seal(&mut e, 1_796_860_799_900, w_ms);
            // A writer of its own: a restart between epochs.
            db.writer().await.commit(&e).await.unwrap();
        }
    };
    commit(1, 1_796_000_000_000).await;
    commit(2, 1_796_000_001_000).await;
    commit(3, 0).await;
    let rows = batches(&db).await;
    assert_eq!(rows.iter().map(|b| b.epoch).collect::<Vec<_>>(), [3, 2, 1]);
    let got = c.epochs(2).await.unwrap();
    assert_eq!(got, rows[..2]);
    assert_eq!((got[0].epoch, got[0].w), (3, UNIX_EPOCH));
    assert_eq!(c.w_ms().await.unwrap(), Some(1_796_000_001_000));
    assert_eq!(c.epochs(0).await.unwrap(), []);
    assert_eq!(c.epochs(u32::MAX).await.unwrap(), rows);

    db.postgres()
        .batch_execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES \
               (100, 'import:1', '2030-01-01 00:00:00+00', 1, 1, 1), \
               (4, 'collect', '9999-12-31 23:59:59.999+00', -2147483648, 9223372036854775807, 2147483647), \
               (5, 'collect', '1900-01-01 00:00:00+00', 2147483647, 0, 0)",
        )
        .await
        .unwrap();
    let rows = batches(&db).await;
    let got = c.epochs(3).await.unwrap();
    assert_eq!(got, rows[..3]);
    assert_eq!(got.iter().map(|b| b.epoch).collect::<Vec<_>>(), [5, 4, 3]);
    assert_eq!(
        (got[1].ins, got[1].rows, got[1].chain_ms),
        (i32::MIN, i64::MAX, i32::MAX)
    );
    assert_eq!(got[0].w, UNIX_EPOCH - Duration::from_secs(2_208_988_800));
    assert_eq!(c.w_ms().await.unwrap(), Some(253_402_300_799_999));
    assert_eq!(c.w_ms().await.unwrap(), max_w(&db).await);
}
