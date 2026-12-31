#![allow(clippy::unwrap_used, clippy::panic)]

//! The heartbeat in this process on the engines of compose.yaml: the ticks are the times that a test sends, and the row
//! is read with SQL.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use bigbrotr_census::canary::Canary;
use bigbrotr_census::cycle::{self, EVIDENCE_WAIT_MS, SLICE_MS};
use bigbrotr_census::discover::Options;
use bigbrotr_census::installation::Installation;
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_net::addr::TokioClock;
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::testkit::{Manual, TempDb};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::*;
use proxy::Proxy;

#[path = "../../tests/common/proxy.rs"]
mod proxy;

/// 2026-12-09 22:15:00 UTC, a slice boundary.
const T0: i64 = 1_796_854_500_000;
/// An installation whose canary probe starts at the boundary, with no delay.
const STILL: Installation = Installation::new(22886);
/// A wait on an event that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(180);
/// A wait for a write that ends only with the write.
const LONG: Duration = Duration::from_secs(86_400);

/// The time of tick `n`, 10 s apart.
fn at(n: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(T0.unsigned_abs() + n * 10_000)
}

/// The tick whose time PostgreSQL gives as `ms`.
fn tick_of(ms: i64) -> i64 {
    (ms - T0) / 10_000
}

/// A heartbeat of a run that started at `at(0)`, whose ticks the test sends. The channel holds one tick: once a tick is
/// taken, the write of the one before has ended.
struct Beat {
    ticks: mpsc::Sender<SystemTime>,
    clean: oneshot::Sender<()>,
    engines: LastLook,
    task: JoinHandle<()>,
}

/// The hash of what the census of these tests runs.
const LOADED_HASH: &str = "5e1d07c2";

impl Beat {
    async fn start(
        db: &TempDb,
        url: &str,
        fields: watch::Receiver<Map<String, Value>>,
        wait: Duration,
    ) -> Beat {
        Beat::asking(db.store_as("census").await, url, fields, wait).await
    }

    /// `start` with the store whose ClickHouse is asked.
    async fn asking(
        asked: Store,
        url: &str,
        fields: watch::Receiver<Map<String, Value>>,
        wait: Duration,
    ) -> Beat {
        let fields = move || fields.borrow().clone();
        let of_run = (Role::Census, at(0), LOADED_HASH.into());
        let heartbeat = Heartbeat::connect(url, Arc::new(asked), of_run, fields, wait);
        let heartbeat = heartbeat.await.unwrap();
        let (ticks, ticked) = mpsc::channel(1);
        let (clean, stop) = oneshot::channel();
        let engines = LastLook::default();
        Beat {
            ticks,
            clean,
            engines: engines.clone(),
            task: tokio::spawn(heartbeat.run(ticked, engines, stop)),
        }
    }

    /// Sends tick `n` and returns once it is taken.
    async fn tick(&self, n: u64) {
        let taken = tokio::time::timeout(DEADLINE, async {
            self.ticks.send(at(n)).await.unwrap();
            drop(self.ticks.reserve().await.unwrap());
        });
        assert!(taken.await.is_ok(), "tick {n} is not taken in {DEADLINE:?}");
    }
}

/// The row of the census: its state and the tick that wrote it.
async fn row(db: &TempDb) -> Option<(String, i64)> {
    let sql = "SELECT state, (extract(epoch FROM at) * 1000)::bigint FROM role_status WHERE role = 'census'";
    let row = db.postgres().query_opt(sql, &[]).await.unwrap()?;
    Some((row.get(0), tick_of(row.get(1))))
}

fn running(n: i64) -> Option<(String, i64)> {
    Some(("running".to_owned(), n))
}

/// The writes of the row that wait for a lock of the table.
async fn waiting(db: &TempDb) -> i64 {
    let sql = "SELECT count(*) FROM pg_locks WHERE relation = 'role_status'::regclass AND NOT granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

/// The writes of the row that PostgreSQL has not ended, also those that this process gave up.
async fn in_flight(db: &TempDb) -> i64 {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND state = 'active' \
               AND query LIKE 'INSERT INTO role_status%'";
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let first = Instant::now();
    while !done().await {
        assert!(
            first.elapsed() < DEADLINE,
            "not reached in {DEADLINE:?}: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Keeps each write of the row that PostgreSQL commits, in the order of the writes, in the table `writes`.
const SEE: &str = "CREATE TABLE writes (n bigserial, state text, since timestamptz, fields jsonb); \
    CREATE FUNCTION see() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN \
      INSERT INTO writes (state, since, fields) VALUES (NEW.state, NEW.since, NEW.fields); RETURN NEW; END$$; \
    CREATE TRIGGER see AFTER INSERT OR UPDATE ON role_status FOR EACH ROW EXECUTE FUNCTION see()";

struct NoName;

impl Resolve for NoName {
    async fn lookup(&self, _: &str) -> Result<Vec<IpAddr>, Dns> {
        Err(Dns::NoName)
    }
}

// Property: a tick that PostgreSQL refuses and ticks that hang on a lock of the table end no round and no run: a round
// closes and is stored in each case, the row keeps the last tick written, and a later tick writes it. A tick that was
// given up does not go on waiting in PostgreSQL, so a long lock collects no connections. The login of the
// heartbeat may read, insert and update `role_status` and nothing else, which is enough; the refusal is its UPDATE
// revoked. A heartbeat whose `stop` is dropped, as at a run that failed, leaves the row `running`. Source of truth:
// docs/spec/data.md#postgresql (`role_status`: `stopped` at a clean stop only); `GRANT` and `LOCK TABLE` of the
// PostgreSQL manual; the `rounds` rows and the row, read here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tick_refused_or_hung_ends_no_round() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    let user = format!("{}_hb", db.name());
    let url = db.postgres_url();
    let (scheme, rest) = url.split_once("://").unwrap();
    let restricted = format!("{scheme}://{user}:hb@{}", rest.split_once('@').unwrap().1);
    pg.batch_execute(&format!(
        "CREATE ROLE {user} LOGIN PASSWORD 'hb'; GRANT SELECT, INSERT, UPDATE ON role_status TO {user}"
    ))
    .await
    .unwrap();

    let store = db.store_as("census").await;
    let clock = Manual::new(T0);
    let held = cycle::start(&store, &clock, STILL).await.unwrap();
    let fields = held.fields();
    let net = crate::census::net(
        Guard::default(),
        NoName,
        Arc::new(TokioClock::default()),
        &NetMetrics::default(),
        Coordination::connect(&url).await.unwrap(),
        Duration::from_millis(200),
    );
    let (stop, stopped) = oneshot::channel::<()>();
    let of_run = clock.clone();
    let run = tokio::spawn(async move {
        cycle::run(
            &store,
            held,
            &net,
            Some(&[]),
            bigbrotr_census::places::Places::default(),
            Options::default(),
            // It has no relay to ask: the rounds are `unknown`, and stored as any other.
            Canary::new(&[], &[], Box::new(|| Ok(NoName))),
            &of_run,
            &CensusMetrics::default(),
            bigbrotr_store::governor::Every::new(),
            async {
                let _ = stopped.await;
            },
        )
        .await
    });
    let close_round = async |n: i64| {
        let end = T0 + n * SLICE_MS;
        until("the round is open", async || {
            *clock.deadline().borrow() == Some(end)
        })
        .await;
        clock.set(end + EVIDENCE_WAIT_MS);
        until("the round is stored", async || {
            let sql = "SELECT count() FROM rounds";
            let rounds: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
            i64::try_from(rounds).unwrap() == n
        })
        .await;
    };

    let refused = Beat::start(&db, &restricted, fields.clone(), LONG).await;
    refused.tick(0).await;
    until("tick 0 is written", async || row(&db).await == running(0)).await;
    until("ready", async || refused.engines.answer() == Ok(())).await;
    pg.batch_execute(&format!("REVOKE UPDATE ON role_status FROM {user}"))
        .await
        .unwrap();
    refused.tick(1).await;
    refused.tick(2).await;
    // Of tick 1: its write has ended.
    let refused_look = refused.engines.answer();
    close_round(1).await;
    assert_eq!(row(&db).await, running(0));
    pg.batch_execute(&format!("GRANT UPDATE ON role_status TO {user}"))
        .await
        .unwrap();
    refused.tick(3).await;
    until("tick 3 is written", async || row(&db).await == running(3)).await;
    drop(refused.clean);
    refused.task.await.unwrap();
    assert_eq!(row(&db).await, running(3));

    assert!(refused_look.is_err());
    let hung = Beat::start(&db, &restricted, fields, Duration::from_secs(1)).await;
    pg.batch_execute("BEGIN; LOCK TABLE role_status IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    hung.tick(4).await;
    hung.tick(5).await;
    until("no write waits", async || waiting(&db).await == 0).await;
    close_round(2).await;
    assert_eq!(row(&db).await, running(3));
    pg.batch_execute("COMMIT").await.unwrap();
    // On a busy host a tick can be given up with no lock too: a tick sent now is written in the end.
    let mut n = 5;
    until("a tick after the hang is written", async || {
        n += 1;
        hung.tick(n).await;
        row(&db).await.is_some_and(|r| r.1 > 5)
    })
    .await;
    assert!(!run.is_finished());
    drop(hung.clean);
    hung.task.await.unwrap();

    stop.send(()).unwrap();
    run.await.unwrap().unwrap();
    pg.batch_execute(&format!("DROP OWNED BY {user}; DROP ROLE {user}"))
        .await
        .unwrap();
}

// Property: a tick is ready when both engines answered it: with a ClickHouse that is gone it names ClickHouse, and the row
// is written as before; with it back it is ready again. Source of truth: docs/spec/deploy.md#ready; a proxy that this test
// turns off; the row, read here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_tick_looks_at_both_engines() {
    let db = TempDb::new().await;
    let proxy = Proxy::to(db.clickhouse_addr().to_owned()).await;
    let asked = db.store_through("census", proxy.addr).await;
    let (_fields, fields) = watch::channel(Map::new());
    let beat = Beat::asking(asked, &db.postgres_url(), fields, LONG).await;
    beat.tick(1).await;
    until("ready", async || beat.engines.answer() == Ok(())).await;
    proxy.set(false);
    beat.tick(2).await;
    until("not ready", async || beat.engines.answer().is_err()).await;
    let why = beat.engines.answer().unwrap_err();
    assert!(why.starts_with("ClickHouse does not answer: "), "{why}");
    assert_eq!(row(&db).await, running(2));
    proxy.set(true);
    beat.tick(3).await;
    until("ready again", async || beat.engines.answer() == Ok(())).await;
}

// Property: `stopped` is the last write of a run, also when the stop comes while the write of a tick waits in
// PostgreSQL and the next tick is due: the write in flight ends first, the due tick is never written, and the row
// keeps the start of the run and the fields read last. Source of truth: docs/spec/data.md#postgresql (`role_status`:
// `stopped` at a clean stop); every write of the row in its order, kept by a trigger of this test, and `pg_locks` for
// the write that waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_is_the_last_write() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute(SEE).await.unwrap();
    let (read, fields) = watch::channel(Map::new());
    let beat = Beat::start(&db, &db.postgres_url(), fields, LONG).await;
    beat.tick(1).await;
    until("tick 1 is written", async || row(&db).await == running(1)).await;

    read.send_replace(Map::from_iter([("last_check_ms".to_owned(), 7.into())]));
    pg.batch_execute("BEGIN; LOCK TABLE role_status IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    beat.tick(2).await;
    until("the write of tick 2 waits", async || {
        waiting(&db).await == 1
    })
    .await;
    beat.ticks.try_send(at(3)).unwrap();
    beat.clean.send(()).unwrap();
    assert_eq!(waiting(&db).await, 1);
    assert!(!beat.task.is_finished());
    pg.batch_execute("COMMIT").await.unwrap();
    beat.task.await.unwrap();

    let seen: Vec<(String, i64, String)> = pg
        .query(
            "SELECT state, (extract(epoch FROM since) * 1000)::bigint, fields::text FROM writes ORDER BY n",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), tick_of(r.get(1)), r.get(2)))
        .collect();
    let write = |state: &str, fields: &str| (state.to_owned(), 0, fields.to_owned());
    assert_eq!(
        seen,
        [
            write("running", "{\"config_loaded\": \"5e1d07c2\"}"),
            write(
                "running",
                "{\"config_loaded\": \"5e1d07c2\", \"last_check_ms\": 7}",
            ),
            write(
                "stopped",
                "{\"config_loaded\": \"5e1d07c2\", \"last_check_ms\": 7}",
            ),
        ]
    );
    assert_eq!(row(&db).await.unwrap().0, "stopped");
}

// Property: `stopped` is the last write of a run also when PostgreSQL stalls for longer than each wait of the
// heartbeat: the commit of a tick hangs, and the heartbeat gives that tick and `stopped` up. PostgreSQL ends the tick
// between them, so only these two are in flight, and `stopped` waits for the tick: after the stall the row says
// `stopped`. Source of truth: docs/spec/data.md#postgresql (`role_status`: `stopped` at a clean stop); the stall
// is a deferred trigger, which PostgreSQL runs at the commit, on an advisory lock that this test holds;
// `pg_stat_activity` for the writes in flight, and the writes in their order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_is_last_after_a_stall() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute(SEE).await.unwrap();
    pg.batch_execute(
        "CREATE FUNCTION stall() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN \
           PERFORM pg_advisory_xact_lock_shared(42); RETURN NULL; END$$; \
         CREATE CONSTRAINT TRIGGER stall AFTER INSERT OR UPDATE ON role_status \
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION stall(); \
         SELECT pg_advisory_lock(42)",
    )
    .await
    .unwrap();
    let (_read, fields) = watch::channel(Map::new());
    // The stall ends when the test says, so the order does not depend on how long a wait is: a short one.
    let beat = Beat::start(&db, &db.postgres_url(), fields, Duration::from_secs(1)).await;
    // On a busy host a tick can be given up before its commit: the ticks go on until one waits there.
    let mut n = 0;
    until("a commit stalls", async || {
        n += 1;
        beat.tick(n).await;
        let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        pg.query_one(sql, &[]).await.unwrap().get::<_, i64>(0) == 1
    })
    .await;
    beat.tick(n + 1).await;
    beat.clean.send(()).unwrap();
    beat.task.await.unwrap();
    until("the stalled tick and `stopped` are in flight", async || {
        in_flight(&db).await == 2
    })
    .await;
    assert_eq!(row(&db).await, None);

    pg.batch_execute("SELECT pg_advisory_unlock(42)")
        .await
        .unwrap();
    until("no write is in flight", async || in_flight(&db).await == 0).await;
    let seen: Vec<String> = pg
        .query("SELECT state FROM writes ORDER BY n", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(seen, ["running", "stopped"]);
    assert_eq!(row(&db).await.unwrap().0, "stopped");
}

// Property: the connection of the ticks is the one of the URL with a `statement_timeout`, for a URL with parameters and
// one without, and for a password with a `?`. Source of truth: the PostgreSQL manual, "Connection URIs" (parameters
// after the first `?`, joined by `&`) and "options" (`-c name=value`, percent-encoded in a URI).
#[test]
fn ticks_have_a_server_limit() {
    for (url, limited_url) in [
        (
            "postgres://u@h:5432/db",
            "postgres://u@h:5432/db?options=-c%20statement_timeout%3D4000",
        ),
        (
            "postgres://u:p?w@h/db",
            "postgres://u:p?w@h/db?options=-c%20statement_timeout%3D4000",
        ),
        (
            "postgres://u@h/db?connect_timeout=5",
            "postgres://u@h/db?connect_timeout=5&options=-c%20statement_timeout%3D4000",
        ),
    ] {
        assert_eq!(limited(url, Duration::from_secs(4)), limited_url);
    }
}
