//! `bigbrotr collect` as a process, against replay relays on loopback and the engines of compose.yaml
//! (docs/spec/collect.md#role, #start-stop-crash, docs/spec/flow.md#path). The record is read with the SQL of this
//! file, written from the rules of docs/spec/data.md and docs/spec/cli.md#doctor, never with product code.
//!
//! Every wait is on an event: a row in an engine, a line of the role's log, the exit of the process. A wait that
//! never ends fails the test at its deadline.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_replay::{Config, Rate};
use bigbrotr_store::testkit::TempDb;

mod common;

const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";
/// The deadline of a wait: far above what each wait takes, so only a lost event reaches it.
const DEADLINE: Duration = Duration::from_secs(180);
/// A clean stop ends within 30 s (docs/spec/collect.md#start-stop-crash).
const CLEAN_STOP: Duration = Duration::from_secs(30);

/// One `bigbrotr collect` process with the lines of its stderr.
struct Collect {
    child: Child,
    log: Arc<Mutex<Vec<String>>>,
    /// The end of stderr: the process has ended.
    ended: Arc<AtomicBool>,
}

impl Collect {
    /// Starts collect on the test pair of `db` with the relays `urls`. ClickHouse is reached as the user `collect`,
    /// the writer user of an installation (docs/spec/code.md#isolation).
    fn start(db: &TempDb, urls: &[String]) -> Collect {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .arg("collect")
            .env("BIGBROTR_CONFIG", config(db, urls))
            .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
            .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(db, "collect"))
            .env("BIGBROTR_POSTGRES_URL", postgres_url(db))
            .env("BB_TEST_HOSTS", hosts(urls))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let ended = Arc::new(AtomicBool::new(false));
        let (sink, end) = (Arc::clone(&log), Arc::clone(&ended));
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
            end.store(true, Ordering::Relaxed);
        });
        Collect { child, log, ended }
    }

    fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().join("\n")
    }

    /// Lines of the log that hold `text`.
    fn count(&self, text: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains(text))
            .count()
    }

    /// Sends SIGTERM and waits for the exit, at most `CLEAN_STOP`.
    async fn term(mut self) -> (ExitStatus, String) {
        let sent = Command::new("kill")
            .args(["-TERM", &self.pid().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let first = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                // The reader thread ends at the end of the pipe; the last lines are in by then or soon after.
                return (status, self.log());
            }
            assert!(
                first.elapsed() < CLEAN_STOP,
                "no exit {CLEAN_STOP:?} after SIGTERM; log:\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// SIGKILL: the unclean stop of a crash.
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// The resident memory of the process, in kB (`VmRSS` of /proc).
    fn rss_kb(&self) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.pid())).unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }
}

impl Drop for Collect {
    fn drop(&mut self) {
        // A failed test leaves no process behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The URLs of the replay relays by names that the URL rules accept: relay `i` is `r<i>.replay.test` (RFC 6761
/// reserves `.test`), one host each, so the per-host budgets of `net::addr` hold one relay.
fn urls(net: &bigbrotr_replay::Handle) -> Vec<String> {
    (0..net.urls().len())
        .map(|i| format!("ws://r{i}.replay.test:{}", net.addr(i).port()))
        .collect()
}

/// `BB_TEST_HOSTS` for `urls`: each name at 127.0.0.1, where the replay server listens.
fn hosts(urls: &[String]) -> String {
    let names: Vec<String> = urls
        .iter()
        .map(|u| format!("{}=127.0.0.1", canonical(u).unwrap().host()))
        .collect();
    names.join(",")
}

/// A file with the relays and a memory whose collect share holds 20 relays, in the target folder of the tests.
fn config(db: &TempDb, urls: &[String]) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("collect");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.toml", db.name()));
    let list: Vec<String> = urls.iter().map(|u| format!("\"{u}\"")).collect();
    std::fs::write(
        &path,
        format!(
            "[collect]\nrelays = [{}]\n\n[resources]\nmemory = \"8GB\"\n",
            list.join(", ")
        ),
    )
    .unwrap();
    path
}

/// The ClickHouse URL of the test pair as `user`, with the password of the engine URL (docs/spec/code.md#isolation).
fn clickhouse_url(db: &TempDb, user: &str) -> String {
    let base = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let (scheme, rest) = base.split_once("://").unwrap();
    let (_, at) = rest.split_once('@').unwrap();
    format!(
        "{scheme}://{user}:{}@{}/{}",
        db.clickhouse_password(),
        at.trim_end_matches('/'),
        db.name()
    )
}

fn postgres_url(db: &TempDb) -> String {
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name())
}

/// Replay relays with no stored event and no live rate but `Handle::publish`, or `rate` a second each.
async fn replay(relays: usize, corpus: Vec<Event>, rate: Rate) -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays,
        rate,
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap()
}

/// Polls `probe` until it holds; the deadline names `what`.
async fn wait_until<F, Fut>(what: &str, c: &Collect, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let first = Instant::now();
    while !probe().await {
        assert!(
            !c.ended(),
            "collect ended before: {what}; log:\n{}",
            c.log()
        );
        assert!(
            first.elapsed() < DEADLINE,
            "not reached in {DEADLINE:?}: {what}; log:\n{}",
            c.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn count(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// W: the `w` of the `batch` row of collect with the highest epoch, in Unix milliseconds; 0 before any.
async fn w_ms(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT coalesce((SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch \
             WHERE writer = 'collect' ORDER BY epoch DESC LIMIT 1), 0)",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

async fn epochs(db: &TempDb) -> i64 {
    db.postgres()
        .query_one("SELECT count(*) FROM batch WHERE writer = 'collect'", &[])
        .await
        .unwrap()
        .get(0)
}

/// The registry id of each replay relay, by its index.
async fn relay_ids(db: &TempDb, net: &bigbrotr_replay::Handle) -> Vec<u32> {
    let rows = db
        .postgres()
        .query("SELECT url, id FROM relay", &[])
        .await
        .unwrap();
    let by_url: HashMap<String, i32> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    urls(net)
        .iter()
        .map(|u| u32::try_from(by_url[canonical(u).unwrap().as_str()]).unwrap())
        .collect()
}

/// The (event, relay) pairs of the live sightings, the id in hex.
async fn live_pairs(db: &TempDb) -> BTreeSet<(String, u32)> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)), relay FROM sightings WHERE method = 'live'")
        .fetch_all::<(String, u32)>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The six invariants of `doctor/1` (docs/spec/cli.md#doctor), each from its rule in docs/spec/data.md.
async fn invariants(db: &TempDb) -> Vec<(&'static str, u64)> {
    let w = w_ms(db).await;
    let ch = |sql: &'static str| count(db, sql);
    let sessions_beyond_data: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE status != 'open' AND toUnixTimestamp64Milli(ended) > ?")
        .bind(w)
        .fetch_one()
        .await
        .unwrap();
    let pg = db.postgres();
    // v0.1 writes no history cursor; a live cursor never passes W.
    let cursors: i64 = pg
        .query_one(
            "SELECT count(*) FROM cursor WHERE stream = 'history' OR pos > $1",
            &[&w],
        )
        .await
        .unwrap()
        .get(0);
    // The value n of `session_id` gives the ids 1000 n to 1000 n + 999; a sequence is behind when its next value is
    // not above the largest id in ClickHouse.
    let (relay_next, session_next): (i64, i64) = {
        let row = pg
            .query_one(
                "SELECT (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM relay_id_seq), \
                        (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM session_id)",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    let relay_max = count(db, "SELECT toUInt64(max(id)) FROM relays").await;
    let session_max = count(db, "SELECT max(id) FROM sessions").await;
    let behind = u64::from(i128::from(relay_next) <= i128::from(relay_max))
        + u64::from(i128::from(session_next) * 1000 <= i128::from(session_max));
    vec![
        (
            "sightings_without_event",
            ch("SELECT count() FROM (SELECT DISTINCT created_at, id FROM sightings) \
                WHERE (created_at, id) NOT IN (SELECT created_at, id FROM events)")
            .await,
        ),
        (
            "events_without_sighting",
            ch("SELECT count() FROM (SELECT DISTINCT created_at, id FROM events) \
                WHERE (created_at, id) NOT IN (SELECT created_at, id FROM sightings)")
            .await,
        ),
        ("sessions_beyond_data", sessions_beyond_data),
        ("cursors_beyond_acknowledged", u64::try_from(cursors).unwrap()),
        (
            "relays_missing_in_clickhouse",
            ch("SELECT uniqExact(relay) FROM (SELECT relay FROM sightings UNION ALL SELECT relay FROM sessions) \
                WHERE relay NOT IN (SELECT id FROM relays)")
            .await,
        ),
        ("identity_sequences_behind_data", behind),
    ]
}

/// `bigbrotr doctor --json` on the test pair, as the admin user of the engine URL: every invariant of `doctor/1` is 0,
/// and doctor exits 0 (with warnings, such as the stopped role; 3 with an invariant above 0, docs/spec/cli.md#doctor).
fn assert_doctor_zero(db: &TempDb) {
    let ch = std::env::var("BB_TEST_CLICKHOUSE").unwrap_or_else(|_| CLICKHOUSE.to_owned());
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["doctor", "--json"])
        .env_remove("BIGBROTR_CONFIG")
        .env(
            "BIGBROTR_CLICKHOUSE_URL",
            format!("{}/{}", ch.trim_end_matches('/'), db.name()),
        )
        .env("BIGBROTR_POSTGRES_URL", postgres_url(db))
        .output()
        .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "doctor --json: {e}; stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let invariants = &doc["invariants"];
    let values: Vec<u64> = invariants
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_u64().unwrap())
        .collect();
    assert_eq!(values.len(), 6, "{invariants}");
    assert!(values.iter().all(|&v| v == 0), "{invariants}");
    assert_eq!(out.status.code(), Some(0), "{doc}");
}

fn assert_invariants_zero(found: &[(&str, u64)], log: &str) {
    let broken: Vec<_> = found.iter().filter(|(_, n)| *n > 0).collect();
    assert!(
        broken.is_empty(),
        "invariants above 0: {broken:?}; log:\n{log}"
    );
}

/// A fixed pseudo-random sequence (splitmix64), so a failure repeats.
struct Draw(u64);

impl Draw {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((z ^ (z >> 31)) % u64::try_from(below).unwrap()).unwrap()
    }
}

/// Every replay relay has its live session open in the record: the relay sent `EOSE`, so what it pushes from now
/// is a live copy (docs/spec/collect.md#live).
async fn live_open(db: &TempDb, c: &Collect, relays: u64) {
    wait_until("every relay has its live session open", c, || async {
        count(
            db,
            "SELECT count() FROM sessions FINAL WHERE method = 'live' AND status = 'open'",
        )
        .await
            == relays
    })
    .await;
}

// Property: the record of a run holds each copy that the relays pushed after EOSE as one live sighting of that relay,
// no other live sighting, and after a clean stop every invariant of doctor/1 is 0, in `doctor --json` and in SQL.
// Source of truth: the push list of the replay server; the invariant rules of docs/spec/cli.md#doctor in SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_record_is_complete() {
    let db = TempDb::new().await;
    let net = replay(20, Vec::new(), Rate::off()).await;
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 20).await;

    let mut draw = Draw(508);
    for event in synthetic(2_000) {
        let mut relays: Vec<usize> = (0..20).collect();
        let n = 1 + draw.next(20);
        for i in 0..n {
            let j = i + draw.next(20 - i);
            relays.swap(i, j);
        }
        for &r in &relays[..n] {
            net.publish(r, event.clone());
        }
    }
    let ids = relay_ids(&db, &net).await;
    let pushed: BTreeSet<(String, u32)> = net
        .pushed()
        .iter()
        .map(|p| (hex::encode(p.id.0), ids[p.relay]))
        .collect();
    assert!(pushed.len() > 2_000 * 5, "{}", pushed.len());
    let want = u64::try_from(pushed.len()).unwrap();
    wait_until("every pushed copy is a live sighting", &c, || async {
        count(
            &db,
            "SELECT count() FROM (SELECT DISTINCT id, relay FROM sightings WHERE method = 'live')",
        )
        .await
            >= want
    })
    .await;

    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(live_pairs(&db).await, pushed);
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE status = 'open'"
        )
        .await,
        0
    );
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a second collect on the same database exits 1 with the line of docs/spec/collect.md#role, and the first
// one runs on.
// Source of truth: docs/spec/collect.md#role (the lock and its message), docs/spec/cli.md#exit-codes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_instance_exits_1() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let first = Collect::start(&db, &urls(&net));
    wait_until("the first collect commits an epoch", &first, || async {
        epochs(&db).await > 0
    })
    .await;

    let second = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("collect")
        .env("BIGBROTR_CONFIG", config(&db, &urls(&net)))
        .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
        .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(&db, "collect"))
        .env("BIGBROTR_POSTGRES_URL", postgres_url(&db))
        .env("BB_TEST_HOSTS", hosts(&urls(&net)))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert_eq!(second.status.code(), Some(1), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|l| l.contains("another collect holds this database")),
        "{stderr}"
    );

    let before = epochs(&db).await;
    wait_until("the first collect goes on", &first, || async {
        epochs(&db).await > before
    })
    .await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

// Property: SIGTERM while every relay floods ends collect with exit 0, no open session, and every session closed at
// or before W of the last committed epoch, which is the end of the last session.
// Source of truth: docs/spec/collect.md#start-stop-crash (clean stop) and #live (clean stop row); the `batch` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_is_clean() {
    let db = TempDb::new().await;
    let net = replay(4, synthetic(5_000), Rate::live(500.0)).await;
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 4).await;
    wait_until("the flood is in the record", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await > 2_000
    })
    .await;

    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE status = 'open'"
        )
        .await,
        0
    );
    let w = w_ms(&db).await;
    let last_end: i64 = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(max(ended)) FROM sessions FINAL")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(w, last_end, "log:\n{log}");
    let live: Vec<(String, i64)> = db
        .clickhouse()
        .query(
            "SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL WHERE method = 'live'",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(live.len(), 4);
    assert!(
        live.iter().all(|(s, ended)| s == "ok" && *ended <= w),
        "{live:?}"
    );
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: after SIGKILL, the next start closes every session that was open as `interrupted` at W of the last
// acknowledged epoch (at its start, if it started after W), and the invariants stay 0.
// Source of truth: docs/spec/collect.md#start-stop-crash (start step 3.1); the `batch` rows before the restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_9_then_restart() {
    let db = TempDb::new().await;
    let net = replay(4, synthetic(2_000), Rate::live(100.0)).await;
    let first = Collect::start(&db, &urls(&net));
    live_open(&db, &first, 4).await;
    wait_until("live copies are in the record", &first, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await > 200
    })
    .await;
    first.kill();

    let w = w_ms(&db).await;
    let open: Vec<(u64, i64)> = db
        .clickhouse()
        .query(
            "SELECT id, toUnixTimestamp64Milli(started) FROM sessions FINAL WHERE status = 'open'",
        )
        .fetch_all()
        .await
        .unwrap();
    assert!(open.len() >= 4, "{open:?}");

    let second = Collect::start(&db, &urls(&net));
    let before = epochs(&db).await;
    wait_until("the second collect commits an epoch", &second, || async {
        epochs(&db).await > before
    })
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    for (id, started) in open {
        let (status, ended): (String, i64) = db
            .clickhouse()
            .query("SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL WHERE id = ?")
            .bind(id)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(status, "interrupted", "session {id}");
        assert_eq!(ended, started.max(w), "session {id}");
    }
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE status = 'open'"
        )
        .await,
        0
    );
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a writer that ClickHouse refuses stops the reads of every actor, so the memory of collect stays under
// 2 × its value at the first acknowledged epoch while the relays push far more than that; when the grant returns,
// every pushed copy is in the record.
// Source of truth: docs/spec/flow.md#path (steps 3 and 7: a full queue stops the actor); /proc VmRSS; the push list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_channel_stops_reads() {
    const PUSHED: usize = 100_000;
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let events = synthetic(PUSHED + 10);
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let start_kb = c.rss_kb();

    db.revoke_insert("events").await;
    for e in &events[..10] {
        net.publish(0, e.clone());
    }
    // Six refused commits: the waits between them (0.1 s doubling) pass 2 s, so the next epoch is due and the chain
    // reads no row until the sealed one is acknowledged.
    let refused = "epoch not acknowledged";
    wait_until("six refused commits", &c, || async {
        c.count(refused) >= 6
    })
    .await;
    for (i, e) in events[10..].iter().enumerate() {
        net.publish(i % 2, e.clone());
    }
    // Two more refused commits, 8 s: the actors read until the channels are full.
    wait_until("two more refused commits", &c, || async {
        c.count(refused) >= 8
    })
    .await;
    let stalled_kb = c.rss_kb();
    assert!(
        stalled_kb < 2 * start_kb,
        "RSS {stalled_kb} kB at the stall, {start_kb} kB at start"
    );

    db.grant_insert("events").await;
    let ids = relay_ids(&db, &net).await;
    let pushed: BTreeSet<(String, u32)> = net
        .pushed()
        .iter()
        .map(|p| (hex::encode(p.id.0), ids[p.relay]))
        .collect();
    let want = u64::try_from(pushed.len()).unwrap();
    wait_until("every pushed copy is in the record", &c, || async {
        count(
            &db,
            "SELECT count() FROM (SELECT DISTINCT id, relay FROM sightings WHERE method = 'live')",
        )
        .await
            >= want
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(live_pairs(&db).await, pushed);
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}
