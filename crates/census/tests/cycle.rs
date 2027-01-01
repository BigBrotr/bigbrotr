//! The census run on the engines of compose.yaml (docs/spec/census.md#canary, "Round" and "Gaps";
//! docs/spec/census.md#life-cycle, the census lock): the rounds go through the census chain of the store, as the user
//! `census`, on a clock that the test moves, and their checks reach replay relays on loopback by names of a fixed
//! resolver. The checks are SQL written here from the DDL of docs/spec/data.md#census-tables and from the PostgreSQL
//! manual, and replay counters, never read from the loop.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;
mod common;

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bigbrotr_census::Error;
use bigbrotr_census::canary::Canary;
use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::cycle::{self, EVIDENCE_WAIT_MS, SLICE_MS};
use bigbrotr_census::discover;
use bigbrotr_census::epochs::Epochs;
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_census::places::Places;
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Hostile, Rate, Server, fixtures};
use bigbrotr_store::alias::{AliasTest, Step, Verdict};
use bigbrotr_store::chain::{self, Inputs};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::{
    self as store_migrations, CLICKHOUSE, Files, Migration, Options, SchemaLock,
};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{CensusAck, CensusEpoch, CheckKind, CheckRow, RoundRow};
use prometheus_client::registry::Registry;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use clock::{STILL, Virtual, each_check};
use common::Canaries;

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
/// "bbur", the first key of the URL lock as docs/spec/data.md#postgresql writes it.
const URL_LOCK: i32 = 0x6262_7572;
/// A wait on an event of the engines that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(180);
/// The governor tick, 10 s (docs/spec/deploy.md#upgrade): a census that waits for `migrate` reads the announcement
/// again one tick later on its clock.
const TICK_MS: i64 = 10_000;

/// The clock of a census chain whose epochs are due at once: a wait for the end of an epoch lasts 5 ms.
struct Quick;

impl chain::Clock for Quick {
    fn now_ms(&self) -> i64 {
        T0
    }

    fn until(&self, _at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(Duration::from_millis(5)))
    }
}

/// A census chain of `db` on the clock `Quick`, so a loop of rounds never waits for the 10 s of an epoch.
struct Chain {
    rows: mpsc::Sender<CensusEpoch>,
    acked: watch::Receiver<Option<CensusAck>>,
    task: JoinHandle<()>,
}

impl Chain {
    async fn start(db: &TempDb) -> Chain {
        let writer = db.census_writer().await.with_inputs(Inputs {
            clock: Arc::new(Quick),
            ..Inputs::default()
        });
        let (rows, taken) = mpsc::channel(1);
        let (acks, acked) = watch::channel(None);
        Chain {
            rows,
            acked,
            task: tokio::spawn(chain::census::run(taken, writer, acks)),
        }
    }

    /// Returns once the chain has committed what it holds; the loops on it have ended.
    async fn end(self) {
        drop(self.rows);
        self.task.await.unwrap();
    }
}

/// A loop of rounds on `clock` of the database of `db`, as the user `census` with its lock, into a census chain. Only
/// the loop waits on `clock`, so the deadline of `clock` is the next check of its open round, then the end of that
/// round once its checks have ended, then the time of its judgement: the test knows that a round closed, and that the
/// loop started, from it.
struct Loop {
    first: u32,
    metrics: CensusMetrics,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), Error>>,
}

impl Loop {
    /// A loop whose checks know no relay name, once its first round is open.
    async fn start(db: &TempDb, clock: &Manual, chain: &Chain) -> Loop {
        Loop::begin(db, clock, &chain.rows, &chain.acked, Fixed::default(), None).await
    }

    /// A loop whose checks resolve the names of `hosts`, with `listed` as the list of `[collect] relays`, once its
    /// first round is open with its checks ended.
    async fn begin(
        db: &TempDb,
        clock: &Manual,
        rows: &mpsc::Sender<CensusEpoch>,
        acked: &watch::Receiver<Option<CensusAck>>,
        hosts: Fixed,
        listed: Option<Vec<RelayUrl>>,
    ) -> Loop {
        let store = db.store_as("census").await;
        let held = cycle::start(&store, clock, STILL).await.unwrap();
        let first = held.first();
        let net = dialer(db, clock, hosts).await;
        let metrics = CensusMetrics::default();
        let (stop, stopped) = oneshot::channel();
        let (run, of_run) = (clock.clone(), metrics.clone());
        let mut epochs = Epochs::new(rows.clone(), acked.clone(), first);
        let mut canary = Canaries::spawn().await.canary(Fixed);
        let task = tokio::spawn(async move {
            let mut checks = Checks::new(&net, STILL, listed.as_deref());
            Box::pin(cycle::rounds(
                &store,
                &held,
                &mut checks,
                &mut canary,
                &mut epochs,
                &run,
                &of_run,
                async {
                    let _ = stopped.await;
                },
            ))
            .await
        });
        open_until(clock, cycle::slice_end(clock.now())).await;
        Loop {
            first,
            metrics,
            stop,
            task,
        }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

/// A census run of `cycle::start` and `cycle::run` on the database of `db` as the user `census`, with the rounds on
/// `clock` and the census chain on the wall clock (10 s epochs). Only the loop waits on `clock`, so the deadline of
/// `clock` is the next check of the open round, then its end once its checks have ended; in a pause for a migration it
/// is the next read of the announcement. The governor ticks of the run are the ones that the test sends (`Run::tick`).
/// The runs of this file have a list in `[collect] relays`: they validate none, so no validation pass shares the
/// connection of the store with the reads of their rounds.
struct Run {
    first: u32,
    fields: watch::Receiver<Map<String, Value>>,
    metrics: CensusMetrics,
    ticks: mpsc::Sender<SystemTime>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), Error>>,
}

impl Run {
    async fn start(db: &TempDb, clock: &Manual) -> Run {
        Run::start_with(db, clock, CensusMetrics::default(), Fixed::default()).await
    }

    /// Takes the lock and returns once the first round is open, its checks ended; they resolve the names of `hosts`.
    async fn start_with(db: &TempDb, clock: &Manual, metrics: CensusMetrics, hosts: Fixed) -> Run {
        let run = Run::begin(db, clock, metrics, hosts).await;
        open_until(clock, cycle::slice_end(clock.now())).await;
        run
    }

    /// Takes the lock and starts the run: its first round checks the relays due at the time of `clock`. Its list is
    /// every relay of the registry at its start.
    async fn begin(db: &TempDb, clock: &Manual, metrics: CensusMetrics, hosts: Fixed) -> Run {
        let every: Vec<RelayUrl> = db
            .postgres()
            .query("SELECT url FROM relay_url", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| canonical(r.get(0)).unwrap())
            .collect();
        Run::listed(db, clock, metrics, hosts, every).await
    }

    /// `begin` with `listed` as the list of `[collect] relays`.
    async fn listed(
        db: &TempDb,
        clock: &Manual,
        metrics: CensusMetrics,
        hosts: Fixed,
        listed: Vec<RelayUrl>,
    ) -> Run {
        let canary = Canaries::spawn().await.canary(Fixed);
        Run::with_canary(db, clock, metrics, hosts, listed, canary).await
    }

    async fn with_canary(
        db: &TempDb,
        clock: &Manual,
        metrics: CensusMetrics,
        hosts: Fixed,
        listed: Vec<RelayUrl>,
        canary: Canary<Fixed>,
    ) -> Run {
        let store = db.store_as("census").await;
        let held = cycle::start(&store, clock, STILL).await.unwrap();
        let (first, fields) = (held.first(), held.fields());
        let (stop, stopped) = oneshot::channel();
        let (ticks, ticked) = mpsc::channel(1);
        let (run, of_run) = (clock.clone(), metrics.clone());
        let net = dialer(db, clock, hosts).await;
        let task = tokio::spawn(async move {
            let stop = async {
                let _ = stopped.await;
            };
            cycle::run(
                &store,
                held,
                &net,
                Some(&listed),
                Places::default(),
                discover::Options::default(),
                canary,
                &run,
                &of_run,
                ticked,
                stop,
            )
            .await
        });
        Run {
            first,
            fields,
            metrics,
            ticks,
            stop,
            task,
        }
    }

    /// Sends one governor tick and returns once the run took it. The channel holds one tick, so once the run took the
    /// tick after a first one, it has ended the work of that first one.
    async fn tick(&self) {
        let taken = tokio::time::timeout(DEADLINE, async {
            self.ticks.send(SystemTime::now()).await.unwrap();
            drop(self.ticks.reserve().await.unwrap());
        })
        .await;
        assert!(taken.is_ok(), "the run took no tick in {DEADLINE:?}");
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

/// The resolver of a run: each host name of its replay relays to its loopback addresses. The runs with no relay know
/// no name, and have no candidate to validate.
#[derive(Default)]
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.get(host).cloned().ok_or(Dns::NoName)
    }
}

/// The dialer of a run on `clock` with `hosts`, paced at the census gap of the default key (200 ms,
/// docs/spec/census.md#pace, rule 6). Each of its waits ends at once and moves its own time only, never `clock`.
async fn dialer(db: &TempDb, clock: &Manual, hosts: Fixed) -> Net<Fixed> {
    let clock: Arc<dyn Clock> = Arc::new(Virtual::new(clock).a_minute_at_most());
    Net::new(
        Guard::default(),
        hosts,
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
        ch("SELECT max(round) FROM checks WHERE written_by < 128").await,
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

/// The relays by state and health, sorted; the placeholder relays of imports are no relays (docs/spec/census.md#sources).
async fn registry_counts(db: &TempDb) -> Vec<(String, String, u64)> {
    let mut counts: Vec<(String, String, u64)> = db
        .postgres()
        .query(
            "SELECT r.state, CASE WHEN r.state = 'active' AND s.refused_since <= to_timestamp($1::bigint / 1000) - interval '7 days' \
               THEN 'unknown' ELSE r.health END, count(*) \
             FROM relay_url r LEFT JOIN relay_status s ON s.relay_url_id = r.id WHERE r.network <> 'import' GROUP BY 1, 2",
            &[&T0],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get::<_, i64>(2).unsigned_abs()))
        .collect();
    counts.sort();
    counts
}

/// Waits until the round that ends at `end` is open and its checks have ended (`each_check`). A round that never opens
/// fails the test at `DEADLINE`.
async fn open_until(clock: &Manual, end: i64) {
    tokio::time::timeout(DEADLINE, each_check(clock, end))
        .await
        .unwrap_or_else(|_| panic!("no round that ends at {end} opened in {DEADLINE:?}"));
}

/// Moves `clock` past `at_ms`, where a round closes, to its judgement, and waits until the loop has sent it and opened
/// the round that ends at `next_end`.
async fn close_at(clock: &Manual, at_ms: i64, next_end: i64) {
    clock.set(at_ms + EVIDENCE_WAIT_MS);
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
// empty database, each `started` equal to the `finished` before, each 5 min long and stored `ok` (the canary relays
// answer); a stop of 10 simulated minutes leaves a gap that no row overlaps, the open round at the stop is not stored,
// and the next run numbers on from the last stored round, read by `Store::last_round` from `rounds` alone (no census
// `checks` row and no `relay_state_log` row exists). Source of truth: docs/spec/census.md#canary ("Round": a slice of 5
// min; "Gaps": a time with no rounds row judges nothing); docs/spec/census.md#check-result (counted from 1, never
// reset); docs/spec/data.md#census-tables (`monitor` 1, one census per database); the times written here by hand.
#[tokio::test]
async fn rounds_tile_time() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);

    let chain = Chain::start(&db).await;
    let first = Loop::start(&db, &clock, &chain).await;
    assert_eq!(first.first, 1);
    for k in 1..=12 {
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
    }
    first.stop().await;
    chain.end().await;
    key_free(&db).await;
    clock.set(T0 + 70 * MIN);
    assert_eq!(
        sources(&db).await,
        (12, 0, 0, 0),
        "only rounds holds a round number"
    );
    let chain = Chain::start(&db).await;
    let second = Loop::start(&db, &clock, &chain).await;
    assert_eq!(second.first, 13);
    close_at(&clock, T0 + 75 * MIN, T0 + 80 * MIN).await;
    clock.set(T0 + 77 * MIN);
    let metrics = second.metrics.clone();
    second.stop().await;
    chain.end().await;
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

// Property: the end of a round sends the rows of the alias tests that wait, here those of a census before it, as one insert
// that ends before the one of its `rounds` row starts; the rounds after it, with no new test, make no insert there. Source
// of truth: docs/spec/census.md#alias-journal; the query log of ClickHouse as the admin user, and both engines by SQL.
#[tokio::test]
async fn a_round_sends_the_alias_tests() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let test = |n: i64| AliasTest {
        relay: None,
        url: canonical(&format!("wss://waits.test/{n}")).unwrap(),
        reference: RelayId(1),
        at_ms: T0 - n * MIN,
        step: Step::Content,
        catch_all: Some(true),
        doc_norms: [None, None],
        events: [20, 20],
        overlap: 0.25,
        access: [String::new(), String::new()],
        verdict: Verdict::Separate,
    };
    let store = db.store_as("census").await;
    let before = store.census_lock().await.unwrap();
    for n in 1..=3 {
        before.alias_tests(&[test(n)]).await.unwrap();
    }
    drop((before, store));
    key_free(&db).await;

    let chain = Chain::start(&db).await;
    let rounds = Loop::start(&db, &clock, &chain).await;
    for k in 1..=3 {
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
    }
    rounds.stop().await;
    chain.end().await;

    let inserts = async |table: &str, n: usize| -> Vec<(u64, i64, i64)> {
        let sql = format!(
            "SELECT written_rows, toUnixTimestamp64Micro(query_start_time_microseconds), \
               toUnixTimestamp64Micro(event_time_microseconds) FROM system.query_log \
             WHERE current_database = ? AND type = 'QueryFinish' AND query_kind = 'Insert' \
               AND startsWith(query, 'INSERT INTO `{table}`') ORDER BY 2"
        );
        db.query_log(&sql, n).await
    };
    let tests = inserts("alias_tests", 1).await;
    let rounds = inserts("rounds", 3).await;
    assert_eq!(tests.iter().map(|i| i.0).collect::<Vec<_>>(), [3]);
    assert_eq!(rounds.len(), 3);
    assert!(tests[0].2 <= rounds[0].1, "{tests:?} {rounds:?}");
    let urls: Vec<String> = db
        .clickhouse()
        .query("SELECT url FROM alias_tests ORDER BY url")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(urls, [1, 2, 3].map(|n| test(n).url.as_str().to_owned()));
    let waiting = db
        .postgres()
        .query_one("SELECT count(*) FROM alias_journal", &[]);
    assert_eq!(waiting.await.unwrap().get::<_, i64>(0), 0);
}

// Property: a run ends with `LockLost`, the problem `census-lock-lost` with exit 1, as soon as the session of its lock
// ends: (1) while the loop waits in an open round, which is then never stored; (2) during the clean stop while the
// chain sends a closed round again and again because the engine refuses it: the run does not wait for the chain, and
// the round is never stored, also after the engine takes inserts again. A census that takes the free lock afterwards numbers from 1. Source of truth:
// docs/spec/census.md#life-cycle ("Census not running": one census per database, the lock on a session it keeps);
// the backend pid in `pg_locks`, `pg_terminate_backend` of it, a REVOKE of INSERT on `rounds` from the user `census`,
// and `rounds` counted with SQL.
#[tokio::test]
async fn lost_lock_ends_the_run() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);

    let run = Run::start(&db, &clock).await;
    end_lock_session(&db).await;
    let e = run.ended().await.unwrap_err();
    assert!(matches!(e, Error::LockLost), "{e}");
    assert_eq!(e.problem().kind, "/docs/problems#census-lock-lost");
    assert_eq!((e.problem().status, e.exit_code()), (503, 1));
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

/// The statements that wait for the table `candidate`, once they are `those`.
async fn until_waiting(db: &TempDb, those: impl Fn(&[String]) -> bool) -> Vec<String> {
    let first = Instant::now();
    loop {
        let rows = db
            .postgres()
            .query(
                "SELECT a.query FROM pg_locks AS l JOIN pg_stat_activity AS a USING (pid) \
                 WHERE l.relation = 'candidate'::regclass AND NOT l.granted \
                   AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[],
            )
            .await
            .unwrap();
        let texts: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
        if those(&texts) {
            return texts;
        }
        assert!(
            first.elapsed() < DEADLINE,
            "these statements wait on candidate: {texts:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// Property: a lost lock ends a run at once also while the read of the registry counts and the discovery pass wait, and
// the rounds wait for neither: the first round opens, its checks ended, while both wait on a table lock that the test
// holds to its end, and the run ends with `LockLost` when the session of its lock ends. So does a run whose discovery
// waits for the count of the hosts of the day, its longest statement, which it asks after the known URLs. The clock never
// moves and the reads have no timer, so a run that waited for one would never end. The lock is on `candidate`, which the
// counts and discovery read and no check of a round reads. Source of truth: `LOCK TABLE candidate IN ACCESS EXCLUSIVE
// MODE` (the PostgreSQL manual, "Table-level Locks": it conflicts with every read of the table, and a request waits
// behind those that came before it), the statements that `pg_locks` shows as waiting, and `pg_terminate_backend` of the
// pid that holds the census key.
#[tokio::test]
async fn lost_lock_ends_a_read_of_the_counts() {
    const LOCK: &str = "BEGIN; LOCK TABLE candidate IN ACCESS EXCLUSIVE MODE";
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let pg = db.postgres();
    // A list that came today names a relay that nobody knows.
    let insert_day = T0 / 86_400_000;
    pg.batch_execute(&format!(
        "INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) VALUES (1, 'live', now(), {insert_day}, 0, 0), \
           (2, 'bulk', now(), {insert_day}, 0, 0), (3, 'import:9', now(), {insert_day}, 1, 0)"
    ))
    .await
    .unwrap();
    for sql in [
        "INSERT INTO by_arrival SELECT 3, unhex(repeat('a1', 8)), 10002, 1600000000, unhex(repeat('ee', 4))".to_owned(),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 10002, unhex(repeat('ee', 32)), 1600000000, unhex(repeat('a1', 32)), unhex(repeat('00', 64)), \
               [['r', 'wss://new.example.com']], '', 0, 'full', {insert_day}"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }

    let both = |texts: &[String]| texts.len() == 2;
    let mut held = db.postgres_beside().await;
    held.batch_execute(LOCK).await.unwrap();
    let run = Run::start(&db, &clock).await;
    until_waiting(&db, both).await;
    end_lock_session(&db).await;
    assert!(matches!(run.ended().await, Err(Error::LockLost)));
    held.batch_execute("ROLLBACK").await.unwrap();

    // The statement that the run left ends, and with it the session that has the right to a pass.
    let first = Instant::now();
    while db.store().discovery().await.unwrap().is_none() {
        assert!(first.elapsed() < DEADLINE, "the pass keeps its lock");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    clock.set(T0 + SLICE_MS);
    held.batch_execute(LOCK).await.unwrap();
    let run = Run::start(&db, &clock).await;
    let mut waiting = until_waiting(&db, both).await;
    let mut next = db.postgres_beside().await;
    // One step of the pass after the other: a second lock waits behind the reads that wait now, so it has the table before
    // the read that comes after them.
    while !waiting.iter().any(|text| text.contains("GROUP BY host")) {
        let locked = tokio::spawn(async move {
            next.batch_execute(LOCK).await.unwrap();
            next
        });
        until_waiting(&db, |texts| texts.iter().any(|text| text == LOCK)).await;
        held.batch_execute("ROLLBACK").await.unwrap();
        next = held;
        held = locked.await.unwrap();
        waiting = until_waiting(&db, |texts| !texts.is_empty()).await;
    }
    end_lock_session(&db).await;
    assert!(matches!(run.ended().await, Err(Error::LockLost)));
    held.batch_execute("ROLLBACK").await.unwrap();
}

/// `relays` of the fields: the addresses alone, as the reader counts the relays by their word.
fn role_relays(addresses: u32, cdn: u32) -> Value {
    json!({"up": null, "down": null, "unknown": null, "refusing": null, "addresses": addresses, "addresses_cdn": cdn})
}

/// The next fields of the `role_status` row that a run reads; a read that never comes fails the test at `DEADLINE`.
async fn next_fields(fields: &mut watch::Receiver<Map<String, Value>>) -> Value {
    tokio::time::timeout(DEADLINE, fields.changed())
        .await
        .unwrap_or_else(|_| panic!("the run read no fields in {DEADLINE:?}"))
        .unwrap();
    Value::Object(fields.borrow_and_update().clone())
}

// Property: a run reads the registry at its start and again after a stored round: `bb_census_relays` holds its counts,
// by their word (one that has refused for 7 days is `unknown`; one ms less: still its word), and a pair that has no
// relay any more has no series; and the fields of `roles.census` are the distinct addresses of the newest `open` of the
// `active` relays with the CDN apart, and the newest check. No relay of another state counts there, and the placeholder
// relay of an import (docs/spec/census.md#sources) neither there nor in the metric. An empty registry gives 0 in each
// count and no check, which is a value that was read; before the first read the fields are empty. With no `Date` of 10
// hosts the offset of the clock is not known (docs/spec/census.md#clock). With the keys that the row has as columns
// they are `roles.census` of the document. Source of truth: the census rows of docs/spec/flow.md#metrics,
// docs/spec/api.md#res-status (`roles.census`), docs/spec/census.md#refusals (the table) and #reading (addresses); the
// SQL of `registry_counts`, and the counts, addresses and times written here.
#[tokio::test]
async fn relay_counts_and_role_fields_follow_the_registry() {
    let db = TempDb::new().await;
    let mut run = Run::start(&db, &Manual::new(T0)).await;
    assert_eq!(
        next_fields(&mut run.fields).await,
        json!({"last_check_ms": null, "last_round_ms": null, "clock_offset_s": null, "relays": role_relays(0, 0)})
    );
    run.stop().await.unwrap();
    key_free(&db).await;

    let clock = Manual::new(T0);
    let pg = db.postgres();
    let mut ids = Vec::new();
    for (name, state, health) in [
        ("up1", "active", "up"),
        ("up2", "active", "up"),
        ("cdn", "active", "up"),
        ("down", "active", "down"),
        ("new", "active", "unknown"),
        ("week", "active", "up"),
        ("days", "active", "up"),
        ("dormant", "dormant", "down"),
        ("excluded", "excluded", "up"),
        ("alias", "alias", "up"),
    ] {
        ids.push(
            relay(&db, &format!("wss://{name}.test"), state, health)
                .await
                .0,
        );
    }
    pg.batch_execute(
        "INSERT INTO relay_url (url, norm_version, network, state, health, state_at, discovered_at, discovered_source) \
         VALUES ('import:lab', 1, 'import', 'active', 'unknown', now(), now(), 'import')",
    )
    .await
    .unwrap();
    // `week` refuses since 7 days to the ms, `days` since one ms less.
    for (relay, since) in [
        (ids[5], T0 - 7 * 1_440 * MIN),
        (ids[6], T0 - 7 * 1_440 * MIN + 1),
    ] {
        pg.execute(
            "INSERT INTO relay_status (relay_url_id, at, socket, attempts, refused_since) \
             VALUES ($1, now(), 'refused', 1, to_timestamp($2::bigint / 1000.0))",
            &[&i32::try_from(relay).unwrap(), &since],
        )
        .await
        .unwrap();
    }
    let at = |ms: i64| SystemTime::UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs());
    db.census_measures(at(T0)).await;
    // The newest `open` of each relay: `up1` and `up2` on one address (`up1` was on another before), `cdn` on a CDN
    // address, `week` on a second one, `dormant` on an address of its own. `down` reached none.
    let ch = db.clickhouse();
    ch.query("INSERT INTO hosts (id, name, network) SELECT ?, 'h.test', 'clearnet'")
        .bind(1_u32)
        .execute()
        .await
        .unwrap();
    for (i, at, ip, cdn, status) in [
        (0, T0 - 9 * MIN, "'203.0.113.9'", "", "ok"),
        (0, T0 - 5 * MIN, "'203.0.113.1'", "", "ok"),
        (1, T0 - 5 * MIN, "'203.0.113.1'", "", "ok"),
        (2, T0 - 5 * MIN, "'203.0.113.2'", "testcdn", "ok"),
        (3, T0 - 5 * MIN, "NULL", "", "fail"),
        (5, T0 - 5 * MIN, "'203.0.113.3'", "", "ok"),
        (7, T0 - 5 * MIN, "'203.0.113.4'", "", "ok"),
    ] {
        ch.query(&format!(
            "INSERT INTO checks (type, host, relay_url_id, at, port, round, monitor, written_by, status, reason, ip, cdn) \
             SELECT 'open', 1, ?, fromUnixTimestamp64Milli(?), 0, 1, 1, 1, '{status}', '', \
               toIPv6OrNull({ip}), '{cdn}'"
        ))
        .bind(ids[i])
        .bind(at)
        .execute()
        .await
        .unwrap();
    }
    let checked = |at: i64| {
        ch.query(
            "INSERT INTO relay_latest (host, relay_url_id, type, port, at, status, reason, health) \
             SELECT 1, ?, 'open', 0, fromUnixTimestamp64Milli(?), 'ok', '', 'up'",
        )
        .bind(ids[0])
        .bind(at)
        .execute()
    };
    checked(T0 - 5 * MIN).await.unwrap();

    let mut registry = Registry::default();
    let metrics = bigbrotr_census::metrics::register(&mut registry);
    let every = pg.query("SELECT url FROM relay_url WHERE network != 'import'", &[]);
    let every = every.await.unwrap();
    let every = every.iter().map(|r| canonical(r.get(0)).unwrap()).collect();
    let mut run = Run::listed(&db, &clock, metrics, Fixed::default(), every).await;
    // The task of the run has not run yet: this test has one thread.
    assert!(run.fields.borrow().is_empty());
    let read = next_fields(&mut run.fields).await;
    let relays = role_relays(2, 1);
    assert_eq!(
        read,
        json!({"last_check_ms": T0 - 5 * MIN, "last_round_ms": null, "clock_offset_s": null, "relays": relays})
    );
    let series = |counts: &[(&str, &str, u64)]| -> Vec<(String, String, u64)> {
        let owned = |c: &(&str, &str, u64)| (c.0.to_owned(), c.1.to_owned(), c.2);
        counts.iter().map(owned).collect()
    };
    // The metric is set before the fields of the same read.
    let counted = relay_series(&registry);
    assert_eq!(counted, registry_counts(&db).await);
    assert_eq!(
        counted,
        series(&[
            ("active", "down", 1),
            ("active", "unknown", 2),
            ("active", "up", 4),
            ("alias", "up", 1),
            ("excluded", "up", 1),
            ("dormant", "down", 1),
        ])
    );
    let mut role = read;
    for (key, value) in [
        ("state", json!("running")),
        ("since_ms", json!(T0)),
        ("heartbeat_age_s", json!(0)),
        // `status` compares the files of the role, the census does not
        ("config_applied", Value::Null),
    ] {
        role[key] = value;
    }
    let doc: bigbrotr_core::doc::CensusStatus = serde_json::from_value(role.clone()).unwrap();
    assert_eq!(serde_json::to_value(doc).unwrap(), role);

    // A user blocks a relay and the one alias, one relay goes down and one comes back between two rounds.
    open_until(&clock, T0 + SLICE_MS).await;
    pg.batch_execute(
        "UPDATE relay_url SET state = 'excluded' WHERE url IN ('wss://up2.test', 'wss://alias.test'); \
         UPDATE relay_url SET health = 'down' WHERE url = 'wss://up1.test'; \
         UPDATE relay_status SET refused_since = NULL",
    )
    .await
    .unwrap();
    checked(T0 + MIN).await.unwrap();
    db.census_measures(at(T0 + 2 * SLICE_MS)).await;
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    let read = next_fields(&mut run.fields).await;
    let relays = role_relays(2, 1);
    assert_eq!(
        read,
        json!({"last_check_ms": T0 + MIN, "last_round_ms": T0 + SLICE_MS, "clock_offset_s": null, "relays": relays})
    );
    let counted = relay_series(&registry);
    assert_eq!(counted, registry_counts(&db).await);
    assert_eq!(
        counted,
        series(&[
            ("active", "down", 2),
            ("active", "unknown", 1),
            ("active", "up", 3),
            ("excluded", "up", 3),
            ("dormant", "down", 1),
        ])
    );
    assert_eq!(rounds(&db).await.len(), 1);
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
    let chain = Chain::start(&db).await;

    let run = Loop::start(&db, &clock, &chain).await;
    clock.set(T0 + 27 * MIN);
    open_until(&clock, T0 + 30 * MIN).await;
    close_at(&clock, T0 + 30 * MIN, T0 + 35 * MIN).await;
    run.stop().await;
    chain.end().await;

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

// Property: a stop ends the loop at once also while the chain has not acknowledged the round before: that round is the
// last one sent, and the round that waits for it is not. A chain that ended is `ChainEnded` at the first closed round,
// never a loop that runs on with no writer. Source of truth: docs/spec/census.md#canary ("Gaps": a round that is not
// stored judges nothing); docs/spec/flow.md#path step 11 (a held chain holds the round). The runtime of the test has
// one thread, so the loop, woken by the clock with the checks of its round ended, runs into the wait for the chain
// before the test sends the stop.
#[tokio::test]
async fn stop_and_chain_end() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let (rows, mut held) = mpsc::channel(1);
    let (acks, acked) = watch::channel(None);
    let run = Loop::begin(&db, &clock, &rows, &acked, Fixed::default(), None).await;
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    clock.set(T0 + 2 * SLICE_MS + EVIDENCE_WAIT_MS);
    tokio::task::yield_now().await;
    let metrics = run.metrics.clone();
    run.stop().await;
    assert!(!held.try_recv().unwrap().is_empty());
    assert!(held.try_recv().is_err());
    assert_eq!(
        metrics.last_round_timestamp_seconds.get(),
        (T0 + SLICE_MS) / 1_000
    );

    key_free(&db).await;
    drop((held, acks));
    let run = Loop::begin(&db, &clock, &rows, &acked, Fixed::default(), None).await;
    clock.set(T0 + 3 * SLICE_MS + EVIDENCE_WAIT_MS);
    assert!(matches!(within(run.task).await, Err(Error::ChainEnded)));
}

/// The replay relays of a run: `relays` normal ones, then one for each mode of `hostile`, with no stored event.
fn replay(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// Registers `url` as a relay of its host with this state and health; returns its id.
async fn relay(db: &TempDb, url: &str, state: &str, health: &str) -> RelayId {
    let host = bigbrotr_core::url::canonical(url)
        .unwrap()
        .host()
        .to_owned();
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO host (name, network) VALUES ($1, 'clearnet') ON CONFLICT (name) DO NOTHING",
        &[&host],
    )
    .await
    .unwrap();
    let id: i32 = pg
        .query_one(
            "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), 'clearnet', $3, $4, now(), now(), 'seed') \
             RETURNING id",
            &[&url, &host, &state, &health],
        )
        .await
        .unwrap()
        .get(0);
    RelayId(u32::try_from(id).unwrap())
}

/// Waits until `done` holds; a wait that never ends fails the test at `DEADLINE`.
async fn until(what: &str, done: impl Fn() -> bool) {
    let first = Instant::now();
    while !done() {
        assert!(first.elapsed() < DEADLINE, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Property: a governor tick that comes while a check waits for its budget statement stops nothing: the check goes on
// once the statement has its answer, the round ends, and the tick after it writes the `REQ` of the check into the day
// counters of the relay. Both statements have the one connection of the run. Source of truth:
// docs/spec/collect.md#limits (the refusal measure: written at each tick); the lock that this test holds on the row of
// the relay (`pg_locks`); the `REQ`s that the replay relay counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tick_beside_a_waiting_statement() {
    let db = TempDb::new().await;
    let relays = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let mut hosts = Fixed::default();
    hosts
        .0
        .insert("held.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let url = format!("ws://held.test:{}", relays.addr(0).port());
    let r = relay(&db, &url, "dormant", "down").await;
    let recheck = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(T0 - MIN).unwrap());
    let pg = db.postgres();
    pg.execute("UPDATE relay_url SET recheck_at = $1", &[&recheck])
        .await
        .unwrap();
    pg.batch_execute(&format!(
        "INSERT INTO relay_status (relay_url_id, at, socket, attempts) VALUES ({0}, to_timestamp({T0} / 1000 - 60), 'idle', 0); \
         BEGIN; SELECT 1 FROM relay_status WHERE relay_url_id = {0} FOR UPDATE",
        r.0
    ))
    .await
    .unwrap();
    let clock = Manual::new(T0);
    let run = Run::begin(&db, &clock, CensusMetrics::default(), hosts).await;
    let waits = "SELECT count(*) FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid))";
    let first = Instant::now();
    while pg.query_one(waits, &[]).await.unwrap().get::<_, i64>(0) == 0 {
        assert!(first.elapsed() < DEADLINE, "no statement of the run waits");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    run.tick().await;
    pg.batch_execute("COMMIT").await.unwrap();
    open_until(&clock, T0 + SLICE_MS).await;
    run.tick().await;
    run.stop().await.unwrap();
    let asked = relays.counters(0).reqs.len();
    assert!(asked > 0);
    let row = "SELECT requests_day::bigint FROM relay_status WHERE relay_url_id = $1";
    let counted: i64 = pg
        .query_one(row, &[&r.0.cast_signed()])
        .await
        .unwrap()
        .get(0);
    assert_eq!(usize::try_from(counted).unwrap(), asked);
}

/// The census rows of the checks `open`, `read` and `nip11` of a relay: (relay, round, type, status, at), by relay, round
/// and type.
async fn census_rows(db: &TempDb) -> Vec<(u32, u32, String, String, i64)> {
    db.clickhouse()
        .query(
            "SELECT relay_url_id, round, toString(type), toString(status), toUnixTimestamp64Milli(at) FROM checks \
             WHERE written_by < 128 AND type IN ('open', 'read', 'nip11') ORDER BY relay_url_id, round, type",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: over 2 simulated hours of 5-min rounds, 8 replay relays on hosts of their own are each checked in one
// round of every 6 (30 min), at the same place of each period: each `rounds` row has the `open` and `read` rows of the
// relays due in it, `ok`, with its round number, and the `at` of each inside the slice of its round, so no check of a
// round comes after the end of its `rounds` row. A run stopped in a round whose checks reached their relays stores
// none of them, nor that round. Source of truth: docs/spec/census.md#canary ("Round", "Gaps"), #cadence (every 30
// min), #pace rule 1 (a fixed offset), #check-result (`round`, `at`); the rows read with SQL and the upgrades that the
// replay relays counted.
#[tokio::test]
async fn checks_stored() {
    let db = TempDb::new().await;
    let relays = Server::spawn(replay(8, Vec::new())).await.unwrap();
    let mut hosts = Fixed::default();
    let mut ids = Vec::new();
    for i in 0..8 {
        let name = format!("r{i}.test");
        hosts
            .0
            .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let url = format!("ws://{name}:{}", relays.addr(i).port());
        ids.push(relay(&db, &url, "active", "up").await);
    }
    let upgrades = || {
        (0..8)
            .map(|i| relays.counters(i).upgrades.len())
            .sum::<usize>()
    };
    let clock = Manual::new(T0);
    // Each round is open once its checks have ended: 2 hours of closed rounds, then the stop in the first round whose
    // checks reached a relay.
    let chain = Chain::start(&db).await;
    let run = Loop::begin(&db, &clock, &chain.rows, &chain.acked, hosts, None).await;
    let mut k = 0;
    let mut closed = upgrades();
    loop {
        k += 1;
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
        let reached = upgrades();
        if k >= 24 && reached > closed {
            break;
        }
        closed = reached;
    }
    run.stop().await;
    chain.end().await;

    // Rounds 1 to k are stored, each its slice; round k + 1 was open at the stop.
    let spans: Vec<(u32, i64, i64)> = rounds(&db).await.iter().map(|r| (r.0, r.2, r.3)).collect();
    let tiles: Vec<(u32, i64, i64)> = (0..k)
        .map(|i| {
            let n = u32::try_from(i + 1).unwrap();
            (n, T0 + i * SLICE_MS, T0 + (i + 1) * SLICE_MS)
        })
        .collect();
    assert_eq!(spans, tiles);
    let mut rows = census_rows(&db).await;
    // No relay has a NIP-11 document.
    rows.retain(|r| r.2 != "nip11");
    for (relay, round, _, status, at) in &rows {
        let span = spans
            .iter()
            .find(|s| s.0 == *round)
            .unwrap_or_else(|| panic!("relay {relay}: no rounds row {round}"));
        assert!(
            span.1 <= *at && *at < span.2,
            "relay {relay}, round {round}: {at}"
        );
        assert_eq!(status, "ok", "relay {relay}, round {round}");
    }
    for id in &ids {
        let of: Vec<(u32, &str)> = rows
            .iter()
            .filter(|r| r.0 == id.0)
            .map(|r| (r.1, r.2.as_str()))
            .collect();
        let checked: Vec<u32> = of.iter().step_by(2).map(|r| r.0).collect();
        for (pair, round) in of.chunks(2).zip(&checked) {
            assert_eq!(pair, [(*round, "open"), (*round, "read")], "{id:?}");
        }
        assert_eq!(
            checked.iter().filter(|r| **r <= 24).count(),
            4,
            "{id:?}: {checked:?}"
        );
        assert!(
            checked.windows(2).all(|w| w[1] - w[0] == 6),
            "{id:?}: {checked:?}"
        );
    }
    // Each stored `open` row is one connection; the checks of the stopped round reached their relays, and none of them
    // is stored.
    assert_eq!(rows.len() / 2, closed);
    assert!(upgrades() > closed);
}

// Property: a relay that holds its check past the end of the round (a `REQ` answered only after the clock passed that
// end) keeps its rows in the round of their `at`, and the round closes once they are done; the next relay of its host,
// whose check would start after that end, starts none in the round: it is late, and checked in the next round, inside
// that round's slice. Source of truth: docs/spec/census.md#canary ("Round": a slice of 5 min), #pace rule 6 ("a check
// that waits is late, never failed", its `at` the start of the check); the rows read with SQL and the requests and
// upgrades that the replay relays counted.
#[tokio::test]
async fn a_check_after_its_round_is_late() {
    let db = TempDb::new().await;
    // Relay 1 answers no `REQ` by itself; one listener serves both paths of one host.
    let paths = vec![(At::Exact("/a".into()), 1), (At::Exact("/b".into()), 0)];
    let relays = Server::spawn_with_paths(replay(1, vec![Hostile::NoEose]), vec![paths])
        .await
        .unwrap();
    let port = relays.addr(1).port();
    let mut hosts = Fixed::default();
    hosts
        .0
        .insert("slow.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    // Registered in this order, so `a` is checked first on its host; both `dormant` and due in the first round.
    let a = relay(&db, &format!("ws://slow.test:{port}/a"), "dormant", "down").await;
    let b = relay(&db, &format!("ws://slow.test:{port}/b"), "dormant", "down").await;
    let recheck = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(T0 - MIN).unwrap());
    db.postgres()
        .execute("UPDATE relay_url SET recheck_at = $1", &[&recheck])
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let run = Run::begin(&db, &clock, CensusMetrics::default(), hosts).await;
    until("the REQ of the first check reaches its relay", || {
        !relays.counters(1).reqs.is_empty()
    })
    .await;
    let judged = T0 + SLICE_MS + EVIDENCE_WAIT_MS;
    clock.set(judged);
    relays.publish(1, fixtures::sized_at(0, T0.cast_unsigned() / 1_000));
    relays.closed(1, "error: done");
    // Round 2 is open once its checks have ended: the late one among them.
    open_until(&clock, T0 + 2 * SLICE_MS).await;
    assert_eq!(relays.counters(0).upgrades.len(), 1);
    close_at(&clock, T0 + 2 * SLICE_MS, T0 + 3 * SLICE_MS).await;
    run.stop().await.unwrap();

    let ok = |relay: RelayId, round: u32, kind: &str, at: i64| {
        (relay.0, round, kind.to_owned(), "ok".to_owned(), at)
    };
    // The relays have no NIP-11 document. The `GET` of the held check goes out once it ended, in its round.
    let none = |relay: RelayId, round: u32| {
        let fail = ("nip11".to_owned(), "fail".to_owned());
        (relay.0, round, fail.0, fail.1, judged)
    };
    assert_eq!(
        census_rows(&db).await,
        [
            ok(a, 1, "open", T0),
            ok(a, 1, "read", T0),
            none(a, 1),
            ok(b, 2, "open", judged),
            ok(b, 2, "read", judged),
            none(b, 2)
        ]
    );
    let spans: Vec<(u32, i64, i64)> = rounds(&db).await.iter().map(|r| (r.0, r.2, r.3)).collect();
    assert_eq!(
        spans,
        [
            (1, T0, T0 + SLICE_MS),
            (2, T0 + SLICE_MS, T0 + 2 * SLICE_MS)
        ]
    );
}

// Property: a round whose registry cannot be read is not stored: no `rounds` row covers its time, the run goes on, and
// the next round, which reads the registry again, is stored with the number that the failed one did not use. Source of
// truth: docs/spec/census.md#canary ("Gaps": a time with no rounds row judges nothing), #check-result (round numbers
// counted from 1); a table lock of the test, the reads that `pg_locks` shows waiting on it, and `pg_cancel_backend` of
// them (the PostgreSQL manual, "Table-level Locks", "Server Signaling Functions"), and `rounds` read with SQL.
#[tokio::test]
async fn a_round_that_cannot_read_is_a_gap() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute("BEGIN; LOCK TABLE relay_status IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let mut run = Run::begin(&db, &clock, CensusMetrics::default(), Fixed::default()).await;
    // Two registry reads wait on the lock, at once or one after the other: that of the first round and that of the
    // counts at the start of the run. Each is cancelled, until the round, whose read failed, waits for its end.
    // `pg_locks` is read live in the transaction of the lock, where `pg_stat_activity` would keep its first snapshot.
    let waiting = "SELECT pid FROM pg_locks WHERE relation = 'relay_status'::regclass AND NOT granted \
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let first = Instant::now();
    let asked = clock.deadline();
    let mut cancelled = 0;
    while *asked.borrow() != Some(T0 + SLICE_MS) {
        for row in pg.query(waiting, &[]).await.unwrap() {
            let pid: i32 = row.get(0);
            pg.execute("SELECT pg_cancel_backend($1)", &[&pid])
                .await
                .unwrap();
            cancelled += 1;
        }
        if run.task.is_finished() {
            panic!("the run ended: {:?}", (&mut run.task).await);
        }
        assert!(
            first.elapsed() < DEADLINE,
            "the first round does not wait for its end after {cancelled} cancelled reads"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(cancelled > 0, "no registry read waited on the lock");
    pg.batch_execute("ROLLBACK").await.unwrap();
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    close_at(&clock, T0 + 2 * SLICE_MS, T0 + 3 * SLICE_MS).await;
    let metrics = run.metrics.clone();
    run.stop().await.unwrap();

    // The round open at the stop is not stored either.
    let spans: Vec<(u32, i64, i64)> = rounds(&db).await.iter().map(|r| (r.0, r.2, r.3)).collect();
    assert_eq!(spans, [(1, T0 + SLICE_MS, T0 + 2 * SLICE_MS)]);
    assert_eq!(
        metrics.last_round_timestamp_seconds.get(),
        (T0 + 2 * SLICE_MS) / 1_000
    );
}

// Property: a round whose evidence cannot be read at its end is not stored, and the `dormant` relay that it checked
// stays due: a relay with `recheck_at` in the past (`relay unblock` writes now) is checked again in the next round, and
// that check is stored with the first stored round of the run. A dropped round that kept its check as done would leave
// the relay unchecked for the rest of the run. Source of truth: docs/spec/census.md#canary ("Gaps": a time with no
// rounds row judges nothing), #life-cycle (`relay unblock`: "the dormant re-check runs at once"); a table lock of the
// test on `host`, taken once the check has ended, the registry read that `pg_locks` shows waiting on it, and
// `pg_cancel_backend` of that read (the PostgreSQL manual, "Table-level Locks", "Server Signaling Functions"); the
// requests and upgrades that the replay relay counted, and the rows read with SQL.
#[tokio::test]
async fn a_dropped_round_keeps_its_dormant_relays_due() {
    let db = TempDb::new().await;
    // The relay answers no `REQ` by itself, so the test chooses when each check ends.
    let relays = Server::spawn(replay(0, vec![Hostile::NoEose]))
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    hosts
        .0
        .insert("dormant.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let url = format!("ws://dormant.test:{}", relays.addr(0).port());
    let d = relay(&db, &url, "dormant", "unknown").await;
    let recheck = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(T0 - MIN).unwrap());
    db.postgres()
        .execute("UPDATE relay_url SET recheck_at = $1", &[&recheck])
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let mut run = Run::begin(&db, &clock, CensusMetrics::default(), hosts).await;
    until("the REQ of the first check reaches the relay", || {
        relays.counters(0).reqs.len() == 1
    })
    .await;
    relays.publish(0, fixtures::synthetic(1).remove(0));
    relays.closed(0, "error: done");
    open_until(&clock, T0 + SLICE_MS).await;
    // The counts at the start of the run are a registry read too: it has ended before the lock, so the one that waits on
    // the lock is that of the round.
    next_fields(&mut run.fields).await;
    let pg = db.postgres();
    pg.batch_execute("BEGIN; LOCK TABLE host IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let judged = T0 + SLICE_MS + EVIDENCE_WAIT_MS;
    clock.set(judged);
    let waiting = "SELECT pid FROM pg_locks WHERE relation = 'host'::regclass AND NOT granted \
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let first = Instant::now();
    let pid: i32 = loop {
        if let Some(row) = pg.query_opt(waiting, &[]).await.unwrap() {
            break row.get(0);
        }
        if run.task.is_finished() {
            panic!("the run ended: {:?}", (&mut run.task).await);
        }
        assert!(first.elapsed() < DEADLINE, "no registry read waits");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let cancelled: bool = pg
        .query_one("SELECT pg_cancel_backend($1)", &[&pid])
        .await
        .unwrap()
        .get(0);
    assert!(cancelled);
    pg.batch_execute("ROLLBACK").await.unwrap();

    // The next round checks the relay again, or has no check and is open at once.
    let asked = clock.deadline();
    until("the next round checks the relay or opens", || {
        relays.counters(0).reqs.len() == 2 || *asked.borrow() == Some(T0 + 2 * SLICE_MS)
    })
    .await;
    assert_eq!(
        relays.counters(0).reqs.len(),
        2,
        "the dormant relay is not checked again"
    );
    relays.publish(0, fixtures::synthetic(2).remove(1));
    relays.closed(0, "error: done");
    open_until(&clock, T0 + 2 * SLICE_MS).await;
    close_at(&clock, T0 + 2 * SLICE_MS, T0 + 3 * SLICE_MS).await;
    run.stop().await.unwrap();

    // Two checks reached the relay; only the one of the stored round is stored.
    assert_eq!(relays.counters(0).upgrades.len(), 2);
    let ok = |kind: &str| (d.0, 1, kind.to_owned(), "ok".to_owned(), judged);
    // The relay has no NIP-11 document, and the probe that started the round could not be made: its failure says
    // nothing.
    let none = (d.0, 1, "nip11".to_owned(), "unknown".to_owned(), judged);
    assert_eq!(census_rows(&db).await, [ok("open"), ok("read"), none]);
    let spans: Vec<(u32, i64, i64)> = rounds(&db).await.iter().map(|r| (r.0, r.2, r.3)).collect();
    assert_eq!(spans, [(1, T0 + SLICE_MS, T0 + 2 * SLICE_MS)]);
}

/// The ClickHouse files of a release one file ahead of this binary: a new table `census_pause_probe`.
fn ahead() -> Vec<Migration> {
    let next = Migration {
        version: CLICKHOUSE.last().map_or(0, |m| m.version) + 1,
        name: "census_pause_probe",
        sql: "-- online\nCREATE TABLE IF NOT EXISTS census_pause_probe (x UInt64 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x",
    };
    CLICKHOUSE.iter().copied().chain([next]).collect()
}

/// A `migrate` of the files `clickhouse` on the database of `db`, as the admin user, with its 300 s wait for the schema
/// lock on `clock`: it writes the announcement, then waits for the lock in exclusive mode (docs/spec/deploy.md#upgrade).
/// The deadline that it asks of `clock` says that it waits.
async fn migrate(
    db: &TempDb,
    clickhouse: &[Migration],
    clock: &Manual,
) -> Result<store_migrations::MigrateDoc, bigbrotr_store::Error> {
    let o = Options {
        files: Files {
            clickhouse,
            ..Files::BINARY
        },
        clock,
        ..Options::new()
    };
    store_migrations::run(db.store(), &o).await
}

/// Waits until the `migrate` of `clock` has written its announcement and waits for the lock.
async fn announced(clock: &Manual) {
    let mut asked = clock.deadline();
    let waited = tokio::time::timeout(DEADLINE, asked.wait_for(Option::is_some)).await;
    assert!(waited.is_ok(), "migrate wrote no announcement in time");
}

/// The application names of the sessions that hold an advisory lock in shared mode in this database, sorted: only
/// the schema lock is taken in that mode on a named connection. An epoch transaction holds it too, for its `batch` row
/// (trigger batch_fence), on the connection of a writer, which has no name: it is no hold of a role.
async fn shared_holders(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT a.application_name FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND l.mode = 'ShareLock' AND l.granted AND a.application_name <> '' \
             AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             ORDER BY a.application_name",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// Waits until the sessions that hold the schema lock in shared mode are `names`; at `DEADLINE` the test fails.
async fn holders_are(db: &TempDb, names: &[&str]) {
    let first = Instant::now();
    loop {
        let now = shared_holders(db).await;
        if now == names {
            return;
        }
        assert!(
            first.elapsed() < DEADLINE,
            "the holders stay {now:?}, not {names:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// Property: a run holds the schema lock in shared mode on a connection that `pg_stat_activity` names `bigbrotr census`
// and reads the announcement at each governor tick. A `migrate` with one file more than this binary that announces
// itself pauses the run at the next tick: the round open then is never stored, the round closed before it is, the lock
// goes, and nothing is stored while the announcement lives; the census reads it again a governor tick (10 s) later on
// its clock. When that `migrate` gives up (the hold of another role keeps it off for its 300 s), the next read of the
// census takes the lock again and its rounds go on, numbered after the last stored one. A second `migrate` applies its
// file once the census let the lock go; the next read of the census finds a schema newer than its binary, and the run
// ends with the error of exit 2; a start on that database is refused with it. Hostile: an announcement row that a
// killed `migrate` left (written by SQL; no `migrate` holds its lock) pauses nothing. Race: the pause comes while a
// round is open. Restricted: the census reads the ledgers as the ClickHouse user `census`. Source of truth:
// docs/spec/deploy.md#upgrade ("Two versions never write at the same time": the read at each governor tick of 10 s,
// steps 1 to 4, the start table: "database newer: exits 2"); pg_locks and pg_stat_activity; the `migrate` of the store
// with one file more than this binary; `rounds` read with SQL. The ticks and the census clock are the test's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_for_a_migration() {
    let db = TempDb::new().await;
    db.postgres()
        .execute(
            "INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_left_by_a_kill', now())",
            &[],
        )
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let run = Run::start(&db, &clock).await;
    assert_eq!(shared_holders(&db).await, ["bigbrotr census"]);
    // The run takes the second tick only after the read of the first one, which found no live announcement.
    run.tick().await;
    run.tick().await;
    // Round 1 is closed; the pause commits it (the chain seals what it holds once its sender is gone).
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    assert_eq!(shared_holders(&db).await, ["bigbrotr census"]);

    // A `migrate` that gives up: another role holds the lock to its end.
    let other = SchemaLock::read(db.store(), "maintain").await.unwrap();
    let (files, first_clock) = (ahead(), Manual::new(0));
    {
        let mut gives_up = std::pin::pin!(migrate(&db, &files, &first_clock));
        tokio::select! {
            r = &mut gives_up => panic!("migrate ended with the lock held: {r:?}"),
            () = async {
                announced(&first_clock).await;
                run.tick().await;
                holders_are(&db, &["bigbrotr maintain"]).await;
                // Paused: the open round [T0 + 5 min, T0 + 10 min) is never stored; the next read is a tick later.
                open_until(&clock, clock.now() + TICK_MS).await;
            } => {}
        }
        first_clock.set(300_000);
        let e = tokio::time::timeout(DEADLINE, gives_up)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(e.exit_code(), 1, "{e}");
    }
    clock.set(T0 + 12 * MIN);
    holders_are(&db, &["bigbrotr census", "bigbrotr maintain"]).await;
    other.release().await.unwrap();
    open_until(&clock, T0 + 15 * MIN).await;
    close_at(&clock, T0 + 15 * MIN, T0 + 20 * MIN).await;

    // A `migrate` that applies once the census let the lock go, and another role then: its last hold.
    let other = SchemaLock::read(db.store(), "maintain").await.unwrap();
    let applies = Manual::new(0);
    let mut applying = std::pin::pin!(migrate(&db, &files, &applies));
    tokio::select! {
        r = &mut applying => panic!("migrate ended with the lock held: {r:?}"),
        () = async {
            announced(&applies).await;
            run.tick().await;
            holders_are(&db, &["bigbrotr maintain"]).await;
            open_until(&clock, clock.now() + TICK_MS).await;
        } => {}
    }
    other.release().await.unwrap();
    let doc = tokio::time::timeout(DEADLINE, applying)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.applied.len(), 1);
    assert_eq!(doc.applied[0].name, "census_pause_probe");
    clock.set(clock.now() + TICK_MS);
    match run.ended().await {
        Err(Error::Store(e)) => assert_eq!(e.exit_code(), 2, "{e}"),
        other => panic!("the census ran on a newer schema: {other:?}"),
    }
    let spans: Vec<(u32, i64, i64)> = rounds(&db)
        .await
        .into_iter()
        .map(|r| (r.0, r.2, r.3))
        .collect();
    assert_eq!(
        spans,
        [(1, T0, T0 + SLICE_MS), (2, T0 + 12 * MIN, T0 + 15 * MIN)]
    );
    key_free(&db).await;
    let store = db.store_as("census").await;
    match cycle::start(&store, &clock, STILL).await {
        Err(e) => assert_eq!(e.exit_code(), 2, "{e}"),
        Ok(_) => panic!("a census started on a newer schema"),
    }
}

// Property: a census that starts while a `migrate` is announced takes its census lock and waits for that `migrate`
// with no schema lock, reading the announcement again a governor tick (10 s) later on its clock; it starts at the first
// read after the announcement is gone (the `migrate` gave up), holding the schema lock on a connection named
// `bigbrotr census`. Source of truth: docs/spec/deploy.md#upgrade, the start table ("a migration announced: waits for
// migrate") and the read at each governor tick; pg_locks and pg_stat_activity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_waits_for_migrate() {
    let db = TempDb::new().await;
    let other = SchemaLock::read(db.store(), "maintain").await.unwrap();
    let (files, migrate_clock) = (ahead(), Manual::new(0));
    let mut gives_up = std::pin::pin!(migrate(&db, &files, &migrate_clock));
    tokio::select! {
        r = &mut gives_up => panic!("migrate ended with the lock held: {r:?}"),
        () = announced(&migrate_clock) => {}
    }
    let clock = Manual::new(T0);
    let store = db.store_as("census").await;
    let start = {
        let clock = clock.clone();
        tokio::spawn(async move {
            cycle::start(&store, &clock, STILL)
                .await
                .map(|held| (held, store))
        })
    };
    open_until(&clock, T0 + TICK_MS).await;
    // The census lock is held and the census waits for its next read: the start cannot end before it.
    assert!(
        db.postgres()
            .query_opt(&format!("SELECT pid FROM {HOLDER}"), &[&KEY])
            .await
            .unwrap()
            .is_some()
    );
    assert!(shared_holders(&db).await == ["bigbrotr maintain"] && !start.is_finished());
    migrate_clock.set(300_000);
    let e = tokio::time::timeout(DEADLINE, gives_up)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    clock.set(T0 + TICK_MS);
    let (held, _store) = tokio::time::timeout(DEADLINE, start)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(held.first(), 1);
    assert_eq!(
        shared_holders(&db).await,
        ["bigbrotr census", "bigbrotr maintain"]
    );
    other.release().await.unwrap();
}

/// The resolver of `<name>.test` to loopback for each of `names`.
fn names(names: &[&str]) -> Fixed {
    let mut hosts = Fixed::default();
    for name in names {
        hosts.0.insert(
            format!("{name}.test"),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        );
    }
    hosts
}

/// Every row of `relay`: (url, state, health, source), in the order of its entry.
async fn relays_of(db: &TempDb) -> Vec<(String, String, String, String)> {
    db.postgres()
        .query(
            "SELECT url, state, health, discovered_source FROM relay_url ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

/// Waits until a session of this database that is not in `seen` waits for a URL lock, and adds it to `seen`. The
/// session of a run that ended in its wait stays in `pg_locks` until it gets the lock.
async fn waits_for_a_url(db: &TempDb, seen: &mut Vec<i32>) {
    let first = Instant::now();
    loop {
        // The two-key form has `objsubid` 2, its first key in `classid` (the PostgreSQL manual, "Advisory locks").
        let waiting = db
            .postgres()
            .query_opt(
                "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objsubid = 2 \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                 AND classid = ($1::integer)::oid AND pid <> ALL($2)",
                &[&URL_LOCK, &*seen],
            )
            .await
            .unwrap();
        if let Some(row) = waiting {
            seen.push(row.get(0));
            return;
        }
        assert!(first.elapsed() < DEADLINE, "no session waits for a URL");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Property: with no relay in `[collect] relays` the census makes no round, so neither a check nor the probe of the
// canary opens a connection; it takes its ticks and stops cleanly. Source of truth: docs/spec/census.md#scope; the loop
// waits on the clock for each round and each probe, and `rounds` has a row for each round.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_list_asks_no_relay() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    relay(&db, "wss://known.test", "active", "unknown").await;
    let canary = Canaries::spawn().await.canary(Fixed).off(true);
    let (metrics, hosts) = (CensusMetrics::default(), Fixed::default());
    let mut run = Run::with_canary(&db, &clock, metrics, hosts, Vec::new(), canary).await;
    // The counts of the start come from the connection that a first round reads the registry with; the ticks give such a
    // round the time of 200 reads more to come to its wait.
    next_fields(&mut run.fields).await;
    for _ in 0..200 {
        run.tick().await;
        assert_eq!(*clock.deadline().borrow(), None, "a round is open");
    }
    clock.set(T0 + 2 * SLICE_MS);
    run.tick().await;
    run.stop().await.unwrap();
    assert!(rounds(&db).await.is_empty());
}

// Property: a run enters the URLs of its list at its start, with no start of collect, and its first round checks them.
// A URL with no row, listed in two spellings, becomes one relay, `active` `unknown` with the source `operator`; a
// candidate gives way to its relay, which keeps the source `seed`; a `dormant` relay whose re-check is not due and a
// `blocked` one keep their rows and get no connection. Source of truth: docs/spec/census.md#scope (a listed URL enters
// "directly as `active` with health `unknown`", at the start of any process that reads the file), #registry-writes (one
// URL has one row), #url-rules (R2 and R7: the two spellings are one URL), docs/spec/data.md#postgresql (the discovery
// columns are facts of the first discovery); the rows read with SQL and the upgrades that the replay relays counted.
#[tokio::test]
async fn a_run_enters_its_list() {
    let db = TempDb::new().await;
    let relays = Server::spawn(replay(4, Vec::new())).await.unwrap();
    let all = ["new", "candidate", "dormant", "excluded"];
    let urls: Vec<RelayUrl> = all
        .iter()
        .enumerate()
        .map(|(i, name)| canonical(&format!("ws://{name}.test:{}", relays.addr(i).port())).unwrap())
        .collect();
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
         VALUES ($1, 'clearnet', now(), 'seed', now(), 'waiting')",
        &[&urls[1].as_str()],
    )
    .await
    .unwrap();
    relay(&db, urls[2].as_str(), "dormant", "down").await;
    relay(&db, urls[3].as_str(), "excluded", "unknown").await;
    let recheck =
        std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(T0 + 60 * MIN).unwrap());
    pg.execute(
        "UPDATE relay_url SET recheck_at = $1 WHERE state = 'dormant'",
        &[&recheck],
    )
    .await
    .unwrap();

    let mut listed = urls.clone();
    listed.push(canonical(&format!("WS://NEW.test:{}/", relays.addr(0).port())).unwrap());
    let clock = Manual::new(T0);
    let run = Run::listed(&db, &clock, CensusMetrics::default(), names(&all), listed).await;
    open_until(&clock, T0 + SLICE_MS).await;
    let upgrades = || -> Vec<usize> { (0..4).map(|i| relays.counters(i).upgrades.len()).collect() };
    // The checks of the first round have ended.
    assert_eq!(upgrades(), [1, 1, 0, 0]);
    let row = |i: usize, state: &str, health: &str, source: &str| {
        (
            urls[i].as_str().to_owned(),
            state.to_owned(),
            health.to_owned(),
            source.to_owned(),
        )
    };
    assert_eq!(
        relays_of(&db).await,
        [
            row(2, "dormant", "down", "seed"),
            row(3, "excluded", "unknown", "seed"),
            row(0, "active", "unknown", "operator"),
            row(1, "active", "unknown", "seed"),
        ]
    );
    let candidates: i64 = pg
        .query_one("SELECT count(*) FROM candidate", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(candidates, 0);
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    run.stop().await.unwrap();

    let ids: Vec<i32> = pg
        .query(
            "SELECT id FROM relay_url WHERE state = 'active' ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let checked: Vec<(i32, u32, String, String)> = census_rows(&db)
        .await
        .into_iter()
        .map(|r| (i32::try_from(r.0).unwrap(), r.1, r.2, r.3))
        .collect();
    let ok = |id: i32, kind: &str| (id, 1, kind.to_owned(), "ok".to_owned());
    // The relays have no NIP-11 document.
    let none = |id: i32| (id, 1, "nip11".to_owned(), "fail".to_owned());
    assert_eq!(
        checked,
        [
            ok(ids[0], "open"),
            ok(ids[0], "read"),
            none(ids[0]),
            ok(ids[1], "open"),
            ok(ids[1], "read"),
            none(ids[1])
        ]
    );
    // The next round can check the two again, at their points.
    assert_eq!(upgrades()[2..], [0, 0]);
}

// Property: a run whose list cannot be entered ends with `Err(Store)` before its first round: PostgreSQL refuses the
// row of the second URL, so no round opens, no relay is dialed, also not the first URL, and no `rounds` row is stored;
// the next run, once PostgreSQL takes the row, enters both and opens its round. Source of truth:
// docs/spec/census.md#scope (the census applies the list at its start), a CHECK constraint of the test on `relay`; the
// rows read with SQL and the upgrades that the replay relays counted.
#[tokio::test]
async fn a_list_that_is_refused_ends_the_run() {
    let db = TempDb::new().await;
    let relays = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let all = ["taken", "refused"];
    let urls: Vec<RelayUrl> = all
        .iter()
        .enumerate()
        .map(|(i, name)| canonical(&format!("ws://{name}.test:{}", relays.addr(i).port())).unwrap())
        .collect();
    let pg = db.postgres();
    pg.batch_execute(
        "ALTER TABLE relay_url ADD CONSTRAINT of_the_test CHECK (url NOT LIKE 'ws://refused.%')",
    )
    .await
    .unwrap();
    let clock = Manual::new(T0);
    let begin = || {
        Run::listed(
            &db,
            &clock,
            CensusMetrics::default(),
            names(&all),
            urls.clone(),
        )
    };
    match begin().await.ended().await {
        Err(Error::Store(e)) => assert!(e.to_string().contains("relay"), "{e}"),
        other => panic!("the run went on with a list that is not entered: {other:?}"),
    }
    assert_eq!(*clock.deadline().borrow(), None, "a round opened");
    let upgrades = || {
        (0..2)
            .map(|i| relays.counters(i).upgrades.len())
            .sum::<usize>()
    };
    assert_eq!(upgrades(), 0);
    assert!(rounds(&db).await.is_empty());

    key_free(&db).await;
    pg.batch_execute("ALTER TABLE relay_url DROP CONSTRAINT of_the_test")
        .await
        .unwrap();
    let run = begin().await;
    open_until(&clock, T0 + SLICE_MS).await;
    assert_eq!(relays_of(&db).await.len(), 2);
    assert_eq!(upgrades(), 2);
    run.stop().await.unwrap();
}

// Property: a run that enters a URL while the start of collect enters it waits for that writer, and takes its row: one
// URL has one row. No round opens before that row is committed, and a stop or a lost census lock ends the wait. Source
// of truth: docs/spec/data.md#postgresql ("URL lock": the entry of a listed URL holds it to the end of its
// transaction); the test is that writer, with the lock and an uncommitted row whose source is `seed`; `pg_locks`, and
// `relay` read with SQL.
#[tokio::test]
async fn a_list_waits_for_another_writer() {
    let db = TempDb::new().await;
    let relays = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let url = canonical(&format!("ws://both.test:{}", relays.addr(0).port())).unwrap();
    let pg = db.postgres();
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
        &[&URL_LOCK, &url.as_str()],
    )
    .await
    .unwrap();
    relay(&db, url.as_str(), "active", "unknown").await;

    let clock = Manual::new(T0);
    let begin = || {
        Run::listed(
            &db,
            &clock,
            CensusMetrics::default(),
            names(&["both"]),
            vec![url.clone()],
        )
    };
    let mut seen = Vec::new();
    let stopped = begin().await;
    waits_for_a_url(&db, &mut seen).await;
    stopped.stop().await.unwrap();
    key_free(&db).await;
    let lost = begin().await;
    waits_for_a_url(&db, &mut seen).await;
    end_lock_session(&db).await;
    assert!(matches!(lost.ended().await, Err(Error::LockLost)));
    let run = begin().await;
    waits_for_a_url(&db, &mut seen).await;
    assert_eq!(*clock.deadline().borrow(), None, "a round opened");
    assert_eq!(relays.counters(0).upgrades.len(), 0);

    pg.batch_execute("COMMIT").await.unwrap();
    open_until(&clock, T0 + SLICE_MS).await;
    let word = str::to_owned;
    assert_eq!(
        relays_of(&db).await,
        [(
            word(url.as_str()),
            word("active"),
            word("unknown"),
            word("seed")
        )]
    );
    assert_eq!(relays.counters(0).upgrades.len(), 1);
    run.stop().await.unwrap();
}

// Property: a run reads the list of `[collect] relays` at its start and keeps it to its end, and the list holds URLs:
// each round reads the registry again. A run that lists `a` checks only `a` over 35 min of rounds, also after `b`
// enters the registry `active` in its first round (as `relay add` or a validation would) and is due in a later one.
// The next run lists `b` and `c`, `blocked` at its start and `active` from its first round on. Its rounds check `b`
// and `c`, each due in them, and no more `a`. Source of truth: docs/spec/census.md#scope (only the listed relays; a
// `blocked` relay is never contacted), #cadence (every 30 min), #pace rule 1 (each relay has one check point in any
// 30 min); the rows read with SQL and the upgrades that the replay relays counted.
#[tokio::test]
async fn a_list_holds_for_its_run() {
    let db = TempDb::new().await;
    let relays = Server::spawn(replay(3, Vec::new())).await.unwrap();
    let all = ["a", "b", "c"];
    let urls: Vec<String> = (0..3)
        .map(|i| format!("ws://{}.test:{}", all[i], relays.addr(i).port()))
        .collect();
    let url = |i: usize| canonical(&urls[i]).unwrap();
    let upgrades = || -> Vec<usize> { (0..3).map(|i| relays.counters(i).upgrades.len()).collect() };
    let a = relay(&db, &urls[0], "active", "up").await;
    let clock = Manual::new(T0);

    let chain = Chain::start(&db).await;
    let begin = |listed| {
        Loop::begin(
            &db,
            &clock,
            &chain.rows,
            &chain.acked,
            names(&all),
            Some(listed),
        )
    };
    let run = begin(vec![url(0)]).await;
    let b = relay(&db, &urls[1], "active", "up").await;
    for k in 1..=7 {
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
    }
    run.stop().await;
    key_free(&db).await;
    let first = upgrades();
    assert_eq!(first[1..], [0, 0]);

    let c = relay(&db, &urls[2], "excluded", "unknown").await;
    // Round 8 opens with its checks ended: they did not reach `c`.
    let run = begin(vec![url(1), url(2)]).await;
    assert_eq!(upgrades()[2], 0);
    db.postgres()
        .execute(
            "UPDATE relay_url SET state = 'active' WHERE id = $1",
            &[&i32::try_from(c.0).unwrap()],
        )
        .await
        .unwrap();
    for k in 8..=14 {
        close_at(&clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS).await;
    }
    run.stop().await;
    chain.end().await;

    // The relays with stored rows in the rounds of each run: 1 to 7, then 8 to 14.
    let rows = census_rows(&db).await;
    let checked = |rounds: std::ops::RangeInclusive<u32>| {
        let mut ids: Vec<u32> = rows
            .iter()
            .filter(|r| rounds.contains(&r.1) && r.2 == "open")
            .map(|r| r.0)
            .collect();
        ids.dedup();
        ids
    };
    assert_eq!(checked(1..=7), [a.0], "{rows:?}");
    assert_eq!(checked(8..=14), [b.0, c.0], "{rows:?}");
    let last = upgrades();
    assert_eq!(last[0], first[0], "{last:?}");
    assert!(last[1] >= 1 && last[2] >= 1, "{last:?}");
}

/// Of round `round`: its `subjects`, the distinct relays of its census `open` rows, those of the rows that ran (not
/// `skip`), and the distinct hosts of its `open` rows, as SQL reads them from `rounds` and `checks`.
async fn subjects(db: &TempDb, round: u32) -> (u32, u64, u64, u64) {
    let ch = db.clickhouse();
    let stored: u32 = ch
        .query("SELECT subjects FROM rounds WHERE round = ?")
        .bind(round)
        .fetch_one()
        .await
        .unwrap();
    let (open, ran, hosts): (u64, u64, u64) = ch
        .query(
            "SELECT uniqExact(relay_url_id), uniqExactIf(relay_url_id, status != 'skip'), uniqExact(host) FROM checks \
             WHERE written_by < 128 AND type = 'open' AND round = ?",
        )
        .bind(round)
        .fetch_one()
        .await
        .unwrap();
    (stored, open, ran, hosts)
}

// Property: a round that checks 5 relays on 2 hosts stores `subjects` 5, the number of distinct relays of its `open`
// rows: three relays on one host, checked one after the other, and two on another, one of which refuses the TCP
// connection, whose `open` row `fail` is still a check that ran. Source of truth: docs/spec/data.md#census-tables
// (`subjects`: the relays whose `open` check the round ran), docs/spec/census.md#check-result (`fail`: the check
// ran); the rows read with SQL.
#[tokio::test]
async fn round_subjects() {
    let db = TempDb::new().await;
    // Relays 0 to 2 on one listener of host `a`; 3 and 4 on listeners of their own on host `b`, 4 with its port closed.
    let paths = vec![
        (At::Exact("/1".into()), 0),
        (At::Exact("/2".into()), 1),
        (At::Exact("/3".into()), 2),
    ];
    let relays = Server::spawn_with_paths(replay(5, Vec::new()), vec![paths])
        .await
        .unwrap();
    relays.kill(4).await;
    let a = relays.addr(0).port();
    for url in [
        format!("ws://a.test:{a}/1"),
        format!("ws://a.test:{a}/2"),
        format!("ws://a.test:{a}/3"),
        format!("ws://b.test:{}", relays.addr(3).port()),
        format!("ws://b.test:{}", relays.addr(4).port()),
    ] {
        // `active` `unknown`: each is due at once, in the first round.
        relay(&db, &url, "active", "unknown").await;
    }
    let clock = Manual::new(T0);
    let run = Run::start_with(&db, &clock, CensusMetrics::default(), names(&["a", "b"])).await;
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    run.stop().await.unwrap();

    assert_eq!(subjects(&db, 1).await, (5, 5, 5, 2));
    let statuses: Vec<String> = census_rows(&db)
        .await
        .into_iter()
        .filter(|r| r.2 == "open")
        .map(|r| r.3)
        .collect();
    assert_eq!(statuses, ["ok", "ok", "ok", "ok", "fail"]);
}

// Property: the subjects of a round are its relays whose `open` check ran, each once, whatever the round is judged:
// a round stored `unknown` with `canary` `fail` keeps the relays of its `open` rows that ran, the `fail` row that the
// canary stores `unknown` `monitor` too; a relay whose check is made again inside the round counts once; a relay of a
// paused host, whose rows are `skip` `monitor`, is no subject, nor a row that the epoch refuses (a relay with no
// registry row: it is not stored). The test writes the round as the loop does after a failed probe
// (docs/spec/census.md#canary: its census `fail` rows `unknown` `monitor`, the round `unknown`), through `Epochs` and
// the census writer. Source of truth: docs/spec/data.md#census-tables (`subjects`),
// docs/spec/census.md#check-result (`skip`: the check did not run; `unknown`: the round failed the canary), #canary;
// the rows read with SQL.
#[tokio::test]
async fn round_subjects_unknown() {
    let db = TempDb::new().await;
    // 0 answers, 1 has its port closed, 2 is on a host that collect paused.
    let relays = Server::spawn(replay(3, Vec::new())).await.unwrap();
    relays.kill(1).await;
    let mut ids = Vec::new();
    for i in 0..3 {
        let url = format!("ws://r{i}.test:{}", relays.addr(i).port());
        ids.push(relay(&db, &url, "active", "unknown").await);
    }
    let at = |ms: i64| std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap());
    Coordination::connect(&db.postgres_url())
        .await
        .unwrap()
        .pause_host(ids[2], at(T0), at(T0 + 2 * MIN), 120)
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let store = db.store_as("census").await;
    let held = cycle::start(&store, &clock, STILL).await.unwrap();
    let net = dialer(&db, &clock, names(&["r0", "r1", "r2"])).await;
    let mut rows = Checks::new(&net, STILL, None)
        .round(&store, &clock, T0, T0 + SLICE_MS)
        .await
        .unwrap()
        .rows;
    for row in rows.iter_mut().filter(|r| r.status == CheckStatus::Fail) {
        row.status = CheckStatus::Unknown;
        row.reason = Some(CheckReason::Monitor);
    }
    let again: Vec<CheckRow> = rows
        .iter()
        .filter(|r| r.relay == ids[0].0)
        .map(|r| CheckRow {
            at_ms: r.at_ms + 1_000,
            ..r.clone()
        })
        .collect();
    rows.extend(again);
    // A relay whose registry row is gone by the time of the epoch: the epoch refuses its row, which is no subject.
    let open = rows
        .iter()
        .find(|r| r.relay == ids[0].0 && r.kind == CheckKind::Open)
        .unwrap();
    let gone = CheckRow {
        relay: 999_999,
        ..open.clone()
    };
    rows.push(gone);
    let (epochs, mut sent) = mpsc::channel(1);
    let mut epochs = Epochs::new(epochs, watch::channel(None).1, held.first());
    let mut round = epochs.open().await.unwrap();
    round.checks(held.lock(), rows).await.unwrap();
    let row = RoundRow {
        started_ms: T0,
        finished_ms: T0 + SLICE_MS,
        canary_ok: false,
        unknown: true,
        subjects: round.subjects(),
        families: None,
        vantage: String::new(),
        vantage_asn: None,
        clock_offset_s: None,
    };
    round.send(row, |_| Health::Unknown).await.unwrap();
    db.census_writer()
        .await
        .commit_census(&mut sent.try_recv().unwrap())
        .await
        .unwrap();

    assert_eq!(subjects(&db, 1).await, (2, 3, 2, 3));
    let open: Vec<(u32, String)> = census_rows(&db)
        .await
        .into_iter()
        .filter(|r| r.2 == "open")
        .map(|r| (r.0, r.3))
        .collect();
    let row = |id: RelayId, status: &str| (id.0, status.to_owned());
    assert_eq!(
        open,
        [
            row(ids[0], "ok"),
            row(ids[0], "ok"),
            row(ids[1], "unknown"),
            row(ids[2], "skip")
        ]
    );
    let stored = &rounds(&db).await[0];
    assert_eq!((stored.4.as_str(), stored.5.as_str()), ("fail", "unknown"));
}

// Property: a round with no relay in scope stores `subjects` 0, and so does a round whose slice holds only rows of
// collect (a `live` row and an `open` row of its own connection) for a relay in scope that is not due; each run ends
// with no error. Source of truth: docs/spec/data.md#census-tables (`subjects`: relays whose `open` check the round
// ran; `method` from 128 is collect), docs/spec/census.md#cadence (a `dormant` relay at its `recheck_at`); the rows
// written and read with SQL.
#[tokio::test]
async fn round_subjects_empty() {
    let db = TempDb::new().await;
    let clock = Manual::new(T0);
    let run = Run::start(&db, &clock).await;
    close_at(&clock, T0 + SLICE_MS, T0 + 2 * SLICE_MS).await;
    run.stop().await.unwrap();
    assert_eq!(subjects(&db, 1).await, (0, 0, 0, 0));

    // A relay in the list of the next run, `dormant` with its re-check in a week, and the rows of collect in the slice
    // of that run's first round, as collect writes them: `round` 0, `method` 128.
    let id = relay(&db, "ws://quiet.test:7777", "dormant", "down").await;
    let recheck = std::time::UNIX_EPOCH
        + Duration::from_millis(u64::try_from(T0 + 7 * 24 * 60 * MIN).unwrap());
    db.postgres()
        .execute("UPDATE relay_url SET recheck_at = $1", &[&recheck])
        .await
        .unwrap();
    let host: u32 = db
        .postgres()
        .query_one(
            "SELECT host FROM relay_url WHERE id = $1",
            &[&i32::try_from(id.0).unwrap()],
        )
        .await
        .unwrap()
        .get::<_, i32>(0)
        .unsigned_abs();
    for kind in ["live", "open"] {
        db.clickhouse()
            .query(
                "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status) \
                 SELECT ?, ?, ?, fromUnixTimestamp64Milli(?), 0, 1, 128, 'ok'",
            )
            .bind(kind)
            .bind(host)
            .bind(id.0)
            .bind(T0 + 2 * SLICE_MS + MIN)
            .execute()
            .await
            .unwrap();
    }
    clock.set(T0 + 2 * SLICE_MS);
    let run = Run::start(&db, &clock).await;
    close_at(&clock, T0 + 3 * SLICE_MS, T0 + 4 * SLICE_MS).await;
    run.stop().await.unwrap();
    assert_eq!(subjects(&db, 2).await, (0, 0, 0, 0));
    let collect: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM checks WHERE written_by >= 128 \
             AND at >= fromUnixTimestamp64Milli(?) AND at < fromUnixTimestamp64Milli(?)",
        )
        .bind(T0 + 2 * SLICE_MS)
        .bind(T0 + 3 * SLICE_MS)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(collect, 2);
}
