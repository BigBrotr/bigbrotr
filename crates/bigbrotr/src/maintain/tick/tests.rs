#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{KindPolicy, Level, Method, Received, SessionId, verify};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::pg::rows::alert_state::{self, Alert};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::role_status::{Role, State};
use bigbrotr_store::testkit::{self, TempDb};

use super::*;
use crate::alerts::notify::tests::{Answering, Got, courier, idle, receiver};
use crate::alerts::notify::{Kind, NotifyDoc};
use crate::status::tests::{NOW, at, derived, governor, part};

const HOUR: i64 = 3_600_000;

/// maintain on `db`, started a minute before `NOW`, with its PostgreSQL connection at `url`.
async fn maintain<'a>(db: &'a TempDb, url: &str, courier: Courier) -> Maintain<'a> {
    Maintain {
        store: db.store(),
        coordination: Coordination::connect(url).await.unwrap(),
        derived: derived(),
        listed: None,
        target: false,
        disk_free_min: DiskFreeMin::Auto,
        boot_id: None,
        since: at(NOW - 60_000),
        previous: Previous::default(),
        courier,
        loaded: false,
        undelivered: Vec::new(),
        disk_day: None,
        lock: None,
        // The test waits for the lock, never for a time (docs/spec/code.md#flaky).
        lock_wait: Duration::from_secs(86_400),
    }
}

/// The end of a maintain whose test goes on: its schema lock is free again.
async fn unlock(m: Maintain<'_>) {
    if let Some(lock) = m.lock {
        lock.release().await.unwrap();
    }
}

/// The `governor` row at `row_ms` with the part of a collect that ticked at `part_ms` and runs since before `NOW`.
fn collect(row_ms: i64, part_ms: i64) -> row::Governor {
    let mut p = part(part_ms);
    p["since_ms"] = (NOW - HOUR).into();
    governor(row_ms, Some(p))
}

/// The `governor` row of a calm collect at `ms`, with `rejected` inserts since the start of the engine and a share of
/// `bodies` repeated bodies.
fn counting(ms: i64, rejected: i64, bodies: f64) -> row::Governor {
    let mut g = collect(ms, ms);
    g.rejected = rejected;
    g.stages["collect"]["ingest"]["repeated_bodies_ratio"] = bodies.into();
    g
}

/// The `alert_state` rows as another process reads them.
async fn stored(db: &TempDb) -> Vec<Alert> {
    let reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    reader.alerts().await.unwrap()
}

/// The stored row of `alert`.
async fn stored_row(db: &TempDb, alert: &str) -> Alert {
    let rows = stored(db).await;
    rows.into_iter().find(|r| r.alert == alert).unwrap()
}

/// The names of the rules whose stored row fires.
async fn firing(db: &TempDb) -> Vec<String> {
    stored(db)
        .await
        .into_iter()
        .filter(|r| r.state == alert_state::State::Firing)
        .map(|r| r.alert)
        .collect()
}

fn doc(got: &Got) -> NotifyDoc {
    serde_json::from_slice(&got.body).unwrap()
}

// maintain::tick_writes_its_row (part of #625). Property: on the engines of compose.yaml, each tick of injected time
// takes the shared schema lock, writes the status row of maintain (`running`, its heartbeat at the tick, its start
// `since`, the setup gaps of an installation with no target), evaluates the rules on the rows and writes the result: a
// collect whose part is 31 s old fires `RoleDown`, and a fresh part resolves it, in `alert_state` as another process
// reads it, with one row for each rule that exists. A clean stop writes `stopped`. Source of truth:
// docs/spec/code.md#roles (the 10 s tick), docs/spec/data.md#postgresql (`role_status`, `stopped` at a clean stop),
// docs/spec/flow.md#alerts (the alert state), docs/spec/deploy.md#setup-gaps, the rows read back here.
#[tokio::test]
async fn tick_writes_its_row() {
    let db = TempDb::new().await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (now, part_ms, down) in [
        (NOW, NOW - 1_000, None),
        (
            NOW + 40_000,
            NOW + 9_000,
            Some((alert_state::State::Firing, None)),
        ),
        (
            NOW + 50_000,
            NOW + 49_000,
            Some((alert_state::State::Resolved, Some(at(NOW + 50_000)))),
        ),
    ] {
        row::upsert(db.postgres(), &collect(now, part_ms))
            .await
            .unwrap();
        m.tick(at(now)).await;
        assert!(m.lock.is_some(), "no schema lock at {now}");
        let roles = reader.snapshot(0).await.unwrap().roles;
        assert_eq!(roles.len(), 1);
        assert_eq!(
            (roles[0].role, roles[0].state, roles[0].at, roles[0].since),
            (Role::Maintain, State::Running, at(now), at(NOW - 60_000))
        );
        let gaps: Vec<&str> = roles[0].fields["setup"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["id"].as_str().unwrap())
            .collect();
        assert_eq!(gaps, ["backup", "notify", "heartbeat"]);
        let r = stored_row(&db, "RoleDown").await;
        match down {
            None => assert_eq!((r.state, r.since), (alert_state::State::Resolved, None)),
            Some((state, resolved_at)) => assert_eq!(
                (r.state, r.since, r.resolved_at),
                (state, Some(at(NOW + 40_000)), resolved_at),
                "at {now}"
            ),
        }
        assert_eq!(
            r.value.as_deref(),
            down.map(|_| "collect status row 31 s old")
        );
        let written: Vec<String> = stored(&db).await.into_iter().map(|r| r.alert).collect();
        let mut rules: Vec<String> = alerts::RULES
            .iter()
            .filter(|r| !r.name.starts_with("Backup"))
            .map(|r| r.name.to_owned())
            .collect();
        rules.sort();
        assert_eq!(written, rules, "a rule with no row, or a row with no rule");
    }

    m.stop(at(NOW + 60_000)).await;
    let roles = reader.snapshot(0).await.unwrap().roles;
    assert_eq!(roles[0].state, State::Stopped);
    unlock(m).await;
}

// alerts::state_survives_a_restart. Property: over five runs of maintain on one database, `since` of a rule that fires
// through a restart stays, and each change reaches the webhook. Run 1 fires `RepeatedBodies` and dies while the webhook
// holds the post: run 2 posts it, with the times of run 1. The engine refuses 2 inserts while no maintain runs: run 3
// fires `InsertRejected` at its first tick, and `RepeatedBodies` ended while it was down. Run 3 dies while the webhook
// holds both posts: run 4 posts both ends. Run 5 posts nothing. The heartbeat goes in run 1, and not in run 2, 60 s
// later: a maintain that starts again and again does not feed the dead-man service faster than one that runs. Source of
// truth: docs/spec/flow.md#alerts (the alert state, one post when an alert starts and when it ends, the heartbeat every
// 5 min) and #status (`InsertRejected` after a restart), the bodies the receivers read, the rows by SQL.
#[tokio::test]
async fn state_survives_a_restart() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let put = async |g: row::Governor| row::upsert(db.postgres(), &g).await.unwrap();

    let (hung, mut held) = receiver(Answering::Never).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    put(counting(NOW, 5, 0.02)).await;
    let mut m = maintain(&db, &url, courier(Some(hung.clone()), Some(beats.clone()))).await;
    m.tick(at(NOW)).await;
    assert_eq!(doc(&held.recv().await.unwrap()).alert, "RepeatedBodies");
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    let r = stored_row(&db, "RepeatedBodies").await;
    assert_eq!((r.since, r.notified_at), (Some(at(NOW)), None));
    unlock(m).await;

    let second = NOW + 60_000;
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    put(counting(second, 5, 0.02)).await;
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), Some(beats.clone()))).await;
    m.tick(at(second)).await;
    let first = doc(&got.recv().await.unwrap());
    assert_eq!(
        (first.kind, first.alert.as_str(), &first.since, &first.at),
        (
            Kind::Firing,
            "RepeatedBodies",
            &"2027-05-12T08:54:03Z".to_owned(),
            &"2027-05-12T08:54:03Z".to_owned()
        )
    );
    let answered = m.courier.answer().await;
    m.previous
        .delivered("RepeatedBodies", NOW, answered.at_ms, answered.error);
    m.stop(at(second + 5_000)).await;
    assert!(beat.try_recv().is_err(), "a heartbeat 60 s after the last");
    let r = stored_row(&db, "RepeatedBodies").await;
    assert_eq!(
        (r.since, r.notified_at, r.notify_error),
        (Some(at(NOW)), Some(at(second)), None)
    );
    unlock(m).await;

    let third = NOW + 120_000;
    put(counting(third, 7, 0.0)).await;
    let mut m = maintain(&db, &url, courier(Some(hung), None)).await;
    m.tick(at(third)).await;
    let mut posts = Vec::new();
    for _ in 0..2 {
        let d = doc(&held.recv().await.unwrap());
        posts.push((d.alert, d.kind, d.value));
    }
    posts.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        posts,
        [
            (
                "InsertRejected".to_owned(),
                Kind::Firing,
                "rejected inserts since the last tick: 2".to_owned()
            ),
            (
                "RepeatedBodies".to_owned(),
                Kind::Resolved,
                "repeated bodies 2.00%".to_owned()
            ),
        ]
    );
    unlock(m).await;

    let fourth = NOW + 300_000;
    put(counting(fourth, 7, 0.0)).await;
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), Some(beats.clone()))).await;
    m.tick(at(fourth)).await;
    let mut ends = Vec::new();
    for _ in 0..2 {
        let d = doc(&got.recv().await.unwrap());
        ends.push((d.alert, d.kind, d.at));
    }
    ends.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        ends,
        [
            (
                "InsertRejected".to_owned(),
                Kind::Resolved,
                "2027-05-12T08:59:03Z".to_owned()
            ),
            (
                "RepeatedBodies".to_owned(),
                Kind::Resolved,
                "2027-05-12T08:56:03Z".to_owned()
            ),
        ]
    );
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    for _ in 0..3 {
        let a = m.courier.answer().await;
        if let Sent::Notify { doc, change_ms, .. } = a.sent {
            m.previous
                .delivered(&doc.alert, change_ms, a.at_ms, a.error);
        }
    }
    m.stop(at(fourth + 5_000)).await;
    unlock(m).await;

    let fifth = NOW + 310_000;
    put(counting(fifth, 7, 0.0)).await;
    let mut m = maintain(&db, &url, courier(Some(hook), Some(beats))).await;
    m.tick(at(fifth)).await;
    assert!(idle(&m.courier), "a change posted twice");
    assert_eq!(firing(&db).await, Vec::<String>::new());
    let r = stored_row(&db, "heartbeat").await;
    assert_eq!((r.notified_at, r.notify_error), (Some(at(fourth)), None));
    unlock(m).await;
}

// alerts::backup_rules_read_the_jobs. Property: with a backup target and no backup, maintain writes the first sight of
// the target, and `BackupLate` counts 26 h from it, also after a restart; with a backup run that ended 27 h ago it
// fires, with the value in hours, and the end of a later run resolves it. A chain that a failed verify marked bad fires
// `BackupVerifyFailed` until the mark goes. Without a target neither rule has a row and no first sight is written.
// Source of truth: docs/spec/flow.md#alerts (`BackupLate`, `BackupVerifyFailed`), docs/spec/data.md#postgresql ("Backup
// runs"), the rows planted here by SQL.
#[tokio::test]
async fn backup_rules_read_the_jobs() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let pg = db.postgres();
    let run = async |m: &mut Maintain<'_>, ms: i64| {
        row::upsert(pg, &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
    };
    let jobs = async || -> i64 {
        let sql = "SELECT count(*) FROM job WHERE name = 'backup'";
        pg.query_one(sql, &[]).await.unwrap().get(0)
    };
    let mut m = maintain(&db, &url, courier(None, None)).await;
    run(&mut m, NOW).await;
    assert_eq!(jobs().await, 0);
    assert!(
        stored(&db)
            .await
            .iter()
            .all(|r| !r.alert.starts_with("Backup"))
    );
    unlock(m).await;

    let mut m = maintain(&db, &url, courier(None, None)).await;
    m.target = true;
    run(&mut m, NOW).await;
    assert_eq!(jobs().await, 1);
    run(&mut m, NOW + 26 * HOUR).await;
    assert_eq!(firing(&db).await, Vec::<String>::new());
    unlock(m).await;
    let mut m = maintain(&db, &url, courier(None, None)).await;
    m.target = true;
    let late = NOW + 26 * HOUR + 1;
    run(&mut m, late).await;
    assert_eq!(firing(&db).await, ["BackupLate"]);
    assert_eq!(
        stored_row(&db, "BackupLate").await.value.as_deref(),
        Some("no backup since the target was set 26 h ago")
    );

    let done = async |ended: i64| {
        pg.execute(
            "INSERT INTO job (name, args, state, started, ended) \
             VALUES ('backup', '{\"by\": \"backup run\"}', 'done', $1, $1)",
            &[&at(ended)],
        )
        .await
        .unwrap();
    };
    done(late - 27 * HOUR).await;
    run(&mut m, late + 10_000).await;
    let r = stored_row(&db, "BackupLate").await;
    assert_eq!(
        (r.state, r.since, r.value.as_deref()),
        (
            alert_state::State::Firing,
            Some(at(late)),
            Some("last backup 27 h ago")
        )
    );
    done(late + 15_000).await;
    run(&mut m, late + 20_000).await;
    let r = stored_row(&db, "BackupLate").await;
    assert_eq!(
        (r.state, r.resolved_at),
        (alert_state::State::Resolved, Some(at(late + 20_000)))
    );

    pg.batch_execute(
        "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result, chain_bad) \
         VALUES ('events', '202705', 'b', 'p', 1, now(), 'fail', true)",
    )
    .await
    .unwrap();
    run(&mut m, late + 30_000).await;
    assert_eq!(firing(&db).await, ["BackupVerifyFailed"]);
    pg.batch_execute("UPDATE backup_proof SET chain_bad = false")
        .await
        .unwrap();
    run(&mut m, late + 40_000).await;
    assert_eq!(firing(&db).await, Vec::<String>::new());
    unlock(m).await;
}

/// Writes one event and its sighting through the writer, the one door to these tables: one acknowledged epoch.
async fn sighting(db: &TempDb) {
    let raw = synthetic_at(1, 1_780_000_000)[0].to_json();
    let url = canonical("wss://relay.example.org").unwrap();
    let received = Received {
        relay: db.store().relay_id(&url, "operator").await.unwrap(),
        session: SessionId(1),
        method: Method::Live,
        raw: raw.into(),
        recv_ms: NOW,
        permit: Pool::new(1 << 20, 1 << 20, 1 << 20)
            .try_take(PoolKind::Live, 1)
            .unwrap(),
    };
    let policy = KindPolicy::all(Level::Full);
    let copy = verify::admit(&received, &policy, 512 << 10, |_| None).unwrap();
    let mut epoch = testkit::epoch(1);
    epoch.push(copy, Seen::New);
    testkit::seal(&mut epoch, NOW, NOW);
    db.writer().await.commit(&epoch).await.unwrap();
}

/// Cuts a file of the first active part of `sightings` inside the ClickHouse container of compose.yaml, which its host
/// name names, and loads the table again, as a server start after a lost write does: the engine sets the part aside.
async fn break_a_sightings_part(db: &TempDb) {
    let ch = db.clickhouse();
    sighting(db).await;
    let (host, path): (String, String) = ch
        .query(
            "SELECT hostName(), path FROM system.parts \
             WHERE database = currentDatabase() AND table = 'sightings' AND active LIMIT 1",
        )
        .fetch_one()
        .await
        .unwrap();
    let cut = std::process::Command::new("docker")
        .args(["exec", &host, "sh", "-c"])
        .arg(format!(
            "f=$(ls {path}*.bin | head -n 1) && truncate -s 3 \"$f\""
        ))
        .status()
        .unwrap();
    assert!(cut.success(), "docker exec {host}");
    // SYNC: the DETACH returns only when no query holds the table, so the ATTACH never meets one.
    for sql in ["DETACH TABLE sightings SYNC", "ATTACH TABLE sightings"] {
        ch.query(sql).execute().await.unwrap();
    }
}

// alerts::record_part_broken. Property: a broken part of a `sightings` partition that the engine set aside fires
// `RecordPartBroken`, severity `critical`, with the verdict `fail`: the post says so, and no heartbeat goes. A maintain
// whose ClickHouse user may not read `system.detached_parts` ends no alert: the row stays `firing`, while a rule of the
// PostgreSQL rows still fires. Once the part is gone the rule ends. Source of truth: docs/spec/flow.md#alerts
// (`RecordPartBroken`) and docs/spec/code.md#roles ("If ClickHouse is down": the alerts that read PostgreSQL rows
// still fire), the part cut here on the disk of the engine.
#[tokio::test]
async fn record_part_broken() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    break_a_sightings_part(&db).await;
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    row::upsert(db.postgres(), &collect(NOW, NOW))
        .await
        .unwrap();
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), Some(hook))).await;
    m.tick(at(NOW)).await;
    let d = doc(&got.recv().await.unwrap());
    assert_eq!(
        (d.alert.as_str(), d.severity.as_str(), d.verdict),
        (
            "RecordPartBroken",
            "critical",
            bigbrotr_core::doc::VerdictState::Fail
        )
    );
    let r = stored_row(&db, "RecordPartBroken").await;
    assert_eq!(
        (r.state, r.severity, r.since),
        (
            alert_state::State::Firing,
            alert_state::Severity::Critical,
            Some(at(NOW))
        )
    );
    assert!(stored(&db).await.iter().all(|r| r.alert != "heartbeat"));

    let census = db.store_as("census").await;
    m.store = &census;
    let later = NOW + 40_000;
    row::upsert(db.postgres(), &collect(later, NOW))
        .await
        .unwrap();
    m.tick(at(later)).await;
    assert_eq!(firing(&db).await, ["RecordPartBroken", "RoleDown"]);

    m.store = db.store();
    let gone = "ALTER TABLE sightings DROP DETACHED PARTITION ALL SETTINGS allow_drop_detached = 1";
    db.clickhouse().query(gone).execute().await.unwrap();
    let last = NOW + 50_000;
    row::upsert(db.postgres(), &collect(last, last))
        .await
        .unwrap();
    m.tick(at(last)).await;
    let r = stored_row(&db, "RecordPartBroken").await;
    assert_eq!(
        (r.state, r.since, r.resolved_at),
        (alert_state::State::Resolved, Some(at(NOW)), Some(at(last)))
    );
    unlock(m).await;
}

// alerts::growth_feeds_disk_low. Property: the first tick of a UTC day writes the bytes of the active parts of every
// table into `disk_day`, a later tick of the day writes nothing, also after a restart, and the first tick of the next
// day writes again. With 7 days of readings that grow so fast that the history guard is 13 days away, `DiskLow` fires
// at once although the free space is above the alert floor; at 15 days it does not. Source of truth:
// docs/spec/flow.md#growth, docs/spec/flow.md#alerts (`DiskLow`), the sizes in `system.parts`, the readings planted here.
#[tokio::test]
async fn growth_feeds_disk_low() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let pg = db.postgres();
    sighting(&db).await;
    let run = async |m: &mut Maintain<'_>, ms: i64| {
        row::upsert(pg, &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
    };
    let days = async || -> Vec<(i32, i64)> {
        let sql = "SELECT day, bytes FROM disk_day ORDER BY day";
        let rows = pg.query(sql, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    let day = |ms: i64| i32::try_from(ms / DAY_MS).unwrap();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    run(&mut m, NOW).await;
    let first = days().await;
    let bytes: u64 = db
        .clickhouse()
        .query("SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase()")
        .fetch_one()
        .await
        .unwrap();
    assert!(bytes > 0);
    assert_eq!(first, [(day(NOW), i64::try_from(bytes).unwrap())]);
    run(&mut m, NOW + 10_000).await;
    unlock(m).await;
    let mut m = maintain(&db, &url, courier(None, None)).await;
    run(&mut m, NOW + 20_000).await;
    assert_eq!(days().await, first);
    let next = (NOW / DAY_MS + 1) * DAY_MS;
    run(&mut m, next).await;
    let written: Vec<i32> = days().await.into_iter().map(|(d, _)| d).collect();
    assert_eq!(written, [day(NOW), day(next)]);
    unlock(m).await;

    // Free space and the history guard of the `governor` row of the tests: 3.19 TB and 5/3 × 10 GB.
    let left = 3_190_000_000_000 - 10_000_000_000 * 5 / 3;
    for (to_guard, fires) in [(13, true), (15, false)] {
        pg.batch_execute("DELETE FROM disk_day").await.unwrap();
        for n in 0..=7 {
            let at_day = NOW - (7 - n) * DAY_MS;
            pg.execute(
                "INSERT INTO disk_day (day, at, bytes) VALUES ($1, $2, $3)",
                &[&day(at_day), &at(at_day), &(n * (left / to_guard))],
            )
            .await
            .unwrap();
        }
        let mut m = maintain(&db, &url, courier(None, None)).await;
        run(&mut m, NOW + 30_000).await;
        let want: &[&str] = if fires { &["DiskLow"] } else { &[] };
        assert_eq!(firing(&db).await, want, "{to_guard} days");
        unlock(m).await;
    }
}

// alerts::posts_leave_a_read_only_postgres. Property: with a PostgreSQL that takes no write (its session is read-only,
// as a server that protects a full disk makes it) the tick writes nothing, and still evaluates the rules it can read,
// posts `RepeatedBodies` once and sends the heartbeat; the first tick with a PostgreSQL that takes writes stores the
// state with the first `since`. Source of truth: docs/spec/flow.md#alerts ("it never blocks maintain"; why the rules
// are in the binary), the requests the receivers read, the rows by SQL.
#[tokio::test]
async fn posts_leave_a_read_only_postgres() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let read_only = format!("{url}&options=-c%20default_transaction_read_only%3Don");
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &read_only, courier(Some(hook), Some(beats))).await;
    m.target = true;
    for ms in [NOW, NOW + 10_000] {
        row::upsert(db.postgres(), &counting(ms, 0, 0.02))
            .await
            .unwrap();
        m.tick(at(ms)).await;
    }
    assert_eq!(doc(&got.recv().await.unwrap()).alert, "RepeatedBodies");
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    assert!(got.try_recv().is_err(), "a post at each tick");
    assert_eq!(stored(&db).await, []);

    m.coordination = Coordination::connect(&url).await.unwrap();
    let ms = NOW + 20_000;
    row::upsert(db.postgres(), &counting(ms, 0, 0.02))
        .await
        .unwrap();
    m.tick(at(ms)).await;
    assert_eq!(stored_row(&db, "RepeatedBodies").await.since, Some(at(NOW)));
    unlock(m).await;
}

// alerts::two_maintains_write_whole_ticks. Property: two maintains that tick at once on one database (an old container
// that has not ended yet) each write every row of their tick in one transaction: the rows after both are those of one
// of them, never a mix, and neither fails on the other. Source of truth: docs/spec/flow.md#alerts ("every row of a tick
// in one transaction"), the two instants chosen here, one of which is `since` of the rule that fires.
#[tokio::test]
async fn two_maintains_write_whole_ticks() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let mut a = maintain(&db, &url, courier(None, None)).await;
    let mut b = maintain(&db, &url, courier(None, None)).await;
    row::upsert(db.postgres(), &counting(NOW, 0, 0.02))
        .await
        .unwrap();
    for round in 0..5 {
        db.postgres()
            .batch_execute("DELETE FROM alert_state")
            .await
            .unwrap();
        (a.previous, b.previous) = (Previous::default(), Previous::default());
        let (first, second) = (at(NOW + round * 1_000), at(NOW + round * 1_000 + 500));
        tokio::join!(a.tick(first), b.tick(second));
        let since = stored_row(&db, "RepeatedBodies").await.since;
        assert!([Some(first), Some(second)].contains(&since), "{since:?}");
        let own = if since == Some(first) { &a } else { &b };
        let mut want: Vec<Alert> = own.previous.rows().into_iter().cloned().collect();
        want.sort_by(|x, y| x.alert.cmp(&y.alert));
        assert_eq!(stored(&db).await, want, "round {round}");
    }
    unlock(a).await;
    unlock(b).await;
}
