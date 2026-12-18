//! The loop of rounds on the engines of compose.yaml (docs/spec/census.md#canary, "Round" and "Gaps"): the rounds go
//! through the census chain of the store, as the user `census`, on a clock that the test moves. The checks are SQL
//! written here from the DDL of docs/spec/data.md#census-tables, never read from the loop.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::CensusEpoch;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// 2026-12-09 22:15:00 UTC, a slice boundary.
const T0: i64 = 1_796_854_500_000;
const MIN: i64 = 60_000;

/// The census chain of `db`, and the sender of its rows. Its clock never moves, so it seals no epoch on its own: it
/// commits what it holds when the sender is dropped.
async fn chain(db: &TempDb) -> (mpsc::Sender<CensusEpoch>, JoinHandle<()>) {
    let writer = db.census_writer().await.with_inputs(Inputs {
        clock: Arc::new(Manual::new(T0)),
        ..Inputs::default()
    });
    let (tx, rx) = mpsc::channel(1);
    let (acks, _) = watch::channel(None);
    (tx, tokio::spawn(chain::census::run(rx, writer, acks)))
}

/// A loop of rounds from `first` on `clock`, whose rows go to `rows`. Only the loop waits on `clock`, so the deadline
/// of `clock` is the end of its open round: the test knows that a round closed, and that the loop started, from it.
struct Loop {
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), bigbrotr_census::Error>>,
}

impl Loop {
    async fn start(clock: &Manual, first: u32, rows: &mpsc::Sender<CensusEpoch>) -> Loop {
        let (stop, stopped) = oneshot::channel();
        let (run, rows) = (clock.clone(), rows.clone());
        let task = tokio::spawn(async move {
            let metrics = CensusMetrics::default();
            cycle::rounds(&run, first, &rows, &metrics, async {
                let _ = stopped.await;
            })
            .await
        });
        let end = cycle::slice_end(clock.now());
        open_until(clock, end).await;
        Loop { stop, task }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

/// Waits until the loop on `clock` waits for the end `end` of its open round.
async fn open_until(clock: &Manual, end: i64) {
    clock
        .deadline()
        .wait_for(|d| *d == Some(end))
        .await
        .unwrap();
}

/// Moves `clock` to `at_ms`, where a round closes, and waits until the loop has sent it and opened the round that
/// ends at `next_end`.
async fn close_at(clock: &Manual, at_ms: i64, next_end: i64) {
    clock.set(at_ms);
    open_until(clock, next_end).await;
}

/// Every `rounds` row: (round, monitor, started, finished, canary, status), in round order.
async fn rounds(db: &TempDb) -> Vec<(u32, u16, i64, i64, String, String)> {
    db.clickhouse()
        .query(
            "SELECT round, monitor, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(finished), \
             toString(canary), toString(status) FROM rounds ORDER BY round",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: over 1 simulated hour from a slice boundary, `rounds` has 12 rows with `monitor` 1, numbered on from the
// first, each `started` equal to the `finished` before, each 5 min long and stored `ok` (no canary yet); a stop of 10
// simulated minutes leaves a gap that no row overlaps, and the open round at the stop is not stored. The number of
// the run after the stop is given here: the read of the next number from `rounds` waits for its store door.
// Source of truth: docs/spec/census.md#canary ("Round": a slice of 5 min; "Gaps": a time with no rounds row judges
// nothing); docs/spec/data.md#census-tables (`monitor` 1, one census per database); the times written here by hand.
#[tokio::test]
async fn rounds_tile_time() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let (tx, chain) = chain(&db).await;

    let first = Loop::start(&clock, 1, &tx).await;
    for k in 1..=12 {
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
    }
    first.stop().await;
    clock.set(T0 + 70 * MIN);
    let second = Loop::start(&clock, 13, &tx).await;
    close_at(&clock, T0 + 75 * MIN, T0 + 80 * MIN).await;
    clock.set(T0 + 77 * MIN);
    second.stop().await;
    drop(tx);
    chain.await.unwrap();

    let rows = rounds(&db).await;
    let hour: Vec<_> = rows.iter().filter(|r| r.2 < T0 + 60 * MIN).collect();
    assert_eq!(hour.len(), 12, "{rows:?}");
    for (i, r) in hour.iter().enumerate() {
        let k = i64::try_from(i).unwrap();
        assert_eq!(
            **r,
            (
                u32::try_from(i + 1).unwrap(),
                1,
                T0 + k * SLICE_MS,
                T0 + (k + 1) * SLICE_MS,
                "ok".to_owned(),
                "ok".to_owned()
            )
        );
    }
    for pair in rows.windows(2).take(11) {
        assert_eq!(pair[1].2, pair[0].3, "{rows:?}");
    }
    assert_eq!(
        rows[12..],
        [(
            13,
            1,
            T0 + 70 * MIN,
            T0 + 75 * MIN,
            "ok".to_owned(),
            "ok".to_owned()
        )]
    );
    // No row covers the stop: from the end of round 12 to the start of round 13.
    assert!(
        rows.iter()
            .all(|r| r.3 <= T0 + 60 * MIN || r.2 >= T0 + 70 * MIN),
        "{rows:?}"
    );
}

// Property: a loop that wakes a whole slice late (a suspended host, a chain held by a slow engine) closes its round at
// the boundary of that round, then starts the next one at the time it woke: the time between has no row, so no round
// claims a time in which the census did nothing.
// Source of truth: docs/spec/census.md#canary ("Gaps"); the times written here by hand.
#[tokio::test]
async fn a_late_wake_leaves_a_gap() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0 + 2 * MIN);
    let (tx, chain) = chain(&db).await;

    let run = Loop::start(&clock, 1, &tx).await;
    close_at(&clock, T0 + 27 * MIN, T0 + 30 * MIN).await;
    close_at(&clock, T0 + 30 * MIN, T0 + 35 * MIN).await;
    run.stop().await;
    drop(tx);
    chain.await.unwrap();

    let spans: Vec<(u32, i64, i64)> = rounds(&db)
        .await
        .into_iter()
        .map(|r| (r.0, r.2, r.3))
        .collect();
    assert_eq!(
        spans,
        [
            (1, T0 + 2 * MIN, T0 + 5 * MIN),
            (2, T0 + 27 * MIN, T0 + 30 * MIN)
        ]
    );
}
