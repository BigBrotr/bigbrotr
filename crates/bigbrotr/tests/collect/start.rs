//! The start path of `bigbrotr collect` as a process (docs/spec/collect.md#start-stop-crash, steps 3 and 4): the
//! cursor check and the close of the sessions after an unclean stop, and the dedupe map loaded before the first dial.
//! The state before a start is written and the record is read with the SQL of this file, from the DDL of
//! docs/spec/data.md, never with product code.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, DEADLINE, count, env, live_open, replay, urls, wait_until};

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// The relays of the seeded state, by their role in the tests, with their registry ids.
struct Seeded {
    /// History cursor 1000, held by its own `ok` window `[500, 2000)`.
    held: i32,
    /// History cursor 1000; the window that proved it was lost, and `[1500, 2000)` is left.
    lost: i32,
    /// History cursor 1000, and only rows that claim more than they prove: an `open` row over `[0, 5000)`, a `live`
    /// row with the same `created_at` window, an `interrupted` `neg` row that covers nothing; its one proof is
    /// `[3000, 4000)`. The `ok` window of `held` also covers 1000, for another relay.
    hostile: i32,
    /// History cursor 1000 and no session.
    none: i32,
    /// Live cursor 60 s past W.
    ahead: i32,
    /// W of the seeded `batch` row, Unix milliseconds.
    w_ms: i64,
    /// The id of the `open` row of `hostile`: the sign of an unclean stop.
    open_id: u64,
}

/// The state that an epoch transaction leaves when the disk lied: PostgreSQL holds the `batch` row with W and the
/// cursors, ClickHouse lost some session rows. Five relays that collect does not list, so no epoch of the test moves
/// their cursors.
async fn seed(db: &TempDb) -> Seeded {
    let pg = db.postgres();
    let mut ids = Vec::new();
    for name in ["held", "lost", "hostile", "none", "ahead"] {
        let host = format!("{name}.seeded.test");
        pg.execute(
            "INSERT INTO host (name, network) VALUES ($1, 'clearnet')",
            &[&host],
        )
        .await
        .unwrap();
        let id: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, \
                 discovered_source) SELECT $1, 1, id, 'clearnet', 'active', now(), now(), 'operator' FROM host \
                 WHERE name = $2 RETURNING id",
                &[&format!("wss://{host}"), &host],
            )
            .await
            .unwrap()
            .get(0);
        ids.push(id);
    }
    let (held, lost, hostile, none, ahead) = (ids[0], ids[1], ids[2], ids[3], ids[4]);
    let w_ms = now_ms() - 600_000;
    pg.execute(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES (1, 'collect', timestamptz 'epoch' + $1::bigint * interval '1 millisecond', $2, 0, 0)",
        &[&w_ms, &i32::try_from(w_ms / 86_400_000).unwrap()],
    )
    .await
    .unwrap();
    for (relay, stream, pos) in [
        (held, "history", 1000),
        (lost, "history", 1000),
        (hostile, "history", 1000),
        (none, "history", 1000),
        (ahead, "live", w_ms + 60_000),
    ] {
        pg.execute(
            "INSERT INTO cursor (relay, stream, pos) VALUES ($1, $2, $3)",
            &[&relay, &stream, &pos],
        )
        .await
        .unwrap();
    }
    let (ended, started) = (w_ms - 300_000, w_ms - 400_000);
    let open_id = 900_003;
    // id, relay, method, t_from, t_to, started, ended, status
    let rows = [
        (900_001_u64, held, "req", 500, 2000, started, ended, "ok"),
        (900_002, lost, "req", 1500, 2000, started, ended, "ok"),
        (open_id, hostile, "req", 0, 5000, w_ms - 200_000, 0, "open"),
        (900_004, hostile, "live", 0, 5000, started, ended, "ok"),
        (
            900_005,
            hostile,
            "neg",
            5000,
            5000,
            started,
            ended,
            "interrupted",
        ),
        (900_006, hostile, "req", 3000, 4000, started, ended, "ok"),
    ];
    for (id, relay, method, t_from, t_to, started, ended, status) in rows {
        db.clickhouse()
            .query(
                "INSERT INTO sessions (id, relay, method, t_from, t_to, started, ended, status) \
                 VALUES (?, ?, ?, ?, ?, fromUnixTimestamp64Milli(?), fromUnixTimestamp64Milli(?), ?)",
            )
            .bind(id)
            .bind(u32::try_from(relay).unwrap())
            .bind(method)
            .bind(t_from)
            .bind(t_to)
            .bind(started)
            .bind(ended)
            .bind(status)
            .execute()
            .await
            .unwrap();
    }
    Seeded {
        held,
        lost,
        hostile,
        none,
        ahead,
        w_ms,
        open_id,
    }
}

/// The position of each cursor of `relays`, by relay; `None` for a cursor with no position.
async fn positions(db: &TempDb, relays: &[i32]) -> BTreeMap<i32, Option<i64>> {
    db.postgres()
        .query(
            "SELECT relay, pos FROM cursor WHERE relay = ANY($1)",
            &[&relays],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// The moves that the log names, by relay: `(from, to)` with `to` as the log writes it.
fn moves(log: &str) -> BTreeMap<i64, (i64, String)> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|l| {
            l["msg"]
                .as_str()
                .is_some_and(|m| m.contains("cursor moved back"))
        })
        .map(|l| {
            (
                l["relay"].as_i64().unwrap(),
                (l["from"].as_i64().unwrap(), l["to"].to_string()),
            )
        })
        .collect()
}

/// The status, `t_from` and `t_to` of a session, by its id.
async fn session(db: &TempDb, id: u64) -> (String, u64, u64) {
    db.clickhouse()
        .query("SELECT toString(status), t_from, t_to FROM sessions FINAL WHERE id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// The ids of the sessions that the seed wrote, as `sessions FINAL` holds them.
async fn seeded_ids(db: &TempDb) -> Vec<u64> {
    db.clickhouse()
        .query("SELECT id FROM sessions FINAL WHERE id >= 900000 ORDER BY id")
        .fetch_all()
        .await
        .unwrap()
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

// Property: after an unclean stop, a cursor that its sessions do not prove moves back to what they prove: a history
// cursor up to the nearest `t_from` of a closed `req` or `neg` window of its relay above it, or to no position; a live
// cursor down to W. A row that claims more than it proves moves nothing: an `open` row, a `live` row with a
// `created_at` window, a `neg` row that covers nothing, the window of another relay. The log names each move with its
// relay, from and to; no session, cursor or relay row is deleted; the `open` row is closed `interrupted` and covers
// nothing.
// Source of truth: docs/spec/collect.md#start-stop-crash (step 3) and #sessions (the written window of a closed
// session is what it covers; `open` covers nothing yet; the two axes never mix); the seeded rows of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_after_unclean_stop() {
    let db = TempDb::new().await;
    let s = seed(&db).await;
    let relays = [s.held, s.lost, s.hostile, s.none, s.ahead];
    let before = seeded_ids(&db).await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    assert_eq!(
        positions(&db, &relays).await,
        BTreeMap::from([
            (s.held, Some(1000)),
            (s.lost, Some(1500)),
            (s.hostile, Some(3000)),
            (s.none, None),
            (s.ahead, Some(s.w_ms)),
        ])
    );
    assert_eq!(
        moves(&log),
        BTreeMap::from([
            (i64::from(s.lost), (1000, "\"Some(1500)\"".to_owned())),
            (i64::from(s.hostile), (1000, "\"Some(3000)\"".to_owned())),
            (i64::from(s.none), (1000, "\"None\"".to_owned())),
            (
                i64::from(s.ahead),
                (s.w_ms + 60_000, format!("\"Some({})\"", s.w_ms))
            ),
        ]),
        "log:\n{log}"
    );
    assert_eq!(seeded_ids(&db).await, before);
    assert_eq!(
        session(&db, s.open_id).await,
        ("interrupted".into(), 5000, 5000)
    );
    let relay_rows: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM relay WHERE id = ANY($1)",
            &[&&relays[..]],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(relay_rows, 5);
}

// Property: a stop between the writes of the repair loses no part of it. ClickHouse refuses the close of the `open`
// sessions to the user `collect` (a writer without INSERT on `sessions`): the start fails with exit 1 after the
// cursor check, and the `open` row, the sign of the unclean stop, stays. The next start, with the grant back, runs
// the repair again: the moved cursors hold, so no move is logged a second time, and the `open` row is closed.
// Source of truth: docs/spec/collect.md#start-stop-crash (step 3: an `open` row is the sign; each step is idempotent;
// a store error at start exits 1, docs/spec/cli.md#exit-codes); the seeded rows; the grants that ClickHouse enforces.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_stopped_midway_runs_again() {
    let db = TempDb::new().await;
    let s = seed(&db).await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    db.revoke_insert("sessions").await;
    let (status, log) = exited(Collect::start(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert_eq!(moves(&log).len(), 4, "log:\n{log}");
    assert_eq!(
        positions(&db, &[s.lost]).await[&s.lost],
        Some(1500),
        "log:\n{log}"
    );
    assert_eq!(session(&db, s.open_id).await.0, "open");

    db.grant_insert("sessions").await;
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(moves(&log).is_empty(), "log:\n{log}");
    assert_eq!(
        positions(&db, &[s.lost, s.hostile]).await,
        BTreeMap::from([(s.lost, Some(1500)), (s.hostile, Some(3000))])
    );
    assert_eq!(
        session(&db, s.open_id).await,
        ("interrupted".into(), 5000, 5000)
    );
}

/// The fallback reads that ClickHouse ran in this database: the read of the `events` key
/// (docs/spec/collect.md#dedupe-map).
async fn fallback_reads(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "SELECT count() FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND startsWith(query, 'SELECT kind, pubkey, created_at, id, min(ins)')",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap()
}

/// A configuration file of the relays `urls` with `provenance`, beside the one of `common::role::config`.
fn config_with(db: &TempDb, urls: &[String], provenance: &str) -> String {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("collect");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}-{provenance}.toml", db.name()));
    let list: Vec<String> = urls.iter().map(|u| format!("\"{u}\"")).collect();
    std::fs::write(
        &path,
        format!(
            "[collect]\nrelays = [{}]\nprovenance = \"{provenance}\"\n\n[resources]\nmemory = \"8GB\"\n",
            list.join(", ")
        ),
    )
    .unwrap();
    path.display().to_string()
}

// Property: the start loads the ids of the last 48 h into the dedupe map before it dials, also with provenance `off`
// (the load reads `events`, as no sighting gives the ids then). Copies of those ids that arrive again after a restart
// are known in RAM: no fallback read, no second body row. A copy of an id from before the 48 h is not loaded: it takes
// one fallback read, which finds its body, so it writes no body either.
// Source of truth: docs/spec/collect.md#start-stop-crash (step 4) and #dedupe-map (fill rule 1, the window load with
// provenance `off`, the fallback read); ClickHouse's own `system.query_log`; `count()` of `events` with merges
// stopped, which shows a repeated body row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn map_loaded_before_dial() {
    for provenance in ["all", "off"] {
        let db = TempDb::new().await;
        let net = replay(2, Vec::new(), Rate::off()).await;
        let now_s = u64::try_from(now_ms() / 1000).unwrap();
        // Two hours old: outside the gap that a restart asks (from W − 120 s), inside the 48 h of the load.
        let recent: Vec<Event> = synthetic_at(20, now_s - 7_200);
        let old: Event = synthetic_at(1, now_s - 49 * 3_600).remove(0);

        let first = Collect::start(&db, &urls(&net));
        live_open(&db, &first, 2).await;
        for e in recent.iter().chain([&old]) {
            net.publish(0, e.clone());
        }
        wait_until("relay 0's copies are in the record", &first, || async {
            count(&db, "SELECT count() FROM sightings").await >= 21
        })
        .await;
        let (status, log) = first.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        assert_eq!(count(&db, "SELECT count() FROM events").await, 21);
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let reads_before = fallback_reads(&db).await;

        let mut env = env(&db, &urls(&net));
        for (k, v) in &mut env {
            if *k == "BIGBROTR_CONFIG" {
                *v = config_with(&db, &urls(&net), provenance);
            }
        }
        let second = Collect::spawn(&env, &[], Stdio::null());
        // The live sessions of the first process are closed: only the second's are open.
        live_open(&db, &second, 2).await;
        // On one socket in this order: when the read of `old` has run, every copy before it has passed the map.
        for e in recent.iter().chain([&old]) {
            net.publish(1, e.clone());
        }
        wait_until(
            "the fallback read of the old copy has run",
            &second,
            || async { fallback_reads(&db).await > reads_before },
        )
        .await;
        let (status, log) = second.term().await;
        assert_eq!(status.code(), Some(0), "{provenance}; log:\n{log}");
        assert_eq!(
            fallback_reads(&db).await - reads_before,
            1,
            "{provenance}: one read, for the copy from before the 48 h"
        );
        assert_eq!(
            count(&db, "SELECT count() FROM events").await,
            21,
            "{provenance}: a second body row"
        );
        if provenance == "all" {
            assert_eq!(
                count(
                    &db,
                    "SELECT count() FROM (SELECT DISTINCT id, relay FROM sightings)"
                )
                .await,
                42,
                "every copy of the second process is a sighting"
            );
        }
    }
}
