//! `bigbrotr collect` as a process, against replay relays on loopback and the engines of compose.yaml
//! (docs/spec/collect.md#role, #start-stop-crash, docs/spec/flow.md#path). The record is read with the SQL of this
//! file, written from the rules of docs/spec/data.md and docs/spec/cli.md#doctor, never with product code. The process
//! and its waits: `common::role`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::net::{IpAddr, TcpListener, ToSocketAddrs};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::{Filter, Hostile, Rate};
use bigbrotr_store::testkit::TempDb;

#[path = "collect/admit.rs"]
mod admit;
mod common;

use common::role::{
    Collect, DEADLINE, clickhouse_admin_url, clickhouse_url, count, env, epochs, hosts, live_open,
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
// acknowledged epoch (at its start, if it started after W), asks each relay one gap `REQ` from that W − 120 s, and
// once the relays have pushed every event again the invariants are 0. The corpus has `created_at` in 2023, outside
// the gap, so an event whose body the killed process wrote without its sightings (docs/spec/data.md, "a crash
// between the two steps can leave a few") gets its sighting only from a later copy here.
// Source of truth: docs/spec/collect.md#start-stop-crash (start steps 3.1 and 6); the `batch` rows after the killed
// process's last request ended; the push list and the `REQ` log of the replay server.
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
    wait_until("every relay has answered its gap", &second, || async {
        closed_req_sessions(&db).await.len() == 4
    })
    .await;
    for r in 0..4 {
        let gaps = gap_reqs(&net, r);
        assert_eq!(gaps.len(), 1, "relay {r}: {gaps:?}");
        assert_eq!(gaps[0].since, Some(gap_since(w)), "relay {r}");
    }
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

// Property: a first start asks no gap. On a new database, and on one whose `batch` rows of collect all have `w` 0
// beside an import's row with a recent `w`, each relay gets the live `REQ` (`limit` 0) and no `REQ` with `since`, and
// the record holds no `req` session; after a clean stop every invariant of doctor/1 is 0.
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
                     (1, 'collect', to_timestamp(0), 0, 0, 0), (2, 'collect', to_timestamp(0), 0, 0, 0), \
                     (3, 'import:1', now(), 0, 0, 0)",
                )
                .await
                .unwrap();
        }
        let net = replay(2, Vec::new(), Rate::off()).await;
        let c = Collect::start(&db, &urls(&net));
        live_open(&db, &c, 2).await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");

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
        for r in 0..2 {
            let reqs = net.counters(r).reqs;
            assert!(!reqs.is_empty(), "zero_w {zero_w}, relay {r}");
            for q in reqs {
                assert_eq!(q.sub, "live", "zero_w {zero_w}, relay {r}");
                let live = Filter {
                    limit: Some(0),
                    ..Filter::default()
                };
                assert_eq!(q.filters, [live], "zero_w {zero_w}, relay {r}");
            }
        }
        assert_invariants_zero(&invariants(&db).await, &log);
        assert_doctor_zero(&db);
    }
}

// Property: after a clean stop, the next start asks each relay one gap `REQ` with `since` = W − 120 s, W of the last
// acknowledged epoch before the restart, and `until` = the time of the request, at or after W; its `req` session names
// that window in its filter. Events that the relays got while collect was stopped with `created_at` before the gap
// (the corpus is of 2023) come in no answer, so the record holds no sighting. After a clean stop every invariant of
// doctor/1 is 0. ClickHouse is reached as the user `collect` (`common::role::env`).
// Source of truth: docs/spec/collect.md#start-stop-crash (step 6) and #live ("Recovery after a gap"); W read from the
// `batch` rows with the SQL of this file before the restart; the `REQ` log of the replay server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_asks_gap_from_w() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = Collect::start(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let w = w_ms(&db).await;
    assert!(w > 0);
    for r in 0..2 {
        assert_eq!(gap_reqs(&net, r), [], "a first start asks no gap");
    }
    for e in synthetic(50) {
        net.publish(0, e.clone());
        net.publish(1, e);
    }

    let second = Collect::start(&db, &urls(&net));
    wait_until("every relay has answered its gap", &second, || async {
        closed_req_sessions(&db).await.len() == 2
    })
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let ids = relay_ids(&db, &net).await;
    let sessions = closed_req_sessions(&db).await;
    let w_s = u64::try_from(w.div_euclid(1000)).unwrap();
    for (r, id) in ids.iter().enumerate() {
        let gaps = gap_reqs(&net, r);
        assert_eq!(gaps.len(), 1, "relay {r}: {gaps:?}");
        let (since, until) = (gaps[0].since.unwrap(), gaps[0].until.unwrap());
        assert_eq!(since, gap_since(w), "relay {r}");
        assert!(until >= w_s, "relay {r}: until {until}, W {w_s}");
        let (_, filter, started, ..) = sessions.iter().find(|s| s.0 == *id).unwrap();
        assert_eq!(filter, &format!(r#"{{"since":{since},"until":{until}}}"#));
        assert_eq!(until, u64::try_from(started.div_euclid(1000)).unwrap());
    }
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 0);
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a kill while the gap `REQ` of a restart has no answer (the relays send no `EOSE`) leaves its `req`
// session open while W moves on; the next start closes it `interrupted` at W (at its start, if it started after W)
// with an empty window, so it claims no second, and asks a new gap from the W it reads. After a clean stop every
// invariant of doctor/1 is 0.
// Source of truth: docs/spec/collect.md#start-stop-crash (steps 3.1 and 6) and #sessions (a session never claims a
// window it did not read); the `batch` rows after the killed process's last request ended; the `REQ` log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_during_gap() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = Collect::start(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let w1 = w_ms(&db).await;

    for r in 0..2 {
        net.set_hostile(r, Some(Hostile::NoEose)).unwrap();
    }
    let second = Collect::start(&db, &urls(&net));
    wait_until("every gap is open and W has moved", &second, || async {
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE method = 'req' AND status = 'open'",
        )
        .await
            == 2
            && w_ms(&db).await > w1
    })
    .await;
    second.kill();
    engines_quiet(&db).await;
    let w2 = w_ms(&db).await;
    let open: Vec<(String, i64)> = db
        .clickhouse()
        .query(
            "SELECT filter, toUnixTimestamp64Milli(started) FROM sessions FINAL \
             WHERE method = 'req' AND status = 'open'",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(open.len(), 2, "{open:?}");

    for r in 0..2 {
        net.set_hostile(r, None).unwrap();
    }
    let third = Collect::start(&db, &urls(&net));
    wait_until(
        "every relay has answered its second gap",
        &third,
        || async { closed_req_sessions(&db).await.len() == 4 },
    )
    .await;
    let (status, log) = third.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    for r in 0..2 {
        let since: Vec<Option<u64>> = gap_reqs(&net, r).iter().map(|f| f.since).collect();
        // The span [W1 − 120 s, W2 − 120 s) gets no answered request again: a v0.1 limit (docs/spec/collect.md#live,
        // "Limits at v0.1"). From v0.2 the live cursor keeps the start of the unanswered gap, and the third start asks
        // from W1 − 120 s (#1309).
        assert_eq!(
            since,
            [Some(gap_since(w1)), Some(gap_since(w2))],
            "relay {r}"
        );
    }
    let sessions = closed_req_sessions(&db).await;
    for (filter, started) in open {
        let s = sessions
            .iter()
            .find(|s| s.1 == filter && s.2 == started)
            .unwrap_or_else(|| panic!("{filter} {started}: {sessions:?}"));
        assert_eq!(s.4, "interrupted", "{s:?}");
        assert_eq!(s.3, started.max(w2), "{s:?}");
        assert_eq!(s.5, s.6, "{s:?}");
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
// `interrupted` with `t_from` = `t_to` = `until` + 1; its filter has `since` = W − 120 s, W read by SQL before the
// restart, and `until` = the second of its `started`; no `req` session is `ok`, no cursor moves, and after a clean stop
// every invariant of doctor/1 is 0. The relays hold 600 events of the gap, more than the page of strfry (500), and 50
// events after it, and answer: relay 0 the 600 and `EOSE`; relay 1 also the 50 after `until` (`IgnoreUntil`), which
// admission drops as `out_of_filter`; relay 2 none and `EOSE` (`EmptyAnswer`: an answer cut before the events of the
// window); relay 3 no `EOSE` (`NoEose`). While relay 3 has no answer, a second collect exits 1, then relay 3 drops its
// socket: its next recovery asks from the same start, and the clean stop ends it.
// Source of truth: docs/spec/collect.md#live ("Recovery after a gap", "The session of a recovery"), #sessions
// (`interrupted`: a live recovery, also at its `EOSE`), #start-stop-crash (step 6), #role (one instance); W from the
// `batch` rows by the SQL of this file; the events published to the replay relays and their `REQ` log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gap_session_claims_no_window() {
    const AFTER_GAP: u64 = 3_600;
    let db = TempDb::new().await;
    let net = replay(4, Vec::new(), Rate::off()).await;
    let first = Collect::start(&db, &urls(&net));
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
    net.set_hostile(3, Some(Hostile::NoEose)).unwrap();

    let second = Collect::start(&db, &urls(&net));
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
        assert_eq!((g.t_from, g.t_to), (g.until + 1, g.until + 1), "{g:?}");
        assert_eq!(g.since, gap_since(w), "{g:?}");
        assert_eq!(
            g.until,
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
        // The answer counts: relay 0 more events than a strfry page; relay 1 the same, and the 50 after `until` dropped.
        let counts: Vec<(u64, u32)> = of_relay
            .iter()
            .map(|g| (g.found, g.out_of_filter))
            .collect();
        match r {
            0 => assert_eq!(counts, [(600, 0)]),
            1 => assert_eq!(counts, [(600, 50)]),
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
        .query_one(
            "SELECT count(*) FROM cursor WHERE pos IS NOT NULL OR pinned IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(moved, 0);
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
            .filter_map(|v| v["relay"].as_u64())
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
