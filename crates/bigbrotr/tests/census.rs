//! `bigbrotr census`, `census status` and `health census` as processes on the engines of compose.yaml
//! (docs/spec/census.md#life-cycle, docs/spec/census.md#reading, docs/spec/deploy.md#monitoring). The role reads
//! ClickHouse as its user `census`, with only its own password; the registry is seeded and counted with the SQL of this
//! file, and the census lock is read in `pg_locks`, never with product code. A round that the role would close at the
//! next 5-minute boundary of the wall clock is closed by `cycle::run` in the test process, on a clock that the test
//! moves: the same loop, so no test waits for the wall clock.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::net::SocketAddr;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use common::role::{Collect as Role, DEADLINE, clickhouse_admin_url, clickhouse_url, postgres_url};

/// "bbcensus", the census key as docs/spec/data.md#postgresql writes it.
const KEY: i64 = 0x626263656e737573;

/// The environment of the census service: ClickHouse as the user `census`, the metrics endpoints on a free port of
/// 127.0.0.1, which the log line "metrics endpoints listen" names.
fn env(db: &TempDb) -> Vec<(&'static str, String)> {
    vec![
        ("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0".into()),
        ("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(db, "census")),
        ("BIGBROTR_POSTGRES_URL", postgres_url(db)),
    ]
}

fn census(db: &TempDb) -> Role {
    Role::role("census", &env(db), &[], Stdio::null())
}

/// A command of the binary with the environment `env` and no other engine URL.
fn bigbrotr(args: &[&str], env: &[(&str, String)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .output()
        .unwrap()
}

/// The pid of the session of this database that holds the census key, from `pg_locks` (the PostgreSQL manual,
/// "Advisory locks": the high half of a bigint key is `classid`, the low half `objid`, with `objsubid` 1).
async fn holder(db: &TempDb) -> Option<i32> {
    db.postgres()
        .query_opt(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid",
            &[&KEY],
        )
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// Waits until `probe` holds; a wait that never ends fails at `DEADLINE`, naming `what`.
async fn until<F, Fut>(what: &str, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let first = Instant::now();
    while !probe().await {
        assert!(
            first.elapsed() < DEADLINE,
            "not reached in {DEADLINE:?}: {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Relays in every state and health, two candidates waiting and one expired: (state, health, relays) per pair, as
/// `SELECT state, health, count(*) FROM relay GROUP BY 1, 2` gives them, sorted.
async fn seed(db: &TempDb) -> Vec<(String, String, u64)> {
    db.postgres()
        .batch_execute(
            "INSERT INTO host (name, network) VALUES ('h.example.com', 'clearnet'); \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT 'wss://h.example.com/' || s || '/' || h || '/' || n, 1, (SELECT id FROM host), 'clearnet', s, h, \
               now(), now(), 'seed' \
             FROM unnest(ARRAY['active', 'dormant', 'alias', 'blocked']) WITH ORDINALITY AS st(s, i), \
                  unnest(ARRAY['up', 'flaky', 'down', 'unknown']) WITH ORDINALITY AS he(h, j), \
                  generate_series(1, (i + 2 * j)::integer % 4) AS n; \
             INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             SELECT 'wss://c' || n || '.example.com', 'clearnet', now(), 'seed', now(), \
               CASE WHEN n <= 2 THEN 'waiting' ELSE 'expired' END FROM generate_series(1, 3) AS n",
        )
        .await
        .unwrap();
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

/// The address of the endpoints of `role`, from its log line.
async fn listening(role: &Role) -> SocketAddr {
    until("the endpoints listen", || async {
        assert!(!role.ended(), "the census ended:\n{}", role.log());
        role.count("metrics endpoints listen") > 0
    })
    .await;
    let log = role.log();
    let line = log
        .lines()
        .find(|l| l.contains("metrics endpoints listen"))
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(line).unwrap();
    json["addr"].as_str().unwrap().parse().unwrap()
}

/// One GET of `path`: the status and the body.
async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: census\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

mod cycle {
    use super::*;

    // Property: one census per database. A second `bigbrotr census` on the database of a running one exits 1 with
    // exactly one line on stderr and nothing on stdout, while the first keeps running and keeps the lock; the first
    // exits 1 when the session of its lock is terminated in the middle of its round. Source of truth:
    // docs/spec/census.md#life-cycle ("exits with code 1 if the lock is taken"), issue #1741 ("one stderr line");
    // the holder pid in `pg_locks` and `pg_terminate_backend` of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn second_census_exits_1() {
        let db = TempDb::new().await;
        let first = census(&db);
        listening(&first).await;
        let pid = holder(&db).await.expect("the first census holds the lock");

        let second = bigbrotr(&["census"], &env(&db));
        let stderr = String::from_utf8(second.stderr).unwrap();
        assert_eq!(second.status.code(), Some(1), "{stderr}");
        assert_eq!(
            stderr.lines().collect::<Vec<_>>(),
            ["error: another census holds this database"]
        );
        assert!(second.stdout.is_empty());
        assert!(!first.ended(), "{}", first.log());
        assert_eq!(holder(&db).await, Some(pid));

        let ended: bool = db
            .postgres()
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap()
            .get(0);
        assert!(ended);
        until("the first census exits", || async { first.ended() }).await;
        let (status, log) = first.term().await;
        assert_eq!(status.code(), Some(1), "{log}");
        assert!(log.contains("the census lost its lock"), "{log}");
        assert_eq!(holder(&db).await, None);
    }

    // Property: a lost lock ends the role at once also while it waits for a read of the registry counts. The read
    // waits on a table lock that the test holds until the role has ended; the role exits 1 on its lock, and it did
    // not wait for the bound of the read, whose log line it never writes. Source of truth: `LOCK TABLE relay IN
    // ACCESS EXCLUSIVE MODE` (the PostgreSQL manual, "Table-level locks": it conflicts with every read of the
    // table), the read that waits in `pg_stat_activity`, `pg_terminate_backend` of the holder pid of `pg_locks`,
    // and the log of the role.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lost_lock_ends_a_read_of_the_counts() {
        let db = TempDb::new().await;
        let pg = db.postgres();
        pg.batch_execute("BEGIN; LOCK TABLE relay IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let role = census(&db);
        listening(&role).await;
        until("the read of the registry counts waits", || async {
            assert!(!role.ended(), "the census ended:\n{}", role.log());
            let waiting: i64 = pg
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND pid <> pg_backend_pid() AND wait_event_type = 'Lock' AND query LIKE '%FROM relay%'",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            waiting == 1
        })
        .await;
        let pid = holder(&db).await.expect("the census holds the lock");
        let ended: bool = pg
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap()
            .get(0);
        assert!(ended);
        until("the census exits", || async { role.ended() }).await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(1), "{log}");
        assert!(log.contains("the census lost its lock"), "{log}");
        assert!(!log.contains("the registry counts are not read"), "{log}");
        pg.batch_execute("ROLLBACK").await.unwrap();
    }
}

mod status {
    use bigbrotr_census::cycle;

    use super::*;

    // Property: `census status --json` is `bigbrotr.census.status/1` with the counts by state and health of the
    // registry, the relays without the aliases, the aliases and the candidates; `ok` is false with no census and true
    // with the start of the holding session while one holds the lock; the same counts read as the user `census`; the
    // text has the v0.3 lines of census status, one per label, in their order. Source of truth:
    // `SELECT state, health, count(*) FROM relay GROUP BY 1, 2` and `backend_start` of `pg_stat_activity`, run here;
    // the labels of the example of docs/spec/census.md#reading.
    #[tokio::test]
    async fn counts_equal_registry() {
        let db = TempDb::new().await;
        let counts = seed(&db).await;
        let admin = vec![
            ("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db)),
            ("BIGBROTR_POSTGRES_URL", postgres_url(&db)),
        ];
        let read = |env: &[(&str, String)]| {
            let out = bigbrotr(&["census", "status", "--json"], env);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
        };
        let doc = read(&admin);
        assert_eq!(doc["format"], "bigbrotr.census.status/1");
        assert_eq!(doc["ok"], false);
        assert!(doc["running_since_ms"].is_null() && doc["round"].is_null());
        let mut items: Vec<(String, String, u64)> = doc["relays"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["state"].as_str().unwrap().to_owned(),
                    r["health"].as_str().unwrap().to_owned(),
                    r["relays"].as_u64().unwrap(),
                )
            })
            .collect();
        items.sort();
        assert_eq!(items, counts);
        let sum = |alias: bool| -> u64 {
            counts
                .iter()
                .filter(|c| (c.0 == "alias") == alias)
                .map(|c| c.2)
                .sum()
        };
        let r = &doc["registry"];
        assert_eq!(
            (r["relays"].as_u64(), r["aliases"].as_u64()),
            (Some(sum(false)), Some(sum(true)))
        );
        assert_eq!(
            (r["candidates"].as_u64(), r["expired"].as_u64()),
            (Some(2), Some(1))
        );
        assert_eq!(read(&env(&db))["relays"], doc["relays"]);

        let store = db.store_as("census").await;
        let held = cycle::start(&store).await.unwrap();
        let pid = holder(&db).await.unwrap();
        let started: i64 = db
            .postgres()
            .query_one(
                "SELECT (extract(epoch FROM backend_start) * 1000)::bigint FROM pg_stat_activity WHERE pid = $1",
                &[&pid],
            )
            .await
            .unwrap()
            .get(0);
        let doc = read(&admin);
        assert_eq!(doc["ok"], true);
        let since = doc["running_since_ms"].as_i64().unwrap();
        // backend_start has microseconds; the document has whole ms.
        assert!((since - started).abs() <= 1, "{since} {started}");
        drop(held);

        let out = bigbrotr(&["census", "status"], &admin);
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        let labels: Vec<&str> = text
            .lines()
            .map(|l| l.split('\t').next().unwrap())
            .collect();
        assert_eq!(
            labels,
            [
                "census", "registry", "active", "-", "-", "dormant", "-", "blocked", "vantage",
                "checks"
            ],
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "registry\t{} relays\t2 candidates waiting\t1 expired\t{} aliases\n",
                sum(false),
                sum(true)
            )),
            "{text}"
        );
    }
}

mod health {
    use bigbrotr_census::cycle;
    use bigbrotr_census::metrics::CensusMetrics;
    use bigbrotr_store::testkit::Manual;
    use tokio::sync::oneshot;

    use super::*;

    /// `bigbrotr health census` as the census service runs it: exit code and stderr.
    fn health(db: &TempDb) -> (Option<i32>, String) {
        let out = bigbrotr(&["health", "census"], &env(db));
        (out.status.code(), String::from_utf8(out.stderr).unwrap())
    }

    // Property: the census role serves its three metrics with a HELP line each on its port, and the registry counts
    // by state and health from its start; `health census` and `/readyz` say not ready, with one line, before a census
    // holds the lock and before it has stored a round, and ready once a round of the holding census is stored, until
    // that census stops; SIGTERM exits 0. The role closes its own rounds on the wall clock, so while the test reads
    // it, ClickHouse refuses its `rounds` inserts (REVOKE INSERT from `census`): it stores no round, at whatever time
    // the test runs. Source of truth: the census rows of docs/spec/flow.md#metrics; docs/spec/deploy.md#monitoring;
    // `SELECT state, health, count(*) FROM relay GROUP BY 1, 2` and the `rounds` rows, read here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn metrics_then_ready_after_a_round() {
        let db = TempDb::new().await;
        let counts = seed(&db).await;
        assert_eq!(
            health(&db),
            (
                Some(1),
                "census is not ready: no census holds the census lock of this database\n".into()
            )
        );

        db.revoke_insert_from("census", "rounds").await;
        let role = census(&db);
        let addr = listening(&role).await;
        // The port listens before the role reads the registry; a family with no series has no line yet.
        let first = Instant::now();
        let body = loop {
            let (status, body) = get(addr, "/metrics").await;
            assert_eq!(status, 200);
            if body.contains("\nbb_census_relays{") {
                break body;
            }
            assert!(first.elapsed() < DEADLINE, "no registry counts: {body}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        for name in [
            "bb_census_relays",
            "bb_census_last_round_timestamp_seconds",
            "bb_census_canary_ok",
        ] {
            assert!(
                body.lines()
                    .any(|l| l.starts_with(&format!("# HELP {name} "))),
                "{name}: {body}"
            );
        }
        for (state, health, n) in &counts {
            let line = format!("bb_census_relays{{state=\"{state}\",health=\"{health}\"}} {n}");
            assert!(body.lines().any(|l| l == line), "{line}: {body}");
        }
        assert_eq!(
            body.lines()
                .filter(|l| l.starts_with("bb_census_relays{"))
                .count(),
            counts.len()
        );
        let not_yet = "census is not ready: no round is stored yet";
        assert_eq!(get(addr, "/readyz").await, (503, format!("{not_yet}\n")));
        assert_eq!(health(&db), (Some(1), format!("{not_yet}\n")));
        // A round that the role closed meanwhile is committed at the stop.
        db.grant_insert_to("census", "rounds").await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");

        // The loop of the role on a clock that the test moves, from the wall clock on.
        let store = db.store_as("census").await;
        let held = cycle::start(&store).await.unwrap();
        let first = held.first();
        // Read after the take: the first round ends after this time, so after the start of the lock session, which
        // is what the readiness asks of a round. Read before the take, a 5-minute boundary of the wall clock between
        // the two would end the round before that session started, and the census would never be ready.
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let clock = Manual::new(now);
        let (stop, stopped) = oneshot::channel::<()>();
        let run = {
            let clock = clock.clone();
            tokio::spawn(async move {
                let metrics = CensusMetrics::default();
                cycle::run(&store, held, &clock, &metrics, async {
                    let _ = stopped.await;
                })
                .await
            })
        };
        let end = cycle::slice_end(now);
        until("the first round is open", || async {
            *clock.deadline().borrow() == Some(end)
        })
        .await;
        // Not ready: no round yet, or only one of the stopped role, which ended before this lock session started.
        let (code, line) = health(&db);
        assert_eq!(code, Some(1));
        assert!(
            line.starts_with("census is not ready: no round is stored ")
                && line.lines().count() == 1,
            "{line}"
        );
        clock.set(end);
        until("the first round of the run is stored", || async {
            db.clickhouse()
                .query("SELECT count() FROM rounds WHERE round = ?")
                .bind(first)
                .fetch_one::<u64>()
                .await
                .unwrap()
                == 1
        })
        .await;
        assert_eq!(health(&db), (Some(0), String::new()));
        stop.send(()).unwrap();
        run.await.unwrap().unwrap();
        // PostgreSQL frees the key when its backend has read the end of the dropped session, not when the run returns.
        until("the census key is free", || async {
            holder(&db).await.is_none()
        })
        .await;
        assert_eq!(
            health(&db),
            (
                Some(1),
                "census is not ready: no census holds the census lock of this database\n".into()
            )
        );
    }
}
