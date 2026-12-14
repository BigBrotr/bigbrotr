//! `bigbrotr collect` as a process, against replay relays on loopback and the engines of compose.yaml
//! (docs/spec/collect.md#role, #start-stop-crash, docs/spec/flow.md#path). The record is read with the SQL of this
//! file, written from the rules of docs/spec/data.md and docs/spec/cli.md#doctor, never with product code. The process
//! and its waits: `common::role`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::net::TcpListener;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use bigbrotr_core::url::canonical;
use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::testkit::TempDb;

mod common;

use common::role::{
    Collect, DEADLINE, clickhouse_admin_url, clickhouse_url, count, env, epochs, live_open,
    postgres_url, replay, urls, wait_until,
};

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
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["doctor", "--json"])
        .env_remove("BIGBROTR_CONFIG")
        .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(db))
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
        .envs(env(&db, &urls(&net)))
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

/// Waits until no connection of another process is open on the test pair and ClickHouse runs no query of another
/// user in it. A process killed by SIGKILL leaves the requests it had sent: an engine still runs them, so a `batch`
/// row or an `events` part can land after the process has ended.
async fn engines_quiet(db: &TempDb) {
    let first = Instant::now();
    loop {
        let pg: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let ch: u64 = db
            .clickhouse()
            .query("SELECT count() FROM system.processes WHERE current_database = ? AND user != currentUser()")
            .bind(db.name())
            .fetch_one()
            .await
            .unwrap();
        if pg == 0 && ch == 0 {
            return;
        }
        assert!(
            first.elapsed() < DEADLINE,
            "the engines still serve the killed process: {pg} PostgreSQL connections, {ch} ClickHouse queries"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// Property: after SIGKILL, the next start closes every session that was open as `interrupted` at W of the last
// acknowledged epoch (at its start, if it started after W), and once the relays have pushed every event again the
// invariants are 0. Until #1219, a restart asks no gap, so an event whose body the killed process wrote without
// its sightings (docs/spec/data.md, "a crash between the two steps can leave a few") gets its sighting only from a
// later copy.
// Source of truth: docs/spec/collect.md#start-stop-crash (start step 3.1); the `batch` rows after the killed
// process's last request ended; the push list of the replay server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_9_then_restart() {
    const CORPUS: usize = 500;
    let db = TempDb::new().await;
    // Each relay pushes the whole corpus once in 5 s.
    let net = replay(4, synthetic(CORPUS), Rate::live(100.0)).await;
    let first = Collect::start(&db, &urls(&net));
    live_open(&db, &first, 4).await;
    wait_until("live copies are in the record", &first, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await > 200
    })
    .await;
    first.kill();
    engines_quiet(&db).await;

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
    // The sessions of the killed process stay `open` until the repair: only a session of the second process counts.
    let killed: Vec<u64> = open.iter().map(|(id, _)| *id).collect();
    wait_until("every relay has a live session of the second collect open", &second, || async {
        db.clickhouse()
            .query("SELECT count() FROM sessions FINAL WHERE method = 'live' AND status = 'open' AND id NOT IN ?")
            .bind(&killed)
            .fetch_one::<u64>()
            .await
            .unwrap()
            == 4
    })
    .await;
    // Every push from now reaches an open live session: its row is in the record, so its EOSE came before.
    let since = tokio::time::Instant::now();
    let after = || {
        net.pushed()
            .into_iter()
            .filter(|p| p.at >= since)
            .collect::<Vec<_>>()
    };
    wait_until("the relays push every event again", &second, || async {
        after()
            .iter()
            .map(|p| p.id.0)
            .collect::<BTreeSet<_>>()
            .len()
            == CORPUS
    })
    .await;
    let ids = relay_ids(&db, &net).await;
    let again: BTreeSet<(String, u32)> = after()
        .iter()
        .map(|p| (hex::encode(p.id.0), ids[p.relay]))
        .collect();
    wait_until(
        "the copies pushed again are in the record",
        &second,
        || async { live_pairs(&db).await.is_superset(&again) },
    )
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

/// `bigbrotr health collect` with the environment `env`.
fn health(env: &[(&str, String)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["health", "collect"])
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .output()
        .unwrap()
}

/// The exit code and the stderr lines of a `health` run that printed nothing on stdout.
fn not_ready(out: &Output) -> (Option<i32>, Vec<String>) {
    assert!(out.stdout.is_empty(), "{out:?}");
    let stderr = String::from_utf8(out.stderr.clone()).unwrap();
    (
        out.status.code(),
        stderr.lines().map(str::to_owned).collect(),
    )
}

// Property: before collect starts, `health collect` exits 1; beside a running collect it exits 0, with nothing on
// stdout and stderr, once an epoch has W.
// Source of truth: docs/spec/cli.md#short-commands (`health <role>`: nothing when ready, one line when not; 0 ready,
// 1 not ready); the `batch` rows that collect writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_ready_once_an_epoch_has_w() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let env = env(&db, &urls(&net));
    let (code, lines) = not_ready(&health(&env));
    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(lines.len(), 1, "{lines:?}");

    let c = Collect::start(&db, &urls(&net));
    let mut last = None;
    wait_until("health collect exits 0", &c, || {
        let out = health(&env);
        let ok = out.status.code() == Some(0);
        last = Some(out);
        async move { ok }
    })
    .await;
    let out = last.unwrap();
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    assert!(epochs(&db).await > 0);
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

// Property: with no collect, no `batch` row gives exit 1 and one line at once; a `batch` row whose `w` is 31 s old
// gives exit 1 and one line with its age in ms, at least 31,000.
// Source of truth: docs/spec/collect.md#start-stop-crash (ready: the last epoch acknowledged in the last 30 s); the
// `batch` row written by this SQL with the clock of PostgreSQL, which is the clock of this host.
#[tokio::test]
async fn health_old_w_is_not_ready() {
    let db = TempDb::new().await;
    let env = env(&db, &[]);
    let (code, lines) = not_ready(&health(&env));
    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(lines.len(), 1, "{lines:?}");

    db.postgres()
        .execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (1, 'collect', now() - interval '31 s', 0, 0, 0)",
            &[],
        )
        .await
        .unwrap();
    let (code, lines) = not_ready(&health(&env));
    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let age: u64 = lines[0]
        .split_once("W is ")
        .and_then(|(_, rest)| rest.split_once(" ms old"))
        .map(|(ms, _)| ms.replace(',', "").parse().unwrap())
        .unwrap_or_else(|| panic!("no age: {lines:?}"));
    assert!(age >= 31_000, "{lines:?}");
}

// Property: a PostgreSQL URL on a closed port gives exit 1 and one stderr line that names the engine: one try, since
// a retry would log one more line (the warning of collect's start path).
// Source of truth: docs/spec/cli.md#short-commands (`health`: 1 not reachable, one line with the reason); a port of
// this host where nothing listens.
#[tokio::test]
async fn health_engine_down_is_not_ready() {
    let db = TempDb::new().await;
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let env = vec![
        ("BIGBROTR_CLICKHOUSE_URL", clickhouse_url(&db, "collect")),
        (
            "BIGBROTR_POSTGRES_URL",
            format!("postgres://bigbrotr:bigbrotr@127.0.0.1:{closed}/postgres"),
        ),
    ];
    let (code, lines) = not_ready(&health(&env));
    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("PostgreSQL"), "{lines:?}");
    // The line never holds an engine URL: it can hold a password.
    assert!(!lines[0].contains("bigbrotr:bigbrotr"), "{lines:?}");
}
