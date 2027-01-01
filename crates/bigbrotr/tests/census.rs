//! `bigbrotr census`, `status census` and `health census` as processes on the engines of compose.yaml
//! (docs/spec/census.md#life-cycle, docs/spec/census.md#reading, docs/spec/deploy.md#monitoring). The role reads
//! ClickHouse as its user `census`, with only its own password; the registry is seeded and counted with the SQL of this
//! file, and the census lock is read in `pg_locks`, never with product code. A round that the role would close at the
//! next 5-minute boundary of the wall clock is closed by `cycle::run` in the test process, on a clock that the test
//! moves: the same loop, so no test waits for the wall clock.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
#[path = "common/record.rs"]
mod record;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use bigbrotr_census::installation::Installation;
use bigbrotr_store::testkit::{Running, TempDb};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use common::role::{Collect as Role, DEADLINE, clickhouse_admin_url, clickhouse_url, postgres_url};

/// "bbcensus", the census key as docs/spec/data.md#postgresql writes it.
const KEY: i64 = 0x626263656e737573;
/// An installation whose canary probe starts at the boundary, with no delay.
const STILL: Installation = Installation::new(22886);

/// The environment of the census service: ClickHouse as the user `census`, the metrics endpoints on a free port of
/// 127.0.0.1, which the log line "metrics endpoints listen" names; a file with a list of relays, so the census
/// validates no candidate (docs/spec/census.md#scope), and a seed list of one URL.
fn env(db: &TempDb) -> Vec<(&'static str, String)> {
    let config = file(
        &format!("{}.toml", db.name()),
        "[collect]\nrelays = [\"wss://listed.example.net\"]\n[resources]\nmemory = \"8GB\"\n",
    );
    let seeds = seed_list(
        &format!("{}-seeds.txt", db.name()),
        &["wss://seed1.example.net".to_owned()],
    );
    vec![
        ("BIGBROTR_METRICS_LISTEN", "127.0.0.1:0".into()),
        ("BIGBROTR_CONFIG", config.display().to_string()),
        ("BIGBROTR_SEEDS", seeds.display().to_string()),
        ("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(db, "census")),
        ("BIGBROTR_POSTGRES_URL", postgres_url(db)),
    ]
}

/// `env` with the ClickHouse admin of the test in place of `census`, as a user of the host runs a command.
fn admin_env(db: &TempDb) -> Vec<(&'static str, String)> {
    let mut env = env(db);
    for (key, v) in &mut env {
        if *key == "BIGBROTR_CLICKHOUSE_URL" {
            *v = clickhouse_admin_url(db);
        }
    }
    env
}

/// `admin_env` with `urls` as the relays of the file, which are those that the census measures.
fn listed_env(db: &TempDb, urls: &[&str]) -> Vec<(&'static str, String)> {
    let mut env = admin_env(db);
    let text = format!("[collect]\nrelays = {urls:?}\n[resources]\nmemory = \"8GB\"\n");
    let config = file(&format!("{}-listed.toml", db.name()), &text);
    let of = env.iter_mut().find(|(key, _)| *key == "BIGBROTR_CONFIG");
    of.unwrap().1 = config.display().to_string();
    env
}

/// The document that `bigbrotr <args> --json` prints.
fn document(args: &[&str], env: &[(&str, String)]) -> serde_json::Value {
    let out = bigbrotr(&[args, &["--json"]].concat(), env);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{args:?}: {stderr}");
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The file `name` with `text`, in the target folder of the tests.
fn file(name: &str, text: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("census");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// A seed list of `urls` with the header of docs/spec/census.md#seeds, at a network rate of 100,000 events a day.
fn seed_list(name: &str, urls: &[String]) -> std::path::PathBuf {
    let mut text = "# date: 2027-01-20\n# network_rate: 100000\n# relays_per_event: 2\n".to_owned();
    for (n, url) in urls.iter().enumerate() {
        // The cumulative share of the first n + 1 lines, in thousandths, rounded down.
        let share = (n + 1) * 1_000 / urls.len();
        text.push_str(&format!(
            "{url}  # {}.{:03} 1\n",
            share / 1_000,
            share % 1_000
        ));
    }
    file(name, &text)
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

/// Relays in every state and health, two candidates waiting and one expired: (state, relays), as
/// `SELECT state, count(*) FROM relay_url GROUP BY 1` gives them, sorted. None is in the list of `env`.
async fn seed(db: &TempDb) -> Vec<(String, u64)> {
    db.postgres()
        .batch_execute(
            "INSERT INTO host (name, network) VALUES ('h.example.com', 'clearnet'); \
             INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT 'wss://h.example.com/' || s || '/' || h || '/' || n, 1, (SELECT id FROM host), 'clearnet', s, h, \
               now(), now(), 'seed' \
             FROM unnest(ARRAY['active', 'dormant', 'alias', 'excluded']) WITH ORDINALITY AS st(s, i), \
                  unnest(ARRAY['up', 'down', 'unknown']) WITH ORDINALITY AS he(h, j), \
                  generate_series(1, (i + 2 * j)::integer % 4) AS n; \
             INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             SELECT 'wss://c' || n || '.example.com', 'clearnet', now(), 'seed', now(), \
               CASE WHEN n <= 2 THEN 'waiting' ELSE 'expired' END FROM generate_series(1, 3) AS n",
        )
        .await
        .unwrap();
    let mut counts: Vec<(String, u64)> = db
        .postgres()
        .query("SELECT state, count(*) FROM relay_url GROUP BY 1", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get::<_, i64>(1).unsigned_abs()))
        .collect();
    counts.sort();
    counts
}

/// The resolver of the tests that run the census in this process: each host name to its loopback addresses.
#[derive(Default)]
struct Fixed(std::collections::HashMap<String, Vec<std::net::IpAddr>>);

impl bigbrotr_net::dial::Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<std::net::IpAddr>, bigbrotr_net::dial::Dns> {
        self.0
            .get(host)
            .cloned()
            .ok_or(bigbrotr_net::dial::Dns::NoName)
    }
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

/// Waits until the role has read its seed list and starts its run.
async fn started(role: &Role) {
    until("the census starts", || async {
        assert!(!role.ended(), "the census ended:\n{}", role.log());
        role.count("census starts") > 0
    })
    .await;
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
    // exits 1 when the session of its lock is terminated while it runs. Source of truth:
    // docs/spec/census.md#life-cycle ("exits with code 1 if the lock is taken"), issue #1741 ("one stderr line");
    // the holder pid in `pg_locks` and `pg_terminate_backend` of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn second_census_exits_1() {
        let db = TempDb::new().await;
        let first = census(&db);
        // The seed list is entered on the session of the lock: a session that ends then is an error of that write.
        started(&first).await;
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
        // PostgreSQL frees the key when the ended backend has gone, after it told its client.
        until("the census key is free", || async {
            holder(&db).await.is_none()
        })
        .await;
    }

    // Property: a ClickHouse that runs as many statements as it takes ends no census at its start. The census waits, says
    // since when in PostgreSQL, and starts by itself when a place is free. A SIGTERM ends such a wait with exit 0, also
    // while the census holds its lock. Source of truth: docs/spec/deploy.md#places ("A refusal is a wait"); ClickHouse
    // takes one statement of this user, and the test runs one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_engine_ends_no_census() {
        let db = TempDb::new().await;
        let user = db.user("census");
        let sql = format!("ALTER USER {user} MODIFY SETTINGS max_concurrent_queries_for_user = 1");
        db.clickhouse().query(&sql).execute().await.unwrap();
        let beside = db.store_as("census").await;

        let held = Running::on(&beside).await;
        let role = census(&db);
        until("the wait in PostgreSQL", || async {
            assert!(!role.ended(), "the census ended:\n{}", role.log());
            let sql = "SELECT count(*) FROM statement_wait WHERE role = 'census' AND since < at";
            let rows = db.postgres().query_one(sql, &[]).await.unwrap();
            rows.get::<_, i64>(0) == 1
        })
        .await;
        assert_eq!(role.count("census starts"), 0, "{}", role.log());
        drop(held);
        started(&role).await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");

        let _held = Running::on(&beside).await;
        let role = census(&db);
        until("the census has its lock", || async {
            assert!(!role.ended(), "the census ended:\n{}", role.log());
            holder(&db).await.is_some()
        })
        .await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");
        assert!(
            log.contains("census stopped before its start ended"),
            "{log}"
        );
        assert!(!log.contains("census starts"), "{log}");
    }

    // Property: a directory of `[census] directories` is a source of the running census, also with a list of relays: the
    // URL at its path becomes a candidate with the source `directory:<name>`. Source of truth: docs/spec/config.md#census
    // and docs/spec/census.md#sources; the list that this test serves and the `candidate` row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_directory_of_the_file() {
        let db = TempDb::new().await;
        let site = tokio::net::TcpListener::bind((common::role::RELAYS_AT, 0))
            .await
            .unwrap();
        let addr = site.local_addr().unwrap();
        tokio::spawn(async move {
            let body = r#"{"relays":[{"url":"wss://found.example.net"}]}"#;
            loop {
                let (mut stream, _) = site.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                let len = body.len();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {len}\r\nconnection: close\r\n\r\n{body}"
                );
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let config = file(
            &format!("{}-directory.toml", db.name()),
            &format!(
                "[collect]\nrelays = [\"wss://listed.example.net\"]\n[resources]\nmemory = \"8GB\"\n[census]\n\
                 directories = [{{ name = \"lists\", url = \"http://lists.example.org:{}/all\", \
                 path = \"$.relays[*].url\" }}]\n",
                addr.port()
            ),
        );
        let mut env = env(&db);
        for (key, v) in &mut env {
            if *key == "BIGBROTR_CONFIG" {
                *v = config.display().to_string();
            }
        }
        env.push(("BB_TEST_HOSTS", format!("lists.example.org={}", addr.ip())));
        let role = Role::role("census", &env, &[], Stdio::null());
        until("the directory is read", || async {
            assert!(!role.ended(), "the census ended:\n{}", role.log());
            let found = db
                .postgres()
                .query(
                    "SELECT url FROM candidate WHERE discovered_source = 'directory:lists'",
                    &[],
                )
                .await
                .unwrap();
            found
                .iter()
                .any(|r| r.get::<_, String>(0) == "wss://found.example.net")
        })
        .await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");
    }

    // Property: a list with one URL that the URL rules refuse enters none of its URLs: the census exits 2 before it
    // takes its lock, and the registry has no row. Source of truth: docs/spec/census.md#url-rules (R10: a private
    // address is rejected), docs/spec/config.md#errors; `relay` and `pg_locks`, read here.
    #[tokio::test]
    async fn a_refused_list_enters_nothing() {
        let db = TempDb::new().await;
        let config = file(
            &format!("{}-refused.toml", db.name()),
            "[collect]\nrelays = [\"wss://good.example.net\", \"wss://10.0.0.1\"]\n[resources]\nmemory = \"8GB\"\n",
        );
        let mut env = env(&db);
        for (key, v) in &mut env {
            if *key == "BIGBROTR_CONFIG" {
                *v = config.display().to_string();
            }
        }
        let refused = bigbrotr(&["census"], &env);
        let stderr = String::from_utf8(refused.stderr).unwrap();
        assert_eq!(refused.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("the URL rules refuse it"), "{stderr}");
        assert_eq!(holder(&db).await, None);
        let relays: i64 = db
            .postgres()
            .query_one("SELECT count(*) FROM relay_url", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(relays, 0);
    }
}

mod role_status {
    use serde_json::{Value, json};

    use super::*;

    /// The length of a round: a slice of the clock (docs/spec/census.md#canary).
    const SLICE_MS: i64 = 300_000;

    /// The row of the census in `role_status`.
    #[derive(Clone, Debug, PartialEq)]
    struct Row {
        state: String,
        at_ms: i64,
        since_ms: i64,
        fields: Value,
    }

    async fn row(db: &TempDb) -> Option<Row> {
        let row = db
            .postgres()
            .query_opt(
                "SELECT state, (extract(epoch FROM at) * 1000)::bigint, \
                   (extract(epoch FROM since) * 1000)::bigint, fields::text FROM role_status WHERE role = 'census'",
                &[],
            )
            .await
            .unwrap()?;
        Some(Row {
            state: row.get(0),
            at_ms: row.get(1),
            since_ms: row.get(2),
            fields: serde_json::from_str(row.get(3)).unwrap(),
        })
    }

    /// The first row of `role` for which `holds`.
    async fn row_that(what: &str, db: &TempDb, role: &Role, holds: impl Fn(&Row) -> bool) -> Row {
        let first = Instant::now();
        loop {
            assert!(!role.ended(), "the census ended:\n{}", role.log());
            match row(db).await {
                Some(r) if holds(&r) => return r,
                r => assert!(first.elapsed() < DEADLINE, "{what}: {r:?}"),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The `fields` of the census by `relay_latest` and `rounds`: no relay here has an address, fewer than 10 hosts
    /// give no offset of the clock (docs/spec/census.md#clock), and the reader counts the relays by health itself.
    async fn counted(db: &TempDb) -> Value {
        let newest = async |sql: &str| -> Option<i64> {
            let read = db.clickhouse().query(sql).fetch_one();
            read.await.unwrap()
        };
        let check = "SELECT toUnixTimestamp64Milli(maxOrNull(at)) FROM relay_latest WHERE type IN ('open', 'read')";
        let round = "SELECT toUnixTimestamp64Milli(maxOrNull(finished)) FROM rounds";
        let (check, round) = (newest(check).await, newest(round).await);
        // no address answers here: 0 of them once a check has said so, and not known before
        let addresses = "SELECT if(count() > 0, toInt64(0), NULL) FROM checks \
                         WHERE type = 'open' AND written_by < 128 AND status IN ('ok', 'fail')";
        let addresses = newest(addresses).await;
        let relays = json!({"up": null, "down": null, "unknown": null, "refusing": null, "addresses": addresses,
                            "addresses_cdn": addresses});
        json!({"last_check_ms": check, "last_round_ms": round, "clock_offset_s": null, "relays": relays})
    }

    /// Announces a `migrate` that waits (docs/spec/deploy.md#upgrade, step 1): its row, and its key "bbmigrat"
    /// (`LOCK` of crates/store/src/migrations/mod.rs) held by the session of `db`, which began before the row.
    async fn announce(db: &TempDb) {
        db.postgres()
            .batch_execute(
                "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
                 INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())",
            )
            .await
            .unwrap();
    }

    // Property: from its start on, before its first round closes, the census has a `running` row whose `at` and
    // `since` are of this start; a later tick moves `at` while the same round is open (both times are in one slice of
    // the clock), and `fields` holds the end of the newest check and round. SIGTERM (exit 0) and SIGINT (exit 130)
    // leave the row `stopped` with the `since` of the run, and a new start makes it `running` with a new `since`. A
    // census that waits for an announced `migrate` goes on with its row, and a stop in that wait leaves it `stopped`.
    // Source of truth: docs/spec/data.md#postgresql (`role_status`), docs/spec/deploy.md#upgrade (step 2),
    // docs/spec/api.md#res-status (`roles.census`); the clock of this host; the SQL of `counted`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn running_at_each_tick_then_stopped() {
        let db = TempDb::new().await;
        seed(&db).await;
        let mut before = record::now_ms();
        for (signal, code) in [("TERM", 0), ("INT", 130)] {
            let role = census(&db);
            let first = row_that("the first row", &db, &role, |r| r.since_ms >= before).await;
            assert_eq!(first.state, "running");
            assert!(first.since_ms <= first.at_ms && first.at_ms <= record::now_ms());
            let closed: u64 = db
                .clickhouse()
                .query(
                    "SELECT count() FROM rounds WHERE finished > fromUnixTimestamp64Milli(?) \
                     AND finished <= fromUnixTimestamp64Milli(?)",
                )
                .bind(first.since_ms)
                .bind(first.at_ms)
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(closed, 0);

            // Two rows in one slice: at a boundary of the clock the second one is of the next tick but one.
            let slice = |r: &Row| r.at_ms.div_euclid(SLICE_MS);
            let mut earlier = first.clone();
            let later = loop {
                let next = row_that("a later tick", &db, &role, |r| r.at_ms > earlier.at_ms).await;
                if slice(&next) == slice(&earlier) {
                    break next;
                }
                earlier = next;
            };
            assert_eq!(
                (later.state.as_str(), later.since_ms),
                ("running", first.since_ms)
            );
            until("the fields of the row", async || {
                let mut fields = row(&db).await.unwrap().fields;
                // The hash of what the role runs: `applied` of `tests/status/applied.rs` proves its value.
                let of_role = fields.as_object_mut().unwrap();
                let loaded = of_role.remove("config_loaded");
                // No relay here has an address.
                let transfer = of_role.remove("transfer").unwrap();
                assert_eq!(transfer["used"], 0, "{transfer}");
                loaded.is_some_and(|hash| hash.is_string()) && fields == counted(&db).await
            })
            .await;

            if signal == "INT" {
                announce(&db).await;
                until("the census pauses", async || {
                    role.count("the census pauses for a migration") == 1
                })
                .await;
                let paused = record::now_ms();
                let ticked = row_that("a tick in the wait", &db, &role, |r| r.at_ms > paused).await;
                assert_eq!(
                    (ticked.state.as_str(), ticked.since_ms),
                    ("running", first.since_ms)
                );
            }
            let (status, log) = role.signal(signal).await;
            assert_eq!(status.code(), Some(code), "{log}");
            let stopped = row(&db).await.unwrap();
            assert_eq!(
                (stopped.state.as_str(), stopped.since_ms),
                ("stopped", first.since_ms)
            );
            assert!(stopped.at_ms >= later.at_ms);
            assert!(stopped.fields["relays"].is_object(), "{stopped:?}");
            before = record::now_ms();
        }
    }
}

mod status {
    use std::time::UNIX_EPOCH;

    use bigbrotr_census::canary::Pools;
    use bigbrotr_census::cycle;
    use bigbrotr_core::url::canonical;

    use super::record::{self, Chk, DAY, HOUR, MIN, R, SLICE};
    use super::*;

    // Property: `status census --json` is `bigbrotr.status.census/1`, valid under the schema that `schema json
    // status.census` prints, with the counts of the registry by state, each with no health because no census measures
    // them, the relays without the aliases, the aliases and the candidates; it answers though no collect has written a
    // row, with the verdict `starting` in the first moments of an installation and with none after them; `ok` is false
    // with no census and true with the start of the holding session while one holds the lock; the same counts read as
    // the user `census`; the text has the lines of status census, one per label, in their order. Source of truth:
    // `SELECT state, count(*) FROM relay_url GROUP BY 1` and `backend_start` of `pg_stat_activity`, run here; the labels of
    // the example of docs/spec/census.md#reading; docs/spec/flow.md#who-watches.
    #[tokio::test]
    async fn census_part_document() {
        let db = TempDb::new().await;
        let counts = seed(&db).await;
        let admin = admin_env(&db);
        let read = |env: &[(&str, String)]| document(&["status", "census"], env);
        let new = read(&admin);
        assert_eq!(new["verdict"]["state"], "starting", "{new}");
        assert_eq!(new["ok"], false);
        let old = "UPDATE schema_migrations SET applied = now() - interval '1 day'";
        db.postgres().batch_execute(old).await.unwrap();
        let doc = read(&admin);
        assert_eq!(doc["format"], "bigbrotr.status.census/1");
        let schema = bigbrotr(&["schema", "json", "status.census"], &[]);
        assert_eq!(schema.status.code(), Some(0));
        let schema: serde_json::Value = serde_json::from_slice(&schema.stdout).unwrap();
        let mut errors = Vec::new();
        common::schema::validate(&schema, &schema, &doc, "$", &mut errors);
        assert!(errors.is_empty(), "{errors:#?}\n{doc:#}");
        assert_eq!(doc["ok"], false);
        assert!(doc["running_since_ms"].is_null() && doc["round"].is_null());
        assert!(doc["verdict"].is_null(), "{}", doc["verdict"]);
        let mut items: Vec<(String, u64)> = doc["relays"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                assert!(r["health"].is_null(), "{r}");
                let state = r["state"].as_str().unwrap().to_owned();
                (state, r["relays"].as_u64().unwrap())
            })
            .collect();
        items.sort();
        assert_eq!(items, counts);
        let sum = |alias: bool| -> u64 {
            counts
                .iter()
                .filter(|c| (c.0 == "alias") == alias)
                .map(|c| c.1)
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
        let held = cycle::start(&store, &bigbrotr_store::chain::Wall, STILL)
            .await
            .unwrap();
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

        let shown = |args: &[&str]| {
            let out = bigbrotr(args, &admin);
            assert_eq!(out.status.code(), Some(0));
            String::from_utf8(out.stdout).unwrap()
        };
        let labels = |text: &str| -> Vec<String> {
            let label = |l: &str| l.split('\t').next().unwrap().to_owned();
            text.lines().map(label).collect()
        };
        let text = shown(&["status", "census"]);
        let detail = shown(&["status", "census", "-v"]);
        drop(held);
        let short = [
            "answer", "census", "registry", "active", "dormant", "excluded",
        ];
        assert_eq!(labels(&text), [&short[..], &["more"]].concat(), "{text}");
        let more = [
            "clearnet",
            "vantage",
            "checks",
            "last 24 h",
            "probe",
            "publish",
            "canary",
        ];
        assert_eq!(labels(&detail), [&short[..], &more].concat(), "{detail}");
        assert!(
            text.contains(&format!(
                "registry\t{} relays\t2 candidates waiting\t1 expired\t{} aliases\n",
                sum(false),
                sum(true)
            )),
            "{text}"
        );
    }

    /// `admin_env` with a file of its own, `name`, that ends with the tables `census`.
    fn with_census(db: &TempDb, name: &str, census: &str) -> Vec<(&'static str, String)> {
        let config = file(
            &format!("{}-{name}.toml", db.name()),
            &format!(
                "[collect]\nrelays = [\"wss://listed.example.net\"]\n[resources]\nmemory = \"8GB\"\n{census}"
            ),
        );
        let mut env = admin_env(db);
        for (key, v) in &mut env {
            if *key == "BIGBROTR_CONFIG" {
                *v = config.display().to_string();
            }
        }
        env
    }

    // Property: `probe` and `publish` of `status census` are on as `[census] write_probe` and `[census.publish]
    // enabled` of the file say, each by its own key; both are off in a file with neither. The counts are numbers when on
    // and null when off. Source of truth: docs/spec/census.md#reading, the keys of docs/spec/config.md#census.
    #[tokio::test]
    async fn probe_and_publish_of_the_file() {
        let db = TempDb::new().await;
        let probe = "[census]\nwrite_probe = true\n";
        let publish = "[census.publish]\nenabled = true\nrelays = [\"wss://out.example.net\"]\nvantage = \"\"\n";
        for (name, census, on) in [
            ("neither", "", [false, false]),
            ("probe", probe, [true, false]),
            ("publish", publish, [false, true]),
        ] {
            let doc = document(&["status", "census"], &with_census(&db, name, census));
            for (key, count, on) in [("probe", "relays_24h", on[0]), ("publish", "events", on[1])] {
                assert_eq!(doc[key]["on"], on, "{name}: {doc}");
                let count = &doc[key][count];
                assert_eq!(
                    (count.is_null(), count.as_u64()),
                    (!on, on.then_some(0)),
                    "{doc}"
                );
            }
        }
    }

    // Property: the canary pool of `status census` is `[census] canary` of the file, and the seed list for a file with
    // no such key; before the first round no relay is asked now. A file that `config check` refuses gives exit 2 and
    // names the error, before an engine is asked. Source of truth: docs/spec/census.md#canary, docs/spec/cli.md#census
    // and #exit-codes; the file and the seed list written here.
    #[tokio::test]
    async fn canary_pool_of_the_file() {
        let db = TempDb::new().await;
        let with = |name: &str, census: &str| with_census(&db, name, census);
        let listed = "[census]\ncanary = [\"wss://c1.example.net\", \"wss://c2.example.net\"]\n";
        for (name, census, pool) in [("seeds", "", 1), ("listed", listed, 2)] {
            let doc = document(&["status", "census"], &with(name, census));
            assert_eq!(doc["checks"]["canary_pool"], pool, "{name}: {doc}");
            assert_eq!(doc["checks"]["canary_now"], serde_json::json!([]), "{name}");
        }

        let mut env = with("refused", "[census]\ncanary = 3\n");
        for (key, v) in &mut env {
            if key.ends_with("_URL") {
                *v = "http://127.0.0.1:1".to_owned();
            }
        }
        let out = bigbrotr(&["status", "census"], &env);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("canary"), "{stderr}");
        assert!(out.stdout.is_empty());
    }

    /// Writes the change to `dormant` of `relay` at `at` for `reason`, after a change to `active` 20 days before it.
    async fn dormant(db: &TempDb, relay: u32, at: i64, reason: &str) {
        let log = "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, reason) VALUES \
             ($1, $2, NULL, 'active', 'unknown', 'validated'), ($1, $3, 'active', 'dormant', 'down', $4)";
        let time = |ms: i64| UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs());
        db.postgres()
            .execute(
                log,
                &[
                    &relay.cast_signed(),
                    &time(at - 20 * DAY),
                    &time(at),
                    &reason,
                ],
            )
            .await
            .unwrap();
    }

    async fn count(db: &TempDb, sql: &str) -> u64 {
        let n: i64 = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
        n.unsigned_abs()
    }

    // Property: `refusing` and `paused` are the `active` relays by the words that `relay show` has for them, in each of
    // its four words; the `limited` rounds of 24 h and their relays are those of `relay show` (a refused or failed
    // check while a socket delivers; a 503 with no `Retry-After` while a socket to the host is open), without those of
    // 25 h ago, of a relay with failed checks alone, of an alias and of a `dormant` relay; `dormant.refused` counts the
    // relays whose newest change of state has the reason `refused-30d`; the canary fields are those of the pool of the
    // census for the same rows. Source of truth: docs/spec/census.md#refusals, #health-evidence, #reading and #canary;
    // the SQL of this test, and the documents of `relay show`.
    #[tokio::test]
    async fn v03_counts() {
        let db = record::database().await;
        let now = record::now_ms();
        let url = |id: u32| format!("wss://s{id}.example");
        let relay = |id, state, health| R {
            state,
            ..R::active(id, &url(id), id, health)
        };
        let relays = [
            relay(1, "active", "up"),
            relay(2, "active", "up"),
            relay(3, "active", "up"),
            relay(4, "active", "down"),
            relay(5, "active", "up"),
            relay(6, "active", "up"),
            relay(7, "active", "up"),
            relay(8, "dormant", "down"),
            relay(9, "dormant", "down"),
            relay(10, "dormant", "down"),
            relay(11, "alias", "unknown"),
        ];
        record::registry(&db, &relays, now).await;
        record::rounds(&db, now - 16 * DAY, now).await;
        // One minute into the slice that ended `ago` before the newest one, and the `live` row of a socket in it.
        let at = |ago: i64| now - now.rem_euclid(SLICE) - SLICE - ago + MIN;
        let live = |id, ago| Chk::live(id, id, at(ago) - 30_000, at(ago) + 2 * MIN);
        let mut rows = Vec::new();
        // The runs: 2 days of 429; 8 days of 429, of 403, and of 403 from the bot protection of a CDN.
        for (id, days, http) in [(1, 2, 429), (2, 8, 429), (3, 8, 403), (4, 8, 403)] {
            for ago in [days * DAY, HOUR] {
                let mut round = record::refused_round(id, id, at(ago), http);
                round[0].cf_mitigated = (id == 4).then_some("challenge");
                rows.extend(round);
            }
            record::status(&db, id, ("refused", now), Some(at(days * DAY)), None).await;
        }
        for (id, ago) in [
            (5, 2 * HOUR),
            (5, 23 * HOUR),
            (5, 25 * HOUR),
            (8, HOUR),
            (11, HOUR),
        ] {
            rows.push(live(id, ago));
            rows.extend(record::refused_round(id, id, at(ago), 429));
        }
        // 5 answered twice and 6 once in the 7 days before this UTC day; the 503 of 6 is within 7 days of its answer.
        rows.extend(record::answered(5, 5, at(3 * DAY)));
        rows.extend(record::answered(5, 5, at(4 * DAY)));
        rows.extend(record::answered(6, 6, at(4 * DAY)));
        for (id, sockets) in [(6, 1), (7, 0)] {
            let mut round = record::refused_round(id, id, at(3 * HOUR), 503);
            round[0].host_sockets = sockets;
            rows.extend(round);
        }
        record::checks(&db, &rows).await;
        dormant(&db, 8, now - 2 * DAY, "down-7d").await;
        dormant(&db, 9, now - 3 * DAY, "refused-30d").await;
        // Once dormant by refusals, then back, then dormant by failures.
        dormant(&db, 10, now - 25 * DAY, "refused-30d").await;
        dormant(&db, 10, now - 2 * DAY, "down-7d").await;

        let listed: Vec<String> = (1..=11).map(url).collect();
        let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
        let env = listed_env(&db, &listed);
        let doc = document(&["status", "census"], &env);
        let as_of = doc["as_of_ms"].as_i64().unwrap();
        let of = |words: &str| {
            format!(
                "SELECT count(*) FROM relay_url r JOIN relay_status s ON s.relay_url_id = r.id WHERE r.state = 'active' \
                   AND s.refused_since {words} to_timestamp({}::float8 / 1000)",
                as_of - 7 * DAY
            )
        };
        let (rounds, of_relays): (u64, u64) = db
            .clickhouse()
            .query(
                "SELECT count(), uniqExact(relay_url_id) FROM checks \
                 WHERE type = 'open' AND status = 'fail' AND toUnixTimestamp64Milli(at) >= ? AND relay_url_id <= 7 \
                   AND ((relay_url_id, toStartOfFiveMinutes(at)) IN \
                          (SELECT relay_url_id, toStartOfFiveMinutes(at) FROM checks WHERE type = 'live') \
                        OR (http_status = 503 AND host_sockets > 0))",
            )
            .bind(as_of - DAY)
            .fetch_one()
            .await
            .unwrap();
        let (refusing, paused) = (count(&db, &of("<=")).await, count(&db, &of(">")).await);
        assert_eq!(
            (refusing, paused, rounds, of_relays),
            (3, 1, 3, 2),
            "the rows of this test"
        );
        let active = &doc["active"];
        let field = |key: &str| active[key].as_u64().unwrap();
        assert_eq!(
            (
                field("refusing"),
                field("paused"),
                field("limited_rounds_24h"),
                field("limited_relays_24h")
            ),
            (refusing, paused, rounds, of_relays)
        );
        assert_eq!(doc["dormant"]["refused"], 1);

        // The same relays, as `relay show` has them.
        let shown: Vec<(Option<String>, u64)> = (1..=7)
            .map(|id| {
                let relay = document(&["relay", "show", &url(id)], &env);
                let words = relay["refused"]["words"].as_str().map(str::to_owned);
                (words, relay["limited"]["count"].as_u64().unwrap())
            })
            .collect();
        let words: Vec<Option<&str>> = shown.iter().map(|s| s.0.as_deref()).collect();
        assert_eq!(
            words,
            [
                Some("paused"),
                Some("refuses"),
                Some("refuses_daily"),
                Some("bot_protection"),
                None,
                None,
                None
            ]
        );
        assert_eq!(shown.iter().map(|s| s.1).sum::<u64>(), rounds);
        assert_eq!(
            u64::try_from(shown.iter().filter(|s| s.1 > 0).count()).unwrap(),
            of_relays
        );

        // The pool of 5, 6 and the seed of the file, and the one whose turn it was.
        let store = db.store_as("census").await;
        let seeds = [canonical("wss://seed1.example.net").unwrap()];
        let ended = doc["round"]["finished_ms"].as_i64().unwrap();
        let registry = store.census_relays().await.unwrap().relays;
        let of = Installation::read(&store).await.unwrap();
        let pool = Pools::new(&[], &seeds)
            .at(&store, &registry, of, ended)
            .await
            .unwrap();
        let mut urls: Vec<String> = pool.turn().iter().map(|u| u.as_str().to_owned()).collect();
        let first = urls[0].clone();
        urls.sort();
        assert_eq!(urls, [url(5), url(6), seeds[0].as_str().to_owned()]);
        assert_eq!(doc["checks"]["canary_pool"], 3);
        assert_eq!(doc["checks"]["canary_now"], serde_json::json!([first]));
    }

    // Property: one `dormant` relay with the reason `refused-30d` and one `active` relay whose run of refused rounds is
    // 8 days read apart from the relays that are down: the document has 1 in `dormant.refused` and in
    // `active.refusing`, and the `active` relay is `unknown`; the text prints 1 `active` relay, and "refuse 1"
    // beside "down 0", with no relay that is "not checked yet". Source of truth: docs/spec/census.md#reading and
    // #refusals ("in place of the health word").
    #[tokio::test]
    async fn refusals_apart() {
        let db = record::database().await;
        let now = record::now_ms();
        let relays = [
            R::active(1, "wss://refuses.example", 1, "up"),
            R {
                state: "dormant",
                ..R::active(2, "wss://refused.example", 2, "down")
            },
        ];
        record::registry(&db, &relays, now).await;
        record::status(&db, 1, ("refused", now), Some(now - 8 * DAY), None).await;
        dormant(&db, 2, now - DAY, "refused-30d").await;
        db.census_measures(std::time::SystemTime::now()).await;

        let env = listed_env(&db, &["wss://refuses.example", "wss://refused.example"]);
        let doc = document(&["status", "census"], &env);
        assert_eq!(
            (&doc["dormant"]["refused"], &doc["active"]["refusing"]),
            (&serde_json::json!(1), &serde_json::json!(1))
        );
        assert_eq!(
            doc["relays"],
            serde_json::json!([
                {"state": "active", "health": "unknown", "relays": 1},
                {"state": "dormant", "health": "down", "relays": 1}
            ])
        );
        let out = bigbrotr(&["status", "census", "-v"], &env);
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        for line in [
            "\nactive\t1 relay on 0 addresses and 0 CDN addresses\t\
             up 0\tdown 0\trefuse 1\t",
            "\tdown 0\trefuse 1\n",
        ] {
            assert!(text.contains(line), "{line:?}: {text}");
        }
    }
}

mod health {

    use super::common::role::{health, no_role_at};
    use super::*;

    // Property: the census role serves its three metrics with a HELP line each on its port, and the registry counts
    // from its start, the URL of its list among them, `active` `unknown`; a relay that is not in the list counts as
    // `unknown` whatever word its row has, because this census does not measure it; `health census` and `/readyz` say
    // ready beside a census that has stored no round; SIGTERM exits 0, and `health census` then says not ready, with one
    // line. The role closes its own rounds on the wall clock, so ClickHouse refuses its `rounds` inserts
    // (REVOKE INSERT from `census`): it stores no round, at whatever time the test runs. Source of truth: the census
    // rows of docs/spec/flow.md#metrics; docs/spec/deploy.md#ready; docs/spec/census.md#scope (a listed URL enters
    // `active` `unknown`); `SELECT state, count(*) FROM relay_url GROUP BY 1` before the role starts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn metrics_and_ready_before_a_round() {
        let db = TempDb::new().await;
        let mut counts = seed(&db).await;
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
        // The role entered the one URL of its list, which has no seeded row.
        let listed = counts.iter_mut().find(|c| c.0 == "active").unwrap();
        listed.1 += 1;
        for (state, n) in &counts {
            let line = format!("bb_census_relays{{state=\"{state}\",health=\"unknown\"}} {n}");
            assert!(body.lines().any(|l| l == line), "{line}: {body}");
        }
        assert_eq!(
            body.lines()
                .filter(|l| l.starts_with("bb_census_relays{"))
                .count(),
            counts.len()
        );
        until("the first look at the engines", || async {
            get(addr, "/readyz").await == (200, "ready\n".to_owned())
        })
        .await;
        assert_eq!(health("census", addr), (Some(0), String::new()));
        // A round that the role closed meanwhile is committed at the stop.
        db.grant_insert_to("census", "rounds").await;
        let (status, log) = role.term().await;
        assert_eq!(status.code(), Some(0), "{log}");

        // PostgreSQL frees the key when its backend has read the end of the dropped session, not when the run returns.
        until("the census key is free", || async {
            holder(&db).await.is_none()
        })
        .await;
        assert_eq!(health("census", addr), no_role_at("census", addr));
    }
}

/// `status census` of the rows that `cycle::address_counts` of crates/census/tests/checks.rs stores, written here as
/// SQL rows: 9 `active` relays, 3 on each of 127.0.0.1, 127.0.0.2 and 127.0.0.3, the last address in a CDN range.
mod census_status {
    use super::record::{self, Chk, R};
    use super::*;

    // Property: `status census` counts the 9 `active` relays on 2 addresses and 1 CDN address, from the newest census
    // `open` of each relay, in text ("9 relays on 2 addresses and 1 CDN address", a noun in the singular for 1) and
    // in `--json`; the `dormant` set has none. Source of truth: docs/spec/census.md#reading (addresses beside a relay
    // count, CDN addresses apart; the line of the example) and the addresses typed here.
    #[tokio::test]
    async fn addresses() {
        let db = record::database().await;
        let now = record::now_ms();
        let urls: Vec<String> = (1..=9).map(|id| format!("wss://a{id}.example")).collect();
        let relays: Vec<R> = (1..)
            .zip(&urls)
            .map(|(id, url)| R::active(id, url, id, "up"))
            .collect();
        record::registry(&db, &relays, now).await;
        db.census_measures(std::time::SystemTime::now()).await;
        let ips = ["127.0.0.1", "127.0.0.2", "127.0.0.3"];
        let rows: Vec<Chk> = relays
            .iter()
            .map(|r| {
                let at = usize::try_from(r.id - 1).unwrap() / 3;
                Chk {
                    ip: Some(ips[at]),
                    cdn: if at == 2 { "testcdn" } else { "" },
                    ..Chk::census("open", r.id, r.host, now - 10 * record::MIN, "ok").ms(90)
                }
            })
            .collect();
        record::checks(&db, &rows).await;
        let env = listed_env(&db, &urls.iter().map(String::as_str).collect::<Vec<_>>());
        let doc = document(&["status", "census"], &env);
        assert_eq!(
            (&doc["active"]["addresses"], &doc["active"]["addresses_cdn"]),
            (&serde_json::json!(2), &serde_json::json!(1)),
            "{doc}"
        );
        assert_eq!(
            (
                &doc["dormant"]["addresses"],
                &doc["dormant"]["addresses_cdn"]
            ),
            (&serde_json::json!(0), &serde_json::json!(0)),
            "{doc}"
        );
        let out = bigbrotr(&["status", "census", "-v"], &env);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains("\nactive\t9 relays on 2 addresses and 1 CDN address\tup 9\t"),
            "{text}"
        );
    }
}

/// The pace of the census opens (docs/spec/census.md#pace, rule 6) on replay relays: the checks of one round through
/// `Checks::round`, with the time of the census and of its table on tokio's paused clock, which this file moves only
/// while every check in flight waits for its turn (`Turns`). Each relay has a host and an address of its own, so only
/// the pace spaces the opens.
mod pace {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr};
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    use bigbrotr_census::checks::{Checked, Checks, GETS, Net, PARALLEL};
    use bigbrotr_core::doc::CheckStatus;
    use bigbrotr_net::addr::{CdnRanges, Clock, Table};
    use bigbrotr_net::dial::Guard;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_replay::{Config, Handle, Rate, Server};
    use bigbrotr_store::chain;
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::writer::CheckKind;
    use tokio::time::Instant as Tick;

    use super::*;

    /// 2026-12-09 22:00:00 UTC: an hour boundary.
    pub(super) const HOUR: i64 = 1_796_853_600_000;
    const PERIOD: i64 = 1_800_000;

    /// The time of the census and of its table: tokio's paused clock from `start`, at `base_ms` of the wall clock. Each
    /// sleep of the table keeps its deadline in `waits` until it ends or drops, so the driver knows the next turn.
    struct Turns {
        start: Tick,
        base_ms: i64,
        waits: Arc<Mutex<BTreeMap<Tick, usize>>>,
    }

    impl Turns {
        fn ms(&self) -> i64 {
            self.base_ms + i64::try_from(self.start.elapsed().as_millis()).unwrap()
        }

        /// The wall time of a tokio instant of the run, in Unix ms.
        fn unix_ms(&self, at: Tick) -> i64 {
            self.base_ms + i64::try_from((at - self.start).as_millis()).unwrap()
        }

        /// The sleeps that run now, but for those to one of `ends` or less than 1 ms after it, and the earliest deadline
        /// of all.
        fn waiting(&self, ends: &[Tick]) -> (usize, Option<Tick>) {
            let waits = self.waits.lock().unwrap();
            let ms = Duration::from_millis(1);
            let is_end = |at: Tick| ends.iter().any(|end| (*end..*end + ms).contains(&at));
            let others = waits.iter().filter(|(at, _)| !is_end(**at));
            (others.map(|(_, n)| n).sum(), waits.keys().next().copied())
        }
    }

    /// A sleep of the table, counted in `waits` while it runs.
    struct Wait {
        sleep: Pin<Box<tokio::time::Sleep>>,
        deadline: Tick,
        waits: Arc<Mutex<BTreeMap<Tick, usize>>>,
    }

    impl Future for Wait {
        type Output = ();
        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            self.sleep.as_mut().poll(cx)
        }
    }

    impl Drop for Wait {
        fn drop(&mut self) {
            let mut waits = self.waits.lock().unwrap();
            if let Some(n) = waits.get_mut(&self.deadline) {
                *n -= 1;
                if *n == 0 {
                    waits.remove(&self.deadline);
                }
            }
        }
    }

    impl Clock for Turns {
        fn now(&self) -> Duration {
            self.start.elapsed()
        }

        fn unix_ms(&self) -> i64 {
            self.ms()
        }

        fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let deadline = Tick::now() + wait;
            *self.waits.lock().unwrap().entry(deadline).or_default() += 1;
            Box::pin(Wait {
                sleep: Box::pin(tokio::time::sleep_until(deadline)),
                deadline,
                waits: Arc::clone(&self.waits),
            })
        }
    }

    impl chain::Clock for Turns {
        fn now_ms(&self) -> i64 {
            self.ms()
        }

        fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            if at_ms <= self.ms() {
                // A timer for now would wait for the next ms, which the driver does not know of.
                return Box::pin(std::future::ready(()));
            }
            let after = Duration::from_millis(u64::try_from(at_ms - self.base_ms).unwrap_or(0));
            Box::pin(tokio::time::sleep_until(self.start + after))
        }
    }

    /// What a paced round gave: its rows, and the wall time of each upgrade and of each connection, `GET`s too, that
    /// the replay relays counted, sorted.
    pub(super) struct Paced {
        pub(super) checked: Checked,
        pub(super) upgrades_ms: Vec<i64>,
        pub(super) opens_ms: Vec<i64>,
        pub(super) ids: Vec<i32>,
    }

    /// `relays` replay relays that answer `EOSE`, each on a host and an address of its own, registered in `db` with no
    /// round yet, so all are due at once; the checks of the round `[started, finished)` with the table paced at `gap`,
    /// from the wall time `base_ms`. The paused clock moves to the next turn only while each check in flight waits for
    /// one: every relay that upgraded has sent its `EOSE`, and the relays with no upgrade yet and those whose `GET` is
    /// due after its 20 s (`GETS` at most) sleep in the pace of the table, as many of them as the round has places
    /// (`PARALLEL`). So no open or read timeout of a check runs while the clock moves, and each open is at a turn of
    /// the pace. At the end of the round the relays that got no turn leave the pace.
    pub(super) async fn round(
        db: &TempDb,
        relays: usize,
        gap: Duration,
        base_ms: i64,
        (started, finished): (i64, i64),
    ) -> Paced {
        let mut hosts = Fixed::default();
        let mut nets: Vec<Handle> = Vec::new();
        let mut ids = Vec::new();
        for i in 0..relays {
            let ip = Ipv4Addr::new(
                127,
                1,
                u8::try_from(i / 250).unwrap(),
                u8::try_from(i % 250 + 1).unwrap(),
            );
            let net = Server::spawn_on(
                ip,
                Config {
                    corpus: Vec::new(),
                    relays: 1,
                    rate: Rate::off(),
                    hostile: Vec::new(),
                    classes: Vec::new(),
                    served_log: None,
                },
            )
            .await
            .unwrap();
            let name = format!("r{i}.paced.test");
            hosts.0.insert(name.clone(), vec![IpAddr::V4(ip)]);
            ids.push(registered(db, &format!("ws://{name}:{}", net.addr(0).port())).await);
            nets.push(net);
        }
        let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
        let store = db.store_as("census").await;
        // From here the clock is tokio's, paused, and moves only by `advance`: a blocking task that runs keeps the
        // runtime from moving it by itself (tokio::time::pause, "Preventing auto-advance").
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = held.recv();
        });
        tokio::time::pause();
        // One time, and the sleeps of the pace apart from those of the turns of a host.
        let start = Tick::now();
        let [turns, gaps] = [(); 2].map(|()| {
            Arc::new(Turns {
                start,
                base_ms,
                waits: Arc::default(),
            })
        });
        let net = Net::new(
            Guard::default(),
            hosts,
            Table::with_cdn(turns.clone(), &NetMetrics::default(), CdnRanges::default()),
            gaps.clone(),
            coordination,
            gap,
        );
        let mut checks = Checks::new(&net, STILL, None);
        let first = Instant::now();
        let gets = || -> usize {
            let made = nets.iter().map(|n| n.counters(0));
            made.map(|c| c.http.len() - c.upgrades.len()).sum()
        };
        // The time of each `GET`: that of the clock when the driver sees it, before it moves the clock.
        let mut gets_ms: Vec<i64> = Vec::new();
        let length = Duration::from_millis(u64::try_from(finished - base_ms).unwrap());
        // Beside the gaps of the hosts each open that waits for the pace sleeps to the end of the round, and each `GET`
        // to 2 min after it (docs/spec/census.md#pace, rule 6).
        let ends = [start + length, start + length + Duration::from_secs(120)];
        let drive = async {
            loop {
                tokio::task::yield_now().await;
                assert!(first.elapsed() < DEADLINE, "the paced round did not end");
                let ((paced, turn), (apart, end)) = (turns.waiting(&[]), gaps.waiting(&ends));
                let Some(next) = turn.into_iter().chain(end).min() else {
                    continue;
                };
                gets_ms.resize(gets(), turns.ms());
                let (upgraded, eoses) = nets.iter().fold((0, 0), |(u, e), n| {
                    let c = n.counters(0);
                    (u + c.upgrades.len(), e + usize::try_from(c.eoses).unwrap())
                });
                let due = (upgraded - gets_ms.len() - apart).min(GETS);
                let waits = |opens: usize| paced == (opens + due).min(PARALLEL);
                let is_past = turns.ms() >= finished;
                if upgraded == eoses && (waits(relays - upgraded) || is_past && waits(0)) {
                    // tokio fires a timer at the end of the ms of its deadline: a deadline reached that has not
                    // fired yet takes one ms more.
                    let wait = next.saturating_duration_since(Tick::now());
                    tokio::time::advance(wait.max(Duration::from_millis(1))).await;
                }
            }
        };
        let checked = tokio::select! {
            checked = checks.round(&store, turns.as_ref(), started, finished) => checked.unwrap(),
            () = drive => unreachable!(),
        };
        let mut upgrades_ms: Vec<i64> = nets
            .iter()
            .flat_map(|n| n.counters(0).upgrades)
            .map(|at| turns.unix_ms(at))
            .collect();
        upgrades_ms.sort_unstable();
        gets_ms.resize(gets(), turns.ms());
        let mut opens_ms = upgrades_ms.clone();
        opens_ms.append(&mut gets_ms);
        opens_ms.sort_unstable();
        tokio::time::resume();
        drop(hold);
        blocker.await.unwrap();
        net.write_asks().await;
        Paced {
            checked,
            upgrades_ms,
            opens_ms,
            ids,
        }
    }

    /// Registers `url` as an `active` · `unknown` relay of its own host, due at the start of the round; returns its id.
    async fn registered(db: &TempDb, url: &str) -> i32 {
        let host = bigbrotr_core::url::canonical(url)
            .unwrap()
            .host()
            .to_owned();
        db.postgres()
            .query_one(
                "WITH h AS (INSERT INTO host (name, network) VALUES ($2, 'clearnet') RETURNING id) \
                 INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) \
                 SELECT $1, 1, h.id, 'clearnet', 'active', 'unknown', now(), now(), 'seed' FROM h RETURNING id",
                &[&url, &host],
            )
            .await
            .unwrap()
            .get(0)
    }

    /// Every relay of the round, each on a host of its own, has its six rows once: `open` and `read`, both `ok`, `http`
    /// with the 101 of its upgrade, `nip11`, HTTP 404, as no relay has a document, and of its host `dns`, `ok`, and `ssl`,
    /// `skip`, as a `ws` relay has no certificate. `net` and `geo` come when the round is stored (`Checks::settle`).
    pub(super) fn all_ok(checked: &Checked, relays: usize) {
        let each: BTreeSet<(u32, String)> = checked
            .rows
            .iter()
            .map(|r| (r.host, format!("{:?}", r.kind)))
            .collect();
        assert_eq!(each.len(), checked.rows.len(), "a row is there twice");
        assert_eq!(checked.rows.len(), 6 * relays);
        for (kind, status, http) in [
            (CheckKind::Open, CheckStatus::Ok, None),
            (CheckKind::Read, CheckStatus::Ok, None),
            (CheckKind::Http, CheckStatus::Ok, Some(101)),
            (CheckKind::Nip11, CheckStatus::Fail, Some(404)),
            (CheckKind::Dns, CheckStatus::Ok, None),
            (CheckKind::Ssl, CheckStatus::Skip, None),
        ] {
            let ok = checked
                .rows
                .iter()
                .filter(|r| (r.kind, r.status, r.http_status) == (kind, status, http))
                .count();
            assert_eq!(ok, relays, "{kind:?}: {:?}", checked.rows);
        }
    }

    pub(super) fn period() -> (i64, i64) {
        (HOUR, HOUR + PERIOD)
    }

    pub(super) fn before_hour() -> (i64, i64) {
        (HOUR - PERIOD, HOUR)
    }
}

// Property: at the key 20 (the census gap of 200 ms), a round with 302 due replay relays, each on an address of its
// own, opens them, and gets their documents, at least 200 ms apart and all within 121.2 s (603 gaps of 200 ms are 120.6
// s, and a timer of tokio ends each up to 1 ms late), and every relay has its six rows once: the 200 parallel checks of
// the round never start in one second. Source of truth: docs/spec/census.md#checks (the types and their status) and
// docs/spec/census.md#pace, rule 6 (one open every ⌈4,000 / value⌉ ms, 200 ms at 20) and rule 5 (200 parallel checks),
// and the instants of the upgrades that the replay relays counted, on the test clock.
#[tokio::test]
async fn round_paced() {
    let db = TempDb::new().await;
    let gap = Duration::from_millis(200);
    let paced = pace::round(&db, 302, gap, pace::HOUR, pace::period()).await;
    pace::all_ok(&paced.checked, 302);
    let opens = &paced.opens_ms;
    assert_eq!((opens.len(), paced.upgrades_ms.len()), (604, 302));
    for pair in opens.windows(2) {
        assert!(pair[1] - pair[0] >= 200, "{pair:?}");
    }
    assert!(
        opens[603] - opens[0] <= 603 * 201,
        "{} ms",
        opens[603] - opens[0]
    );
}

/// `conns_full` in ms and `conns_day` of each relay of `ids`, by its id.
async fn counted(db: &TempDb, ids: &[i32]) -> Vec<(i32, Option<i64>, i64)> {
    db.postgres()
        .query(
            "SELECT relay_url_id, (extract(epoch FROM conns_full) * 1000)::bigint, conns_day::bigint \
             FROM relay_status WHERE relay_url_id = ANY($1) ORDER BY relay_url_id",
            &[&ids],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

// Property: at the key 1 (the census gap of 4 s), 20 relays that are due together open over the next 76 s of a round
// that is longer: no `open` or `read` row is `fail` or `skip`, and each `open` row has its `at` at its start, the instant
// of its count. The `GET` of each relay comes 20 s after its `open` at the earliest, and its row has its own `at`, the
// instant of its count in PostgreSQL. Source of truth: docs/spec/census.md#pace, rule 6 ("a check that waits is late,
// never failed", "Its row keeps the `at` of its start, the instant of its count") and rule 2 (20 s),
// docs/spec/collect.md#limits (a connection is back after 5 min); `conns_full` and `conns_day` of `relay_status`, read
// here with SQL, and the upgrade instants of the replay relays.
#[tokio::test]
async fn late_not_failed() {
    use bigbrotr_store::writer::CheckKind;

    let db = TempDb::new().await;
    let gap = Duration::from_secs(4);
    let paced = pace::round(&db, 20, gap, pace::HOUR, pace::period()).await;
    pace::all_ok(&paced.checked, 20);
    let ups = &paced.upgrades_ms;
    assert_eq!(ups.len(), 20);
    for pair in ups.windows(2) {
        assert!(pair[1] - pair[0] >= 4_000, "{pair:?}");
    }
    assert!(
        ups[19] >= pace::HOUR + 70_000,
        "the last open came too early: {ups:?}"
    );
    let counted = counted(&db, &paced.ids).await;
    assert_eq!(counted.len(), 20);
    for (relay, full, in_day) in &counted {
        assert_eq!(*in_day, 2, "relay {relay}");
        let at = |kind: CheckKind| {
            let mut rows = paced.checked.rows.iter();
            let row = rows.find(|r| r.kind == kind && r.relay == relay.cast_unsigned());
            row.unwrap().at_ms
        };
        assert_eq!(at(CheckKind::Open), pace::HOUR, "relay {relay}");
        let get = at(CheckKind::Nip11);
        assert!(get >= pace::HOUR + 20_000, "relay {relay}: at {get}");
        // Two connections are back 10 min after the first count, or 5 min after a second one that came later than that.
        let first = pace::HOUR + 300_000;
        assert_eq!(*full, Some(first.max(get) + 300_000), "relay {relay}");
    }
}

// Property: at the key 1 the round of 20 relays that are due 10 s before its end makes the opens of its 3 turns before
// that end, and their `GET`s after it. The other 17 relays get no connection and no `open`, `read`, `http` or `nip11` row,
// so they are due in the next round, and their budget is whole at the time of the count. Source of truth:
// docs/spec/census.md#pace, rule 6 ("when its round ends before its turn … it makes no connection, the budget gets it
// back"); 10 s hold the turns at 0, 4 and 8 s; the upgrades of the replay relays and `conns_full`, read here with SQL.
#[tokio::test]
async fn no_turn_in_the_round() {
    use bigbrotr_store::writer::CheckKind;

    let db = TempDb::new().await;
    let gap = Duration::from_secs(4);
    let paced = pace::round(&db, 20, gap, pace::HOUR - 10_000, pace::before_hour()).await;
    assert_eq!(paced.upgrades_ms.len(), 3, "{:?}", paced.upgrades_ms);
    assert!(paced.upgrades_ms[2] < pace::HOUR);
    assert_eq!(paced.opens_ms.len(), 6, "{:?}", paced.opens_ms);
    let relays = |kind: CheckKind| {
        let rows = paced.checked.rows.iter().filter(|r| r.kind == kind);
        let relays: BTreeSet<i32> = rows.map(|r| r.relay.cast_signed()).collect();
        relays
    };
    let opened = relays(CheckKind::Open);
    assert_eq!(opened.len(), 3);
    for kind in [CheckKind::Read, CheckKind::Http, CheckKind::Nip11] {
        assert_eq!(relays(kind), opened, "{kind:?}");
    }
    let counted = counted(&db, &paced.ids).await;
    assert_eq!(counted.len(), 20);
    for (relay, full, _) in counted {
        let is_whole = full == Some(pace::HOUR - 10_000);
        assert_eq!(
            is_whole,
            !opened.contains(&relay),
            "relay {relay}: {full:?}"
        );
    }
}

// Property: `bigbrotr census` reads its file and its seed list as `config check` does. A seed list with a URL that the
// URL rules refuse, or `new_connections_per_second = 0`, makes it exit 2 with the rule of `config check` on stderr,
// and it reaches nothing: no metrics port, no census lock, no seed row, no connection to a relay of its seed list.
// With 5 its start line logs the census gap of 800 ms; with `relays = "discovered"` the seed list of its release
// enters as candidates and the census validates them: the two replay relays that answer `EOSE` become `active` relays
// with a `validated` log row, and the one that answers HTTP 502 stays a candidate with one attempt and its reason.
// The validation dials each seed once; each further dial is a check of a relay, counted in the shared budget.
// Source of truth: docs/spec/census.md#pace, rule 6 (⌈4,000 / 5⌉ = 800 ms) and rule 2 (every census connection counts
// in the budget), docs/spec/config.md#resources (the key from 1 to 1,000), docs/spec/census.md#url-rules (no
// userinfo), #sources, #validation and #life-cycle (the first round of an `unknown` relay: "as soon as possible"), and
// docs/EXIT.md#run (the registry of a run, built through validation); the rows and the replay counters read
// here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_paced_and_seeded() {
    use bigbrotr_replay::{Config, Hostile, Rate, Refusal, Server};
    use common::role::{RELAYS_AT, hosts, urls};

    let db = TempDb::new().await;
    let net = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 2,
            rate: Rate::off(),
            hostile: vec![Hostile::Refuse(Refusal::Upgrade {
                status: 502,
                retry_after_s: None,
                headers: Vec::new(),
            })],
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let seeds = urls(&net);
    let list = seed_list(&format!("{}-replay-seeds.txt", db.name()), &seeds);
    // The canary dials its pool at each round boundary, which can fall inside the test: with a relay of its own, each
    // dial of a seed is one of the census.
    let canary = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let pool = urls(&canary);
    let with_key = |value: u32| {
        let config = file(
            &format!("{}-discovered-{value}.toml", db.name()),
            &format!(
                "[collect]\nrelays = \"discovered\"\n[resources]\nmemory = \"8GB\"\nnew_connections_per_second = {value}\n\
                 [census]\ncanary = {pool:?}\n"
            ),
        );
        let mut env = env(&db);
        for (key, v) in &mut env {
            match *key {
                "BIGBROTR_CONFIG" => *v = config.display().to_string(),
                "BIGBROTR_SEEDS" => *v = list.display().to_string(),
                _ => {}
            }
        }
        env.push(("BB_TEST_HOSTS", hosts(&[seeds.as_slice(), &pool].concat())));
        env
    };
    let upgrades = || {
        (0..3)
            .map(|i| net.counters(i).upgrades.len())
            .sum::<usize>()
    };
    let candidates = || async {
        db.postgres()
            .query_one("SELECT count(*) FROM candidate", &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
    };

    // A seed list with a line that the URL rules refuse: `config check` refuses the list, so nothing enters.
    let bad = seed_list(
        &format!("{}-bad-seeds.txt", db.name()),
        &["wss://user@bad.example.net".to_owned()],
    );
    let mut bad_env = with_key(5);
    for (key, v) in &mut bad_env {
        if *key == "BIGBROTR_SEEDS" {
            *v = bad.display().to_string();
        }
    }
    let refused = bigbrotr(&["census"], &bad_env);
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert_eq!(refused.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("URL rules"), "{stderr}");
    assert_eq!(holder(&db).await, None);
    assert_eq!((candidates().await, upgrades()), (0, 0));

    let refused = bigbrotr(&["census"], &with_key(0));
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert_eq!(refused.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("new_connections_per_second"), "{stderr}");
    assert!(!stderr.contains("metrics endpoints listen"), "{stderr}");
    assert_eq!(holder(&db).await, None);
    assert_eq!((candidates().await, upgrades()), (0, 0));

    let role = Role::role("census", &with_key(5), &[], Stdio::null());
    started(&role).await;
    let log = role.log();
    let start: serde_json::Value =
        serde_json::from_str(log.lines().find(|l| l.contains("census starts")).unwrap()).unwrap();
    assert_eq!(start["gap_ms"], 800, "{start}");
    let state = || async {
        db.postgres()
            .query(
                "SELECT r.url, r.state || ' ' || r.health || ' ' || r.discovered_source, \
                   (SELECT count(*) FROM relay_state_log l WHERE l.relay_url_id = r.id AND l.reason = 'validated') \
                 FROM relay_url r ORDER BY r.url",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1), r.get::<_, i64>(2)))
            .collect::<Vec<_>>()
    };
    until("the seeds are validated", || async {
        assert!(!role.ended(), "the census ended:\n{}", role.log());
        let tried: i64 = db
            .postgres()
            .query_one("SELECT count(*) FROM candidate WHERE attempts > 0", &[])
            .await
            .unwrap()
            .get(0);
        state().await.len() == 2 && tried == 1
    })
    .await;
    let canonical = |i: usize| {
        bigbrotr_core::url::canonical(&seeds[i])
            .unwrap()
            .as_str()
            .to_owned()
    };
    // The first round reads the registry beside the validation pass, so it can check a seed that has just become a
    // relay. The budget counts a check before its dial: the dials are read first, so no count is missing.
    let dials: Vec<usize> = (0..3).map(|i| net.counters(i).upgrades.len()).collect();
    for (i, dials) in dials.into_iter().enumerate() {
        let checks: i64 = db
            .postgres()
            .query_one(
                "SELECT coalesce(sum(s.conns_day), 0)::bigint FROM relay_status s JOIN relay_url r ON r.id = s.relay_url_id \
                 WHERE r.url = $1",
                &[&canonical(i)],
            )
            .await
            .unwrap()
            .get(0);
        assert!(
            (1..=1 + usize::try_from(checks).unwrap()).contains(&dials),
            "seed {i}: {dials} dials, one of its validation and {checks} counted checks"
        );
    }
    assert_eq!(
        state().await,
        [
            (canonical(0), "active unknown seed".to_owned(), 1),
            (canonical(1), "active unknown seed".to_owned(), 1),
        ]
    );
    let left = db
        .postgres()
        .query_one(
            "SELECT url, attempts, last_reason, status, discovered_source FROM candidate",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            left.get::<_, String>(0),
            left.get::<_, i16>(1),
            left.get::<_, Option<String>>(2),
            left.get::<_, String>(3),
            left.get::<_, String>(4),
        ),
        (
            canonical(2),
            1,
            Some("http 502".to_owned()),
            "waiting".to_owned(),
            "seed".to_owned()
        )
    );
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
}

/// The key file `name` with the secret of 32 times `byte` in hex, as the user of the test, mode 0600.
fn key_file(name: &str, byte: u8) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = file(name, &format!("{}\n", hex::encode([byte; 32])));
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    path
}

// Property: a census with an identity key and a probe key, publishing and the write probe on, writes its probe event with
// the probe key to a relay whose time of the day comes, to no relay that is not in the registry, and reads it back. Its
// log holds the npub of both keys, and neither secret in any form: hex, nsec or the list of its bytes.
// Source of truth: docs/spec/census.md#write-probe and #keys; NIP-19 by `bigbrotr_core`, whose
// own tests hold the vectors; the events that the replay relays received.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_not_logged() {
    use bigbrotr_core::RelayId;
    use bigbrotr_core::nip19::{Input, encode};
    use bigbrotr_core::sign::Signer;
    use bigbrotr_replay::{Config, Rate, Server};
    use common::role::{RELAYS_AT, hosts, urls};

    const IDENTITY: u8 = 0x5e;
    const PROBE: u8 = 0x6d;
    const DAY_MS: i64 = 24 * 3_600_000;
    const AFTER_CHECKS_MS: i64 = 15 * 60_000;

    let db = TempDb::new().await;
    let net = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 4,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let urls = urls(&net);
    // The id of a relay gives the time of its probe. Three times come one after the other, so a slow start of the census
    // misses the first ones only.
    let of = Installation::read(db.store()).await.unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let now = i64::try_from(now.as_millis()).unwrap();
    for (relay, after_s) in [(0, 30), (1, 70), (2, 110)] {
        let due = now + after_s * 1_000;
        let id = (1..=i32::MAX.unsigned_abs())
            .find(|id| {
                let start = of.offset(RelayId(*id), DAY_MS) + AFTER_CHECKS_MS;
                (start - due).rem_euclid(DAY_MS) < 5_000
            })
            .unwrap();
        let url = bigbrotr_core::url::canonical(&urls[relay]).unwrap();
        db.postgres()
            .execute(
                "WITH h AS (INSERT INTO host (name, network) VALUES ($1, 'clearnet') RETURNING id) \
                 INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) OVERRIDING SYSTEM VALUE \
                 SELECT $2, $3, 1, h.id, 'clearnet', 'active', 'up', now(), now(), 'seed' FROM h",
                &[&url.host(), &id.cast_signed(), &url.as_str()],
            )
            .await
            .unwrap();
    }
    let config = file(
        &format!("{}-keys.toml", db.name()),
        &format!(
            "[collect]\nrelays = {:?}\n[resources]\nmemory = \"8GB\"\n[census]\ncanary = [{:?}]\n\
             write_probe = true\n[census.publish]\nenabled = true\nrelays = [{:?}]\n",
            &urls[..3],
            urls[3],
            urls[3]
        ),
    );
    let key = |name: &str, byte| {
        let path = key_file(&format!("{}-{name}", db.name()), byte);
        path.display().to_string()
    };
    let mut env = env(&db);
    env.retain(|(k, _)| *k != "BIGBROTR_CONFIG");
    env.extend([
        ("BIGBROTR_CONFIG", config.display().to_string()),
        ("BIGBROTR_IDENTITY_KEY_FILE", key("identity", IDENTITY)),
        ("BIGBROTR_PROBE_KEY_FILE", key("probe", PROBE)),
        ("BB_TEST_HOSTS", hosts(&urls)),
    ]);
    let role = Role::role("census", &env, &[], Stdio::null());
    started(&role).await;
    until("the probe event is read back", || async {
        assert!(!role.ended(), "the census ended:\n{}", role.log());
        (0..3).any(|i| {
            let relay = net.counters(i);
            // The read-back asks by the id of the event.
            relay.events.first().is_some_and(|e| {
                let ids = |r: &bigbrotr_replay::Req| {
                    let of = |f: &bigbrotr_replay::Filter| f.ids.as_deref() == Some(&[e.id][..]);
                    r.filters.iter().any(of)
                };
                relay.reqs.iter().any(ids)
            })
        })
    })
    .await;
    let signer = |byte| Signer::from_secret([byte; 32]).unwrap();
    for i in 0..3 {
        for e in net.counters(i).events {
            assert_eq!(e.pubkey, signer(PROBE).public_key());
        }
    }
    // The relay of the publication can have the own events of a first judged round, and never a probe event.
    assert!(net.counters(3).events.iter().all(|e| e.kind.0 != 30_078));
    let (status, log) = role.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    for byte in [IDENTITY, PROBE] {
        let npub = encode(&Input::Author(signer(byte).public_key()));
        assert!(log.contains(&npub), "{npub} is not in the log:\n{log}");
        let bytes = format!("{byte}, {byte}, {byte}");
        for secret in [hex::encode([byte; 8]), "nsec1".to_owned(), bytes] {
            let found = log.to_lowercase().contains(&secret);
            assert!(!found, "a secret is in the log");
        }
    }
}

// Property (`own_events::retry_same_bytes` and `own_events::signer_is_identity` of the role): the census sends the own
// events of its signing key alone, `identity_key` or the key of `key_file`. An event whose relay is down is tried and
// stays; after a SIGKILL a new census sends it once, with the same id and bytes. The events of the other key do not go
// out: they leave the table when a census with the publication starts. With the key and the relays but `enabled = false`, none does, and the publish relay gets no connection
// (`own_events::enable_rule`, `restore::no_send_until_on`). Source of truth: docs/spec/nip66.md#own-events and #enable;
// the events signed here with `core::sign` and the ones that the replay relay received.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn own_events_after_a_kill() {
    use bigbrotr_census::own::signed;
    use bigbrotr_core::Kind;
    use bigbrotr_core::sign::{Signer, Template};
    use bigbrotr_replay::{Config, Rate, Server};
    use bigbrotr_store::pg::rows::own_events::{OwnEvent, Publication};
    use common::role::{RELAYS_AT, hosts, urls};

    const IDENTITY: u8 = 0x5e;
    const OTHER: u8 = 0x71;

    let db = TempDb::new().await;
    let config = Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_on(RELAYS_AT, config).await.unwrap();
    let urls = urls(&net);
    let out = bigbrotr_core::url::canonical(&urls[0]).unwrap();
    let mut events = Vec::new();
    for byte in [IDENTITY, OTHER] {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let template = Template {
            created_at: now - 60,
            kind: Kind(30_166),
            tags: vec![vec!["d".to_owned(), "wss://a/".to_owned()]],
            content: String::new(),
        };
        let signer = Signer::from_secret([byte; 32]).unwrap();
        let addr = "30166:wss://a/".to_owned();
        events.push(signed(
            Publication::Nip66,
            &signer,
            template,
            addr,
            Some(28_800),
        ));
    }
    let put = async |event: &OwnEvent| {
        let relays = [out.as_str().to_owned()];
        assert!(db.store().put_own_event(event, &relays).await.unwrap());
    };
    for event in &events {
        put(event).await;
    }
    let key = |name: &str, byte| {
        let path = key_file(&format!("{}-{name}", db.name()), byte);
        path.display().to_string()
    };
    let (identity, other) = (key("identity", IDENTITY), key("other", OTHER));
    let role = |name: &str, enabled: bool, key_file: &str| {
        let config = file(
            &format!("{}-{name}.toml", db.name()),
            &format!(
                "[collect]\nrelays = [{0:?}]\n[resources]\nmemory = \"8GB\"\n[census]\ncanary = [{0:?}]\n\
                 [census.publish]\nenabled = {enabled}\nrelays = [{1:?}]\n{key_file}",
                urls[1], urls[0]
            ),
        );
        let mut env = env(&db);
        env.retain(|(k, _)| *k != "BIGBROTR_CONFIG");
        env.extend([
            ("BIGBROTR_CONFIG", config.display().to_string()),
            ("BIGBROTR_IDENTITY_KEY_FILE", identity.clone()),
            ("BB_TEST_HOSTS", hosts(&urls)),
        ]);
        Role::role("census", &env, &[], Stdio::null())
    };
    // The tries of the send of each event, and whether it is done; `None`: the event left the table.
    let sends = async || -> Vec<Option<(i16, bool)>> {
        let mut out = Vec::new();
        for event in &events {
            let sql = "SELECT attempts, sent_at IS NOT NULL FROM own_event_send WHERE event = $1";
            let row = db.postgres().query_opt(sql, &[&&event.id[..]]).await;
            out.push(row.unwrap().map(|row| (row.get(0), row.get(1))));
        }
        out
    };
    let received = || -> Vec<Vec<u8>> {
        let events = net.counters(0).events;
        events.iter().map(bigbrotr_core::Event::to_json).collect()
    };

    let off = role("off", false, "");
    until("the census connects to its own relay", || async {
        assert!(!off.ended(), "{}", off.log());
        !net.counters(1).upgrades.is_empty()
    })
    .await;
    assert_eq!(off.term().await.0.code(), Some(0));
    assert_eq!(net.counters(0).upgrades.len(), 0);
    assert_eq!(sends().await, [Some((0, false)); 2]);

    net.kill(0).await;
    let first = role("identity", true, "");
    until("the event is tried", || async {
        assert!(!first.ended(), "{}", first.log());
        sends().await[0] == Some((1, false))
    })
    .await;
    first.kill();
    net.restart(0).await.unwrap();
    // The time of the next try has come.
    db.postgres()
        .execute(
            "UPDATE own_event_send SET next_try_at = now() WHERE attempts > 0",
            &[],
        )
        .await
        .unwrap();
    let second = role("identity", true, "");
    until("the event is sent", || async {
        assert!(!second.ended(), "{}", second.log());
        sends().await[0] == Some((2, true))
    })
    .await;
    assert_eq!(second.term().await.0.code(), Some(0));
    assert_eq!(received(), [events[0].event.clone()]);
    assert_eq!(sends().await, [Some((2, true)), None]);

    put(&events[1]).await;
    let third = role("key-file", true, &format!("key_file = {other:?}\n"));
    until("the event of the other key is sent", || async {
        assert!(!third.ended(), "{}", third.log());
        sends().await == [None, Some((1, true))]
    })
    .await;
    assert_eq!(third.term().await.0.code(), Some(0));
    let both: Vec<Vec<u8>> = events.iter().map(|e| e.event.clone()).collect();
    assert_eq!(received(), both);
}
