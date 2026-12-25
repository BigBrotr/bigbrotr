//! `bigbrotr collect` as a process, against replay relays on loopback and the engines of compose.yaml
//! (docs/spec/collect.md#role, #start-stop-crash, docs/spec/flow.md#path). The record is read with the SQL of this
//! file, written from the rules of docs/spec/data.md and docs/spec/cli.md#doctor, never with product code. The process
//! and its waits: `common::role`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::net::{IpAddr, TcpListener, ToSocketAddrs};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::{sized_at, synthetic, synthetic_at};
use bigbrotr_replay::{Filter, Hostile, Rate, Refusal};
use bigbrotr_store::testkit::TempDb;

#[path = "collect/admit.rs"]
mod admit;
#[path = "collect/chain.rs"]
mod chain;
mod common;
#[path = "collect/evidence.rs"]
mod evidence;
#[path = "collect/flow.rs"]
mod flow;
#[path = "collect/history.rs"]
mod history;
#[path = "collect/live.rs"]
mod live;
#[path = "collect/memory.rs"]
mod memory;
#[path = "collect/pause.rs"]
mod pause;
#[path = "collect/real.rs"]
mod real;
#[path = "collect/relays.rs"]
mod relays;
#[path = "collect/restored.rs"]
mod restored;
#[path = "collect/served.rs"]
mod served;
#[path = "collect/start.rs"]
mod start;
#[path = "collect/stop.rs"]
mod stop;

use common::role::{
    Collect, DEADLINE, clickhouse_admin_url, clickhouse_url, count, epochs, hosts, live_open,
    postgres_url, recent, replay, urls, wait_until,
};

/// The environment of `common::role::env` with `since = "none"` in its file. These tests check the live part of
/// collect: with history on, a process starts history sessions at its first credit (docs/spec/flow.md#history-start),
/// and its rows would depend on the time the test takes.
fn env(db: &TempDb, urls: &[String]) -> Vec<(&'static str, String)> {
    let mut env = common::role::env(db, urls);
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap();
            let path = value.replace(".toml", "-live.toml");
            std::fs::write(
                &path,
                file.replacen("[collect]\n", "[collect]\nsince = \"none\"\n", 1),
            )
            .unwrap();
            *value = path;
        }
    }
    env
}

/// collect on the relays `urls` with the environment of `env`, stdout to null.
fn live_only(db: &TempDb, urls: &[String]) -> Collect {
    Collect::spawn(&env(db, urls), &[], std::process::Stdio::null())
}

/// `live_only` with a governor tick of 2 s, not 10 s (`BB_TEST_TICK`, docs/spec/code.md#replay), for a test that waits for
/// a pause. The wait of a paused role before its first read is as short, so a test in which this process resumes ends
/// the pause only after `lock_free`, or by a prune, which goes on only once it read the lock free.
fn live_only_ticking(db: &TempDb, urls: &[String]) -> Collect {
    let mut env = env(db, urls);
    env.push(("BB_TEST_TICK", "2".to_owned()));
    Collect::spawn(&env, &[], std::process::Stdio::null())
}

/// Waits until the process has ended by itself, then reads its exit: a SIGTERM to a process that has exited and is
/// not yet reaped is delivered to nothing, and `term` reaps it.
async fn exited(c: Collect) -> (std::process::ExitStatus, String) {
    let first = Instant::now();
    while !c.ended() {
        assert!(
            first.elapsed() < DEADLINE,
            "collect did not end; log:\n{}",
            c.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    c.term().await
}

/// Waits until no session holds the collect lock: the connection of the lock closed with the writer of `c`, and its
/// backend ends a moment later. A take before that end is `CollectLocked` (exit 1).
async fn lock_free(db: &TempDb, c: &Collect) {
    wait_until("no session holds the collect lock", c, || async {
        holders(db, COLLECT).await.is_empty()
    })
    .await;
}

/// W: the highest `w` of the `batch` rows of the live lane, in Unix milliseconds; 0 before any. Not the `w` of the
/// newest row: an epoch sealed before the first watermark of a process has `w` 0 and confirms no live row
/// (docs/spec/collect.md#live, "a W of 0 writes nothing").
async fn w_ms(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT coalesce((extract(epoch FROM max(w)) * 1000)::bigint, 0) FROM batch WHERE writer = 'live'",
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

/// The (event, relay) pairs of the sightings of `method`, the id in hex.
async fn pairs(db: &TempDb, method: &str) -> BTreeSet<(String, u32)> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)), relay FROM sightings WHERE method = ?")
        .bind(method)
        .fetch_all::<(String, u32)>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The (event, relay) pair of each event of `events` at each relay of `relays`, the id in hex.
fn copies(events: &[Event], relays: &[u32]) -> BTreeSet<(String, u32)> {
    events
        .iter()
        .flat_map(|e| relays.iter().map(|&r| (hex::encode(e.id.0), r)))
        .collect()
}

/// `calls` × `per` signed events with seconds from `end` − `per` − `calls` + 1 to `end` − 1: `calls` runs of
/// `fixtures::synthetic_at`, one base each, so the ids differ, and a short span holds more events than one run.
fn signed_before(end: u64, calls: u64, per: usize) -> Vec<Event> {
    (0..calls)
        .flat_map(|k| synthetic_at(per, end - u64::try_from(per).unwrap() - k))
        .collect()
}

/// The filters with `since` that replay relay `r` got, over every connection: the gap `REQ`s. The live `REQ` has
/// `limit` 0 and no `since`, and a replay relay honours `limit` 0, so collect never sends it again with `since`.
fn gap_reqs(net: &bigbrotr_replay::Handle, r: usize) -> Vec<Filter> {
    net.counters(r)
        .reqs
        .into_iter()
        .flat_map(|q| q.filters)
        .filter(|f| f.since.is_some())
        .collect()
}

/// The `since` of a gap from W in ms: W − 120 s in whole seconds (docs/spec/collect.md#live, "Recovery after a gap").
fn gap_since(w_ms: i64) -> u64 {
    u64::try_from(w_ms.div_euclid(1000) - 120).unwrap()
}

/// A `req` session row: relay, filter, `started` and `ended` in ms, status, `t_from`, `t_to`.
type ReqSession = (u32, String, i64, i64, String, u64, u64);

/// The `req` sessions of the record whose final row is in.
async fn closed_req_sessions(db: &TempDb) -> Vec<ReqSession> {
    db.clickhouse()
        .query(
            "SELECT relay, filter, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended), toString(status), \
             t_from, t_to FROM sessions FINAL WHERE method = 'req' AND status != 'open' ORDER BY relay, started",
        )
        .fetch_all()
        .await
        .unwrap()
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
    let cursors: i64 = pg
        .query_one("SELECT count(*) FROM cursor WHERE pos > $1", &[&w])
        .await
        .unwrap()
        .get(0);
    // The value n of `session_id` gives the ids 1000 n to 1000 n + 999; a sequence is behind when its next value is
    // not above the largest id in ClickHouse.
    let (relay_next, session_next, import_next): (i64, i64, i64) = {
        let row = pg
            .query_one(
                "SELECT (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM relay_id_seq), \
                        (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM session_id), \
                        (SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END FROM import_id)",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    let relay_max = count(db, "SELECT toUInt64(max(id)) FROM relays").await;
    let session_max = count(db, "SELECT max(id) FROM sessions").await;
    let import_max = count(
        db,
        "SELECT toUInt64(max(n)) FROM (SELECT max(id) AS n FROM imports UNION ALL SELECT max(src) FROM sightings)",
    )
    .await;
    let behind = u64::from(i128::from(relay_next) <= i128::from(relay_max))
        + u64::from(i128::from(session_next) * 1000 <= i128::from(session_max))
        + u64::from(i128::from(import_next) <= i128::from(import_max));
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

/// `bigbrotr doctor --json` on the test pair, as the admin user of the engine URL: its document and its exit code.
fn doctor(db: &TempDb) -> (serde_json::Value, Option<i32>) {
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
    (doc, out.status.code())
}

/// Every invariant of `doctor/1` is 0, and doctor exits 0 (with warnings, such as the stopped role; 3 with an invariant
/// above 0, docs/spec/cli.md#doctor).
fn assert_doctor_zero(db: &TempDb) {
    let (doc, code) = doctor(db);
    let invariants = &doc["invariants"];
    let values: Vec<u64> = invariants
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_u64().unwrap())
        .collect();
    assert_eq!(values.len(), 6, "{invariants}");
    assert!(values.iter().all(|&v| v == 0), "{invariants}");
    assert_eq!(code, Some(0), "{doc}");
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
// no other live sighting, and after a clean stop (exit 0, after the stop wrote the last snapshot of each actor, whose
// live socket ended, into its relay status row) every invariant of doctor/1 is 0, in `doctor --json` and in SQL. The
// events have their seconds in the 2,000 s before the test reads the clock, so in the current or the previous month,
// both hot: the epoch after each copy writes it. Why: a cold month goes out at 8,192 rows or after 300 s
// (docs/spec/flow.md#epoch, "Hot and cold months"), so the copies of a cold month that come after its last full
// buffer wait 300 s, past the hang guard of the wait.
// Source of truth: the push list of the replay server; the invariant rules of docs/spec/cli.md#doctor in SQL;
// docs/spec/flow.md#status.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_record_is_complete() {
    const EVENTS: usize = 2_000;
    let db = TempDb::new().await;
    let net = replay(20, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 20).await;

    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut draw = Draw(508);
    for event in synthetic_at(EVENTS, now_s - u64::try_from(EVENTS).unwrap()) {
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
    assert!(pushed.len() > EVENTS * 5, "{}", pushed.len());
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
    // The stop writes the last snapshot of each actor into its relay status row: its live socket ended, rate 0.
    let rates: Vec<Option<f32>> = db
        .postgres()
        .query("SELECT live_rate FROM relay_status", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(rates, vec![Some(0.0); 20], "log:\n{log}");
    assert_eq!(pairs(&db, "live").await, pushed);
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
    let first = live_only(&db, &urls(&net));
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

// Property: collect with a wrong ClickHouse password exits 2 at once with the problem that every command prints, and
// does not wait for an engine that answers. Source of truth: docs/spec/cli.md#exit-codes (2: a retry without a change
// fails again); the engine of compose.yaml, which refuses the password.
#[tokio::test]
async fn refused_login_exits_2() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let mut env = env(&db, &urls(&net));
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CLICKHOUSE_URL" {
            *value = value.replacen(&format!(":{}@", db.clickhouse_password()), ":wrong-pw@", 1);
        }
    }
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("collect")
        .envs(env)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("ClickHouse refused the login"), "{stderr}");
    assert!(!stderr.contains("collect tries again"), "{stderr}");
    assert!(!stderr.contains("wrong-pw"), "{stderr}");
}

/// "bbcollec", the collect lock of docs/spec/collect.md#role. The session of each lane of a running collect holds it.
const COLLECT: i64 = 0x6262_636f_6c6c_6563;
/// "bblalive" and "bblabulk": the lock that the session of one lane alone holds (docs/spec/data.md#postgresql).
const LANES: [(&str, i64); 2] = [
    ("live", 0x6262_6c61_6c69_7665),
    ("bulk", 0x6262_6c61_6275_6c6b),
];

/// The pids of the backends that hold the advisory lock `key` of the test database. A bigint advisory key is in
/// `pg_locks` as `classid`, its high half, and `objid`, its low half, with `objsubid` 1 (PostgreSQL manual, "Advisory
/// Locks").
async fn holders(db: &TempDb, key: i64) -> BTreeSet<i32> {
    db.postgres()
        .query(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = $1",
            &[&key],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The pids of the sessions of both lanes of `c`, once each one holds the collect lock.
async fn lock_sessions(db: &TempDb, c: &Collect) -> BTreeSet<i32> {
    wait_until("both lanes hold the collect lock", c, || async {
        holders(db, COLLECT).await.len() == 2
    })
    .await;
    holders(db, COLLECT).await
}

/// Ends the backends `pids`, in one statement.
async fn end_sessions(db: &TempDb, pids: &BTreeSet<i32>) {
    let pids: Vec<i32> = pids.iter().copied().collect();
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM unnest($1::integer[]) AS pid",
            &[&pids],
        )
        .await
        .unwrap();
}

/// Takes the collect lock on the test's own connection, with no wait, as another process does; false: it is held.
async fn try_lock(db: &TempDb) -> bool {
    db.postgres()
        .query_one("SELECT pg_try_advisory_lock($1)", &[&COLLECT])
        .await
        .unwrap()
        .get(0)
}

/// The pid of the test's own connection.
async fn own_pid(db: &TempDb) -> i32 {
    db.postgres()
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0)
}

/// Ends every backend of the test database but the test's own (the engine stays up); returns how many.
async fn end_backends(db: &TempDb) -> usize {
    db.postgres()
        .query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap()
        .len()
}

/// The value of the sequence `session_id`; 0 before its first `nextval`.
async fn session_blocks(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM session_id",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

// Property: every PostgreSQL connection of collect ended by pg_terminate_backend, three times, the engine up: each
// time a new backend of collect holds the collect lock and collect goes on, at the end with a session of each lane. The
// first block of session ids is taken
// only after the ends (no relay answers before them), and gives the live sessions of both relays, which are written;
// a copy pushed then is a live sighting; a second collect exits 1 with the line of collect.md#role; SIGTERM ends with
// exit 0 and no open session; the log names neither the id nor the author of the pushed event.
// Source of truth: `pg_locks` and `pg_stat_activity`; the sequence `session_id` (docs/spec/collect.md#sessions);
// docs/spec/collect.md#role; the push list of the replay server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backends_ended_lock_taken_again() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    net.kill(0).await;
    net.kill(1).await;
    let c = live_only(&db, &urls(&net));
    wait_until(
        "collect holds the lock and starts its actors",
        &c,
        || async { !holders(&db, COLLECT).await.is_empty() && c.count("collect starts") == 1 },
    )
    .await;
    for round in 1..=3 {
        let before = holders(&db, COLLECT).await;
        assert!(end_backends(&db).await >= 1, "round {round}");
        wait_until("a new backend holds the collect lock", &c, || async {
            let now = holders(&db, COLLECT).await;
            !now.is_empty() && now.is_disjoint(&before)
        })
        .await;
    }
    let sessions = lock_sessions(&db, &c).await;
    assert_eq!(session_blocks(&db).await, 0);

    net.restart(0).await.unwrap();
    net.restart(1).await.unwrap();
    live_open(&db, &c, 2).await;
    assert_eq!(session_blocks(&db).await, 1);
    let event = recent(1).remove(0);
    net.publish(0, event.clone());
    wait_until("the pushed copy is a live sighting", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await >= 1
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
        stderr.contains("another collect holds this database"),
        "{stderr}"
    );
    assert_eq!(holders(&db, COLLECT).await, sessions);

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
    assert_eq!(holders(&db, COLLECT).await, BTreeSet::new());
    for nostr in [hex::encode(event.id.0), hex::encode(event.pubkey.0)] {
        assert!(!log.contains(&nostr), "log:\n{log}");
    }
}

// Property: a second collect started while the PostgreSQL connections of the first are ended: exactly one of them
// exits 1, the other one goes on, holds the collect lock with a session of each lane, and stops with exit 0. The second
// one says that another collect holds the database; the first one says that too, or that another collect changed the
// database, when the second has let its sole hold of the start go. Source of truth: docs/spec/collect.md#role and
// #collect-fence; `pg_locks`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_collect_in_the_gap_one_holds() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let old = lock_sessions(&db, &first).await;
    assert!(end_backends(&db).await >= 2);
    let second = live_only(&db, &urls(&net));
    let started = Instant::now();
    while !first.ended() && !second.ended() {
        assert!(started.elapsed() < DEADLINE, "neither collect ended");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let fenced =
        "collect lost its lock session while a prune or another collect changed the database";
    let (ended, survivor, changed) = if first.ended() {
        (first, second, Some(fenced))
    } else {
        (second, first, None)
    };
    let (status, log) = ended.term().await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert!(
        log.contains("another collect holds this database")
            || changed.is_some_and(|line| log.contains(line)),
        "log:\n{log}"
    );
    wait_until("the other collect holds the lock", &survivor, || async {
        let now = holders(&db, COLLECT).await;
        now.len() == 2 && now.is_disjoint(&old)
    })
    .await;
    assert!(!survivor.ended());
    let (status, log) = survivor.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(holders(&db, COLLECT).await, BTreeSet::new());
}

// Property: while one of the two lock sessions of collect is gone, whichever it is, the other one holds the collect
// lock: a process that asks for the lock all the time never gets it, a second collect that starts then exits 1 with the
// line of collect.md#role, and the first one opens the session again and goes on: each lane acknowledges a later epoch.
// Source of truth: docs/spec/collect.md#role; the keys of docs/spec/data.md#postgresql in `pg_locks`;
// `pg_try_advisory_lock` on the test's own connection; the `batch` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_lock_session_lost_lets_no_other_in() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    for (lane, key) in LANES {
        let both = lock_sessions(&db, &c).await;
        let lost = holders(&db, key).await;
        assert_eq!(lost.len(), 1, "{lane}");
        let stays = &both - &lost;
        end_sessions(&db, &lost).await;
        let second = live_only(&db, &urls(&net));
        wait_until("the lane holds its lock again", &c, || async {
            assert!(!try_lock(&db).await, "{lane}: the lock was free");
            assert!(holders(&db, COLLECT).await.is_superset(&stays), "{lane}");
            let now = holders(&db, key).await;
            !now.is_empty() && now.is_disjoint(&lost)
        })
        .await;
        let newest: i64 = db
            .postgres()
            .query_one("SELECT max(epoch) FROM batch", &[])
            .await
            .unwrap()
            .get(0);
        wait_until("each lane acknowledges a later epoch", &c, || async {
            let later = "SELECT count(DISTINCT writer) FROM batch WHERE epoch > $1";
            let row = db.postgres().query_one(later, &[&newest]).await.unwrap();
            row.get::<_, i64>(0) == 2
        })
        .await;
        let (status, log) = exited(second).await;
        assert_eq!(status.code(), Some(1), "{lane}; log:\n{log}");
        assert!(
            log.contains("another collect holds this database"),
            "{lane}; log:\n{log}"
        );
    }
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(holders(&db, COLLECT).await, BTreeSet::new());
}

// Property: another process that takes the collect lock in the gap after both lock sessions of collect ended:
// collect exits 1 with the line of collect.md#role, with no clean stop and no `batch` row after the take, and the other
// process keeps the lock. When collect takes it first, the other one is refused and collect goes on.
// Source of truth: docs/spec/collect.md#role; `pg_locks`; `pg_try_advisory_lock` on the test's own connection; the
// `batch` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lock_taken_in_the_gap_ends_collect() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let old = lock_sessions(&db, &c).await;
    // The rival is the test's own connection, open before the end, so it asks at once.
    let rival = own_pid(&db).await;
    end_sessions(&db, &old).await;
    let rival_won = loop {
        if try_lock(&db).await {
            break true;
        }
        if !holders(&db, COLLECT).await.is_subset(&old) {
            break false;
        }
    };
    if rival_won {
        let before = epochs(&db).await;
        let first = Instant::now();
        while !c.ended() {
            assert!(
                first.elapsed() < DEADLINE,
                "collect did not end; log:\n{}",
                c.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(1), "log:\n{log}");
        assert!(
            log.contains("another collect holds this database"),
            "log:\n{log}"
        );
        assert!(!log.contains("collect stopped"), "log:\n{log}");
        assert_eq!(holders(&db, COLLECT).await, BTreeSet::from([rival]));
        assert_eq!(epochs(&db).await, before);
    } else {
        assert!(!try_lock(&db).await);
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
    }
}

// Property: while another backend holds the collect lock and PostgreSQL refuses new connections, collect commits no
// epoch: it sends its epoch again and again, and `batch` gets no row. A SIGTERM then runs no clean stop without the
// lock: once PostgreSQL takes connections again, collect finds the lock held, exits 1 with the line of
// collect.md#role, writes no `batch` row and no "collect stopped" line, and the other backend keeps the lock.
// Source of truth: the `batch` rows (an epoch is acknowledged by its row, docs/spec/data.md#write-chain);
// docs/spec/collect.md#role; `pg_try_advisory_lock` on the test's own connection, open before the end;
// `ALLOW_CONNECTIONS` of the PostgreSQL manual (no new connection to the database), on the test database only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_epoch_while_another_holds_the_lock() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let old = lock_sessions(&db, &c).await;
    let own = own_pid(&db).await;
    db.allow_connections(false).await;
    end_sessions(&db, &old).await;
    while !try_lock(&db).await {}
    let before = epochs(&db).await;
    let refused = c.count("epoch not acknowledged");
    // Either collect sends its epoch again twice, or it wrote a `batch` row without the lock.
    wait_until("collect sends its epoch again, twice", &c, || async {
        c.count("epoch not acknowledged") >= refused + 2 || epochs(&db).await > before
    })
    .await;
    assert_eq!(epochs(&db).await, before);

    let sent = Command::new("kill")
        .args(["-TERM", &c.pid().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    db.allow_connections(true).await;
    let first = Instant::now();
    while !c.ended() {
        assert!(
            first.elapsed() < DEADLINE,
            "collect did not end; log:\n{}",
            c.log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert!(
        log.contains("another collect holds this database"),
        "log:\n{log}"
    );
    assert!(!log.contains("collect stopped"), "log:\n{log}");
    assert_eq!(epochs(&db).await, before);
    assert_eq!(holders(&db, COLLECT).await, BTreeSet::from([own]));
}

// Property: SIGTERM while every relay floods ends collect with exit 0, no open session, and every session closed at
// or before W of the last committed epoch, which is the end of the last session.
// Source of truth: docs/spec/collect.md#start-stop-crash (clean stop) and #live (clean stop row); the `batch` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_is_clean() {
    let db = TempDb::new().await;
    let net = replay(4, synthetic(5_000), Rate::live(500.0)).await;
    let c = live_only(&db, &urls(&net));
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
// acknowledged epoch (at its start, if it started after W) and asks each relay one gap `REQ` from that W − 120 s. The
// corpus is signed at run time, so it falls in that gap: every event of it, and so every body that the kill left
// without its sightings (docs/spec/data.md, "a crash between the two steps can leave a few") and every event that the
// relays pushed while collect was stopped, has a `req` sighting of each relay from the gap answers, with no second
// push; the invariants are 0.
// Source of truth: docs/spec/collect.md#start-stop-crash (start steps 3.1 and 6) and #live ("Recovery after a gap":
// events of the gap get method `req`); the `batch` rows after the killed process's last request ended; the corpus
// that each replay relay holds and its `REQ` log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_9_then_restart() {
    let db = TempDb::new().await;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // 400 events with seconds from 39 s to 1 s before now: inside the gap of the restart while W − 120 s is at or
    // before the first of them, which the test checks.
    let corpus = signed_before(now_s, 20, 20);
    let first_s = corpus.iter().map(|e| e.created_at).min().unwrap();
    // Each relay pushes the whole corpus once in 4 s.
    let net = replay(4, corpus.clone(), Rate::live(100.0)).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 4).await;
    // W > 0 too: the epochs before the first watermark are sealed with `w` 0, and a W of 0 asks no gap.
    wait_until("live copies and a W are in the record", &first, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await > 200
            && w_ms(&db).await > 0
    })
    .await;
    first.kill();
    let stopped = tokio::time::Instant::now();
    engines_quiet(&db).await;

    let w = w_ms(&db).await;
    assert!(
        gap_since(w) <= first_s,
        "the corpus starts before the gap: W {w} ms, first second {first_s}"
    );
    let open: Vec<(u64, i64)> = db
        .clickhouse()
        .query(
            "SELECT id, toUnixTimestamp64Milli(started) FROM sessions FINAL WHERE status = 'open'",
        )
        .fetch_all()
        .await
        .unwrap();
    assert!(open.len() >= 4, "{open:?}");

    // The stop must miss copies, or the gap has nothing to bring back. A relay pushes once in 10 ms and the four tick
    // together, and the stop can be shorter: wait for a push after the kill before the restart.
    let first_poll = Instant::now();
    while !net.pushed().iter().any(|p| p.at >= stopped) {
        assert!(
            first_poll.elapsed() < DEADLINE,
            "no copy was pushed while collect was stopped"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let second = live_only(&db, &urls(&net));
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
    wait_until("every relay has answered its gap", &second, || async {
        closed_req_sessions(&db).await.len() == 4
    })
    .await;
    for r in 0..4 {
        let gaps = gap_reqs(&net, r);
        assert_eq!(gaps.len(), 1, "relay {r}: {gaps:?}");
        assert_eq!(gaps[0].since, Some(gap_since(w)), "relay {r}");
    }
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let ids = relay_ids(&db, &net).await;
    let req = pairs(&db, "req").await;
    // Every copy that a relay pushed while collect was stopped, and every body that the kill left without its
    // sightings, is a pair of the corpus, so the equality covers both.
    assert_eq!(req, copies(&corpus, &ids));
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

// Property: a first start asks no gap. On a new database, and on one whose `batch` rows of collect all have `w` 0
// beside an import's row with a recent `w`, each relay gets the live `REQ` (`limit` 0) and no `REQ` with `since`, the
// record holds no `req` session, and each live `pos` is missing or NULL by SQL while the live sessions run and after
// they end at the clean stop; after it every invariant of doctor/1 is 0.
// Source of truth: docs/spec/collect.md#start-stop-crash (step 6: the gap starts at W − 120 s) and #live; W is the
// receive time up to which every live row of collect is confirmed, so `w` 0 confirms none (an epoch sealed before
// the first watermark), and `batch.writer` names the writer (docs/spec/data.md, `batch`); the `REQ` log of the replay
// server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_start_asks_no_gap() {
    for zero_w in [false, true] {
        let db = TempDb::new().await;
        if zero_w {
            db.postgres()
                .batch_execute(
                    "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES \
                     (1, 'live', to_timestamp(0), 0, 0, 0), (2, 'live', to_timestamp(0), 0, 0, 0), \
                     (3, 'import:1', now(), 0, 0, 0)",
                )
                .await
                .unwrap();
        }
        let net = replay(2, Vec::new(), Rate::off()).await;
        let c = live_only(&db, &urls(&net));
        live_open(&db, &c, 2).await;
        let ids = relay_ids(&db, &net).await;
        assert_eq!(live_pos(&db, &ids).await, [None, None], "zero_w {zero_w}");
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        assert_eq!(live_pos(&db, &ids).await, [None, None], "zero_w {zero_w}");

        // The clean stop wrote the open row of every session that the process started.
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE method = 'req'"
            )
            .await,
            0,
            "zero_w {zero_w}"
        );
        // The class probe (docs/spec/collect.md#class) sends requests of its own, none with `since`.
        for r in 0..2 {
            let reqs = net.counters(r).reqs;
            assert!(
                reqs.iter().any(|q| q.sub == "live"),
                "zero_w {zero_w}, relay {r}"
            );
            for q in reqs {
                assert!(
                    q.filters.iter().all(|f| f.since.is_none()),
                    "zero_w {zero_w}, relay {r}: {q:?}"
                );
                if q.sub == "live" {
                    // Which kinds a list has is the property of `live::new_kind_joins_the_list`.
                    let mut filters = q.filters;
                    let kinds = filters[0].kinds.take();
                    assert!(kinds.is_some_and(|k| k.contains(&bigbrotr_core::Kind(1))));
                    let live = Filter {
                        limit: Some(0),
                        ..Filter::default()
                    };
                    assert_eq!(filters, [live], "zero_w {zero_w}, relay {r}");
                }
            }
        }
        assert_invariants_zero(&invariants(&db).await, &log);
        assert_doctor_zero(&db);
    }
}

// Property: after a clean stop, the next start asks each relay one gap `REQ` with `since` = W − 120 s, W of the last
// acknowledged epoch before the restart, and `until` = the time of the request, at or after W, + 900 s; its `req`
// session names that window in its filter. Every event that the relays got while collect was stopped with `created_at`
// in that window (signed at run time, its first second included, and one dated 600 s ahead) has a `req` sighting of
// each relay, and the answer of each gap counts them; an event before the gap (one second before it, and a corpus of
// 2023) has no sighting. After a clean stop every invariant of doctor/1 is 0. ClickHouse is reached as the user
// `collect` (`common::role::env`). Source of truth: docs/spec/collect.md#start-stop-crash (step 6) and #live ("Recovery
// after a gap": events of the gap get method `req`); NIP-01 (`since` includes its second); W read from the `batch` rows
// with the SQL of this file before the restart; the events published to the replay relays and their `REQ` log;
// docs/spec/collect.md#sessions (the `filter` holds the skipped kinds as closed runs) and #levels (ephemeral kinds
// 20000 to 29999 are `skip` by default, and `live_only` runs with the default policy).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_asks_gap_from_w() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let w = w_ms(&db).await;
    assert!(w > 0);
    for r in 0..2 {
        assert_eq!(gap_reqs(&net, r), [], "a first start asks no gap");
    }
    let w_s = u64::try_from(w.div_euclid(1000)).unwrap();
    // In the gap: 100 events with seconds from W − 18 s to W, one at its first second, and one dated ahead.
    let mut inside = signed_before(w_s + 1, 10, 10);
    inside.extend(synthetic_at(1, gap_since(w)));
    inside.extend(synthetic_at(
        1,
        u64::try_from(start::now_ms()).unwrap() / 1_000 + 600,
    ));
    let mut outside = synthetic(50);
    outside.extend(synthetic_at(1, gap_since(w) - 1));
    for e in inside.iter().chain(&outside) {
        net.publish(0, e.clone());
        net.publish(1, e.clone());
    }

    let second = live_only(&db, &urls(&net));
    wait_until("every relay has answered its gap", &second, || async {
        closed_req_sessions(&db).await.len() == 2
    })
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let ids = relay_ids(&db, &net).await;
    let sessions = closed_req_sessions(&db).await;
    let rows = gap_rows(&db).await;
    for (r, id) in ids.iter().enumerate() {
        let gaps = gap_reqs(&net, r);
        assert_eq!(gaps.len(), 1, "relay {r}: {gaps:?}");
        let (since, until) = (gaps[0].since.unwrap(), gaps[0].until.unwrap());
        assert_eq!(since, gap_since(w), "relay {r}");
        assert!(until - AHEAD_S >= w_s, "relay {r}: until {until}, W {w_s}");
        let (_, filter, started, ..) = sessions.iter().find(|s| s.0 == *id).unwrap();
        // The row names the list of the kinds that the relay was asked.
        let asked = gaps[0].kinds.as_ref().unwrap();
        let listed: String = db
            .clickhouse()
            .query("SELECT name FROM kind_lists FINAL WHERE kinds = ?")
            .bind(asked.iter().map(|k| k.0).collect::<Vec<u16>>())
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(
            filter,
            &format!(
                r#"{{"since":{since},"until":{until},"limit":500,"listed":"{listed}","skipped":[[20000,29999]]}}"#
            )
        );
        assert_eq!(
            until - AHEAD_S,
            u64::try_from(started.div_euclid(1000)).unwrap()
        );
        let row = rows.iter().find(|g| g.relay == *id).unwrap();
        assert_eq!(row.found, u64::try_from(inside.len()).unwrap(), "relay {r}");
    }
    assert_eq!(pairs(&db, "req").await, copies(&inside, &ids));
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM (SELECT DISTINCT id, relay, method FROM sightings)"
        )
        .await,
        u64::try_from(2 * inside.len()).unwrap()
    );
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

/// How far past its time a recovery `REQ` asks (docs/spec/collect.md#live, "Recovery after a gap").
const AHEAD_S: u64 = 900;

/// How the subscription id of each recovery `REQ` starts (docs/spec/collect.md#live, "Recovery after a gap").
const GAP: &str = "gap";

/// A relay that answers no recovery with `EOSE`, and the live `REQ`s as a normal relay: collect asks a gap only after
/// live, which waits 30 s for each `EOSE` that does not come.
const UNANSWERED_GAP: Hostile = Hostile::NoEoseOf { sub: GAP };

/// The `since` of each recovery `REQ` that replay relay `r` got, over every connection, in order: the subscriptions
/// `gap` and `gap-<n>` (docs/spec/collect.md#live, "Recovery after a gap"). A live `REQ` that replaces one whose relay
/// ignored `limit` 0 has a `since` too, and is no recovery.
fn recovery_since(net: &bigbrotr_replay::Handle, r: usize) -> Vec<Option<u64>> {
    net.counters(r)
        .reqs
        .into_iter()
        .filter(|q| q.sub.starts_with(GAP))
        .map(|q| q.filters[0].since)
        .collect()
}

/// The live `pos` of each relay of `ids` by SQL, in their order: `None` for no position, also for no cursor row.
async fn live_pos(db: &TempDb, ids: &[u32]) -> Vec<Option<i64>> {
    let rows = db
        .postgres()
        .query("SELECT relay, pos FROM cursor", &[])
        .await
        .unwrap();
    let pos: HashMap<i32, Option<i64>> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    ids.iter()
        .map(|&id| pos.get(&i32::try_from(id).unwrap()).copied().flatten())
        .collect()
}

/// The relays of `ids` that have a cursor row with no position, in their order.
async fn live_pos_null(db: &TempDb, ids: &[u32]) -> Vec<u32> {
    let rows = db
        .postgres()
        .query("SELECT relay FROM cursor WHERE pos IS NULL", &[])
        .await
        .unwrap();
    let null: Vec<i32> = rows.iter().map(|r| r.get(0)).collect();
    ids.iter()
        .copied()
        .filter(|&id| null.contains(&i32::try_from(id).unwrap()))
        .collect()
}

// Property: a stop while each relay has a gap that no recovery answered loses no part of it (from v0.2). A clean stop
// with no gap leaves each live `pos` NULL. The next start sets each `pos` to W1, the W of that stop, and while its
// recovery `REQ`s get no `EOSE` (`UNANSWERED_GAP`) each stays W1, also after W has moved on by 2 s; a kill then
// loses nothing: the third start asks each relay again from W1 − 120 s, not from the W of the kill, and the relay
// whose `pinned` the test set to p = W1 − 30 s asks from p − 120 s and gets `pos` = p. Each event with a second in
// the asked span, published while collect was stopped or while the first recovery waited, has a `req` sighting of
// each relay that asked its second after the third start, and an event before the span of a relay has none of it.
// The repair of the third start closes the recoveries that the kill left open `interrupted` with an empty window, at
// W of the kill or at p, never before their start. After a clean stop every invariant of doctor/1 is 0.
// Source of truth: docs/spec/collect.md#live ("the kept start of a gap": the `pos` statement, step 6 asks from `pos`
// − 120 s) and #start-stop-crash (steps 3.3 and 6); NIP-01 (`since` includes its second); the cursors and the
// `batch` rows read by SQL; the events the test published to the replay relays and their `REQ` log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_during_gap() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let ids = relay_ids(&db, &net).await;
    assert_eq!(
        live_pos_null(&db, &ids).await,
        ids,
        "a clean stop opens no gap"
    );
    let w1 = w_ms(&db).await;
    assert!(w1 > 0);
    let gs = gap_since(w1);
    // The relay of index 0 gets `pinned` p before the third start: its span starts 30 s before the others'.
    let p = w1 - 30_000;

    // Each set has seconds of its own, so no two events share an id.
    let stopped = synthetic_at(10, gs + 10);
    let outside_one = synthetic_at(1, gs - 1);
    let outside_both = synthetic_at(1, gap_since(p) - 1);
    for e in stopped.iter().chain(&outside_one).chain(&outside_both) {
        net.publish(0, e.clone());
        net.publish(1, e.clone());
    }
    for r in 0..2 {
        net.set_hostile(r, Some(UNANSWERED_GAP)).unwrap();
    }
    let second = live_only(&db, &urls(&net));
    wait_until("every recovery is open", &second, || async {
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE method = 'req' AND status = 'open'",
        )
        .await
            == 2
    })
    .await;
    assert_eq!(live_pos(&db, &ids).await, [Some(w1), Some(w1)]);
    let waited = synthetic_at(10, gs + 30);
    for e in &waited {
        net.publish(0, e.clone());
        net.publish(1, e.clone());
    }
    // 2 s: the W of the kill gives another second to `since`.
    wait_until("W has moved on by 2 s", &second, || async {
        w_ms(&db).await >= w1 + 2_000
    })
    .await;
    assert_eq!(live_pos(&db, &ids).await, [Some(w1), Some(w1)]);
    second.kill();
    engines_quiet(&db).await;
    let w2 = w_ms(&db).await;
    let open: Vec<(u32, String, i64)> = db
        .clickhouse()
        .query(
            "SELECT relay, filter, toUnixTimestamp64Milli(started) FROM sessions FINAL \
             WHERE method = 'req' AND status = 'open'",
        )
        .fetch_all()
        .await
        .unwrap();
    // The recoveries.
    assert!(open.len() >= 2, "{open:?}");
    // The first two seconds of the span, which a start from W2 − 120 s would not ask.
    let killed = synthetic_at(2, gs);
    assert!(gap_since(w2) >= gs + 2);
    for e in &killed {
        net.publish(0, e.clone());
        net.publish(1, e.clone());
    }
    db.postgres()
        .execute(
            "UPDATE cursor SET pinned = $1 WHERE relay = $2",
            &[&p, &i32::try_from(ids[0]).unwrap()],
        )
        .await
        .unwrap();

    // The recoveries of the third start wait too: each cursor holds the start that the statement wrote.
    let third = live_only(&db, &urls(&net));
    let mut inside: Vec<Event> = stopped;
    inside.extend(waited);
    inside.extend(killed);
    let mut want = copies(&inside, &ids);
    want.extend(copies(&outside_one, &ids[..1]));
    wait_until(
        "every event of each span has its sighting",
        &third,
        || async {
            (0..2).all(|r| recovery_since(&net, r).len() == 2)
                && pairs(&db, "req").await.is_superset(&want)
        },
    )
    .await;
    assert_eq!(live_pos(&db, &ids).await, [Some(p), Some(w1)]);
    let (status, log) = third.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    assert_eq!(
        recovery_since(&net, 0),
        [Some(gs), Some(gap_since(p))],
        "relay 0"
    );
    assert_eq!(recovery_since(&net, 1), [Some(gs), Some(gs)], "relay 1");
    assert_eq!(pairs(&db, "req").await, want);
    let sessions = closed_req_sessions(&db).await;
    for (relay, filter, started) in open {
        let s = sessions
            .iter()
            .find(|s| s.0 == relay && s.1 == filter && s.2 == started)
            .unwrap_or_else(|| panic!("{filter} {started}: {sessions:?}"));
        let closed_at = if relay == ids[0] { w2.min(p) } else { w2 };
        assert_eq!(s.4, "interrupted", "{s:?}");
        assert_eq!(s.3, started.max(closed_at), "{s:?}");
        assert_eq!(s.5, s.6, "{s:?}");
    }
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a gap that a dropped socket opened survives a stop while its recoveries get no answer. Two cuts of every
// relay (`cut_all`), the recoveries getting no `EOSE` (`UNANSWERED_GAP`) after the first: the first ends each live
// session `interrupted`, and its final row writes the live `pos` = its `ended`; the second ends the recovery that
// asked from it with no answer, and its final row keeps that `pos`. Once each `pos` is that `ended`, collect is killed
// (on a second database: stopped by SIGTERM); after the restart each relay asks its gap again from that `ended` −
// 120 s, as every recovery before it did. After a clean stop every invariant of doctor/1 is 0.
// Source of truth: docs/spec/collect.md#live ("the kept start of a gap": the start of the oldest gap that no recovery
// answered; "Recovery after a gap": every recovery of a relay asks from that start); the `ended` of the first
// `interrupted` live session of each relay and the cursors, read by SQL; the `REQ` log of the replay relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_after_live_drop() {
    for clean in [false, true] {
        let db = TempDb::new().await;
        let net = replay(2, Vec::new(), Rate::off()).await;
        let first = live_only(&db, &urls(&net));
        live_open(&db, &first, 2).await;
        let ids = relay_ids(&db, &net).await;
        for r in 0..2 {
            net.set_hostile(r, Some(UNANSWERED_GAP)).unwrap();
        }
        let recoveries = |n: usize| {
            let net = &net;
            move || async move { (0..2).all(|r| recovery_since(net, r).len() == n) }
        };
        net.cut_all().await;
        net.restore_all().await.unwrap();
        wait_until(
            "each live pos is the end of the cut session",
            &first,
            || async {
                let ended = first_drop(&db, &ids).await;
                ended.iter().all(Option::is_some) && live_pos(&db, &ids).await == ended
            },
        )
        .await;
        let ended = first_drop(&db, &ids).await;
        wait_until("every relay asks its gap", &first, recoveries(1)).await;
        net.cut_all().await;
        net.restore_all().await.unwrap();
        wait_until("every relay asks its gap again", &first, recoveries(2)).await;
        wait_until("the first recoveries are closed", &first, || async {
            closed_req_sessions(&db).await.len() == 2
        })
        .await;
        assert_eq!(live_pos(&db, &ids).await, ended, "clean {clean}");
        if clean {
            let (status, log) = first.term().await;
            assert_eq!(status.code(), Some(0), "log:\n{log}");
        } else {
            first.kill();
            engines_quiet(&db).await;
        }
        assert_eq!(live_pos(&db, &ids).await, ended, "clean {clean}");

        let second = live_only(&db, &urls(&net));
        wait_until(
            "every relay asks its gap after the restart",
            &second,
            recoveries(3),
        )
        .await;
        let (status, log) = second.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        for (r, end) in ended.iter().enumerate() {
            let since = Some(gap_since(end.unwrap()));
            assert_eq!(
                recovery_since(&net, r),
                [since; 3],
                "clean {clean}, relay {r}"
            );
        }
        assert_invariants_zero(&invariants(&db).await, &log);
        assert_doctor_zero(&db);
    }
}

/// The `ended` in ms of the first `interrupted` live session of each relay of `ids`, in their order.
async fn first_drop(db: &TempDb, ids: &[u32]) -> Vec<Option<i64>> {
    let rows: Vec<(u32, i64)> = db
        .clickhouse()
        .query(
            "SELECT relay, min(toUnixTimestamp64Milli(ended)) FROM sessions FINAL \
             WHERE method = 'live' AND status = 'interrupted' GROUP BY relay",
        )
        .fetch_all()
        .await
        .unwrap();
    ids.iter()
        .map(|id| rows.iter().find(|r| r.0 == *id).map(|r| r.1))
        .collect()
}

// Property: a recovery that the relay answers clears the kept gap start. After a cut of every relay, the recovery of
// each one gets its `EOSE`, and once its final row is in each live `pos` is NULL by SQL; a clean stop then and a
// start ask each relay its gap from the new W − 120 s, W of that stop.
// Source of truth: docs/spec/collect.md#live ("the kept start of a gap": NULL once the recovery that answered the gap
// is acknowledged; the `pos` statement) and #start-stop-crash (step 6); the cursors and the `batch` rows read by
// SQL; the `REQ` log of the replay relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answered_gap_clears_pos() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let ids = relay_ids(&db, &net).await;
    net.cut_all().await;
    net.restore_all().await.unwrap();
    // The `pos` of a drop goes NULL only when the final row of the recovery commits, after its ClickHouse step.
    wait_until("every recovery is answered", &first, || async {
        closed_req_sessions(&db).await.len() == 2 && live_pos_null(&db, &ids).await == ids
    })
    .await;
    assert!(first_drop(&db, &ids).await.iter().all(Option::is_some));
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let w = w_ms(&db).await;

    let second = live_only(&db, &urls(&net));
    wait_until("every relay asks its gap", &second, || async {
        (0..2).all(|r| recovery_since(&net, r).len() == 2)
    })
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    for (r, &id) in ids.iter().enumerate() {
        let first_since = gap_since(first_drop(&db, &[id]).await[0].unwrap());
        assert_eq!(
            recovery_since(&net, r),
            [Some(first_since), Some(gap_since(w))],
            "relay {r}"
        );
    }
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

/// A gap `req` session (its filter has `since`): relay, `since`, `until`, `started` in ms, status, `t_from`, `t_to`,
/// `found`, and the `out_of_filter` count of `rejected`.
#[derive(Debug)]
struct GapRow {
    relay: u32,
    since: u64,
    until: u64,
    started_ms: i64,
    status: String,
    t_from: u64,
    t_to: u64,
    found: u64,
    out_of_filter: u32,
}

/// A `req` session row as read: relay, filter, `started` in ms, status, `t_from`, `t_to`, `found`, `out_of_filter`.
type ReqRow = (u32, String, i64, String, u64, u64, u64, u32);

/// The gap `req` sessions of the record, open ones too, by relay and start.
async fn gap_rows(db: &TempDb) -> Vec<GapRow> {
    let rows: Vec<ReqRow> = db
        .clickhouse()
        .query(
            "SELECT relay, filter, toUnixTimestamp64Milli(started), toString(status), t_from, t_to, found, \
             rejected['out_of_filter'] FROM sessions FINAL WHERE method = 'req' ORDER BY relay, started",
        )
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .filter_map(
            |(relay, filter, started_ms, status, t_from, t_to, found, out_of_filter)| {
                let f: serde_json::Value = serde_json::from_str(&filter).unwrap();
                Some(GapRow {
                    relay,
                    since: f.get("since")?.as_u64().unwrap(),
                    until: f["until"].as_u64().unwrap(),
                    started_ms,
                    status,
                    t_from,
                    t_to,
                    found,
                    out_of_filter,
                })
            },
        )
        .collect()
}

// Property: the `req` session of a recovery claims no window. After a restart every gap session of each relay ends
// `interrupted` with `t_from` = `t_to` = the second after its `started`; its filter has `since` = W − 120 s, W read by SQL
// before the restart, and `until` = the second of its `started` + 900; no `req` session is `ok` and no `pinned`
// is set; the live `pos` of each relay whose recovery got its `EOSE` is NULL, and of relay 3, whose recoveries got
// none, stays W, the start of its gap (from v0.2, #1309); after a clean stop every invariant of doctor/1 is 0. The
// relays hold 600 events of the gap, more than the `limit` of the recovery (500), and 50 events after it, and answer
// newest first: relay 0 with 500 of the 600 and `EOSE`; relay 1 with the 50 after `until` (`IgnoreUntil`), which
// admission drops as `out_of_filter`, and 450 of the 600; relay 2 none and `EOSE` (`EmptyAnswer`: an answer cut before
// the events of the window); relay 3 no `EOSE` (`UNANSWERED_GAP`). While relay 3 has no answer, a second collect exits
// 1, then relay 3 drops its socket: its next recovery asks from the same start, and the clean stop ends it.
// Source of truth: docs/spec/collect.md#live ("Recovery after a gap", "The session of a recovery"), #sessions
// (`interrupted`: a live recovery, also at its `EOSE`), #start-stop-crash (step 6), #role (one instance); W from the
// `batch` rows by the SQL of this file; the events published to the replay relays and their `REQ` log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gap_session_claims_no_window() {
    const AFTER_GAP: u64 = 3_600;
    let db = TempDb::new().await;
    let net = replay(4, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 4).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let w = w_ms(&db).await;
    assert!(w > 0);
    let w_s = u64::try_from(w.div_euclid(1000)).unwrap();
    // Six runs of 100 events with seconds in [b, b + 100), b from W − 120 s: inside every gap filter, whose `until` is
    // at or after W. Each base gives other seconds, so other ids.
    let mut events: Vec<_> = (0..6)
        .flat_map(|k| synthetic_at(100, w_s - 120 + k))
        .collect();
    // An hour after W: after the `until` of every gap of this test.
    events.extend(synthetic_at(50, w_s + AFTER_GAP));
    for r in 0..4 {
        for e in &events {
            net.publish(r, e.clone());
        }
    }
    net.set_hostile(1, Some(Hostile::IgnoreUntil)).unwrap();
    net.set_hostile(2, Some(Hostile::EmptyAnswer)).unwrap();
    net.set_hostile(3, Some(UNANSWERED_GAP)).unwrap();

    let second = live_only(&db, &urls(&net));
    let ids = relay_ids(&db, &net).await;
    let of = |rows: &[GapRow], r: usize, open: bool| {
        rows.iter()
            .filter(|g| g.relay == ids[r] && (g.status == "open") == open)
            .count()
    };
    wait_until(
        "relays 0 to 2 have answered their gap, relay 3 has its gap open",
        &second,
        || async {
            let rows = gap_rows(&db).await;
            (0..3).all(|r| of(&rows, r, false) == 1) && of(&rows, 3, true) == 1
        },
    )
    .await;

    let another = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("collect")
        .envs(env(&db, &urls(&net)))
        .output()
        .unwrap();
    assert_eq!(
        another.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&another.stderr)
    );
    net.kill(3).await;
    net.restart(3).await.unwrap();
    wait_until(
        "relay 3 has a second gap open after the first one ended",
        &second,
        || async {
            let rows = gap_rows(&db).await;
            of(&rows, 3, false) >= 1 && of(&rows, 3, true) == 1 && gap_reqs(&net, 3).len() >= 2
        },
    )
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let rows = gap_rows(&db).await;
    for g in &rows {
        assert_eq!(g.status, "interrupted", "{g:?}");
        let to = g.until - AHEAD_S + 1;
        assert_eq!((g.t_from, g.t_to), (to, to), "{g:?}");
        assert_eq!(g.since, gap_since(w), "{g:?}");
        assert_eq!(
            g.until - AHEAD_S,
            u64::try_from(g.started_ms.div_euclid(1000)).unwrap(),
            "{g:?}"
        );
    }
    for (r, id) in ids.iter().enumerate() {
        let reqs = gap_reqs(&net, r);
        // Every recovery of a relay asks from the start of its oldest unanswered gap: W − 120 s.
        assert!(
            reqs.iter().all(|f| f.since == Some(gap_since(w))),
            "relay {r}: {reqs:?}"
        );
        let of_relay: Vec<&GapRow> = rows.iter().filter(|g| g.relay == *id).collect();
        assert_eq!(of_relay.len(), reqs.len(), "relay {r}: {of_relay:?}");
        // The answer counts: relay 0 the page of 500; relay 1 the same page, 50 of it after `until` and dropped.
        let counts: Vec<(u64, u32)> = of_relay
            .iter()
            .map(|g| (g.found, g.out_of_filter))
            .collect();
        match r {
            0 => assert_eq!(counts, [(500, 0)]),
            1 => assert_eq!(counts, [(450, 50)]),
            2 => assert_eq!(counts, [(0, 0)]),
            _ => assert!(counts.len() >= 2, "{counts:?}"),
        }
    }
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE method = 'req' AND status = 'ok'"
        )
        .await,
        0
    );
    let after_gap = db
        .clickhouse()
        .query("SELECT count() FROM sightings WHERE created_at >= ?")
        .bind(w_s + AFTER_GAP)
        .fetch_one::<u64>()
        .await
        .unwrap();
    assert_eq!(after_gap, 0);
    let moved: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM cursor WHERE pinned IS NOT NULL", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(moved, 0);
    let ids = relay_ids(&db, &net).await;
    assert_eq!(live_pos(&db, &ids).await, [None, None, None, Some(w)]);
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a kill while the relays still send the answer of a gap `REQ` loses no event of the gap (from v0.2). The
// second start sets each live `pos` to W1, the W of the first stop, and asks from W1 − 120 s. The relays write one
// frame a second (`Slow`), so the kill comes after the first `req` copy is in the record and after W has moved into a
// later second (W2), and before the last copy: no recovery answered its gap, and each `pos` is still W1. The third
// start asks each relay again from W1 − 120 s, not from W2 − 120 s, and every event of the first gap (signed at run
// time, W1 − 29 s to W1) has a `req` sighting of each relay after it, the bodies that the kill left without their
// sightings too. The answered gaps leave each `pos` NULL after the clean stop; the invariants are 0.
// Source of truth: docs/spec/collect.md#live ("the kept start of a gap": the `pos` statement, a stop while a recovery
// was cut loses no gap, NULL once the recovery that answered it is acknowledged) and #start-stop-crash (steps 3.1 and
// 6); docs/spec/data.md (a crash between bodies and sightings); W and the cursors read by SQL; the events
// published to the replay relays and their `REQ` log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_in_gap_answer() {
    const EVENTS: usize = 30;
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let ids = relay_ids(&db, &net).await;
    let w1 = w_ms(&db).await;
    let w1_s = u64::try_from(w1.div_euclid(1000)).unwrap();
    // Seconds from W1 − 29 s to W1.
    let first_s = w1_s + 1 - u64::try_from(EVENTS).unwrap();
    let events = synthetic_at(EVENTS, first_s);
    for r in 0..2 {
        for e in &events {
            net.publish(r, e.clone());
        }
        // A frame of an event is below 64 KiB: one a second.
        net.set_hostile(
            r,
            Some(Hostile::Slow {
                bytes_per_s: 65_536,
            }),
        )
        .unwrap();
    }

    let second = live_only(&db, &urls(&net));
    // W in a later second than W1: a start from W2 − 120 s would ask a `since` other than the one of the kept start.
    wait_until(
        "a req copy of a gap answer is in the record and W has moved into a later second",
        &second,
        || async {
            count(&db, "SELECT count() FROM sightings WHERE method = 'req'").await > 0
                && gap_since(w_ms(&db).await) > gap_since(w1)
        },
    )
    .await;
    second.kill();
    engines_quiet(&db).await;
    let cut = pairs(&db, "req").await;
    assert!(
        cut.len() < 2 * EVENTS,
        "the kill came after the answers: {cut:?}"
    );
    assert_eq!(live_pos(&db, &ids).await, [Some(w1), Some(w1)]);

    // The kill can come before the open row of a gap session of the second start is in the record. So the wait counts
    // the gap sessions that are new after the kill, those of the third start.
    let killed: BTreeSet<(u32, i64)> = gap_rows(&db)
        .await
        .iter()
        .map(|g| (g.relay, g.started_ms))
        .collect();
    for r in 0..2 {
        net.set_hostile(r, None).unwrap();
    }
    let third = live_only(&db, &urls(&net));
    wait_until(
        "every relay has answered its second gap",
        &third,
        || async {
            let rows = gap_rows(&db).await;
            rows.iter()
                .filter(|g| !killed.contains(&(g.relay, g.started_ms)))
                .count()
                == 2
                && rows.iter().all(|g| g.status != "open")
        },
    )
    .await;
    let (status, log) = third.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    for r in 0..2 {
        let since: Vec<Option<u64>> = gap_reqs(&net, r).iter().map(|f| f.since).collect();
        assert_eq!(since, [Some(gap_since(w1)); 2], "relay {r}");
    }
    assert_eq!(live_pos(&db, &ids).await, [None, None]);
    assert_eq!(pairs(&db, "req").await, copies(&events, &ids));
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

// Property: a hostile answer to the gap `REQ` of a restart costs only its own copies. Four relays hold 100 events of
// the gap (signed at run time), relays 0 and 1 also 10 events an hour after W. Relay 0 answers as asked; relay 1
// ignores `until` and also sends the 10, which admission drops as `out_of_filter`; relay 2 sends bad events first
// (each reject reason of the verification, an invalid id and an invalid signature among them); relay 3 answers the
// gap `REQ` with `CLOSED rate-limited:`. Relays 0 to 2 give a `req` sighting of each of the 100; relay 3's gap session
// ends `refused` with nothing found and no window; no sighting is of an event outside the gap; the invariants are 0.
// ClickHouse is reached as the user `collect` with the grants of its migration (`common::role::env`).
// Source of truth: docs/spec/collect.md#live ("Recovery after a gap", "The session of a recovery"), #verification
// (each copy checked, the 1% rule from 10 invalid copies), #backoff (rule 3: `CLOSED rate-limited:` ends the session
// `refused`) and #sessions (`refused`); W from the `batch` rows by the SQL of this file; the events published to the
// replay relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_gap_hostile_answers() {
    let db = TempDb::new().await;
    let net = replay(4, Vec::new(), Rate::off()).await;
    let all = urls(&net);
    // Relay 3 joins at the restart with a class: the first collect sends it no request and the second no probe, so its
    // live `REQ` is its first request in a minute, which it serves, and its gap `REQ` the second, which it refuses.
    let first = live_only(&db, &all[..3]);
    live_open(&db, &first, 3).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let w = w_ms(&db).await;
    let w_s = u64::try_from(w.div_euclid(1000)).unwrap();
    let inside = signed_before(w_s + 1, 10, 10);
    let after = synthetic_at(10, w_s + 3_600);
    for r in 0..4 {
        for e in &inside {
            net.publish(r, e.clone());
        }
    }
    // Relay 2 makes its bad events from an event that the filter matches, for the live `REQ` too, whose `limit` 0 it
    // ignores: so it holds only events of the gap, and its copies before the live `EOSE` are of the gap too.
    for r in [0, 1] {
        for e in &after {
            net.publish(r, e.clone());
        }
    }
    net.set_hostile(1, Some(Hostile::IgnoreUntil)).unwrap();
    net.set_hostile(2, Some(Hostile::Malformed)).unwrap();
    net.set_hostile(
        3,
        Some(Hostile::Refuse(Refusal::RateLimited { per_minute: 1 })),
    )
    .unwrap();

    flow::probed(&db, &all[3..], &[bigbrotr_replay::Class::Paged]).await;
    let second = live_only(&db, &all);
    wait_until("every relay has ended its gap session", &second, || async {
        let rows = gap_rows(&db).await;
        rows.len() == 4 && rows.iter().all(|g| g.status != "open")
    })
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let ids = relay_ids(&db, &net).await;
    let rows = gap_rows(&db).await;
    let row = |r: usize| rows.iter().find(|g| g.relay == ids[r]).unwrap();
    for r in 0..4 {
        let g = row(r);
        assert_eq!(g.since, gap_since(w), "{g:?}");
        let to = g.until - AHEAD_S + 1;
        assert_eq!((g.t_from, g.t_to), (to, to), "{g:?}");
    }
    let want = u64::try_from(inside.len()).unwrap();
    assert_eq!(
        (row(0).status.as_str(), row(0).found, row(0).out_of_filter),
        ("interrupted", want, 0)
    );
    assert_eq!(
        (row(1).status.as_str(), row(1).found, row(1).out_of_filter),
        ("interrupted", want, 10)
    );
    assert_eq!(row(2).status, "interrupted");
    let (bad_id, bad_sig): (u32, u32) = db
        .clickhouse()
        .query(
            "SELECT rejected['bad_id'], rejected['bad_sig'] FROM sessions FINAL \
             WHERE relay = ? AND method = 'req' AND position(filter, '\"since\"') > 0",
        )
        .bind(ids[2])
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((bad_id, bad_sig), (1, 1));
    assert_eq!((row(3).status.as_str(), row(3).found), ("refused", 0));

    let req = pairs(&db, "req").await;
    assert!(req.is_superset(&copies(&inside, &ids[..3])), "{req:?}");
    let inside_ids: BTreeSet<String> = inside.iter().map(|e| hex::encode(e.id.0)).collect();
    let all_ids: BTreeSet<String> = db
        .clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings")
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert!(all_ids.is_subset(&inside_ids), "{all_ids:?}");
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a writer that ClickHouse refuses stops the reads of every live socket, so the memory of collect stays under
// 2 × its value at the first acknowledged epoch while the relays push 160 MB, more than twice that value; when the
// grant returns, every pushed copy is in the record as a `live` copy. The push is many relays at one burst each: a
// relay gets less than the burst of its live token bucket, so its reads never wait for tokens and the brake of the
// stall is the full channel alone; a relay above the bucket would lose its live subscription for an hour by the
// no-thrash rule. The same with the memory of `init` for these 20 relays, the smallest there is, whose live pool is
// 30 MB, less than the two epochs of the lane. The stall is short: a live socket that is not read for
// 10 s ends its session, and the rest comes as `req`. Source of truth: docs/spec/flow.md#path (steps 3 and 7: a full
// queue stops the actor), docs/spec/flow.md#lanes (what may wait before the lane of live: 16 MB of rows and 1,000
// copies); docs/spec/collect.md#live (the live rate: burst 5,000 per relay, the pause limit); /proc VmRSS; the push
// list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_channel_stops_reads() {
    Box::pin(stops_reads("8GB")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_channel_stops_reads_at_the_smallest_memory() {
    Box::pin(stops_reads("3GB")).await;
}

async fn stops_reads(memory: &str) {
    const RELAYS: usize = 20;
    const BURST: usize = 1_000;
    const SIZE: usize = 8_000;
    let db = TempDb::new().await;
    let net = replay(RELAYS, Vec::new(), Rate::off()).await;
    // 10 events before the stall, then one burst for each relay.
    let events = recent(10);
    let now = events[9].created_at;
    let burst: Vec<Event> = (0..RELAYS * BURST)
        .map(|i| sized_at(SIZE, now - u64::try_from(i).unwrap()))
        .collect();
    let env = env(&db, &urls(&net));
    let (_, file) = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains("memory = \"8GB\""), "{text}");
    std::fs::write(
        file,
        text.replace("memory = \"8GB\"", &format!("memory = \"{memory}\"")),
    )
    .unwrap();
    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    live_open(&db, &c, u64::try_from(RELAYS).unwrap()).await;
    let start_kb = c.rss_kb();

    db.revoke_insert("events").await;
    for e in events {
        net.publish(0, e);
    }
    // The epoch in flight is refused: the push fills the open epoch, then the queue of the lane, then the channels.
    let refused = "epoch not acknowledged";
    wait_until("three refused commits", &c, || async {
        c.count(refused) >= 3
    })
    .await;
    for (i, e) in burst.into_iter().enumerate() {
        net.publish(i % RELAYS, e);
    }
    // Three more refused commits, 2.8 s (their waits double from 0.1 s), and the next one is 3.2 s later.
    wait_until("three more refused commits", &c, || async {
        c.count(refused) >= 6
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
    assert_eq!(pairs(&db, "live").await, pushed);
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

/// A relay of the test that only listens: a TCP connection to it is a dial that the guard let through.
struct Trap {
    name: &'static str,
    listener: TcpListener,
}

impl Trap {
    fn on(name: &'static str, ip: &str) -> Trap {
        let ip: IpAddr = ip.parse().unwrap();
        let listener = TcpListener::bind((ip, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        Trap { name, listener }
    }

    fn url(&self) -> String {
        format!(
            "ws://{}:{}",
            self.name,
            self.listener.local_addr().unwrap().port()
        )
    }

    /// No connection waits in the queue of the listener: the kernel completes a TCP handshake with no `accept`.
    fn untouched(&self) -> bool {
        matches!(self.listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock)
    }
}

/// Runs collect with `-v` on the two replay relays of `net` and the relays `traps`, whose names `extra` (`name=ip,…`)
/// gives addresses, with the PostgreSQL URL `pg` (else the one of `env`). Ends when both replay relays have their live
/// session and the guard has refused a dial of each trap (`dial failed` with `blocked-address`, a debug line of
/// `net::actor`); then asserts the clean stop and that no trap got a TCP connection.
async fn traps_refused(db: &TempDb, traps: &[Trap], extra: &str, pg: Option<String>) {
    let net = replay(2, Vec::new(), Rate::off()).await;
    let mut relays = urls(&net);
    relays.extend(traps.iter().map(Trap::url));
    let mut env = env(db, &relays);
    for (key, value) in &mut env {
        match *key {
            "BB_TEST_HOSTS" => *value = format!("{},{extra}", hosts(&urls(&net))),
            "BIGBROTR_POSTGRES_URL" => {
                if let Some(pg) = &pg {
                    value.clone_from(pg);
                }
            }
            _ => {}
        }
    }
    let c = Collect::spawn(&env, &["-v"], std::process::Stdio::null());
    live_open(db, &c, 2).await;
    let mut ids = BTreeSet::new();
    for t in traps {
        let url = canonical(&t.url()).unwrap();
        let row = db
            .postgres()
            .query_one("SELECT id FROM relay WHERE url = $1", &[&url.as_str()])
            .await
            .unwrap();
        ids.insert(u64::try_from(row.get::<_, i32>(0)).unwrap());
    }
    wait_until("the guard has refused each trap", &c, || {
        let refused: BTreeSet<u64> = c
            .log()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["msg"] == "dial failed" && v["reason"] == "blocked-address")
            .filter_map(|v| v["relay_id"].as_u64())
            .collect();
        let done = ids.is_subset(&refused);
        async move { done }
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    for t in traps {
        assert!(t.untouched(), "{} got a connection; log:\n{log}", t.name);
    }
}

// Property: with the engines of the gate on 127.0.0.1, a listed relay whose name resolves to that address, or to its
// IPv4-mapped form, gets no TCP connection, on a port that is no engine port, while the replay relays on 127.0.0.2
// get their live session. A test-dial build allows all of loopback, so each refusal is the engine rule.
// Source of truth: docs/spec/census.md#dial-guard (steps 2 and 8: the whole engine address, mapped forms by their
// IPv4) and docs/spec/code.md#replay (the allow list of test-dial); the listeners of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engine_address_refused() {
    let db = TempDb::new().await;
    let traps = [
        Trap::on("engine.trap.test", "127.0.0.1"),
        Trap::on("mapped.trap.test", "127.0.0.1"),
    ];
    let extra = "engine.trap.test=127.0.0.1,mapped.trap.test=::ffff:127.0.0.1";
    traps_refused(&db, &traps, extra, None).await;
}

/// The PostgreSQL URL of the test pair with `host` as its host. With `hostaddr`, the address of the gate's PostgreSQL
/// is its `hostaddr`: the client connects to that address and never looks `host` up (libpq 34.1.2).
fn postgres_url_at(db: &TempDb, host: &str, hostaddr: bool) -> String {
    let url = postgres_url(db);
    let (scheme, rest) = url.split_once("://").unwrap();
    let (user, rest) = rest.split_once('@').unwrap();
    let (authority, path) = rest.split_once('/').unwrap();
    let addr: std::net::SocketAddr = authority.parse().unwrap();
    let url = format!("{scheme}://{user}@{host}:{}/{path}", addr.port());
    if hostaddr {
        format!("{url}?hostaddr={}", addr.ip())
    } else {
        url
    }
}

// Property: an engine URL with a host name whose answers are an IPv4 and an IPv6 address gives the guard both: a relay
// at each answer gets no TCP connection, while the replay relays on 127.0.0.2 get their live session.
// Source of truth: docs/spec/census.md#dial-guard (step 8: the resolved addresses of the engine endpoints); the fixed
// table of `BB_TEST_HOSTS`, so no lookup leaves the host; the listeners of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engine_name_gives_every_address() {
    let db = TempDb::new().await;
    let traps = [
        Trap::on("v4.trap.test", "127.0.0.3"),
        Trap::on("v6.trap.test", "::1"),
    ];
    let extra =
        "engine.trap.test=127.0.0.3,engine.trap.test=::1,v4.trap.test=127.0.0.3,v6.trap.test=::1";
    let pg = postgres_url_at(&db, "engine.trap.test", true);
    traps_refused(&db, &traps, extra, Some(pg)).await;
}

// Property: a one-label engine host, as a Compose service name, has the addresses that its client resolves with the
// system resolver, every one of them: with the PostgreSQL URL at `localhost`, a relay at each address of `localhost`
// gets no TCP connection.
// Source of truth: the answers of `getaddrinfo` (`ToSocketAddrs`, the lookup of tokio-postgres) for `localhost`, from
// the hosts file of this host: no lookup leaves it; the listeners of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engine_name_resolved_as_its_client_does() {
    let db = TempDb::new().await;
    let answers: BTreeSet<IpAddr> = ("localhost", 0)
        .to_socket_addrs()
        .unwrap()
        .map(|a| a.ip())
        .collect();
    assert!(!answers.is_empty());
    let names = ["a.trap.test", "b.trap.test"];
    let traps: Vec<Trap> = answers
        .iter()
        .zip(names)
        .map(|(ip, name)| Trap::on(name, &ip.to_string()))
        .collect();
    assert_eq!(traps.len(), answers.len(), "{answers:?}");
    let extra: Vec<String> = traps
        .iter()
        .map(|t| format!("{}={}", t.name, t.listener.local_addr().unwrap().ip()))
        .collect();
    let pg = postgres_url_at(&db, "localhost", false);
    traps_refused(&db, &traps, &extra.join(","), Some(pg)).await;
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

    let c = live_only(&db, &urls(&net));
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
             VALUES (1, 'live', now() - interval '31 s', 0, 0, 0)",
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
