//! The census run on the engines of compose.yaml (docs/spec/census.md#canary, "Round" and "Gaps";
//! docs/spec/census.md#life-cycle, the census lock): the rounds go through the census chain of the store, as the user
//! `census`, on a clock that the test moves. The checks are SQL written here from the DDL of
//! docs/spec/data.md#census-tables and from the PostgreSQL manual, never read from the loop.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use bigbrotr_census::Error;
use bigbrotr_census::checks::Net;
use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::CensusEpoch;
use prometheus_client::registry::Registry;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// 2026-12-09 22:15:00 UTC, a slice boundary.
const T0: i64 = 1_796_854_500_000;
const MIN: i64 = 60_000;
/// "bbcensus", the census key as docs/spec/data.md#postgresql writes it.
const KEY: i64 = 0x626263656e737573;
/// The rows of `pg_locks` by which a session of this database holds the bigint key `$1`, from the PostgreSQL manual
/// ("Advisory locks": the high half is `classid`, the low half `objid`, with `objsubid` 1).
const HOLDER: &str = "pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
    AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
    AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid";
/// A wait on an event of the engines that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(180);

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
    task: JoinHandle<Result<(), Error>>,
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

/// A census run of `cycle::start` and `cycle::run` on the database of `db` as the user `census`, with the rounds on
/// `clock` and the census chain on the wall clock (10 s epochs). Only the loop waits on `clock`.
struct Run {
    first: u32,
    metrics: CensusMetrics,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), Error>>,
}

impl Run {
    async fn start(db: &TempDb, clock: &Manual) -> Run {
        Run::start_with(db, clock, CensusMetrics::default()).await
    }

    /// Takes the lock and returns once the first round is open.
    async fn start_with(db: &TempDb, clock: &Manual, metrics: CensusMetrics) -> Run {
        let store = db.store_as("census").await;
        let held = cycle::start(&store).await.unwrap();
        let first = held.first();
        let (stop, stopped) = oneshot::channel();
        let (run, of_run) = (clock.clone(), metrics.clone());
        let net = idle_net(db).await;
        let task = tokio::spawn(async move {
            cycle::run(&store, held, &net, true, &run, &of_run, async {
                let _ = stopped.await;
            })
            .await
        });
        open_until(clock, cycle::slice_end(clock.now())).await;
        Run {
            first,
            metrics,
            stop,
            task,
        }
    }

    /// The clean stop: the run ends once the chain has committed every closed round.
    async fn stop(self) -> Result<(), Error> {
        self.stop.send(()).unwrap();
        within(self.task).await
    }

    /// How the run ended by itself, with no stop.
    async fn ended(self) -> Result<(), Error> {
        within(self.task).await
    }
}

/// A resolver that knows no name: the runs of this file have no candidate to validate.
struct NoNames;

impl Resolve for NoNames {
    async fn lookup(&self, _host: &str) -> Result<Vec<std::net::IpAddr>, Dns> {
        Err(Dns::NoName)
    }
}

/// The dialer of a run, paced at the census gap of the default key (200 ms, docs/spec/census.md#pace, rule 6).
async fn idle_net(db: &TempDb) -> Net<NoNames> {
    let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
    Net::new(
        Guard::default(),
        NoNames,
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        Duration::from_millis(200),
    )
}

/// The end of the task of a run; a run that does not end fails the test at `DEADLINE`.
async fn within(task: JoinHandle<Result<(), Error>>) -> Result<(), Error> {
    tokio::time::timeout(DEADLINE, task)
        .await
        .unwrap_or_else(|_| panic!("the run did not end in {DEADLINE:?}"))
        .unwrap()
}

/// Ends the PostgreSQL session that holds the census key, as a PostgreSQL restart or an operator would, and returns
/// once PostgreSQL has freed the key.
async fn end_lock_session(db: &TempDb) {
    let pg = db.postgres();
    let pid: i32 = pg
        .query_one(&format!("SELECT pid FROM {HOLDER}"), &[&KEY])
        .await
        .unwrap()
        .get(0);
    let ended: bool = pg
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap()
        .get(0);
    assert!(ended);
    key_free(db).await;
}

/// Returns once no session holds the census key. PostgreSQL frees it when the backend of the session has ended: after
/// the answer of `pg_terminate_backend`, and after a run that dropped its lock has returned.
async fn key_free(db: &TempDb) {
    let first = Instant::now();
    while db
        .postgres()
        .query_opt(&format!("SELECT pid FROM {HOLDER}"), &[&KEY])
        .await
        .unwrap()
        .is_some()
    {
        assert!(first.elapsed() < DEADLINE, "the census key stays held");
    }
}

/// The highest round of each source of `Store::last_round`, as the test reads them: `rounds`, the census rows of
/// `checks` (`method` below 128), the ClickHouse `relay_state_log`, the PostgreSQL `relay_state_log`.
async fn sources(db: &TempDb) -> (u32, u32, u32, i32) {
    let ch = |sql: &'static str| async move {
        db.clickhouse().query(sql).fetch_one::<u32>().await.unwrap()
    };
    let pg: Option<i32> = db
        .postgres()
        .query_one("SELECT max(round) FROM relay_state_log", &[])
        .await
        .unwrap()
        .get(0);
    (
        ch("SELECT max(round) FROM rounds").await,
        ch("SELECT max(round) FROM checks WHERE method < 128").await,
        ch("SELECT max(round) FROM relay_state_log").await,
        pg.unwrap_or(0),
    )
}

/// The samples of `bb_census_relays` in a scrape of `registry`: (state, health, value), sorted.
fn relay_series(registry: &Registry) -> Vec<(String, String, u64)> {
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, registry).unwrap();
    let mut series: Vec<_> = text
        .lines()
        .filter_map(|l| l.strip_prefix("bb_census_relays{state=\""))
        .map(|l| {
            let (state, rest) = l.split_once("\",health=\"").unwrap();
            let (health, value) = rest.split_once("\"} ").unwrap();
            (state.to_owned(), health.to_owned(), value.parse().unwrap())
        })
        .collect();
    series.sort();
    series
}

/// `SELECT state, health, count(*) FROM relay GROUP BY 1, 2`, sorted.
async fn registry_counts(db: &TempDb) -> Vec<(String, String, u64)> {
    let mut counts: Vec<(String, String, u64)> = db
        .postgres()
        .query(
            "SELECT state, health, count(*) FROM relay GROUP BY 1, 2",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get::<_, i64>(2).unsigned_abs()))
        .collect();
    counts.sort();
    counts
}

/// Waits until the loop on `clock` waits for the end `end` of its open round; a round that never opens fails the test
/// at `DEADLINE`.
async fn open_until(clock: &Manual, end: i64) {
    let mut asked = clock.deadline();
    tokio::time::timeout(DEADLINE, asked.wait_for(|d| *d == Some(end)))
        .await
        .unwrap_or_else(|_| panic!("no round that ends at {end} opened in {DEADLINE:?}"))
        .unwrap();
}

/// Waits until `bb_census_relays` in `registry` has `pairs` series: a read of the registry counts has ended.
async fn series(registry: &Registry, pairs: usize) {
    let first = Instant::now();
    while relay_series(registry).len() != pairs {
        assert!(first.elapsed() < DEADLINE, "{:?}", relay_series(registry));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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

// Property: over 1 simulated hour from a slice boundary, `rounds` has 12 rows with `monitor` 1, numbered from 1 on an
// empty database, each `started` equal to the `finished` before, each 5 min long and stored `ok` (no canary yet); a
// stop of 10 simulated minutes leaves a gap that no row overlaps, the open round at the stop is not stored, and the
// next run numbers on from the last stored round, read by `Store::last_round` from `rounds` alone (no census `checks`
// row and no `relay_state_log` row exists). Source of truth: docs/spec/census.md#canary ("Round": a slice of 5 min;
// "Gaps": a time with no rounds row judges nothing); docs/spec/census.md#check-result (counted from 1, never reset);
// docs/spec/data.md#census-tables (`monitor` 1, one census per database); the times written here by hand.
#[tokio::test]
async fn rounds_tile_time() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);

    let first = Run::start(&db, &clock).await;
    assert_eq!(first.first, 1);
    for k in 1..=12 {
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
    }
    first.stop().await.unwrap();
    key_free(&db).await;
    clock.set(T0 + 70 * MIN);
    assert_eq!(
        sources(&db).await,
        (12, 0, 0, 0),
        "only rounds holds a round number"
    );
    let second = Run::start(&db, &clock).await;
    assert_eq!(second.first, 13);
    close_at(&clock, T0 + 75 * MIN, T0 + 80 * MIN).await;
    clock.set(T0 + 77 * MIN);
    let metrics = second.metrics.clone();
    second.stop().await.unwrap();
    assert_eq!(
        metrics.last_round_timestamp_seconds.get(),
        (T0 + 75 * MIN) / 1_000
    );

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

// Property: a run ends with `LockLost` as soon as the session of its lock ends: (1) while the loop waits in an open
// round, which is then never stored; (2) during the clean stop while the chain sends a closed round again and again
// because the engine refuses it: the run does not wait for the chain, and the round is never stored, also after the
// engine takes inserts again. A census that takes the free lock afterwards numbers from 1. Source of truth:
// docs/spec/census.md#life-cycle ("Census not running": one census per database, the lock on a session it keeps);
// the backend pid in `pg_locks`, `pg_terminate_backend` of it, a REVOKE of INSERT on `rounds` from the user `census`,
// and `rounds` counted with SQL.
#[tokio::test]
async fn lost_lock_ends_the_run() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);

    let run = Run::start(&db, &clock).await;
    end_lock_session(&db).await;
    assert!(matches!(run.ended().await, Err(Error::LockLost)));
    clock.set(T0 + SLICE_MS);
    assert!(rounds(&db).await.is_empty());

    db.revoke_insert_from("census", "rounds").await;
    let run = Run::start(&db, &clock).await;
    assert_eq!(run.first, 1);
    close_at(&clock, T0 + 2 * SLICE_MS, T0 + 3 * SLICE_MS).await;
    let Run { stop, task, .. } = run;
    stop.send(()).unwrap();
    end_lock_session(&db).await;
    assert!(matches!(within(task).await, Err(Error::LockLost)));
    db.grant_insert_to("census", "rounds").await;
    assert!(rounds(&db).await.is_empty());
    let again = Run::start(&db, &clock).await;
    assert_eq!(again.first, 1);
    again.stop().await.unwrap();
}

// Property: a lost lock ends a run at once also while a read of the registry counts waits, and the rounds do not wait
// for that read: the first round opens while the read waits on a table lock that the test holds to its end, and the
// run ends with `LockLost` when the session of its lock ends. The clock never moves and the read has no timer, so a
// run that waited for the read would never end. Source of truth: `LOCK TABLE relay IN ACCESS EXCLUSIVE MODE` (the
// PostgreSQL manual, "Table-level Locks": it conflicts with every read of the table), the lock on `relay` that
// `pg_locks` shows as not granted, and `pg_terminate_backend` of the pid that holds the census key.
#[tokio::test]
async fn lost_lock_ends_a_read_of_the_counts() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let pg = db.postgres();
    pg.batch_execute("BEGIN; LOCK TABLE relay IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();

    let run = Run::start(&db, &clock).await;
    let first = Instant::now();
    while pg
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE relation = 'relay'::regclass AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            &[],
        )
        .await
        .unwrap()
        .get::<_, i64>(0)
        != 1
    {
        assert!(first.elapsed() < DEADLINE, "no read waits on relay");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    end_lock_session(&db).await;
    assert!(matches!(run.ended().await, Err(Error::LockLost)));
    pg.batch_execute("ROLLBACK").await.unwrap();
}

// Property: `bb_census_relays` holds the registry counts from the start of a run, and after a stored round the counts
// of that time: a pair that has no relay any more has no series. Source of truth: the census rows of
// docs/spec/flow.md#metrics; `SELECT state, health, count(*) FROM relay GROUP BY 1, 2`, run here on the seeded rows.
#[tokio::test]
async fn relay_counts_follow_the_registry() {
    let db = TempDb::new().await;
    db.postgres()
        .batch_execute(
            "INSERT INTO host (name, network) VALUES ('h.example.com', 'clearnet'); \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT 'wss://h.example.com/' || n, 1, (SELECT id FROM host), 'clearnet', \
               CASE WHEN n <= 3 THEN 'active' ELSE 'dormant' END, CASE WHEN n = 1 THEN 'up' ELSE 'down' END, \
               now(), now(), 'seed' \
             FROM generate_series(1, 6) AS n",
        )
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let mut registry = Registry::default();
    let metrics = bigbrotr_census::metrics::register(&mut registry);
    let run = Run::start_with(&db, &clock, metrics).await;
    series(&registry, 3).await;
    assert_eq!(relay_series(&registry), registry_counts(&db).await);
    assert_eq!(
        relay_series(&registry),
        [
            ("active".to_owned(), "down".to_owned(), 2),
            ("active".to_owned(), "up".to_owned(), 1),
            ("dormant".to_owned(), "down".to_owned(), 3)
        ]
    );

    db.postgres()
        .execute("UPDATE relay SET health = 'down' WHERE health = 'up'", &[])
        .await
        .unwrap();
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    // The chain stores the round within its 10 s epoch, then the run reads the registry again.
    series(&registry, 2).await;
    assert_eq!(rounds(&db).await.len(), 1);
    assert_eq!(relay_series(&registry), registry_counts(&db).await);
    run.stop().await.unwrap();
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
