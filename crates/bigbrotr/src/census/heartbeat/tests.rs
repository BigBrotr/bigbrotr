#![allow(clippy::unwrap_used, clippy::panic)]

//! The heartbeat in this process on the engines of compose.yaml: the ticks are the times that a test sends, and the row
//! is read with SQL.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_net::addr::TokioClock;
use bigbrotr_net::dial::{Dns, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::testkit::{Manual, TempDb};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::*;

/// 2026-12-09 22:15:00 UTC, a slice boundary.
const T0: i64 = 1_796_854_500_000;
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
    task: JoinHandle<()>,
}

impl Beat {
    async fn start(url: &str, fields: watch::Receiver<Map<String, Value>>, wait: Duration) -> Beat {
        let heartbeat = Heartbeat {
            coordination: Coordination::connect(url).await.unwrap(),
            since: at(0),
            fields,
            wait,
        };
        let (ticks, ticked) = mpsc::channel(1);
        let (clean, stop) = oneshot::channel();
        Beat {
            ticks,
            clean,
            task: tokio::spawn(heartbeat.run(ticked, stop)),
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

struct NoName;

impl Resolve for NoName {
    async fn lookup(&self, _: &str) -> Result<Vec<IpAddr>, Dns> {
        Err(Dns::NoName)
    }
}

// Property: a tick that PostgreSQL refuses and ticks that hang on a lock of the table end no round and no run: a round
// closes and is stored in each case, the row keeps the last tick written, and a later tick writes it. The login of the
// heartbeat may read, insert and update `role_status` and nothing else, which is enough; the refusal is its UPDATE
// revoked. A heartbeat whose `stop` is dropped, as at a run that failed, leaves the row `running`. Source of truth:
// issue #2242 (the third box), docs/spec/data.md#postgresql (`role_status`: `stopped` at a clean stop only); `GRANT`
// and `LOCK TABLE` of the PostgreSQL manual; the `rounds` rows and the row, read here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tick_refused_or_hung_ends_no_round() {
    let db = TempDb::new().await;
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
    let held = cycle::start(&store, &clock).await.unwrap();
    let fields = held.fields();
    let net = crate::census::net(
        Vec::new(),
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
        clock.set(end);
        until("the round is stored", async || {
            let sql = "SELECT count() FROM rounds";
            let rounds: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
            i64::try_from(rounds).unwrap() == n
        })
        .await;
    };

    let refused = Beat::start(&restricted, fields.clone(), LONG).await;
    refused.tick(0).await;
    until("tick 0 is written", async || row(&db).await == running(0)).await;
    pg.batch_execute(&format!("REVOKE UPDATE ON role_status FROM {user}"))
        .await
        .unwrap();
    refused.tick(1).await;
    refused.tick(2).await;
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

    let hung = Beat::start(&restricted, fields, Duration::from_millis(200)).await;
    pg.batch_execute("BEGIN; LOCK TABLE role_status IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    hung.tick(4).await;
    hung.tick(5).await;
    until("two writes wait", async || waiting(&db).await == 2).await;
    close_round(2).await;
    assert_eq!(row(&db).await, running(3));
    pg.batch_execute("COMMIT").await.unwrap();
    // The writes given up can still land, and on a busy host so can a later one: a tick sent now is written in the end.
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

// Property: `stopped` is the last write of a run, also when the stop comes while the write of a tick waits in
// PostgreSQL and the next tick is due: the write in flight ends first, the due tick is never written, and the row
// keeps the start of the run and the fields read last. Source of truth: docs/spec/data.md#postgresql (`role_status`:
// `stopped` at a clean stop); every write of the row in its order, kept by a trigger of this test, and `pg_locks` for
// the write that waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_is_the_last_write() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute(
        "CREATE TABLE seen (n bigserial, state text, at timestamptz, since timestamptz, fields jsonb); \
         CREATE FUNCTION see() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN \
           INSERT INTO seen (state, at, since, fields) VALUES (NEW.state, NEW.at, NEW.since, NEW.fields); \
           RETURN NEW; END$$; \
         CREATE TRIGGER see AFTER INSERT OR UPDATE ON role_status FOR EACH ROW EXECUTE FUNCTION see()",
    )
    .await
    .unwrap();
    let (read, fields) = watch::channel(Map::new());
    let beat = Beat::start(&db.postgres_url(), fields, LONG).await;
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
            "SELECT state, (extract(epoch FROM since) * 1000)::bigint, fields::text FROM seen ORDER BY n",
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
            write("running", "{}"),
            write("running", "{\"last_check_ms\": 7}"),
            write("stopped", "{\"last_check_ms\": 7}"),
        ]
    );
    assert_eq!(row(&db).await.unwrap().0, "stopped");
}
