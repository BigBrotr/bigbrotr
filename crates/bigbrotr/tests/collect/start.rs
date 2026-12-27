//! The start path of `bigbrotr collect` as a process (docs/spec/collect.md#start-stop-crash, steps 2 to 4): the schema
//! lock and the start table of docs/spec/deploy.md#upgrade, the pause for a migration announcement and the resume as
//! after a start, the completion of a cut epoch from its `epoch_journal` row, the cursor check and the close of the
//! sessions after an unclean stop, and the events that an earlier run stored.
//! The state before a start is written and the record is read with the SQL of this file, from the DDL of
//! docs/spec/data.md, never with product code.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Hostile, Rate};
use bigbrotr_store::migrations::{
    self, CLICKHOUSE, Files, MigrateDoc, Migration, Mode, Options, POSTGRES, SchemaLock,
};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::{Error, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

use super::common::role::{
    CLEAN_STOP, Collect, DEADLINE, clickhouse_admin_url, count, epochs, live_open, postgres_url,
    replay, urls, wait_until,
};
use super::served::{ADMITTED_KNOWN, listening, scrape};
use super::{
    COLLECT, UNANSWERED_GAP, assert_doctor_zero, assert_invariants_zero, copies, doctor, env,
    exited, gap_since, holders, invariants, live_only, live_only_ticking, live_pos, lock_free,
    pairs, recovery_since, relay_ids, w_ms,
};

pub(super) fn now_ms() -> i64 {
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
    /// Its cursor stands 5 min before W, and its one session is an `open` row over `[0, 5000)`.
    held: i32,
    /// Its cursor stands 60 s after W.
    ahead: i32,
    /// Its cursor has no position.
    none: i32,
    /// W of the seeded `batch` row, Unix milliseconds.
    w_ms: i64,
    /// The id of the `open` row of `held`: the sign of an unclean stop.
    open_id: u64,
}

/// The state that an epoch transaction leaves when the disk lied: PostgreSQL holds the `batch` row with W and a cursor
/// after it. Three relays that collect does not list, so no epoch of the test moves their cursors.
async fn seed(db: &TempDb) -> Seeded {
    let pg = db.postgres();
    let mut ids = Vec::new();
    for name in ["held", "ahead", "none"] {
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
    let (held, ahead, none) = (ids[0], ids[1], ids[2]);
    let w_ms = now_ms() - 600_000;
    pg.execute(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES (1, 'live', timestamptz 'epoch' + $1::bigint * interval '1 millisecond', $2, 0, 0)",
        &[&w_ms, &i32::try_from(w_ms / 86_400_000).unwrap()],
    )
    .await
    .unwrap();
    for (relay, pos) in [
        (held, Some(w_ms - 300_000)),
        (ahead, Some(w_ms + 60_000)),
        (none, None),
    ] {
        pg.execute(
            "INSERT INTO cursor (relay, pos) VALUES ($1, $2)",
            &[&relay, &pos],
        )
        .await
        .unwrap();
    }
    let open_id = 900_003;
    db.clickhouse()
        .query(
            "INSERT INTO sessions (id, relay, method, t_from, t_to, started, ended, status) \
             VALUES (?, ?, 'req', 0, 5000, fromUnixTimestamp64Milli(?), 0, 'open')",
        )
        .bind(open_id)
        .bind(u32::try_from(held).unwrap())
        .bind(w_ms - 200_000)
        .execute()
        .await
        .unwrap();
    Seeded {
        held,
        ahead,
        none,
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

/// How many cursors the log says that the start moved back.
fn moved_back(log: &str) -> Option<u64> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|l| (l["msg"].as_str()).is_some_and(|m| m == "start repair: cursors moved back to W"))
        .and_then(|l| l["cursors"].as_u64())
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

// start::killed_run_is_named_once. Property: a run that ends with no line of a clean stop is named by the next start, once,
// and no other start names one: the first start of a database, the start after a clean stop, and (race) a second
// collect that starts while the first one runs, which ends by the lock with its reason in one line. Each clean stop
// writes its signal in its last line. Hostile: SIGKILL, as the kernel ends a process at its memory limit, so the killed
// process writes nothing. Source of truth: docs/spec/collect.md#start-stop-crash; the stderr of each process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_run_is_named_once() {
    const KILLED: &str = "the last run ended without a stop line";
    const NO_STOP: &str = "collect ends with no clean stop";
    const STOPPED: &str = "collect stopped: the last epoch is acknowledged";
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let urls = urls(&net);

    let first = live_only(&db, &urls);
    live_open(&db, &first, 1).await;
    assert_eq!(first.count(KILLED), 0, "first start: {}", first.log());
    let (exit, log) = exited(live_only(&db, &urls)).await;
    assert_eq!(exit.code(), Some(1), "{log}");
    assert!(!log.contains(KILLED), "the first one runs: {log}");
    let end: Vec<&str> = log.lines().filter(|l| l.contains(NO_STOP)).collect();
    assert!(end.len() == 1 && end[0].contains("\"reason\":\""), "{log}");
    first.kill();
    super::engines_quiet(&db).await;

    let after_kill = live_only(&db, &urls);
    // The session of the killed process is `open` until the repair.
    wait_until("the repair of the killed run", &after_kill, || async {
        live(&db, "interrupted").await == 1
    })
    .await;
    live_open(&db, &after_kill, 1).await;
    let (exit, log) = after_kill.term().await;
    assert!(exit.success(), "{log}");
    assert_eq!(log.matches(KILLED).count(), 1, "{log}");
    let end = log.lines().last().unwrap();
    assert!(end.contains(STOPPED) && end.contains("SIGTERM"), "{log}");

    let after_stop = live_only(&db, &urls);
    live_open(&db, &after_stop, 1).await;
    assert_eq!(after_stop.count(KILLED), 0, "{}", after_stop.log());
    let (_, log) = after_stop.signal("INT").await;
    assert!(log.lines().last().unwrap().contains("SIGINT"), "{log}");
}

/// `status --json` on `db`: the state of collect, and the state and the reason of the verdict.
pub(super) fn judged(db: &TempDb, urls: &[String]) -> (String, String, Option<String>) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["status", "--json"])
        .envs(super::common::role::env(db, urls))
        .output()
        .unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = |v: &serde_json::Value| v.as_str().map(str::to_owned);
    (
        text(&doc["roles"]["collect"]["state"]).unwrap_or_else(|| panic!("{doc}")),
        text(&doc["verdict"]["state"]).unwrap(),
        text(&doc["verdict"]["reason"]),
    )
}

// start::clean_stop_is_no_fault. Property: after a SIGTERM `status` reads collect as `stopped` with no `RoleDown`,
// however old its last tick is; a start after it that fails (a file that `config check` refuses) ends the word, and
// once that start is more than 30 s old collect is `stale` and `RoleDown` holds. Source of truth:
// docs/spec/flow.md#alerts (`RoleDown`); the times are moved back with SQL, never waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clean_stop_is_no_fault() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let urls = urls(&net);
    let c = live_only(&db, &urls);
    wait_until("the first tick of collect", &c, || async {
        let part = "SELECT count(*) FROM governor WHERE stages ? 'collect'";
        db.postgres()
            .query_one(part, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 1
    })
    .await;
    assert_eq!(judged(&db, &urls).0, "running");
    // No other role of this installation runs, by its operator, so collect alone can be down.
    let others = "INSERT INTO role_status (role, at, state, since, fields) \
                  SELECT role, now(), 'stopped', now(), '{}' FROM unnest(ARRAY['census', 'maintain', 'serve']) AS role";
    db.postgres().batch_execute(others).await.unwrap();
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
    let older = async || {
        for key in ["at_ms", "started_ms"] {
            let sql = format!(
                "UPDATE governor SET stages = jsonb_set(stages, '{{collect,{key}}}', \
                   to_jsonb((stages #>> '{{collect,{key}}}')::bigint - 3600000)) WHERE stages->'collect' ? '{key}'"
            );
            db.postgres().batch_execute(&sql).await.unwrap();
        }
    };
    older().await;
    let (state, _, reason) = judged(&db, &urls);
    assert_eq!((state.as_str(), reason), ("stopped", None));

    let broken = std::env::temp_dir().join(format!("bigbrotr-stop-{}.toml", std::process::id()));
    std::fs::write(&broken, "[collect]\nno_such_key = 1\n").unwrap();
    let mut env = super::common::role::env(&db, &urls);
    env.push(("BIGBROTR_CONFIG", broken.display().to_string()));
    let (status, log) = exited(Collect::spawn(&env, &[], Stdio::null())).await;
    std::fs::remove_file(&broken).unwrap();
    assert_eq!(status.code(), Some(2), "{log}");
    assert_eq!(
        judged(&db, &urls).0,
        "running",
        "the start has 30 s for its first tick"
    );
    older().await;
    let stale = ["stale", "fail", "RoleDown"].map(str::to_owned);
    let (state, verdict, reason) = judged(&db, &urls);
    assert_eq!([state, verdict, reason.unwrap()], stale);
}

// start::ticks_ask_no_other_role. Property: the tick of collect needs no row of another role: while `role_status`
// cannot be read it goes on, and its part of the `governor` row says nothing of maintain. That part says from its first
// tick on since when the seen-on-no-other shares count, and that they have too few ids yet; the time stays. Source of
// truth: docs/spec/flow.md#who-watches and #status; the rows by SQL, the clock of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ticks_ask_no_other_role() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let before = now_ms();
    let c = live_only_ticking(&db, &urls(&net));
    let part = async || -> Option<serde_json::Value> {
        let sql = "SELECT (stages->'collect')::text FROM governor WHERE stages ? 'collect'";
        let row = db.postgres().query_opt(sql, &[]).await.unwrap()?;
        Some(serde_json::from_str(row.get(0)).unwrap())
    };
    let ticked = async |than: i64| {
        wait_until("collect ticks", &c, || async {
            part()
                .await
                .is_some_and(|p| p["at_ms"].as_i64() > Some(than))
        })
        .await;
        part().await.unwrap()
    };
    let first = ticked(0).await;
    let since = first["no_other"]["since_ms"].as_i64().unwrap();
    assert!((before..=now_ms()).contains(&since), "{first}");
    assert_eq!(first["no_other"]["enough"], false, "{first}");

    let away = "ALTER TABLE role_status RENAME TO away";
    db.postgres().batch_execute(away).await.unwrap();
    let next = ticked(first["at_ms"].as_i64().unwrap()).await;
    assert_eq!(next["no_other"], first["no_other"]);
    assert!(next.get("maintain").is_none(), "{next}");
    let back = "ALTER TABLE away RENAME TO role_status";
    db.postgres().batch_execute(back).await.unwrap();
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "{log}");
}

// Property: after an unclean stop, a cursor after W moves back to W, one with no position gets W, where the stop ended
// live, and one before W, an older gap, does not move. The log says how many moved back; no session, cursor or relay
// row is deleted; the `open` row is closed `interrupted` and covers nothing. After the clean stop of that start
// `collect_span` has the times of every session: of the one that the start closed, and of those that the stop ended.
// Source of truth: docs/spec/collect.md#start-stop-crash (step 3) and #sessions (the written window of a closed session
// is what it covers; `open` covers nothing yet), docs/spec/data.md#collect-span; the seeded rows of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_after_unclean_stop() {
    let db = TempDb::new().await;
    let s = seed(&db).await;
    let relays = [s.held, s.ahead, s.none];
    let before = seeded_ids(&db).await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let positions = positions(&db, &relays).await;
    let want = [
        (s.held, Some(s.w_ms - 300_000)),
        (s.ahead, Some(s.w_ms)),
        (s.none, Some(s.w_ms)),
    ];
    assert_eq!(positions, BTreeMap::from(want));
    assert_eq!(moved_back(&log), Some(1), "log:\n{log}");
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
    assert_eq!(relay_rows, 3);

    let read = async |from: &str| -> Vec<(u32, i64, i64)> {
        let sql = format!(
            "SELECT relay, toUnixTimestamp64Milli(min(a)), toUnixTimestamp64Milli(max(b)) FROM ({from}) \
             GROUP BY relay ORDER BY relay"
        );
        db.clickhouse().query(&sql).fetch_all().await.unwrap()
    };
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE status = 'open'"
        )
        .await,
        0
    );
    let rows = read(
        "SELECT relay, started AS a, greatest(started, ended) AS b FROM sessions UNION ALL SELECT relay, at, at \
         FROM checks WHERE type IN ('open', 'read') AND method = 128 AND relay != 0",
    )
    .await;
    assert!(rows.iter().any(|r| r.2 > s.w_ms), "{rows:?}");
    assert_eq!(
        read("SELECT relay, first_at AS a, last_at AS b FROM collect_span").await,
        rows
    );
}

// Property: with history off the lane of history has nothing to write, and the time up to which an answer is whole goes on
// all the same: the lane seals its epochs with no row, and each brings its W. Source of truth: the clock of the test,
// the `batch` rows of the lane read by SQL, and docs/spec/flow.md#lanes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn as_of_goes_on_with_history_off() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    for _ in 0..2 {
        let now = now_ms();
        wait_until("a W of the lane of history after now", &c, || async {
            let sql = "SELECT count(*) FROM batch WHERE writer = 'bulk' AND w > to_timestamp($1::bigint / 1000.0)";
            let after = db.postgres().query_one(sql, &[&now]).await.unwrap();
            after.get::<_, i64>(0) > 0
        })
        .await;
        // the last epoch of live can be older than this one: its next brings the rest
        wait_until("an answer whole up to after now", &c, || async {
            db.store().as_of_ms().await.unwrap() > Some(now)
        })
        .await;
    }
    let of_history = "SELECT count() FROM sessions WHERE method = 'neg' OR method = 'req' AND NOT JSONHas(filter, 'limit')";
    assert_eq!(count(&db, of_history).await, 0);
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

// Property: a stop between the writes of the repair loses no part of it. A stop inside the completion of a cut epoch
// (PostgreSQL refuses the delete of its journal row after its sightings are written): the start exits 1 before the
// cursor check, the journal row stays whole, and the `open` row, the sign of the unclean stop, stays. A stop after the
// completion (ClickHouse refuses the close of the `open` sessions to the user `collect`): the next start writes the
// same sightings again, deletes the row and logs the epoch, moves the cursor, and exits 2, as for every missing grant,
// with the `open` row still there. The last start completes nothing, moves no cursor a second time, and closes the
// `open` row.
// Source of truth: docs/spec/collect.md#start-stop-crash (step 3: an `open` row is the sign; each step is idempotent;
// step 3.0 goes first; the exit of an engine that refuses a statement, 1, and of `store-privilege`, 2,
// docs/spec/api.md#errors); the seeded rows and the journal row written here with SQL; the trigger and the grants that
// the engines enforce.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_stopped_midway_runs_again() {
    let db = TempDb::new().await;
    let s = seed(&db).await;
    // Ten bodies in `events` and one body that no step stored, all of the relay `held`, whose relay copy is not in
    // ClickHouse: the completion writes it first.
    let relay = u32::try_from(s.held).unwrap();
    let mut entries = planted_bodies(&db, 1_000, 10, relay, 2).await;
    let absent = (
        1,
        entries[0].1,
        1_700_000_500,
        [7; 32],
        relay,
        2,
        now_ms(),
        10,
    );
    entries.push(absent);
    let ins = today();
    put_journal(&db, 2, ins, &entries).await;
    let cut = journal(&db).await;
    let want = sighting_rows(&entries[..10], ins);
    let net = replay(1, Vec::new(), Rate::off()).await;

    refuse_journal_delete(&db, true).await;
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert!(completed(&log).is_empty(), "log:\n{log}");
    assert_eq!(journal(&db).await, cut);
    assert_eq!(sightings_final(&db).await, want);
    assert_eq!(moved_back(&log), None, "log:\n{log}");
    let at = async || positions(&db, &[s.ahead]).await[&s.ahead];
    assert_eq!(at().await, Some(s.w_ms + 60_000));
    assert_eq!(session(&db, s.open_id).await.0, "open");

    refuse_journal_delete(&db, false).await;
    db.revoke_insert("sessions").await;
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(2), "log:\n{log}");
    assert_eq!(completed(&log), [(2, 10, 1)], "log:\n{log}");
    assert!(journal(&db).await.is_empty());
    assert_eq!(sightings_final(&db).await, want);
    assert_eq!(moved_back(&log), Some(1), "log:\n{log}");
    assert_eq!(at().await, Some(s.w_ms), "log:\n{log}");
    assert_eq!(session(&db, s.open_id).await.0, "open");

    db.grant_insert("sessions").await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(completed(&log).is_empty(), "log:\n{log}");
    assert_eq!(moved_back(&log), None, "log:\n{log}");
    assert_eq!(at().await, Some(s.w_ms));
    assert_eq!(
        session(&db, s.open_id).await,
        ("interrupted".into(), 5000, 5000)
    );
    assert_eq!(sightings_final(&db).await, want);
}

/// One journal entry as docs/spec/data.md#postgresql lays out `epoch_journal.rows`: kind, pubkey, created_at, id,
/// relay, method, first_seen (ms), the level at which the body arrives (0: it does not).
type Journaled = (u16, [u8; 32], u64, [u8; 32], u32, i8, i64, i8);

/// The rows of `epoch_journal`, read with SQL: epoch, ins, and the entries cut from the bytes here; `n` is checked.
async fn journal(db: &TempDb) -> Vec<(i64, i32, Vec<Journaled>)> {
    let rows = db
        .postgres()
        .query(
            "SELECT epoch, ins, n, rows FROM epoch_journal ORDER BY epoch",
            &[],
        )
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            let bytes: Vec<u8> = r.get(3);
            let n: i32 = r.get(2);
            assert_eq!(bytes.len(), usize::try_from(n).unwrap() * 88);
            let entries = bytes
                .chunks(88)
                .map(|b| {
                    (
                        u16::from_le_bytes(b[0..2].try_into().unwrap()),
                        b[2..34].try_into().unwrap(),
                        u64::from_le_bytes(b[34..42].try_into().unwrap()),
                        b[42..74].try_into().unwrap(),
                        u32::from_le_bytes(b[74..78].try_into().unwrap()),
                        i8::from_le_bytes(b[78..79].try_into().unwrap()),
                        i64::from_le_bytes(b[79..87].try_into().unwrap()),
                        i8::from_le_bytes(b[87..88].try_into().unwrap()),
                    )
                })
                .collect();
            (r.get(0), r.get(1), entries)
        })
        .collect()
}

/// A journal row of `epoch` with `entries` and the open number of that epoch, taken by the live lane, written with SQL
/// in the layout of docs/spec/data.md#postgresql, as a crash leaves them.
async fn put_journal(db: &TempDb, epoch: i64, ins: i32, entries: &[Journaled]) {
    let mut bytes = Vec::new();
    for (kind, pubkey, created_at, id, relay, method, first_seen, level) in entries {
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(pubkey);
        bytes.extend_from_slice(&created_at.to_le_bytes());
        bytes.extend_from_slice(id);
        bytes.extend_from_slice(&relay.to_le_bytes());
        bytes.extend_from_slice(&method.to_le_bytes());
        bytes.extend_from_slice(&first_seen.to_le_bytes());
        bytes.extend_from_slice(&level.to_le_bytes());
    }
    let n = i32::try_from(entries.len()).unwrap();
    db.postgres()
        .execute(
            "INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES ($1, $2, $3, $4)",
            &[&epoch, &ins, &n, &bytes],
        )
        .await
        .unwrap();
    db.postgres()
        .execute(
            "INSERT INTO open_epoch (epoch, writer) VALUES ($1, 'live')",
            &[&epoch],
        )
        .await
        .unwrap();
}

/// The insert day of now: days since 1970-01-01 UTC (docs/spec/data.md, `ins`).
fn today() -> i32 {
    i32::try_from(now_ms() / 86_400_000).unwrap()
}

/// The SQL of the bodies `from` to `from + n − 1`: kind 1, the pubkey `SHA256('author')`, `created_at`
/// 1,700,000,000 + number, the id `SHA256(toString(number))`, level `meta`.
fn bodies_sql(from: u64, n: u64) -> String {
    format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), toFixedString('', 64), [], '', 0, \
         'meta', {} FROM numbers({from}, {n})",
        today()
    )
}

/// The journal entries of the bodies of `bodies_sql(from, n)` seen by `relay` with `method`, each at its own
/// `first_seen`: the keys as ClickHouse computes them.
async fn body_entries(db: &TempDb, from: u64, n: u64, relay: u32, method: i8) -> Vec<Journaled> {
    let keys: Vec<(String, String, u64)> = db
        .clickhouse()
        .query(
            "SELECT hex(SHA256('author')), hex(SHA256(toString(number))), 1700000000 + number \
             FROM numbers(?, ?) ORDER BY number",
        )
        .bind(from)
        .bind(n)
        .fetch_all()
        .await
        .unwrap();
    let seen = now_ms();
    keys.iter()
        .zip(0_i64..)
        .map(|((pubkey, id, created_at), i)| {
            let pubkey: [u8; 32] = hex::decode(pubkey).unwrap().try_into().unwrap();
            let id: [u8; 32] = hex::decode(id).unwrap().try_into().unwrap();
            (1, pubkey, *created_at, id, relay, method, seen + i, 10)
        })
        .collect()
}

/// `body_entries` whose bodies the admin user wrote into `events` with SQL.
async fn planted_bodies(db: &TempDb, from: u64, n: u64, relay: u32, method: i8) -> Vec<Journaled> {
    db.clickhouse()
        .query(&bodies_sql(from, n))
        .execute()
        .await
        .unwrap();
    body_entries(db, from, n, relay, method).await
}

/// A sighting row: created_at, id in hex, relay, method, src, first_seen (ms), ins, kind.
type SightingOf = (u64, String, u32, i8, u16, i64, u16, u16);

/// Every sighting after the merge.
async fn sightings_final(db: &TempDb) -> Vec<SightingOf> {
    db.clickhouse()
        .query(
            "SELECT created_at, hex(id), relay, toInt8(method), src, toUnixTimestamp64Milli(first_seen), ins, kind \
             FROM sightings FINAL ORDER BY ALL",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The sighting rows that `entries` give with the insert day `ins`, as docs/spec/collect.md#start-stop-crash (step
/// 3.0) writes them: the journal's values, `src` 0, one row per key at its earliest `first_seen`.
fn sighting_rows(entries: &[Journaled], ins: i32) -> Vec<SightingOf> {
    let ins = u16::try_from(ins).unwrap();
    let mut first: BTreeMap<([u8; 32], u32, i8), Journaled> = BTreeMap::new();
    for e in entries {
        let old = first.entry((e.3, e.4, e.5)).or_insert(*e);
        old.6 = old.6.min(e.6);
    }
    let mut out: Vec<SightingOf> = first
        .values()
        .map(|(kind, _, created_at, id, relay, method, seen, _)| {
            let id = hex::encode_upper(id);
            (*created_at, id, *relay, *method, 0, *seen, ins, *kind)
        })
        .collect();
    out.sort();
    out
}

/// The sighting rows of every journal row of `cut` whose body is one of `stored` (hex ids).
fn journaled_rows(
    cut: &[(i64, i32, Vec<Journaled>)],
    stored: &BTreeSet<String>,
) -> Vec<SightingOf> {
    let mut out: Vec<SightingOf> = cut
        .iter()
        .flat_map(|(_, ins, entries)| {
            let kept: Vec<Journaled> = entries
                .iter()
                .filter(|e| stored.contains(&hex::encode_upper(e.3)))
                .copied()
                .collect();
            sighting_rows(&kept, *ins)
        })
        .collect();
    out.sort();
    out
}

/// The ids of `events`, in hex.
async fn stored_ids(db: &TempDb) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT hex(id) FROM events")
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The completions that the log names: epoch, sightings written, bodies not found.
fn completed(log: &str) -> Vec<(u64, u64, u64)> {
    log.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|l| {
            l["msg"]
                .as_str()
                .is_some_and(|m| m.contains("cut epoch completed"))
        })
        .map(|l| {
            (
                l["epoch"].as_u64().unwrap(),
                l["sightings"].as_u64().unwrap(),
                l["not_found"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// Makes PostgreSQL refuse the delete of a journal row (`on`), by a trigger of this database, or lets it again.
async fn refuse_journal_delete(db: &TempDb, on: bool) {
    let sql = if on {
        "CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN RAISE EXCEPTION 'delete refused by the test'; END$$; \
         CREATE TRIGGER refuse_delete BEFORE DELETE ON epoch_journal FOR EACH ROW EXECUTE FUNCTION refuse_delete()"
    } else {
        "DROP TRIGGER refuse_delete ON epoch_journal; DROP FUNCTION refuse_delete()"
    };
    db.postgres().batch_execute(sql).await.unwrap();
}

/// The token of `chain_token`, read here with SQL.
async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0)
}

/// The chain id of the live lane for `table`, in the form of docs/spec/data.md#writer-stopped, built here.
fn chain_id(db: &TempDb, table: &str, token: &str) -> String {
    format!("chain:{}:{table}:live:{token}", db.name())
}

/// The queries with the id `id` whose text holds `text`, as the admin user reads `system.processes`.
async fn running(db: &TempDb, id: &str, text: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, ?) > 0")
        .bind(id)
        .bind(text)
        .fetch_one()
        .await
        .unwrap()
}

/// Stops the query `id` that this test started, as the admin user, and waits for it to end.
async fn kill_query(db: &TempDb, id: &str) {
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id)
        .execute()
        .await
        .unwrap();
}

/// Polls `probe` until it holds, with no process to watch; the deadline names `what`.
async fn until<F, Fut>(what: &str, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let first = Instant::now();
    while !probe().await {
        assert!(first.elapsed() < DEADLINE, "not reached: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The live sessions of the record by status, after the merge.
async fn live(db: &TempDb, status: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE method = 'live' AND status = ?")
        .bind(status)
        .fetch_one()
        .await
        .unwrap()
}

/// Collect on `net`, its relay live, then an epoch of `n` live copies cut after its `events` step: ClickHouse refuses
/// `sightings` to the user `collect`, so the chain sends that epoch again and again and its journal row stays. Returns
/// the process, still running, once the row is there and every body of it is in `events`.
async fn cut_epoch(db: &TempDb, net: &bigbrotr_replay::Handle, n: usize) -> Collect {
    let c = live_only(db, &urls(net));
    live_open(db, &c, 1).await;
    db.revoke_insert("sightings").await;
    let now_s = u64::try_from(now_ms() / 1000).unwrap();
    for e in synthetic_at(n, now_s - 10) {
        net.publish(0, e);
    }
    wait_until("an epoch is cut after its events step", &c, || async {
        let rows = journal(db).await;
        let ids: BTreeSet<String> = rows
            .iter()
            .flat_map(|r| r.2.iter().map(|e| hex::encode_upper(e.3)))
            .collect();
        !ids.is_empty() && ids.is_subset(&stored_ids(db).await)
    })
    .await;
    c
}

/// Waits until a start after a kill has run its repair and dialed: the live session of the killed process is closed
/// `interrupted`, and one live session of this process is open.
async fn repaired_and_live(db: &TempDb, c: &Collect) {
    wait_until("the repair ran and the relay is live", c, || async {
        live(db, "interrupted").await == 1 && live(db, "open").await == 1
    })
    .await;
}

/// A body written with SQL with no sighting and no journal row: `doctor` counts it in `events_without_sighting` and
/// exits 3 (docs/spec/cli.md#doctor). Its insert day is today, the open day that `doctor` reads.
async fn planted_body_counts(db: &TempDb) {
    db.clickhouse()
        .query(&bodies_sql(9_000_000, 1))
        .execute()
        .await
        .unwrap();
    let (doc, code) = doctor(db);
    assert_eq!(doc["invariants"]["events_without_sighting"], 1, "{doc}");
    assert_eq!(code, Some(3), "{doc}");
}

// Property: one crash of collect between the `events` and `sightings` steps of an epoch leaves `doctor` at 0 after the
// next start, with no step for a person. Twice: (1) the process killed while that epoch is sent again and again (the
// writer held its lock), with the ClickHouse relay copies lost; (2) the process killed while an `events` INSERT with
// its chain id still runs on the server, whose bodies a second journal row holds. Each time the relays of the cut
// epoch serve nothing again. While the first process lives, a second collect exits 1 and leaves the row whole. After
// the next start: every stored body of each journal row has its sighting with the journaled relay, method and
// first_seen; a journaled body that never landed has none; the journal is empty; the log names each epoch with the
// sightings written and the bodies not found; `doctor --json` shows 0 in every invariant; a body planted with no
// sighting and no journal row still counts.
// Source of truth: the journal rows read and decoded here with SQL before the start; `events` and `sightings FINAL`
// read with SQL; `system.processes` as the admin user; docs/spec/collect.md#start-stop-crash (step 3.0) and
// docs/spec/cli.md#doctor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_epoch_completed_at_start() {
    // (1) Killed after the `events` step.
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let first = cut_epoch(&db, &net, 20).await;
    let cut = journal(&db).await;
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert!(
        log.contains("another collect holds this database"),
        "log:\n{log}"
    );
    first.kill();
    assert_eq!(
        journal(&db).await,
        cut,
        "the second collect touched the row"
    );
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 0);
    db.grant_insert("sightings").await;
    db.clickhouse()
        .query("TRUNCATE TABLE relays")
        .execute()
        .await
        .unwrap();
    drop(net);
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    repaired_and_live(&db, &c).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let stored = stored_ids(&db).await;
    let want = journaled_rows(&cut, &stored);
    assert_eq!(
        completed(&log),
        [(
            u64::try_from(cut[0].0).unwrap(),
            u64::try_from(want.len()).unwrap(),
            0
        )],
        "log:\n{log}"
    );
    assert_eq!(cut.len(), 1);
    assert!(journal(&db).await.is_empty());
    assert_eq!(sightings_final(&db).await, want);
    assert_doctor_zero(&db);
    db.known_by_the_rule().await;
    planted_body_counts(&db).await;

    // (2) Killed while an `events` INSERT with its chain id runs on the server.
    const ROWS: u64 = 20_000;
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let first = cut_epoch(&db, &net, 20).await;
    let relay: i32 = db
        .postgres()
        .query_one("SELECT id FROM relay", &[])
        .await
        .unwrap()
        .get(0);
    let next = journal(&db).await.last().unwrap().0 + 1;
    let entries = body_entries(&db, 0, ROWS, u32::try_from(relay).unwrap(), 2).await;
    put_journal(&db, next, today(), &entries).await;
    let id = chain_id(&db, "events", &token(&db).await);
    // The retries of the first process send the same id: an insert that met one of them ends at once and is sent again.
    let insert = loop {
        let ch = db.clickhouse_as("collect");
        let sql = format!(
            "{} WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100, min_insert_block_size_rows = 100, \
             min_insert_block_size_bytes = 0",
            bodies_sql(0, ROWS)
        );
        let query_id = id.clone();
        let insert = tokio::spawn(async move {
            ch.query(&sql)
                .with_setting("query_id", query_id)
                .execute()
                .await
        });
        until("the insert runs or ended", || async {
            insert.is_finished() || running(&db, &id, "sleepEachRow").await == 1
        })
        .await;
        if !insert.is_finished() {
            break insert;
        }
    };
    wait_until("bodies of the insert land", &first, || async {
        count(
            &db,
            "SELECT count() FROM events WHERE pubkey = SHA256('author')",
        )
        .await
            > 0
    })
    .await;
    insert.abort();
    assert!(insert.await.unwrap_err().is_cancelled());
    first.kill();
    assert_eq!(running(&db, &id, "sleepEachRow").await, 1);
    let cut = journal(&db).await;
    assert_eq!(cut.len(), 2);
    db.grant_insert("sightings").await;
    drop(net);
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    repaired_and_live(&db, &c).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(running(&db, &id, "sleepEachRow").await, 0);
    let landed = count(
        &db,
        "SELECT count() FROM events WHERE pubkey = SHA256('author')",
    )
    .await;
    assert!(landed > 0 && landed < ROWS, "{landed} bodies landed");
    let stored = stored_ids(&db).await;
    let want = journaled_rows(&cut, &stored);
    let first_epoch = journaled_rows(&cut[..1], &stored).len();
    assert_eq!(
        completed(&log),
        [
            (
                u64::try_from(cut[0].0).unwrap(),
                u64::try_from(first_epoch).unwrap(),
                0
            ),
            (u64::try_from(next).unwrap(), landed, ROWS - landed),
        ],
        "log:\n{log}"
    );
    assert!(journal(&db).await.is_empty());
    assert_eq!(sightings_final(&db).await, want);
    assert_doctor_zero(&db);
    db.known_by_the_rule().await;
    planted_body_counts(&db).await;
}

// Property: when a query of another user holds the true chain id of `events` (the test read the token), the start
// stops before it reads a key: collect exits 1, the journal row stays whole, no sighting is written, the `open`
// session of the killed process stays open (the rest of the repair did not run), and the log names `events` and holds
// no token. Once that query ended, the next start completes the epoch.
// Source of truth: the token read by SQL; the journal, `sightings` and `sessions` read by SQL;
// docs/spec/collect.md#start-stop-crash (step 3.0) and docs/spec/data.md#writer-stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replace_refused_stops_the_start() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    cut_epoch(&db, &net, 20).await.kill();
    let cut = journal(&db).await;
    let token = token(&db).await;
    let id = chain_id(&db, "events", &token);
    // The reader of the test: another user, with query slots of its own (`TempDb::reader`, #1949).
    let reader = db.reader().await;
    let held = tokio::spawn({
        let ch = db.clickhouse_as(&reader);
        let id = id.clone();
        async move {
            ch.query(
                "SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100",
            )
            .with_setting("query_id", id)
            // A test that ends before its KILL leaves no sleeping query: that one holds the CPU slots of every reader.
            .with_setting("cancel_http_readonly_queries_on_client_close", "1")
            .execute()
            .await
        }
    });
    until("the query of reader runs", || async {
        running(&db, &id, "sleepEachRow").await == 1
    })
    .await;

    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert!(log.contains("chain id of events"), "log:\n{log}");
    assert!(!log.contains(&token), "the log holds the token");
    assert!(completed(&log).is_empty(), "log:\n{log}");
    assert_eq!(journal(&db).await, cut);
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 0);
    assert_eq!(live(&db, "open").await, 1);

    // Only now: the engine can still get an insert that the killed process had sent.
    db.grant_insert("sightings").await;
    kill_query(&db, &id).await;
    assert!(held.await.unwrap().is_err());
    drop(net);
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    repaired_and_live(&db, &c).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let want = journaled_rows(&cut, &stored_ids(&db).await);
    assert_eq!(
        completed(&log),
        [(
            u64::try_from(cut[0].0).unwrap(),
            u64::try_from(want.len()).unwrap(),
            0
        )],
        "log:\n{log}"
    );
    assert!(journal(&db).await.is_empty());
    assert_eq!(sightings_final(&db).await, want);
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
            "[collect]\nrelays = [{}]\nprovenance = \"{provenance}\"\nsince = \"none\"\n\n[resources]\nmemory = \"8GB\"\n",
            list.join(", ")
        ),
    )
    .unwrap();
    path.display().to_string()
}

// start::known_after_restart. Property: a copy of an event that an earlier run stored is known after a restart, also with
// provenance `off`: it writes no second body row, and with `all` it writes its sighting. 20 events of 2 hours ago and
// one of 49 hours ago come from the other relay, live, so no read answers them on their way. Source of truth:
// docs/spec/collect.md#dedupe-map; `count()` of `events` with merges stopped, which shows a repeated body row; the count
// of known copies on `/metrics`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_after_restart() {
    for provenance in ["all", "off"] {
        let db = TempDb::new().await;
        let net = replay(2, Vec::new(), Rate::off()).await;
        let now_s = u64::try_from(now_ms() / 1000).unwrap();
        // Outside the gap that a restart asks (from W - 120 s): each comes once more, by the publish below.
        let mut events: Vec<Event> = synthetic_at(20, now_s - 7_200);
        events.extend(synthetic_at(1, now_s - 49 * 3_600));

        let first = live_only(&db, &urls(&net));
        live_open(&db, &first, 2).await;
        for e in &events {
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

        let mut env = env(&db, &urls(&net));
        for (k, v) in &mut env {
            if *k == "BIGBROTR_CONFIG" {
                *v = config_with(&db, &urls(&net), provenance);
            }
        }
        let second = Collect::spawn(&env, &[], Stdio::null());
        let addr = listening(&second).await;
        // The live sessions of the first process are closed: only the second's are open.
        live_open(&db, &second, 2).await;
        for e in &events {
            net.publish(1, e.clone());
        }
        wait_until("21 known copies", &second, || async {
            scrape(addr).await.unwrap()[ADMITTED_KNOWN] >= 21.0
        })
        .await;
        let (status, log) = second.term().await;
        assert_eq!(status.code(), Some(0), "{provenance}; log:\n{log}");
        let bodies = count(&db, "SELECT count() FROM events").await;
        assert_eq!(bodies, 21, "{provenance}: a second body row");
        let copies = "SELECT count() FROM (SELECT DISTINCT id, relay FROM sightings)";
        let want = if provenance == "all" { 42 } else { 21 };
        assert_eq!(count(&db, copies).await, want, "{provenance}");
    }
}

/// The rows of `marked_day`: (table, insert day, `since` in Unix ms).
async fn marks(db: &TempDb) -> BTreeSet<(String, i32, i64)> {
    db.postgres()
        .query(
            "SELECT tbl::text, ins, (extract(epoch FROM since) * 1000)::bigint FROM marked_day",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// The UTC day of a Unix millisecond, in days since 1970-01-01.
fn day_of(ms: i64) -> i32 {
    i32::try_from(ms.div_euclid(86_400_000)).unwrap()
}

// Property: after `kill -9` during an epoch, the restart marks for a rebuild each locator (`id_index`, `tags`,
// `by_time`, `by_author`) on each insert day of the 24 h up to its start, before it closes the `open` sessions; a
// clean stop marks none. The restart whose close of the `open` sessions ClickHouse refuses to the user `collect`
// exits 2 with the marks written and the `open` row still there, so the marks come before the close; the next start
// closes it and adds no mark. A start after a clean stop adds none.
// Source of truth: docs/spec/collect.md#start-stop-crash (steps 3.2 and 3.3: the marks after an unclean stop, the
// close last) and docs/spec/data.md#postgresql (`marked_day`); the rows read with SQL; the days by hand from the
// `since` that each mark keeps, which the test brackets by its own clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_9_marks_locator_days() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let publish = |n: usize| {
        let now_s = u64::try_from(now_ms() / 1000).unwrap();
        for e in synthetic_at(n, now_s - 5) {
            net.publish(0, e);
        }
    };
    // A clean stop, then a start: no mark.
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    publish(3);
    wait_until("the copies are in the record", &c, || async {
        count(&db, "SELECT count() FROM sightings").await >= 3
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let clean = marks(&db).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(
        marks(&db).await,
        clean,
        "a start after a clean stop marked a day"
    );

    // A kill during an epoch.
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    publish(3);
    wait_until("the new copies are in the record", &c, || async {
        count(&db, "SELECT count() FROM sightings").await >= 6
    })
    .await;
    c.kill();
    let killed = marks(&db).await;
    db.revoke_insert("sessions").await;
    let before = now_ms();
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    let after = now_ms();
    assert_eq!(status.code(), Some(2), "log:\n{log}");
    assert_eq!(
        live(&db, "open").await,
        1,
        "the close went before the marks"
    );
    let marked = marks(&db).await;
    let new: Vec<&(String, i32, i64)> = marked.difference(&killed).collect();
    assert!(!new.is_empty(), "log:\n{log}");
    let since = new[0].2;
    assert!(before <= since && since <= after, "{new:?}");
    let days: Vec<i32> = (day_of(since - 86_400_000)..=day_of(since)).collect();
    for tbl in ["id_index", "tags", "by_time", "by_author"] {
        for &d in &days {
            assert!(
                marked.iter().any(|(t, ins, _)| t == tbl && *ins == d),
                "{tbl} day {d}: {marked:?}"
            );
        }
    }
    for (tbl, ins, at) in &new {
        assert!(days.contains(ins) && *at == since, "{tbl} {ins} {at}");
    }
    assert_eq!(
        marked.len(),
        killed.len() + new.len(),
        "a mark that was there changed"
    );

    db.grant_insert("sessions").await;
    let c = live_only(&db, &urls(&net));
    repaired_and_live(&db, &c).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    // The days of the first marks only: a restart after 00:00 UTC marks a new day too.
    let of_days = |m: &BTreeSet<(String, i32, i64)>| -> Vec<(String, i32, i64)> {
        m.iter()
            .filter(|(_, ins, _)| days.contains(ins))
            .cloned()
            .collect()
    };
    assert_eq!(
        of_days(&marks(&db).await),
        of_days(&marked),
        "the start after the repair marked again"
    );
}

/// The replay relay of `sigterm_closes_history_at_w` with its own corpus and mode, on `RELAYS_AT`.
async fn one_relay(
    corpus: Vec<Event>,
    hostile: Hostile,
    class: bigbrotr_replay::Class,
) -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn_with_paths_on(
        super::common::role::RELAYS_AT,
        bigbrotr_replay::Config {
            corpus,
            relays: 0,
            rate: Rate::off(),
            hostile: vec![hostile],
            classes: vec![class],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap()
}

/// The `REQ` filters of a history walk that relay 0 of `net` received, in order: no `ids`, not the live `limit` 0.
fn walk_reqs(net: &bigbrotr_replay::Handle) -> Vec<bigbrotr_replay::Filter> {
    net.counters(0)
        .reqs
        .into_iter()
        .filter(|q| q.sub.starts_with('h'))
        .flat_map(|q| q.filters)
        .filter(|f| f.ids.is_none() && f.limit != Some(0))
        .collect()
}

/// The port of a listener in front of relay 0 of `net`. It passes every byte, until the relay has request `page` of a
/// walk: from then on the role gets no byte of the relay, so that page never ends. The count is of the relay, not of a
/// poll of the test, so the walk goes no page further and never waits for the requests a minute of its host.
async fn held_at(net: &Arc<bigbrotr_replay::Handle>, page: usize) -> u16 {
    let front = tokio::net::TcpListener::bind((super::common::role::RELAYS_AT, 0))
        .await
        .unwrap();
    let port = front.local_addr().unwrap().port();
    let net = Arc::clone(net);
    tokio::spawn(async move {
        while let Ok((role, _)) = front.accept().await {
            let net = Arc::clone(&net);
            tokio::spawn(async move {
                let relay = tokio::net::TcpStream::connect(net.addr(0)).await?;
                let (mut from_role, mut to_role) = role.into_split();
                let (mut from_relay, mut to_relay) = relay.into_split();
                let answers = async {
                    let mut bytes = vec![0; 65_536];
                    loop {
                        let n = from_relay.read(&mut bytes).await?;
                        if walk_reqs(&net).len() >= page {
                            std::future::pending::<()>().await;
                        }
                        if n == 0 {
                            return Ok(());
                        }
                        to_role.write_all(&bytes[..n]).await?;
                    }
                };
                tokio::select! {
                    asked = tokio::io::copy(&mut from_role, &mut to_relay) => asked.map(drop),
                    answered = answers => answered,
                }
            });
        }
    });
    port
}

// Property: SIGTERM during a `REQ` walk and a NIP-77 session exits 0 within 30 s and leaves no `open` session; the
// `req` row covers exactly the stretch walked and checked, the `neg` row covers nothing, and the `wanted` rows of the
// NIP-77 session stay; every final row ends at or before W. Relay A, paged, holds 1,000 events of one per second and
// cuts each page at 3 (`Hostile::PageCap`), so its walk has hundreds of pages; the listener in front of it (`held_at`)
// passes no answer from the fourth page on, and the walk waits on that page when SIGTERM comes. Its first spot check
// would come after 100 pages, so the stretch walked and checked is empty and the row covers nothing; the stretch of a
// passed check is the rule of the actor (net `tests/session.rs`). Relay B, NIP-77, announces 20,000 events of its own
// that it never serves (`Hostile::AdvertisePopular`): its session waits on the `wanted` ids that it asks by id.
// Hostile: A stops answering mid-walk, B never serves. Oracles: the request log of each replay relay; `sessions FINAL`,
// `wanted` and `batch`, read with SQL of this test; the rule of docs/spec/collect.md#sessions ("Partial coverage, one
// rule": a check after each 100 pages sets the bottom of the checked stretch to the `until` of the next page + 1) and
// #start-stop-crash ("Clean stop").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_closes_history_at_w() {
    let db = TempDb::new().await;
    let now_s = u64::try_from(now_ms() / 1000).unwrap();
    let a = one_relay(
        synthetic_at(1_000, now_s - 1_060),
        Hostile::PageCap { events: 3 },
        bigbrotr_replay::Class::Paged,
    )
    .await;
    let a = Arc::new(a);
    let b = one_relay(
        synthetic_at(20_000, now_s - 30_000),
        Hostile::AdvertisePopular,
        bigbrotr_replay::Class::Nip77(bigbrotr_replay::Nip77::default()),
    )
    .await;
    let list = [
        format!("ws://r0.replay.test:{}", held_at(&a, 4).await),
        format!("ws://r1.replay.test:{}", b.addr(0).port()),
    ];
    // Classes as a probe of now writes them: the role does not probe, and history starts at its first step.
    let mut ids = Vec::new();
    for (url, class) in list
        .iter()
        .zip([bigbrotr_core::Class::Paged, bigbrotr_core::Class::Nip77])
    {
        let id = db
            .store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await
            .unwrap();
        let probe = bigbrotr_store::pg::Probe {
            history_filter: None,
            class: Some(class),
            probed_at: Some(SystemTime::now()),
            auth_required: Some(false),
            broad_filters_refused: Some(false),
        };
        db.store()
            .write_probe(id, SystemTime::now(), &probe)
            .await
            .unwrap();
        ids.push(id.0);
    }
    let c = Collect::spawn(&super::common::role::env(&db, &list), &[], Stdio::null());
    // The ids of B's `wanted` rows.
    let wanted = || {
        let db = &db;
        let relay = i32::try_from(ids[1]).unwrap();
        async move {
            db.postgres()
                .query("SELECT id FROM wanted WHERE relay = $1", &[&relay])
                .await
                .unwrap()
                .iter()
                .map(|r| r.get::<_, Vec<u8>>(0))
                .collect::<BTreeSet<_>>()
        }
    };
    wait_until("the fourth page of A's walk is asked", &c, || async {
        walk_reqs(&a).len() == 4
    })
    .await;
    wait_until("B's session waits on its wanted ids", &c, || async {
        !wanted().await.is_empty()
            && b.counters(0)
                .reqs
                .iter()
                .any(|q| q.filters.iter().any(|f| f.ids.is_some()))
    })
    .await;
    // The rows of B before the stop. Its body requests go on until the process ends (#1974): the 18 requests of a
    // minute of its host can all go at once, so which rows are left at the stop is read from B's own log after it.
    let waits = wanted().await;
    let (status, log) = c.term_within(CLEAN_STOP).await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE status = 'open'"
        )
        .await,
        0,
        "log:\n{log}"
    );
    let w: i64 = db
        .postgres()
        .query_one(
            "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = 'live'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let rows: Vec<(u32, String, String, u64, u64, i64)> = db
        .clickhouse()
        .query(
            "SELECT relay, toString(method), toString(status), t_from, t_to, toUnixTimestamp64Milli(ended) \
             FROM sessions FINAL WHERE method IN ('req', 'neg') ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap();
    for r in &rows {
        assert!(r.5 <= w, "{r:?} ends after W {w}");
    }
    // A: one session, which the stop cut on its fourth page: its top is the `until` of its first page + 1 (rule 1 of
    // #req-walk), and with fewer than 101 requests no spot check passed, so its checked stretch is empty.
    let reqs = walk_reqs(&a);
    assert_eq!(reqs.len(), 4, "the walk went past its fourth page");
    let top = reqs[0].until.unwrap() + 1;
    let row: Vec<_> = rows.iter().filter(|r| r.0 == ids[0]).collect();
    assert_eq!(row.len(), 1, "{rows:?}");
    assert_eq!(
        (row[0].1.as_str(), row[0].2.as_str(), row[0].3, row[0].4),
        ("req", "interrupted", top, top),
        "{rows:?}"
    );
    // B: its session covers nothing, and its wanted rows stay.
    let row = rows
        .iter()
        .rfind(|r| r.0 == ids[1] && r.1 == "neg")
        .unwrap();
    assert_eq!(row.2, "interrupted", "{rows:?}");
    assert_eq!(row.3, row.4, "{rows:?}");
    // An id leaves `wanted` only at its third failed attempt (docs/spec/collect.md#nip77, "Unserved ids"); the stop
    // deletes no row. B serves none, so every id that B was asked fewer than 3 times over the run keeps its row.
    let mut asked: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    for f in b.counters(0).reqs.iter().flat_map(|q| &q.filters) {
        for id in f.ids.iter().flatten() {
            *asked.entry(id.0.to_vec()).or_default() += 1;
        }
    }
    let kept: BTreeSet<Vec<u8>> = waits
        .into_iter()
        .filter(|id| asked.get(id).copied().unwrap_or(0) < 3)
        .collect();
    assert!(
        !kept.is_empty(),
        "no wanted id of B was asked fewer than 3 times"
    );
    let after = wanted().await;
    assert!(
        kept.is_subset(&after),
        "a wanted row went: {} of {}",
        kept.difference(&after).count(),
        kept.len()
    );
}

/// The ClickHouse files of a release one file ahead of this binary: a new table `pause_probe`.
fn ahead() -> Vec<Migration> {
    let next = Migration {
        version: CLICKHOUSE.last().map_or(0, |m| m.version) + 1,
        name: "pause_probe",
        sql: "-- online\nCREATE TABLE IF NOT EXISTS pause_probe (x UInt64 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x",
    };
    CLICKHOUSE.iter().copied().chain([next]).collect()
}

/// A `migrate` of `ahead` as a task, on a store of its own as the admin user, with its 300 s wait on the returned clock:
/// it writes the announcement, then waits for the schema lock in exclusive mode until every role released it or 300 s
/// passed on the clock (docs/spec/deploy.md#upgrade, steps 1, 3 and 4).
fn migrate_ahead(db: &TempDb) -> (JoinHandle<Result<MigrateDoc, Error>>, Arc<Manual>) {
    let clock = Arc::new(Manual::new(0));
    let (ch, pg, of_run) = (
        clickhouse_admin_url(db),
        postgres_url(db),
        Arc::clone(&clock),
    );
    let run = tokio::spawn(async move {
        let store = Store::connect(&ch, &pg).await?;
        let clickhouse = ahead();
        let o = Options {
            files: Files {
                clickhouse: &clickhouse,
                postgres: POSTGRES,
            },
            clock: &*of_run,
            ..Options::new()
        };
        migrations::run(&store, &o).await
    });
    (run, clock)
}

/// Waits until the `migrate` of `clock` waits for the schema lock: it asks its clock for its deadline once its
/// announcement is written.
async fn announced(clock: &Manual) {
    tokio::time::timeout(DEADLINE, clock.deadline().wait_for(Option::is_some))
        .await
        .expect("migrate wrote no announcement in time")
        .unwrap();
}

/// Lets that `migrate` give up: 300 s pass on its clock. It deletes the row and exits 1 naming the holders, which this
/// returns.
async fn give_up(run: JoinHandle<Result<MigrateDoc, Error>>, clock: &Manual) -> String {
    clock.set(300_000);
    let e = tokio::time::timeout(DEADLINE, run)
        .await
        .expect("migrate did not give up in time")
        .unwrap()
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    e.to_string()
}

/// A role that holds the schema lock and never lets it go, as one whose cancel takes longer than the wait of `migrate`:
/// the `migrate` of the test can only give up (docs/spec/deploy.md#upgrade, step 4).
async fn stuck(db: &TempDb) -> SchemaLock {
    SchemaLock::shared(db.store(), "census")
        .await
        .unwrap()
        .unwrap()
}

/// The application names of the sessions of the roles that hold an advisory lock in shared mode in this database,
/// sorted: only the schema lock is taken in that mode (docs/spec/deploy.md#upgrade). An epoch transaction holds it too,
/// for its `batch` row (trigger batch_fence), on the writer's connection, which has no name: it is no hold of a role.
async fn schema_holders(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT a.application_name FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND l.mode = 'ShareLock' AND l.granted AND a.application_name <> '' \
             AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// What the record holds: the `batch` rows of collect (each epoch writes one), and `events`, `sightings` and
/// `sessions` after the merge.
async fn record(db: &TempDb) -> (i64, u64, u64, u64) {
    (
        epochs(db).await,
        count(db, "SELECT count() FROM events FINAL").await,
        count(db, "SELECT count() FROM sightings FINAL").await,
        count(db, "SELECT count() FROM sessions FINAL").await,
    )
}

fn publish(net: &bigbrotr_replay::Handle, events: &[Event]) {
    for r in 0..net.urls().len() {
        for e in events {
            net.publish(r, e.clone());
        }
    }
}

/// `n` events at the seconds from `ago` seconds before now on.
pub(super) fn ago(n: usize, ago: u64) -> Vec<Event> {
    synthetic_at(n, u64::try_from(now_ms() / 1000).unwrap() - ago)
}

/// Waits until the log of `c` holds `text` `n` times.
async fn logged(c: &Collect, text: &str, n: usize) {
    wait_until(&format!("{n} lines with {text:?}"), c, || async {
        c.count(text) >= n
    })
    .await;
}

/// The live sessions after the merge that end after `w_ms`, and the `open` sessions.
async fn past_w_or_open(db: &TempDb, w_ms: i64) -> u64 {
    count(
        db,
        &format!(
            "SELECT count() FROM sessions FINAL WHERE status = 'open' OR toUnixTimestamp64Milli(ended) > {w_ms}"
        ),
    )
    .await
}

// Property: a live migration announcement makes collect pause at a governor tick: it closes every session at W (no
// `open` row, none ends past W), acknowledges its last epoch, releases the schema lock and writes nothing while the
// relays keep taking events; when `migrate` gives up and deletes the row, collect resumes as after a start: each relay
// asks its gap as `req` from W − 120 s, and every event that the relays took during the pause has a `req` sighting of
// each relay and no `live` one. Hostile: the relays keep taking events across the pause. Restricted: collect reads
// the engines as the ClickHouse user `collect`; the role that holds on is another role. Sources of truth:
// docs/spec/collect.md#start-stop-crash ("An upgrade", step 6) and docs/spec/deploy.md#upgrade (steps 1, 2 and 4);
// pg_locks and pg_stat_activity; the `batch` rows and the record by SQL; the `migrate` of the store with one file more
// than this binary; the `REQ` log of the replay relays and the events the test published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcement_pauses_and_resumes() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only_ticking(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let ids = relay_ids(&db, &net).await;
    let live = ago(3, 100);
    publish(&net, &live);
    wait_until("the live copies are written", &c, || async {
        pairs(&db, "live").await == copies(&live, &ids)
    })
    .await;
    assert_eq!(schema_holders(&db).await, ["bigbrotr collect"]);

    let census = stuck(&db).await;
    let (run, clock) = migrate_ahead(&db);
    announced(&clock).await;
    logged(&c, "collect paused for a migration", 1).await;
    let w = w_ms(&db).await;
    assert_eq!(past_w_or_open(&db, w).await, 0);
    assert_eq!(schema_holders(&db).await, ["bigbrotr census"]);
    let written = record(&db).await;
    let paused = ago(5, 50);
    publish(&net, &paused);
    assert!(
        !run.is_finished(),
        "migrate waits for the role that holds on"
    );
    assert_eq!(record(&db).await, written, "nothing written while paused");

    lock_free(&db, &c).await;
    let held = give_up(run, &clock).await;
    assert!(
        held.contains("bigbrotr census") && !held.contains("bigbrotr collect"),
        "{held}"
    );
    wait_until("each relay gave the events of the pause", &c, || async {
        (0..2).all(|r| !recovery_since(&net, r).is_empty())
            && pairs(&db, "req").await.is_superset(&copies(&paused, &ids))
    })
    .await;
    live_open(&db, &c, 2).await;
    for r in 0..2 {
        assert_eq!(recovery_since(&net, r), [Some(gap_since(w))], "relay {r}");
    }
    assert!(pairs(&db, "live").await.is_disjoint(&copies(&paused, &ids)));
    assert_eq!(c.count("collect starts"), 2);
    assert_eq!(
        schema_holders(&db).await,
        ["bigbrotr census", "bigbrotr collect"]
    );
    census.release().await.unwrap();
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: start step 2 follows the table of docs/spec/deploy.md#upgrade. An older database (the last row of the
// PostgreSQL ledger gone) or a live announcement: collect waits for `migrate` and writes nothing, then starts once the
// ledger is whole or the announcement is gone (equal: it starts). A newer database (a ClickHouse ledger row above the
// files of this binary): exit 2 with "schema is newer than this binary". A changed fingerprint (a PostgreSQL ledger
// row with another SHA-256, of a build without the tables that the take of the collect lock writes): exit 2 naming the
// file. Restricted: the ClickHouse user `collect` reads its ledger.
// Sources of truth: the table of docs/spec/deploy.md#upgrade; the ledgers written by SQL from the DDL of
// docs/spec/data.md#migrations; the record by SQL; the exit code and stderr of the process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn schema_states() {
    let net = replay(1, Vec::new(), Rate::off()).await;

    let db = TempDb::new().await;
    let row = db
        .postgres()
        .query_one(
            "DELETE FROM schema_migrations WHERE version = (SELECT max(version) FROM schema_migrations) \
             RETURNING version, name, sha256, applied",
            &[],
        )
        .await
        .unwrap();
    let (version, name, sha, applied): (i32, String, String, SystemTime) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    let c = live_only(&db, &urls(&net));
    logged(&c, "the schema is older than this binary", 1).await;
    assert_eq!(record(&db).await, (0, 0, 0, 0), "older: nothing written");
    db.postgres()
        .execute(
            "INSERT INTO schema_migrations (version, name, sha256, applied) VALUES ($1, $2, $3, $4)",
            &[&version, &name, &sha, &applied],
        )
        .await
        .unwrap();
    live_open(&db, &c, 1).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "older, then equal; log:\n{log}");

    let db = TempDb::new().await;
    let census = stuck(&db).await;
    let (run, clock) = migrate_ahead(&db);
    announced(&clock).await;
    let c = live_only(&db, &urls(&net));
    logged(&c, "a migration is announced", 1).await;
    assert_eq!(
        record(&db).await,
        (0, 0, 0, 0),
        "announced: nothing written"
    );
    give_up(run, &clock).await;
    live_open(&db, &c, 1).await;
    census.release().await.unwrap();
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "announced, then equal; log:\n{log}");

    let db = TempDb::new().await;
    db.clickhouse()
        .query(
            "INSERT INTO schema_migrations (version, name, sha256, applied) \
             VALUES (9999, 'from_a_later_release', repeat('0', 64), now64(3))",
        )
        .execute()
        .await
        .unwrap();
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(2), "newer; log:\n{log}");
    assert!(log.contains("schema is newer than this binary"), "{log}");
    assert_eq!(record(&db).await, (0, 0, 0, 0), "newer: nothing written");

    let db = TempDb::new().await;
    db.postgres()
        .execute(
            "UPDATE schema_migrations SET sha256 = repeat('0', 64) WHERE version = 1",
            &[],
        )
        .await
        .unwrap();
    db.postgres()
        .batch_execute("DROP TABLE collect_fence, collect_stop")
        .await
        .unwrap();
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(2), "changed; log:\n{log}");
    assert!(log.contains("migrations/postgres/0001_"), "{log}");
    assert_eq!(record(&db).await, (0, 0, 0, 0), "changed: nothing written");
}

/// The clean-stop mark (docs/spec/statistics.md#clean-stop).
async fn clean(db: &TempDb) -> bool {
    db.postgres()
        .query_one("SELECT clean FROM collect_stop WHERE id = 1", &[])
        .await
        .unwrap()
        .get(0)
}

/// The tables of the PostgreSQL database of the test, by its catalog.
async fn postgres_tables(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema()",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

// Property: collect started before `migrate` waits and starts after it. On an empty pair, and in the middle of an
// upgrade (the ClickHouse files applied, no PostgreSQL table yet), it logs that the schema is older, holds no collect
// lock and makes nothing. Race: of three that wait, one starts once `migrate` applied the rest, and the others exit 1
// at its lock. The one that runs has cleared the clean-stop mark, and its clean stop sets it. Sources of truth: the
// start table of docs/spec/deploy.md#upgrade; docs/spec/collect.md#role; docs/spec/statistics.md#clean-stop;
// `pg_locks`, `pg_tables` and `collect_stop` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unmigrated_waits_then_starts() {
    let net = replay(1, Vec::new(), Rate::off()).await;
    // The user `collect` of the server, which the schema file makes: a new engine has it only after a first `migrate`.
    let _users = TempDb::new().await;
    let db = TempDb::unmigrated().await;
    let older = "the schema is older than this binary";
    let mut waiting = vec![live_only(&db, &urls(&net)), live_only(&db, &urls(&net))];
    for c in &waiting {
        logged(c, older, 1).await;
    }
    assert_eq!(
        holders(&db, COLLECT).await,
        BTreeSet::new(),
        "empty: no lock"
    );
    assert_eq!(postgres_tables(&db).await, 0, "empty: nothing written");

    let half = Options {
        files: Files {
            clickhouse: CLICKHOUSE,
            postgres: &[],
        },
        ..Options::new()
    };
    migrations::run(db.store(), &half).await.unwrap();
    waiting.push(live_only(&db, &urls(&net)));
    logged(&waiting[2], older, 1).await;
    assert!(waiting.iter().all(|c| !c.ended()));
    assert_eq!(
        holders(&db, COLLECT).await,
        BTreeSet::new(),
        "half: no lock"
    );
    assert_eq!(postgres_tables(&db).await, 0, "half: nothing written");

    migrations::migrate(db.store(), Mode::Apply).await.unwrap();
    let first = Instant::now();
    while waiting.iter().filter(|c| c.ended()).count() < 2 {
        assert!(first.elapsed() < DEADLINE, "more than one collect runs");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (ended, mut runs): (Vec<_>, Vec<_>) = waiting.into_iter().partition(Collect::ended);
    for c in ended {
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(1), "log:\n{log}");
        assert!(log.contains("another collect holds this database"), "{log}");
    }
    let c = runs.pop().expect("one collect runs");
    live_open(&db, &c, 1).await;
    assert!(!clean(&db).await, "a collect that runs has no clean stop");
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(clean(&db).await, "log:\n{log}");
}

// Property: a start in the middle of an upgrade by a later release waits for its end. While that `migrate` applies (it
// holds the schema lock in exclusive mode, and the ledger table has the mark of a file that this binary does not know)
// collect waits for the schema lock without the collect lock; once the file has its ledger row, collect exits 2 with
// "schema is newer than this binary", never with the message to build the database again. Sources of truth: the start
// table of docs/spec/deploy.md#upgrade; the mark of docs/spec/data.md#migrations, "Run again"; `pg_locks`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_waits_for_an_apply() {
    let net = replay(1, Vec::new(), Rate::off()).await;
    let db = TempDb::new().await;
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();
    let sql = async |text: String| db.clickhouse().query(&text).execute().await.unwrap();
    let sha = "0".repeat(64);
    sql(format!(
        "ALTER TABLE schema_migrations MODIFY COMMENT 'applying 9999_from_a_later_release {sha}'"
    ))
    .await;
    let c = live_only(&db, &urls(&net));
    wait_until("collect waits for the schema lock", &c, || async {
        db.postgres()
            .query_one(
                "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                 WHERE l.locktype = 'advisory' AND l.mode = 'ShareLock' AND NOT l.granted \
                 AND a.application_name = 'bigbrotr collect' \
                 AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                &[],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 1
    })
    .await;
    assert_eq!(holders(&db, COLLECT).await, BTreeSet::new());
    sql(format!(
        "INSERT INTO schema_migrations (version, name, sha256, applied) \
         VALUES (9999, 'from_a_later_release', '{sha}', now64(3))"
    ))
    .await;
    sql("ALTER TABLE schema_migrations MODIFY COMMENT ''".to_owned()).await;
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();
    let (status, log) = exited(c).await;
    assert_eq!(status.code(), Some(2), "log:\n{log}");
    assert!(log.contains("schema is newer than this binary"), "{log}");
    assert_eq!(record(&db).await, (0, 0, 0, 0), "nothing written");
}

// Property: a pause survives the races around it. (1) `migrate` gives up while collect still commits its last epoch
// (at the line that asks the pause): collect ends its pause and resumes. (2) Two collect processes against one
// announcement: the paused one is killed (SIGKILL), a second starts and waits at step 2 holding the collect lock, a
// third exits 1 at that lock; after `migrate` gives up the second resumes and asks each gap from the W of the pause
// − 120 s. (3) A SIGTERM during the pause ends collect with exit 0. Each time nothing is written while paused, and
// after the last stop every invariant of doctor/1 is 0. Sources of truth: docs/spec/collect.md#role (one collect per
// database: exit 1) and #start-stop-crash ("An upgrade", "Clean stop"); docs/spec/deploy.md#upgrade; the `batch` rows
// and the record by SQL; the `REQ` log of the replay relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcement_races() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let census = stuck(&db).await;

    // On the tick of 10 s: the announcement is gone before this process frees the collect lock, so only its wait of one
    // tick keeps its next take behind the end of the old backend.
    let a = live_only(&db, &urls(&net));
    live_open(&db, &a, 2).await;
    let (run, clock) = migrate_ahead(&db);
    announced(&clock).await;
    logged(&a, "collect pauses", 1).await;
    give_up(run, &clock).await;
    logged(&a, "collect paused for a migration", 1).await;
    logged(&a, "collect starts", 2).await;
    live_open(&db, &a, 2).await;

    let (run, clock) = migrate_ahead(&db);
    announced(&clock).await;
    logged(&a, "collect paused for a migration", 2).await;
    let w = w_ms(&db).await;
    assert_eq!(past_w_or_open(&db, w).await, 0);
    a.kill();
    let written = record(&db).await;
    let b = live_only_ticking(&db, &urls(&net));
    logged(&b, "a migration is announced", 1).await;
    let (status, log) = exited(live_only(&db, &urls(&net))).await;
    assert_eq!(status.code(), Some(1), "a third collect; log:\n{log}");
    assert!(log.contains("another collect holds this database"), "{log}");
    assert_eq!(record(&db).await, written, "nothing written while paused");
    let before: Vec<usize> = (0..2).map(|r| recovery_since(&net, r).len()).collect();
    give_up(run, &clock).await;
    live_open(&db, &b, 2).await;
    wait_until("each relay asked its gap", &b, || async {
        (0..2).all(|r| recovery_since(&net, r).len() > before[r])
    })
    .await;
    for r in 0..2 {
        assert_eq!(
            recovery_since(&net, r).last(),
            Some(&Some(gap_since(w))),
            "relay {r}"
        );
    }

    let (run, clock) = migrate_ahead(&db);
    announced(&clock).await;
    logged(&b, "collect paused for a migration", 1).await;
    let (status, log) = b.term().await;
    assert_eq!(status.code(), Some(0), "SIGTERM while paused; log:\n{log}");
    give_up(run, &clock).await;
    census.release().await.unwrap();
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a pause while each relay has a gap that no recovery answered keeps the gap's start: after a clean stop at
// W1, a start whose recoveries get no `EOSE` (`UNANSWERED_GAP`) keeps each live `pos` at W1; an announcement pauses
// collect, which leaves each `pos` at W1, not at the W of the pause; after `migrate` gives up, each relay asks again
// from W1 − 120 s, and the events published during the pause have their `req` sightings. Hostile: a recovery in
// flight at the pause. Sources of truth: docs/spec/collect.md#live ("the kept start of a gap") and #start-stop-crash
// ("An upgrade": the `pos` statement, then step 6); the cursors by SQL; the `REQ` log of the replay relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcement_during_gap_keeps_its_start() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let first = live_only(&db, &urls(&net));
    live_open(&db, &first, 2).await;
    let (status, log) = first.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let ids = relay_ids(&db, &net).await;
    let w1 = w_ms(&db).await;
    for r in 0..2 {
        net.set_hostile(r, Some(UNANSWERED_GAP)).unwrap();
    }
    let census = stuck(&db).await;
    let c = live_only_ticking(&db, &urls(&net));
    wait_until("every recovery is open", &c, || async {
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE method = 'req' AND status = 'open'",
        )
        .await
            == 2
    })
    .await;
    wait_until("W has moved on", &c, || async { w_ms(&db).await > w1 }).await;
    assert_eq!(live_pos(&db, &ids).await, [Some(w1), Some(w1)]);
    let (run, clock) = migrate_ahead(&db);
    announced(&clock).await;
    logged(&c, "collect paused for a migration", 1).await;
    assert_eq!(live_pos(&db, &ids).await, [Some(w1), Some(w1)]);
    let paused = ago(4, 20);
    publish(&net, &paused);
    lock_free(&db, &c).await;
    give_up(run, &clock).await;
    wait_until(
        "each relay asked again and gave the events of the pause",
        &c,
        || async {
            (0..2).all(|r| recovery_since(&net, r).len() == 2)
                && pairs(&db, "req").await.is_superset(&copies(&paused, &ids))
        },
    )
    .await;
    for r in 0..2 {
        assert_eq!(
            recovery_since(&net, r),
            [Some(gap_since(w1)), Some(gap_since(w1))],
            "relay {r}"
        );
    }
    assert_eq!(live_pos(&db, &ids).await, [Some(w1), Some(w1)]);
    census.release().await.unwrap();
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_invariants_zero(&invariants(&db).await, &log);
}

/// The key of the schema lock as #624 names it ("bbschema").
const SCHEMA_KEY: i64 = 0x6262_7363_6865_6d61;

/// The backends of collect that hold the schema lock in this database (pg_locks, pg_stat_activity). In a transaction
/// `pg_stat_activity` keeps the rows of its first read, so a hold that collect took after it has no row there: each
/// call reads it new.
async fn collect_holds(db: &TempDb) -> Vec<i32> {
    let pg = db.postgres();
    pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
        .await
        .unwrap();
    pg.query(
        "SELECT l.pid FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE l.locktype = 'advisory' AND l.mode = 'ShareLock' AND a.application_name = 'bigbrotr collect' \
         AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// Ends each backend of collect that holds the schema lock, and returns their pids.
async fn end_holds(db: &TempDb) -> Vec<i32> {
    let pids = collect_holds(db).await;
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM unnest($1::int[]) pid",
            &[&pids],
        )
        .await
        .unwrap();
    pids
}

/// Ends the backend of collect that holds the schema lock, then takes the lock in exclusive mode on the connection of
/// the test, as a `migrate` that applies. collect takes the lock again as soon as it sees the end: a take that comes
/// between the two is ended too.
async fn exclusive_after_lost_hold(db: &TempDb) {
    let first = Instant::now();
    loop {
        assert!(
            first.elapsed() < DEADLINE,
            "the exclusive hold was never free; collect holds the lock on {:?}",
            collect_holds(db).await
        );
        end_holds(db).await;
        let held: bool = db
            .postgres()
            .query_one("SELECT pg_try_advisory_lock($1)", &[&SCHEMA_KEY])
            .await
            .unwrap()
            .get(0);
        if held {
            return;
        }
    }
}

/// The highest epoch of the `batch` rows of collect.
async fn last_batch(db: &TempDb) -> Option<i64> {
    db.postgres()
        .query_one("SELECT max(epoch) FROM batch WHERE writer = 'live'", &[])
        .await
        .unwrap()
        .get(0)
}

// Property: collect that loses its schema lock with its connection and finds another session holding it in exclusive
// mode when it takes the lock again at once, as a `migrate` that applies, ends with exit 1 and no clean stop
// (docs/spec/collect.md#start-stop-crash, "An upgrade"): no "paused" line, and its live sessions keep their `open`
// rows, which a clean stop would close at W; no `batch` row comes after the exclusive hold, so no epoch is
// acknowledged beside it (#1898). The next start, after the hold, repairs as after a crash and runs. Hostile: the
// backend of the hold ended by `pg_terminate_backend`. Race: the exclusive hold taken before the take of collect.
// Restricted: collect reads as the ClickHouse user `collect`. Sources of truth: pg_locks and pg_stat_activity; the
// exit code and the log of the process; the `sessions` and `batch` rows by SQL; the key of the schema lock as #624
// names it, 0x6262736368656d61 ("bbschema").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_schema_lock_ends_collect() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    exclusive_after_lost_hold(&db).await;
    let held = last_batch(&db).await;
    let (status, log) = exited(c).await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert_eq!(last_batch(&db).await, held, "a batch row after the hold");
    assert!(
        log.contains("collect lost its schema lock and ended with no clean stop"),
        "{log}"
    );
    assert!(!log.contains("collect pause"), "{log}");
    assert_eq!(
        count(
            &db,
            "SELECT count() FROM sessions FINAL WHERE method = 'live' AND status = 'open'"
        )
        .await,
        2,
        "no clean stop closed the live sessions"
    );
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();

    // The open rows of the first process stand until the repair of the next start closes them.
    let c = live_only(&db, &urls(&net));
    logged(&c, "collect starts", 1).await;
    live_open(&db, &c, 2).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_invariants_zero(&invariants(&db).await, &log);
    assert_doctor_zero(&db);
}

// Property: a SIGTERM never gives the clean stop to a collect whose hold of the schema lock cannot be proven: beside a
// session that holds the lock in exclusive mode, collect exits 1 and closes no session, writes no clean-stop mark,
// logs no "collect stopped" and writes no `batch` row after the hold (docs/spec/collect.md#start-stop-crash, "An
// upgrade"). Race, both orders: (1) the signal at once after the hold, while collect waits to take the lock again;
// (2) the signal after a later line of that take, or after collect ended by itself. Hostile: the backend of the hold
// ended by `pg_terminate_backend`. Restricted: collect reads as the ClickHouse user `collect`. Sources of truth:
// pg_locks, which shows the hold of the test granted until after the exit; the exit code and the log of the process;
// the `sessions`, `collect_stop` and `batch` rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_after_lost_schema_lock_is_no_clean_stop() {
    for at_the_tick in [false, true] {
        let db = TempDb::new().await;
        let net = replay(2, Vec::new(), Rate::off()).await;
        let c = live_only(&db, &urls(&net));
        live_open(&db, &c, 2).await;
        exclusive_after_lost_hold(&db).await;
        let held = last_batch(&db).await;
        if at_the_tick {
            let taken = "it is taken again on a new connection";
            let before = c.count(taken);
            // A tick that read the lost hold just before the take of the test has its line in `before`: then collect
            // ends by itself, and the signal comes after.
            until("the tick after the take, or the end", || async {
                c.count(taken) > before || c.ended()
            })
            .await;
        }
        let (status, log) = c.term().await;
        assert_eq!(
            status.code(),
            Some(1),
            "at the tick {at_the_tick}; log:\n{log}"
        );
        assert!(
            log.contains("collect lost its schema lock and ended with no clean stop"),
            "{log}"
        );
        assert!(!log.contains("collect stopped"), "{log}");
        let exclusive: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND mode = 'ExclusiveLock' AND granted \
                 AND pid = pg_backend_pid()",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(exclusive, 1, "the test held the lock to the exit");
        assert_eq!(
            live(&db, "open").await,
            2,
            "at the tick {at_the_tick}: no clean stop closed the live sessions"
        );
        assert!(
            !clean(&db).await,
            "at the tick {at_the_tick}: no clean-stop mark"
        );
        assert_eq!(
            last_batch(&db).await,
            held,
            "at the tick {at_the_tick}: a batch row after the hold"
        );
    }
}

// Property: a hold of the schema lock that ends during the clean stop, after the stop proved it, is seen at once: the
// stop takes the lock again, and beside a session that holds it in exclusive mode collect exits 1 with no clean-stop
// mark, logs no "collect stopped", and writes no `batch` row after that hold: its last epoch is refused
// (docs/spec/collect.md#start-stop-crash, "An upgrade"; #1898). Race: the end comes while the stop waits for its last
// epoch, which the test holds at its `batch` row with a lock of that table, and which goes on once the exclusive hold
// is taken; the hold ends twice, and the stop has taken it again before the second end. Hostile: the backend of the
// hold ended by `pg_terminate_backend`. Restricted: collect reads as the ClickHouse user `collect`. Sources of truth:
// the live subscriptions of the replay relays, which the stop closes only after its proof of the hold; pg_locks and
// pg_stat_activity; the exit code and the log of the process; the `collect_stop` and `batch` rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn schema_lock_lost_during_the_clean_stop() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let pg = db.postgres();
    pg.batch_execute("BEGIN; LOCK TABLE batch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let sent = std::process::Command::new("kill")
        .args(["-TERM", &c.pid().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    until("the stop closed every live subscription", || async {
        (0..2).all(|r| net.live_subscriptions(r) == 0)
    })
    .await;
    let ended = end_holds(&db).await;
    assert_eq!(ended.len(), 1);
    until("the stop took the lost hold again", || async {
        let now = collect_holds(&db).await;
        !now.is_empty() && now != ended
    })
    .await;
    // A session-level advisory lock outlives the transaction that took it.
    exclusive_after_lost_hold(&db).await;
    let held = last_batch(&db).await;
    pg.batch_execute("ROLLBACK").await.unwrap();
    let (status, log) = exited(c).await;
    assert_eq!(status.code(), Some(1), "log:\n{log}");
    assert!(
        log.contains("collect lost its schema lock and ended with no clean stop"),
        "{log}"
    );
    assert!(!log.contains("collect stopped"), "{log}");
    assert_eq!(last_batch(&db).await, held, "a batch row after the hold");
    assert!(!clean(&db).await, "no clean-stop mark");
    pg.execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();
}

// Property: a hold of the schema lock that ended with its connection does not cost the clean stop when no other
// session holds the lock: the stop takes the lock again on a new connection before it closes a session, then exits 0
// with its sessions closed and the clean-stop mark set. Race: the SIGTERM comes before the tick that would take the
// lock again. Hostile: the backend of the hold ended by `pg_terminate_backend`. Restricted: collect reads as the
// ClickHouse user `collect`. Sources of truth: pg_stat_activity (the backend is gone before the signal); the exit code
// and the log of the process; the `sessions` rows and the `collect_stop` row by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_takes_a_lost_schema_lock_again() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let ended = end_holds(&db).await;
    assert_eq!(ended.len(), 1);
    let pid = ended[0];
    until("the backend of the hold ended", || async {
        db.postgres()
            .query_opt("SELECT 1 FROM pg_stat_activity WHERE pid = $1", &[&pid])
            .await
            .unwrap()
            .is_none()
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(
        log.contains("it is taken again on a new connection"),
        "{log}"
    );
    assert!(log.contains("collect stopped"), "{log}");
    assert_eq!((live(&db, "ok").await, live(&db, "open").await), (2, 0));
    assert!(clean(&db).await, "the clean-stop mark");
}
