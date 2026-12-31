#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::doc::{RoleState, VerdictState};
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{KindPolicy, Level, Method, Received, SessionId, verify};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::engines::LastLook;
use bigbrotr_store::ops::prune::Waiting;
use bigbrotr_store::ops::{Checked, Facts, doctor};
use bigbrotr_store::pg::rows::alert_state::{self, Alert};
use bigbrotr_store::pg::rows::derived as checkpoint;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::pg::rows::relay_status;
use bigbrotr_store::pg::rows::role_status::{self, Role, State};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Lane;

use super::*;
use crate::alerts::notify::tests::{
    Answering, Got, all_answered, courier, courier_of_all, idle, receiver,
};
use crate::alerts::notify::{Kind, NotifyDoc};
use crate::collect::Collecting;
use crate::render;
use crate::status::Engines;
use crate::status::tests::{NOW, PIPE, TTY, at, derived, governor, monitor_only, part};

#[path = "../../../tests/maintain/held.rs"]
pub(in crate::maintain) mod held;
#[path = "../../../tests/common/schema.rs"]
mod schema;

const HOUR: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR;

/// The key `backups` of a test: another number than the default.
pub(in crate::maintain) const BACKUP_DAYS: u32 = 141;

/// What the jobs of a test take from the configuration, with a guard that the disk of the test engine never meets.
pub(in crate::maintain) fn checked() -> Checked {
    Checked {
        disk_free_min: DiskFreeMin::Bytes(1),
        backup_days: BACKUP_DAYS,
        clickhouse_share: derived().split.clickhouse,
    }
}

/// A second store on the pair of `db`, as the admin user of the test engine.
async fn admin(db: &TempDb) -> Store {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let ch = format!("{}/{}", ch.trim_end_matches('/'), db.name());
    Store::connect(&ch, &db.postgres_url()).await.unwrap()
}

/// maintain on `db`, started a minute before `NOW`, with its PostgreSQL connection at `url` and with no job, beside a
/// census and a serve that their operator stopped, so no rule speaks of them.
pub(in crate::maintain) async fn maintain<'a>(
    db: &'a TempDb,
    url: &str,
    courier: Courier,
) -> Maintain<'a> {
    let coordination = Coordination::connect(url).await.unwrap();
    crate::status::tests::stopped(db, Role::Census).await;
    crate::status::tests::stopped(db, Role::Serve).await;
    Maintain {
        store: db.store(),
        coordination,
        keys: derived().keys,
        listed: None,
        target: None,
        guards: None,
        disk_free_min: DiskFreeMin::Auto,
        boot_id: None,
        sync: None,
        release: None,
        ends: None,
        since: at(NOW - 60_000),
        config: String::new(),
        clickhouse: None,
        previous: Previous::default(),
        courier,
        loaded: false,
        stored: Vec::new(),
        undelivered: Vec::new(),
        hour: None,
        lock: None,
        locked_ms: 0,
        // The test waits for the lock, never for a time (docs/spec/code.md#flaky).
        lock_wait: Duration::from_secs(86_400),
        answer_wait: Duration::from_secs(86_400),
        waits: false,
        silent_ms: None,
        chains: Default::default(),
        evaluated_ms: None,
        lag: Lag::default(),
        engines: LastLook::default(),
        unproven: None,
        behind: None,
        jobs: Jobs::new(
            &[],
            admin(db).await,
            db.postgres_url(),
            checked(),
            Facts::default(),
            Default::default(),
        ),
    }
}

/// The end of a maintain whose test goes on: its schema lock is free again.
pub(in crate::maintain) async fn unlock(m: Maintain<'_>) {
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

/// A tick of a calm collect at `ms`, with `rejected` inserts since the start of the engine, and one of census, whose host
/// clock is off by `offset_s`: above 60 s `ClockOffset` holds, a warning that keeps the heartbeat.
async fn ticks(db: &TempDb, ms: i64, rejected: i64, offset_s: i64) {
    let mut g = collect(ms, ms);
    g.rejected = rejected;
    row::upsert(db.postgres(), &g).await.unwrap();
    let mut census = crate::status::tests::ticked(Role::Census, ms);
    let clock = ("clock_offset_s".to_owned(), offset_s.into());
    census.fields.extend([clock]);
    role_status::upsert(db.postgres(), &census).await.unwrap();
}

/// The `alert_state` rows as another process reads them.
async fn stored(db: &TempDb) -> Vec<Alert> {
    let reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    reader.alerts().await.unwrap()
}

/// The stored row of `alert`.
pub(in crate::maintain) async fn stored_row(db: &TempDb, alert: &str) -> Alert {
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

/// Waits for the next answer of a target and keeps it as the next tick would.
async fn answered(m: &mut Maintain<'_>) {
    let a = m.courier.answer().await;
    if let Sent::Notify { doc, change_ms, .. } = a.sent {
        m.previous
            .delivered(&doc.alert, change_ms, a.at_ms, a.error);
    }
}

fn doc(got: &Got) -> NotifyDoc {
    serde_json::from_slice(&got.body).unwrap()
}

// maintain::alert_metrics, metrics::build_and_verdict, metrics::last_backup_time. Property: a backup that is late sets
// the series of `BackupLate` to 1 at the tick that finds it, and to 0 at the tick after a backup ended, while every
// other rule has its series at 0, also before the first tick; the next maintain, whose first evaluation waits for
// collect, shows the alert that still fires. Each post that the webhook refuses, and each heartbeat that is sent, adds 1
// to its counter, and a post that is accepted adds none. `bb_verdict` has 1 for the verdict of each tick and 0 for the
// four others, and no series before the first tick; the time of the last backup is 0 before the first and then its end,
// in Unix seconds. Source of truth: docs/spec/flow.md#metrics (the alert rows) and #alerts (`BackupLate`: 26 h), the
// rule list, the requests that the two receivers read.
#[tokio::test]
async fn alert_metrics() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    let (hook, mut posts) = receiver(Answering::FailFirst(2)).await;
    let (dead_man, mut beats) = receiver(Answering::Status(200)).await;
    let (registry, handles) = crate::metrics::registry();
    let scrape = || {
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        text
    };
    let value = |name: &str| -> u64 {
        let text = scrape();
        let line = text.lines().find_map(|l| l.strip_prefix(name)).unwrap();
        line.trim().parse().unwrap()
    };
    let rules = || {
        let text = scrape();
        let series = |l: &str| {
            let of = l.strip_prefix("bb_jobs_alerts_firing{alert=\"")?;
            let (rule, fires) = of.split_once("\"} ")?;
            Some((rule.to_owned(), fires.to_owned()))
        };
        let read: Vec<_> = text.lines().filter_map(series).collect();
        assert_eq!(read.len(), alerts::RULES.len());
        read.into_iter()
            .filter(|(_, fires)| fires != "0")
            .collect::<Vec<_>>()
    };
    let mut c = courier(Some(hook), Some(dead_man));
    c.metrics = handles.alerts;
    let mut m = maintain(&db, &db.postgres_url(), c).await;
    m.target = Some("file");
    assert_eq!(rules(), []);

    // One tick, and the answers of what it sent: how many requests each target read.
    let mut read = async |m: &mut Maintain<'_>, ms: i64| -> (usize, usize) {
        row::upsert(pg, &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
        while !all_answered(&m.courier) {
            answered(m).await;
        }
        let count = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Got>| {
            std::iter::from_fn(|| rx.try_recv().ok()).count()
        };
        (count(&mut posts), count(&mut beats))
    };
    let counted = || {
        (
            value("bb_jobs_notify_failed_total"),
            value("bb_jobs_heartbeat_sent_total"),
        )
    };
    let verdict = || {
        ["ok", "warn", "fail", "starting", "unknown"]
            .map(|s| value(&format!("bb_verdict{{state=\"{s}\"}}")))
    };
    let last_backup = || value("bb_jobs_backup_last_success_timestamp_seconds");
    assert!(!scrape().contains("bb_verdict{"));
    let (_, beat) = read(&mut m, NOW).await;
    assert_eq!(beat, 1);
    assert_eq!((rules(), counted()), (vec![], (0, 1)));
    assert_eq!((verdict(), last_backup()), ([1, 0, 0, 0, 0], 0));

    let late = NOW + 26 * HOUR + 1;
    let mut sent = (0, 1);
    for (i, ms) in [late, late + 10 * 60_000].into_iter().enumerate() {
        let (post, beat) = read(&mut m, ms).await;
        assert_eq!(post, 1, "post {i}");
        sent = (sent.0 + 1, sent.1 + u64::try_from(beat).unwrap());
        assert_eq!(rules(), [("BackupLate".to_owned(), "1".to_owned())]);
        assert_eq!(counted(), sent);
        assert_eq!((verdict(), last_backup()), ([0, 1, 0, 0, 0], 0));
    }

    // The next maintain, on the handles of a new process: collect is silent, so it evaluates no rule yet.
    let mut c = courier(None, None);
    c.metrics = m.courier.metrics.clone();
    c.metrics.firing.set(&[]);
    let mut next = maintain(&db, &db.postgres_url(), c).await;
    next.target = Some("file");
    next.tick(at(late + 11 * 60_000)).await;
    assert!(next.loaded);
    assert_eq!(rules(), [("BackupLate".to_owned(), "1".to_owned())]);
    next.stop(at(late + 11 * 60_000)).await;

    pg.execute(
        "INSERT INTO job (name, args, state, started, ended) \
         VALUES ('backup', '{\"by\": \"backup run\"}', 'done', $1, $1)",
        &[&at(late + 30 * 60_000)],
    )
    .await
    .unwrap();
    let (post, beat) = read(&mut m, late + 40 * 60_000).await;
    assert!(post > 0);
    assert_eq!(rules(), []);
    let ended = u64::try_from(late + 30 * 60_000).unwrap() / 1000;
    assert_eq!((verdict(), last_backup()), ([1, 0, 0, 0, 0], ended));
    assert_eq!(counted(), (2, sent.1 + u64::try_from(beat).unwrap()));
}

// maintain::tick_names_the_lock_it_waits_for. Property: while a session holds the schema lock alone and no `migrate` is
// announced, the tick ends after its wait, writes its heartbeat and evaluates no rule, and `status` is not `ok`: it
// names the wait and the log of PostgreSQL. Once the session lets go, the next tick takes the lock and evaluates, and
// `status` is `ok`. Source of truth: docs/spec/flow.md#who-watches; the lock ("bbschema") that this test holds.
#[tokio::test]
async fn tick_names_the_lock_it_waits_for() {
    let db = TempDb::with_views().await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    let held = |f: &str| format!("SELECT pg_advisory_{f}(x'6262736368656d61'::bigint)");
    db.postgres().batch_execute(&held("lock")).await.unwrap();
    for (now, wait, value) in [
        (
            NOW,
            Duration::from_millis(100),
            Some("maintain waits for the schema lock, which PostgreSQL has not given"),
        ),
        (NOW + 10_000, m.lock_wait, None),
    ] {
        row::upsert(db.postgres(), &collect(now, now))
            .await
            .unwrap();
        m.lock_wait = wait;
        m.tick(at(now)).await;
        assert_eq!(
            (m.lock.is_none(), m.waits),
            (value.is_some(), value.is_some())
        );
        let rows = crate::status::read(&mut reader, at(now)).await.unwrap();
        let verdict = crate::status::build(&rows, &derived().limits(), now)
            .unwrap()
            .doc
            .verdict;
        assert_eq!(verdict.value.as_deref(), value);
        assert_eq!(
            verdict.state == VerdictState::Ok,
            value.is_none(),
            "{verdict:?}"
        );
        db.postgres().batch_execute(&held("unlock")).await.unwrap();
    }
}

// Property: where the file runs no collect, each tick of maintain writes the `governor` row that `status` and the rules of
// the disk read, with the free space that the engine reports and no part of collect; `RoleDown` does not fire, also 30 s
// after the start, and the heartbeat goes. A session that holds the collect lock keeps its own row. Where the file runs
// collect, maintain writes no row, and after 30 s `RoleDown` fires for the collect that never wrote. Source of truth:
// docs/spec/flow.md#governor (who writes the row), `system.disks` of the engine.
#[tokio::test]
async fn governor_row_with_no_collect() {
    let db = TempDb::with_views().await;
    let (dead_man, mut beats) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, Some(dead_man))).await;
    m.keys = monitor_only().keys;
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    for now in [NOW, NOW + 40_000] {
        m.tick(at(now)).await;
        let rows = status::read(&mut reader, at(NOW)).await.unwrap();
        let g = rows.governor.as_ref().unwrap();
        assert_eq!((g.at, g.stages.get("collect")), (at(now), None));
        assert!(g.disk_free > 0, "{g:?}");
        let doc = status::build(&rows, &m.keys.limits(), now).unwrap().doc;
        assert_eq!(doc.roles.collect, None);
        assert_eq!(doc.verdict.state, bigbrotr_core::doc::VerdictState::Ok);
        assert_eq!(firing(&db).await, Vec::<String>::new());
    }
    while !all_answered(&m.courier) {
        answered(&mut m).await;
    }
    assert!(beats.try_recv().is_ok());

    let lock = db.store().collect_lock().await.unwrap();
    m.tick(at(NOW + 50_000)).await;
    let rows = status::read(&mut reader, at(NOW)).await.unwrap();
    assert_eq!(rows.governor.unwrap().at, at(NOW + 40_000));
    drop(lock);
    unlock(m).await;

    let db = TempDb::with_views().await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    for (now, down) in [(NOW, vec![]), (NOW + 40_000, vec!["RoleDown"])] {
        m.tick(at(now)).await;
        assert_eq!(firing(&db).await, down);
    }
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert!(
        status::read(&mut reader, at(NOW))
            .await
            .unwrap()
            .governor
            .is_none()
    );
    unlock(m).await;
}

// alerts::collection_paused_is_critical. Property: over the free space of the disk, with the row that the governor
// makes of it, collect is `running` above the collection guard and `paused` below it and until the free space is above
// the guard by its margin. The tick of maintain that finds the pause fires `CollectionPaused` with the free space and
// the limit that counts then, the verdict is `fail` with its reason and its fix, one `firing` post goes out, and no
// heartbeat goes while it fires; the tick after the pause posts the end, and the heartbeat goes on. Source of truth:
// docs/spec/flow.md#disk (the guard is 4/3 of `disk_free_min`, left 1/15 above), docs/spec/flow.md#alerts
// (`CollectionPaused`), the requests that the two receivers read.
#[tokio::test]
async fn collection_paused_is_critical() {
    let db = TempDb::with_views().await;
    let (hook, mut posts) = receiver(Answering::Status(200)).await;
    let (dead_man, mut beats) = receiver(Answering::Status(200)).await;
    let targets = courier(Some(hook), Some(dead_man));
    let mut m = maintain(&db, &db.postgres_url(), targets).await;
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    // The `disk_free_min` of the row: the guard is at 13.33 GB and is left at 14 GB. A heartbeat is due at each tick.
    let guards = disk::thresholds(10_000_000_000);
    let mut state = governor::State::START;
    for (tick, free, paused, post) in [
        (0, 3_190_000_000_000, false, None),
        (1, 13_300_000_000, true, Some(Kind::Firing)),
        (2, 13_900_000_000, true, None),
        (3, 21_000_000_000, false, Some(Kind::Resolved)),
    ] {
        let signals = governor::Signals {
            parts: 87,
            merge_pool: 0.3,
            chain_ratio: 0.1,
            delayed_inserts: 0,
            rejected_inserts: 0,
            disk_free: free,
        };
        state = governor::decide(&signals, &state, 640_000_000, &guards);
        let now = NOW + tick * 300_000;
        let mut g = collect(now, now);
        (g.live, g.bulk, g.guard) = (state.live, state.bulk, state.disk);
        (g.credit, g.disk_free) = (
            i64::try_from(state.credit).unwrap(),
            i64::try_from(free).unwrap(),
        );
        row::upsert(db.postgres(), &g).await.unwrap();
        m.tick(at(now)).await;
        while !all_answered(&m.courier) {
            answered(&mut m).await;
        }

        let rows = status::read(&mut reader, at(now)).await.unwrap();
        let doc = status::build(&rows, &m.keys.limits(), now).unwrap().doc;
        let (role, verdict) = (doc.roles.collect.unwrap().state, doc.verdict);
        let sent: Vec<(String, Kind)> = std::iter::from_fn(|| posts.try_recv().ok())
            .map(|got| super::tests::doc(&got))
            .map(|post| (post.alert, post.kind))
            .collect();
        let want = post.map(|kind| ("CollectionPaused".to_owned(), kind));
        assert_eq!(sent, Vec::from_iter(want), "tick {tick}");
        assert_eq!(beats.try_recv().is_ok(), !paused, "tick {tick}");
        if paused {
            assert_eq!(
                (role, verdict.state),
                (RoleState::Paused, VerdictState::Fail)
            );
            assert_eq!(verdict.reason.as_deref(), Some("CollectionPaused"));
            assert_eq!(verdict.fix, ["bigbrotr status disk"]);
            let value = match tick {
                1 => "13.30 GB free, live stops below 13.33 GB",
                _ => "13.9 GB free, live starts again above 14.0 GB",
            };
            assert_eq!(verdict.value.as_deref(), Some(value));
            // A restart of collect at the guard: a clean stop is no end of the pause.
            reader.stop_collect().await.unwrap();
            m.tick(at(now + 10_000)).await;
            assert_eq!(firing(&db).await, ["CollectionPaused"], "tick {tick}");
            assert!(posts.try_recv().is_err(), "tick {tick}");
        } else {
            assert_eq!(
                (role, verdict.state),
                (RoleState::Running, VerdictState::Ok)
            );
        }
    }
    unlock(m).await;
}

// maintain::tick_writes_its_row (part of #625). Property: on the engines of compose.yaml, each tick of injected time
// takes the shared schema lock, writes the status row of maintain (`idle`, its heartbeat at the tick, its start
// `since`, the setup gaps of an installation with no target), evaluates the rules on the rows and writes the result: a
// collect whose part is 31 s old fires `RoleDown`, and a fresh part resolves it, in `alert_state` as another process
// reads it, with one row for each rule that exists. A clean stop writes `stopped`. Source of truth:
// docs/spec/code.md#roles (the 10 s tick), docs/spec/data.md#postgresql (`role_status`, `stopped` at a clean stop),
// docs/spec/flow.md#alerts (the alert state), docs/spec/deploy.md#setup-gaps, the rows read back here.
#[tokio::test]
async fn tick_writes_its_row() {
    let db = TempDb::with_views().await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (now, part_ms, down) in [
        (NOW, NOW, None),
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
        let mut roles = reader.snapshot(0).await.unwrap().roles;
        roles.retain(|r| r.role == Role::Maintain);
        assert_eq!(roles.len(), 1);
        assert_eq!(
            (roles[0].role, roles[0].state, roles[0].at, roles[0].since),
            (Role::Maintain, State::Idle, at(now), at(NOW - 60_000))
        );
        let gaps: Vec<&str> = roles[0].fields["setup"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["id"].as_str().unwrap())
            .collect();
        assert_eq!(gaps, ["backup", "notify", "heartbeat", "ranking"]);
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
    let own = roles.iter().find(|r| r.role == Role::Maintain).unwrap();
    assert_eq!(own.state, State::Stopped);
    unlock(m).await;
}

// alerts::state_survives_a_restart. Property: over eight runs of maintain on one database, `since` of a rule that fires
// through a restart stays, and each change reaches the webhook. Run 1 fires `ClockOffset` and dies while the webhook
// holds the post: run 2 posts it, with the times of run 1. The engine refuses 2 inserts while no maintain runs: run 3
// fires `InsertRejected` at its first tick, and `ClockOffset` ended while it was down. Run 3 dies while the webhook
// holds both posts: run 4 posts them, and the end of `InsertRejected` 10 min after its first tick. Run 5 posts nothing.
// The heartbeat goes in run 1, and not in run 2, 60 s later: a maintain that starts again and again does not feed the
// dead-man service faster than one that runs; nor in run 4 before `InsertRejected` has ended. Run 6 fires
// `ClockOffset` again and the host stops for 90 s: run 7 finds the row of before, and posts nothing, also once
// collect ticks. The host stops again and collect does not come back: run 8 posts `RoleDown` 30 s after its start, and
// its end when collect ticks. `ClockOffset` goes on through both runs with its `since`. Source of truth:
// docs/spec/flow.md#alerts (the alert state, one post when an alert starts and when it ends, a value that was not read,
// the 30 s of a role that starts beside maintain, the heartbeat every 5 min) and #status (`InsertRejected` after a
// restart), the bodies the receivers read, the rows by SQL.
#[tokio::test]
async fn state_survives_a_restart() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();

    let (hung, mut held) = receiver(Answering::Never).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    ticks(&db, NOW, 5, 120).await;
    let mut m = maintain(&db, &url, courier(Some(hung.clone()), Some(beats.clone()))).await;
    m.tick(at(NOW)).await;
    assert_eq!(doc(&held.recv().await.unwrap()).alert, "ClockOffset");
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    let r = stored_row(&db, "ClockOffset").await;
    assert_eq!((r.since, r.notified_at), (Some(at(NOW)), None));
    unlock(m).await;

    let second = NOW + 60_000;
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    ticks(&db, second, 5, 120).await;
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), Some(beats.clone()))).await;
    m.tick(at(second)).await;
    let first = doc(&got.recv().await.unwrap());
    assert_eq!(
        (first.kind, first.alert.as_str(), first.since.as_deref()),
        (Kind::Firing, "ClockOffset", Some(first.at.as_str()))
    );
    assert_eq!(first.at, "2027-05-12T08:54:03Z");
    answered(&mut m).await;
    m.stop(at(second + 5_000)).await;
    assert!(beat.try_recv().is_err(), "a heartbeat 60 s after the last");
    let r = stored_row(&db, "ClockOffset").await;
    assert_eq!(
        (r.since, r.notified_at, r.notify_error),
        (Some(at(NOW)), Some(at(second)), None)
    );
    unlock(m).await;

    let third = NOW + 120_000;
    ticks(&db, third, 7, 0).await;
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
                "ClockOffset".to_owned(),
                Kind::Resolved,
                "clock offset 120 s".to_owned()
            ),
            (
                "InsertRejected".to_owned(),
                Kind::Firing,
                "2 inserts refused".to_owned()
            ),
        ]
    );
    unlock(m).await;

    let fourth = NOW + 300_000;
    ticks(&db, fourth, 7, 0).await;
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), Some(beats.clone()))).await;
    m.tick(at(fourth)).await;
    let mut posts = Vec::new();
    for _ in 0..2 {
        let d = doc(&got.recv().await.unwrap());
        posts.push((d.alert, d.kind, d.at));
    }
    posts.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        posts,
        [
            (
                "ClockOffset".to_owned(),
                Kind::Resolved,
                "2027-05-12T08:56:03Z".to_owned()
            ),
            (
                "InsertRejected".to_owned(),
                Kind::Firing,
                "2027-05-12T08:56:03Z".to_owned()
            ),
        ]
    );
    for _ in 0..2 {
        answered(&mut m).await;
    }
    assert!(beat.try_recv().is_err(), "a heartbeat beside a fault");
    let ended = fourth + 600_000;
    ticks(&db, ended, 7, 0).await;
    m.tick(at(ended)).await;
    let end = doc(&got.recv().await.unwrap());
    assert_eq!(
        (end.alert.as_str(), end.kind, end.at.as_str()),
        ("InsertRejected", Kind::Resolved, "2027-05-12T09:09:03Z")
    );
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    for _ in 0..2 {
        answered(&mut m).await;
    }
    m.stop(at(ended + 5_000)).await;
    unlock(m).await;

    let fifth = ended + 10_000;
    ticks(&db, fifth, 7, 0).await;
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), Some(beats))).await;
    m.tick(at(fifth)).await;
    assert!(idle(&m.courier), "a change posted twice");
    assert_eq!(firing(&db).await, Vec::<String>::new());
    let r = stored_row(&db, "heartbeat").await;
    assert_eq!((r.notified_at, r.notify_error), (Some(at(ended)), None));
    unlock(m).await;

    let sixth = ended + 20_000;
    ticks(&db, sixth, 7, 120).await;
    let mut m = maintain(&db, &url, courier(Some(hook.clone()), None)).await;
    m.tick(at(sixth)).await;
    assert_eq!(doc(&got.recv().await.unwrap()).alert, "ClockOffset");
    answered(&mut m).await;
    m.stop(at(sixth + 5_000)).await;
    unlock(m).await;

    let seventh = sixth + 90_000;
    let eighth = seventh + 120_000;
    // The start of the run, the first tick of collect after it, and what each tick of maintain posts.
    let nothing: [Option<Kind>; 4] = [None; 4];
    let late = [None, None, None, Some(Kind::Firing), Some(Kind::Resolved)];
    for (start, back_ms, posts) in [(seventh, 10_000, &nothing[..]), (eighth, 40_000, &late[..])] {
        let mut m = maintain(&db, &url, courier(Some(hook.clone()), None)).await;
        for (now, post) in (start..).step_by(10_000).zip(posts) {
            if now >= start + back_ms {
                ticks(&db, now, 7, 120).await;
            }
            m.tick(at(now)).await;
            if let Some(kind) = *post {
                let d = doc(&got.recv().await.unwrap());
                assert_eq!((d.alert.as_str(), d.kind), ("RoleDown", kind));
                answered(&mut m).await;
            }
            assert!(idle(&m.courier) && got.try_recv().is_err(), "at {now}");
            let r = stored_row(&db, "ClockOffset").await;
            assert_eq!(
                (r.state, r.since, r.resolved_at),
                (alert_state::State::Firing, Some(at(sixth)), None)
            );
        }
        unlock(m).await;
    }
}

// alerts::backup_rules_read_the_jobs. Property: with a backup target and no backup, maintain writes the first sight of
// the target, and `BackupLate` counts 26 h from it, also after a restart; with a backup run that ended 27 h ago it
// fires, with the value in hours, and the end of a later run resolves it. A chain that a failed verify marked bad fires
// `BackupVerifyFailed` until the mark goes; partitions that a verify leaves with no proof for 34 days fire `BackupLate`,
// with their count, until a verify leaves none. Without a target neither rule has a row and no first sight is written.
// Source of truth: docs/spec/flow.md#alerts (`BackupLate`, `BackupVerifyFailed`), docs/spec/data.md#postgresql ("Backup
// runs"), the rows planted here by SQL.
#[tokio::test]
async fn backup_rules_read_the_jobs() {
    let db = TempDb::with_views().await;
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
    m.target = Some("file");
    run(&mut m, NOW).await;
    assert_eq!(jobs().await, 1);
    run(&mut m, NOW + 26 * HOUR).await;
    assert_eq!(firing(&db).await, Vec::<String>::new());
    unlock(m).await;
    let mut m = maintain(&db, &url, courier(None, None)).await;
    m.target = Some("file");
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

    let verified = async |oldest_ms: i64, n: u64| {
        let cycle = serde_json::json!({
            "cycle": 1, "done": 3, "total": 5, "unproven": n, "oldest_ms": oldest_ms, "late": n,
        });
        let end = serde_json::json!({ "cycle": cycle, "waits": null, "error": null }).to_string();
        pg.execute(
            "INSERT INTO job (name, args, state, started, ended, checkpoint) \
             VALUES ('backup', '{\"by\": \"backup verify\"}', 'done', $1, $1, $2::text::jsonb)",
            &[&at(late), &end],
        )
        .await
        .unwrap();
    };
    verified(late - 34 * 24 * HOUR, 2).await;
    run(&mut m, late + 50_000).await;
    assert_eq!(firing(&db).await, ["BackupLate"]);
    assert_eq!(
        stored_row(&db, "BackupLate").await.value.as_deref(),
        Some(
            "2 partitions of the backup have had no passed proof for 33 days, the first of them for 34"
        )
    );
    verified(late, 0).await;
    run(&mut m, late + 60_000).await;
    assert_eq!(firing(&db).await, Vec::<String>::new());
    unlock(m).await;
}

/// Writes the row of a run of the command `by` that began at `ms` and has no end.
async fn begins(db: &TempDb, by: &str, ms: i64) -> i64 {
    let sql = "INSERT INTO job (name, args, state, started) \
               VALUES ('backup', jsonb_build_object('by', $1::text), 'running', $2) RETURNING id";
    let row = db.postgres().query_one(sql, &[&by, &at(ms)]).await.unwrap();
    row.get(0)
}

// Property: with no good backup for 26 h `BackupLate` leaves out a run that began before that, goes on and moves, and
// fires for one that never began, for one that gave no sign for more than 30 min, whether it stands or its process is
// dead, and beside a verify that runs. Source of truth: docs/spec/flow.md#alerts (`BackupLate`), the rows planted here by
// SQL.
#[tokio::test]
async fn a_backup_that_moves_is_not_late() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let pg = db.postgres();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    m.target = Some("file");
    let mut fires = async |ms: i64| {
        row::upsert(pg, &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
        firing(&db).await == ["BackupLate"]
    };
    assert!(!fires(NOW).await);
    let mut now = NOW + 27 * HOUR;
    assert!(fires(now).await, "it never began");
    begins(&db, "backup verify", now).await;
    now += 10_000;
    assert!(fires(now).await, "a verify makes no backup");
    let id = begins(&db, "backup run", NOW + 26 * HOUR).await;
    job::backup_moved(pg, id, at(now)).await.unwrap();
    now += 30 * 60_000;
    assert!(!fires(now).await, "the last moment with no sign");
    assert!(fires(now + 1).await, "it stands");
    now += 10_000;
    job::backup_moved(pg, id, at(now)).await.unwrap();
    assert!(!fires(now + 10_000).await, "it moves again");
    assert!(fires(now + 31 * 60_000).await, "its process is dead");
    unlock(m).await;
}

// Property: a backup that fails at each try, and one whose process dies in each run, is one `BackupLate`, from 26 h after
// the last good one until a backup is done: a new try that moves neither ends the alert nor keeps it from starting.
// Source of truth: docs/spec/flow.md#one-message and #alerts (`BackupLate`), the rows planted here by SQL.
#[tokio::test]
async fn a_backup_that_never_ends_well_is_one_alert() {
    // How long a try takes, and the pause after it: a failed one is due again in an hour, a killed one at once.
    for (takes, pause) in [(20 * 60_000, HOUR), (20 * 60_000, 0)] {
        let db = TempDb::with_views().await;
        let pg = db.postgres();
        let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
        m.target = Some("file");
        let mut tick = async |ms: i64| {
            row::upsert(pg, &collect(ms, ms)).await.unwrap();
            m.tick(at(ms)).await;
            let row = stored_row(&db, "BackupLate").await;
            (row.state, row.since)
        };
        tick(NOW).await;
        let late = NOW + 26 * HOUR;
        let (mut now, mut since) = (NOW + 24 * HOUR, None);
        while now < late + 6 * HOUR {
            let began = now;
            let id = begins(&db, "backup run", began).await;
            for ms in [began + 10_000, began + takes - 10_000] {
                job::backup_moved(pg, id, at(ms)).await.unwrap();
                let (state, fired) = tick(ms).await;
                let fires = began > late;
                assert_eq!(state == alert_state::State::Firing, fires, "{pause}: {ms}");
                since = since.or(fired.filter(|_| fires));
                assert!(!fires || fired == since, "{pause}: a second alert at {ms}");
            }
            now += takes;
            job::end(pg, &[id], false, at(now)).await.unwrap();
            if pause > 0 {
                tick(now).await;
            }
            now += pause;
        }
        assert!(since.is_some());
        let done = "INSERT INTO job (name, args, state, started, ended) \
                    VALUES ('backup', '{\"by\": \"backup run\"}', 'done', $1, $1)";
        pg.execute(done, &[&at(now)]).await.unwrap();
        assert_eq!(tick(now + 10_000).await.0, alert_state::State::Resolved);
        unlock(m).await;
    }
}

// Property: after a backup that ended a year from now, by a clock that was ahead, `BackupLate` is not silent until that
// date: it counts 26 h from the first tick on the right clock, a backup that is done then resolves it, and it fires
// again 26 h after that one. Source of truth: docs/spec/data.md#postgresql ("Backup runs"), docs/spec/flow.md#alerts
// (`BackupLate`), the rows planted here by SQL.
#[tokio::test]
async fn backup_late_speaks_after_a_clock_ahead() {
    let db = TempDb::with_views().await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    m.target = Some("file");
    let mut tick = async |ms: i64| {
        row::upsert(db.postgres(), &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
        let row = stored_row(&db, "BackupLate").await;
        (row.state, row.value)
    };
    let done = async |ended: i64| {
        let sql = "INSERT INTO job (name, args, state, started, ended) \
                   VALUES ('backup', '{\"by\": \"backup run\"}', 'done', $1, $1)";
        db.postgres().execute(sql, &[&at(ended)]).await.unwrap();
    };
    done(NOW + 365 * 24 * HOUR).await;
    assert_eq!(tick(NOW).await.0, alert_state::State::Resolved);
    let late = NOW + 26 * HOUR + 1;
    let (state, value) = tick(late).await;
    assert_eq!(state, alert_state::State::Firing);
    let text = "no backup since the target was set 26 h ago";
    assert_eq!(value.as_deref(), Some(text));
    done(late).await;
    assert_eq!(tick(late + 10_000).await.0, alert_state::State::Resolved);
    let (state, value) = tick(late + 27 * HOUR).await;
    assert_eq!(state, alert_state::State::Firing);
    assert_eq!(value.as_deref(), Some("last backup 27 h ago"));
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
        access: bigbrotr_core::Access::Anon,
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

/// Cuts a file of the first active part of `table` inside the ClickHouse container of compose.yaml, which its host
/// name names, and loads the table again, as a server start after a lost write does: the engine sets the part aside.
pub(in crate::maintain) async fn break_a_part(db: &TempDb, table: &str) {
    let ch = db.clickhouse();
    let (host, path): (String, String) = ch
        .query(
            "SELECT hostName(), path FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND active LIMIT 1",
        )
        .bind(table)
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
    for sql in [
        format!("DETACH TABLE {table} SYNC"),
        format!("ATTACH TABLE {table}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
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
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    sighting(&db).await;
    break_a_part(&db, "sightings").await;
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

// alerts::derived_lag. Property: a read index that is not whole for more than 24 h fires `DerivedLag`, severity `warn`,
// after its 60 minutes and not before; the time counts from the first failure, also over a try in between, so a table
// that failed two hours ago is not named. The rebuild that writes `ok` ends it. Source of truth: docs/spec/flow.md#alerts
// (`DerivedLag`), the rows and times written here.
#[tokio::test]
async fn derived_lag() {
    let db = TempDb::with_views().await;
    let put = async |tbl: &str, state: checkpoint::State, ms: i64| {
        let row = checkpoint::Derived {
            tbl: tbl.to_owned(),
            done_ins: 0,
            epoch: 1,
            canon: 0,
            canon_removed: None,
            kept_months: Vec::new(),
            moved_months: Vec::new(),
            rolled: 0,
            state,
            updated: at(ms),
        };
        checkpoint::put(db.postgres(), &row).await.unwrap();
    };
    put("tags", checkpoint::State::Failed, NOW - 25 * HOUR).await;
    put("tags", checkpoint::State::Rebuilding, NOW - 60_000).await;
    put("id_index", checkpoint::State::Failed, NOW - 2 * HOUR).await;

    let url = db.postgres_url();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let mut tick = async |ms: i64| {
        row::upsert(db.postgres(), &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
        firing(&db).await
    };
    // The first tick reads how far the tables are, the second one judges it.
    let none: [&str; 0] = [];
    assert_eq!(tick(NOW).await, none);
    let from = NOW + 10_000;
    assert_eq!(tick(from).await, none);
    assert_eq!(tick(from + HOUR - 10_000).await, none);
    assert_eq!(tick(from + HOUR).await, ["DerivedLag"]);
    let r = stored_row(&db, "DerivedLag").await;
    assert_eq!(r.severity, alert_state::Severity::Warn);
    assert_eq!(r.value.as_deref(), Some("tags not whole for 26 h"));

    put("tags", checkpoint::State::Ok, from + HOUR).await;
    tick(from + HOUR + 10_000).await;
    assert_eq!(tick(from + HOUR + 20_000).await, none);
    unlock(m).await;
}

// alerts::derived_lag. Property: a maintain that is killed twice in a row in the daily statistics fires `DerivedLag` at
// the next tick, with no wait, and says the job and which part of the memory to raise; one kill does not, and the run
// that ends ends the alert. Source of truth: docs/spec/flow.md#alerts (`DerivedLag`), the rows written here.
#[tokio::test]
async fn a_job_killed_twice_is_an_alert() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let mut tick = async |ms: i64, row: &str| {
        let pg = db.postgres();
        let clear = "DELETE FROM job WHERE name = 'maintain:statistics'";
        pg.execute(clear, &[]).await.unwrap();
        let put = "INSERT INTO job (name, state, checkpoint) VALUES ('maintain:statistics', 'running', $1::text::jsonb)";
        pg.execute(put, &[&row]).await.unwrap();
        row::upsert(pg, &collect(ms, ms)).await.unwrap();
        // The first tick reads how far the jobs are, the second one judges it.
        m.tick(at(ms)).await;
        m.tick(at(ms + 1_000)).await;
        firing(&db).await
    };
    let none: [&str; 0] = [];
    let started = |starts: i64| format!(r#"{{"started_ms": 1, "done": true, "starts": {starts}}}"#);
    assert_eq!(tick(NOW, &started(2)).await, none);
    assert_eq!(tick(NOW + 10_000, &started(3)).await, ["DerivedLag"]);
    let r = stored_row(&db, "DerivedLag").await;
    assert_eq!(
        r.value.as_deref(),
        Some(
            "maintain was killed 2 times in a row in the daily statistics, most often for lack of memory: raise \
             maintain in [resources.memory_parts]"
        )
    );
    let ended = r#"{"started_ms": 2, "done": true}"#;
    assert_eq!(tick(NOW + 20_000, ended).await, none);
    unlock(m).await;
}

// alert::relay_map_cycle. Property: two decisions of an import that make a cycle fire `RelayMapCycle` at the next tick,
// with both addresses named by their host and their ids; `relay alias --none` on one of them, which leaves the other a plain alias,
// ends it. An alias of a relay that is none is in no value. Source of truth: docs/spec/flow.md#alerts
// (`RelayMapCycle`), docs/spec/data.md#canonical (a cycle maps each address to itself), the rows written here.
#[tokio::test]
async fn relay_map_cycle() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    db.postgres()
        .batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES (1, 'h.example', 'clearnet'); \
             INSERT INTO relay (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             SELECT n, 'wss://h.example/' || n, 1, 1, 'clearnet', 'active', 'unknown', now(), now(), 'import:1' \
             FROM generate_series(1, 4) AS n; \
             UPDATE relay SET alias_of = CASE id WHEN 1 THEN 2 WHEN 2 THEN 1 ELSE 4 END, state = 'alias', \
               alias_method = 'import', alias_at = now() WHERE id < 4",
        )
        .await
        .unwrap();
    row::upsert(db.postgres(), &collect(NOW, NOW))
        .await
        .unwrap();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    m.tick(at(NOW)).await;
    let r = stored_row(&db, "RelayMapCycle").await;
    assert_eq!(
        (r.state, r.value.as_deref(), r.since),
        (
            alert_state::State::Firing,
            Some("h.example (relay 1), h.example (relay 2)"),
            Some(at(NOW))
        )
    );

    let co = Coordination::connect(&url).await.unwrap();
    let first = canonical("wss://h.example/1").unwrap();
    let undone = canon::unalias(&co, &first, &bigbrotr_store::chain::Wall)
        .await
        .unwrap();
    assert_eq!(undone.exit_code(), 0);
    let later = NOW + 10_000;
    row::upsert(db.postgres(), &collect(later, later))
        .await
        .unwrap();
    m.tick(at(later)).await;
    let r = stored_row(&db, "RelayMapCycle").await;
    assert_eq!(
        (r.state, r.resolved_at),
        (alert_state::State::Resolved, Some(at(later)))
    );
    unlock(m).await;
}

// alerts::growth_feeds_disk_low. Property: the first tick of a UTC hour writes the bytes of the active parts of every
// table into `status_hour`, a later tick of the hour writes nothing, also after a restart, and the first tick of the next
// hour writes again. With 7 days of readings that grow so fast that the history guard is 13 days away, `DiskLow` fires
// at once although the free space is above the alert floor; at 15 days it does not. Source of truth:
// docs/spec/flow.md#growth, docs/spec/flow.md#alerts (`DiskLow`), the sizes in `system.parts`, the readings planted here.
#[tokio::test]
async fn growth_feeds_disk_low() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let pg = db.postgres();
    sighting(&db).await;
    let run = async |m: &mut Maintain<'_>, ms: i64| {
        row::upsert(pg, &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
    };
    let hours = async || -> Vec<(i32, i64)> {
        let sql = "SELECT hour, tables FROM status_hour ORDER BY hour";
        let rows = pg.query(sql, &[]).await.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    let hour = |ms: i64| i32::try_from(ms / HOUR).unwrap();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    run(&mut m, NOW).await;
    let first = hours().await;
    let bytes: u64 = db
        .clickhouse()
        .query("SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase()")
        .fetch_one()
        .await
        .unwrap();
    assert!(bytes > 0);
    assert_eq!(first, [(hour(NOW), i64::try_from(bytes).unwrap())]);
    run(&mut m, NOW + 10_000).await;
    unlock(m).await;
    let mut m = maintain(&db, &url, courier(None, None)).await;
    run(&mut m, NOW + 20_000).await;
    assert_eq!(hours().await, first);
    let next = (NOW / HOUR + 1) * HOUR;
    run(&mut m, next).await;
    let written: Vec<i32> = hours().await.into_iter().map(|(h, _)| h).collect();
    assert_eq!(written, [hour(NOW), hour(next)]);
    unlock(m).await;

    // Free space and the history guard of the `governor` row of the tests: 3.19 TB and 5/3 × 10 GB.
    let left = 3_190_000_000_000 - 10_000_000_000 * 5 / 3;
    for (to_guard, fires) in [(13, true), (15, false)] {
        pg.batch_execute("DELETE FROM status_hour").await.unwrap();
        for n in 0..=7 {
            let at_day = NOW - (7 - n) * DAY_MS;
            pg.execute(
                "INSERT INTO status_hour (hour, at, tables) VALUES ($1, $2, $3)",
                &[&hour(at_day), &at(at_day), &(n * (left / to_guard))],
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

// Property: the row of an hour holds the values of that tick: the free space of the governor, the memory and the live delay
// of collect, and the events of `seen`; with a collect that stopped it has no memory and no delay, and a delay of 0,
// which collect writes for a minute with no live event, is none. Source of truth: docs/spec/flow.md#hours, the rows
// written here.
#[tokio::test]
async fn a_row_of_an_hour_says_what_the_tick_saw() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let pg = db.postgres();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let added = seen::Added {
        events: 70,
        relays: vec![1],
        ins: u16::try_from(NOW / DAY_MS).unwrap(),
        at: at(NOW - 1),
    };
    seen::add(pg, Lane::Live, &added).await.unwrap();
    let with = |ms: i64, tick: i64, delay_s: f64| {
        let mut g = collect(ms, tick);
        g.stages["collect"]["lag"]["live_p95_s"] = serde_json::json!(delay_s);
        g
    };
    // before the first row of collect
    m.tick(at(NOW - HOUR)).await;
    for (n, tick, delay_s) in [(0, 0, 1.25), (1, 0, 0.0), (2, 1, 1.25)] {
        let ms = NOW + n * HOUR;
        // the last one is a collect that stopped an hour ago
        let row = with(ms, ms - tick * HOUR, delay_s);
        row::upsert(pg, &row).await.unwrap();
        m.tick(at(ms)).await;
    }
    let first = hour_of(at(NOW - HOUR));
    let mut rows = m.coordination.hours(first).await.unwrap();
    let start = rows.remove(0);
    let known = (start.disk_free, start.memory, start.delay_ms, start.events);
    assert_eq!(known, (None, None, None, Some(70)));
    let g = collect(NOW, NOW);
    let used = g.stages["collect"]["memory"]["used_bytes"].as_u64();
    assert!(used.is_some());
    let got: Vec<_> = rows.iter().map(|h| (h.memory, h.delay_ms)).collect();
    assert_eq!(got, [(used, Some(1_250)), (used, None), (None, None)]);
    for row in rows {
        assert_eq!(row.disk_free, u64::try_from(g.disk_free).ok());
        assert_eq!(row.events, Some(70));
    }
    unlock(m).await;
}

// Property: a collect of less than ten minutes gives the hour no memory and no delay, whatever it says of now, and the
// first tick after that gives both, also in a maintain that began meanwhile; a delay that no tick had yet comes with the
// first live event, and the delay of the hour is the highest of its minutes. What the first tick saw stays: the size of
// the tables and the count of the events, from which the hour is counted, and a memory that is there. Source of truth:
// docs/spec/flow.md#hours, the rows written here, and the first hour of an installation of 29 December 2026, which kept
// 3 MB for ever.
#[tokio::test]
async fn a_young_collect_does_not_speak_for_its_hour() {
    const MIN: i64 = 60_000;
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let start = (NOW / HOUR) * HOUR + 5 * MIN;
    let run = async |m: &mut Maintain<'_>, after: i64, used: u64, delay_s: f64| {
        let mut g = collect(start + after, start + after);
        let part = &mut g.stages["collect"];
        part["since_ms"] = start.into();
        part["memory"]["used_bytes"] = used.into();
        part["lag"]["live_p95_s"] = serde_json::json!(delay_s);
        row::upsert(db.postgres(), &g).await.unwrap();
        m.tick(at(start + after)).await;
        let rows = m.coordination.hours(hour_of(at(start))).await.unwrap();
        let [row] = rows[..] else {
            panic!("one row: {rows:?}")
        };
        row
    };
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let first = run(&mut m, 10_000, 3_000_000, 0.4).await;
    assert_eq!((first.memory, first.delay_ms), (None, None));
    assert!(first.disk_free.is_some());
    let seen = seen::Added {
        events: 3_300,
        relays: vec![1],
        ins: u16::try_from(start / DAY_MS).unwrap(),
        at: at(start + MIN),
    };
    seen::add(db.postgres(), Lane::Live, &seen).await.unwrap();
    assert_eq!(run(&mut m, 9 * MIN, 610_000_000, 0.4).await, first);
    unlock(m).await;

    let mut m = maintain(&db, &url, courier(None, None)).await;
    run(&mut m, 9 * MIN + 30_000, 615_000_000, 0.4).await;
    let sampled = run(&mut m, 10 * MIN, 620_000_000, 0.0).await;
    let with = |memory, delay_ms| Hour {
        memory: Some(memory),
        delay_ms,
        ..first
    };
    assert_eq!(sampled, with(620_000_000, None));
    // live is late for some minutes: the hour has the highest, and neither a faster minute nor a restart takes it away
    for (minute, delay_s, highest_ms) in [
        (11, 1.25, 1_250),
        (12, 9.0, 9_000),
        (13, 60.0, 60_000),
        (14, 3.64, 60_000),
        (15, 0.0, 60_000),
    ] {
        let hour = run(&mut m, minute * MIN, 700_000_000, delay_s).await;
        assert_eq!(hour, with(620_000_000, Some(highest_ms)), "minute {minute}");
    }
    unlock(m).await;
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let after = run(&mut m, 16 * MIN, 800_000_000, 2.0).await;
    assert_eq!(after, with(620_000_000, Some(60_000)));
    unlock(m).await;
}

// alerts::posts_leave_a_read_only_postgres. Property: with a PostgreSQL that takes no write (its session is read-only,
// as a server that protects a full disk makes it) the tick writes nothing, and still evaluates the rules it can read,
// posts `ClockOffset` once and sends the heartbeat; the first tick with a PostgreSQL that takes writes stores the
// state with the first `since`. Source of truth: docs/spec/flow.md#alerts ("it never blocks maintain"; why the rules
// are in the binary), the requests the receivers read, the rows by SQL.
#[tokio::test]
async fn posts_leave_a_read_only_postgres() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let read_only = format!("{url}&options=-c%20default_transaction_read_only%3Don");
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &read_only, courier(Some(hook), Some(beats))).await;
    m.target = Some("file");
    // The row of a tick from before the disk was full: without one maintain itself is `RoleDown`, and no heartbeat goes.
    let last = crate::status::tests::ticked(Role::Maintain, NOW);
    let writes = Coordination::connect(&url).await.unwrap();
    writes.upsert_role_status(&last).await.unwrap();
    for ms in [NOW, NOW + 10_000] {
        ticks(&db, ms, 0, 120).await;
        m.tick(at(ms)).await;
    }
    assert_eq!(doc(&got.recv().await.unwrap()).alert, "ClockOffset");
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    assert!(got.try_recv().is_err(), "a post at each tick");
    assert_eq!(stored(&db).await, []);

    m.coordination = writes;
    let ms = NOW + 20_000;
    ticks(&db, ms, 0, 120).await;
    m.tick(at(ms)).await;
    assert_eq!(stored_row(&db, "ClockOffset").await.since, Some(at(NOW)));
    unlock(m).await;
}

// alerts::two_maintains_write_whole_ticks. Property: two maintains that tick at once on one database (an old container
// that has not ended yet) each write every row of their tick in one transaction: the rows after both are those of one
// of them, never a mix, and neither fails on the other. Source of truth: docs/spec/flow.md#alerts ("every row of a tick
// in one transaction"), the two instants chosen here, one of which is `since` of the rule that fires.
#[tokio::test]
async fn two_maintains_write_whole_ticks() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let mut a = maintain(&db, &url, courier(None, None)).await;
    let mut b = maintain(&db, &url, courier(None, None)).await;
    ticks(&db, NOW, 0, 120).await;
    for round in 0..5 {
        db.postgres()
            .batch_execute("DELETE FROM alert_state")
            .await
            .unwrap();
        (a.previous, b.previous) = (Previous::default(), Previous::default());
        let (first, second) = (at(NOW + round * 1_000), at(NOW + round * 1_000 + 500));
        tokio::join!(a.tick(first), b.tick(second));
        let since = stored_row(&db, "ClockOffset").await.since;
        assert!([Some(first), Some(second)].contains(&since), "{since:?}");
        let own = if since == Some(first) { &a } else { &b };
        let mut want: Vec<Alert> = own.previous.rows().into_iter().cloned().collect();
        want.sort_by(|x, y| x.alert.cmp(&y.alert));
        assert_eq!(stored(&db).await, want, "round {round}");
    }
    unlock(a).await;
    unlock(b).await;
}

// alerts::warnings_wake_nobody. Property: with a webhook on, no change of a warning is posted: `ChainSlow` that an
// earlier maintain left firing with no post, `PartsHigh` that starts after its 10 min, and the end of both; their rows
// are written as those of an alert. A tick of a governor whose engine did not answer (P and L are NULL in a fresh row)
// ends neither. An alert of the next tick is posted, so the webhook was on. Source of truth: docs/spec/flow.md#alerts
// ("Three warnings wake nobody"; a value that was not read), the requests the receiver read, the rows by SQL.
#[tokio::test]
async fn warnings_wake_nobody() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let left = Alert {
        alert: "ChainSlow".to_owned(),
        severity: alert_state::Severity::Warn,
        state: alert_state::State::Firing,
        since: Some(at(NOW - 60_000)),
        value: Some("chain of history 60% of its epoch".to_owned()),
        resolved_at: None,
        notified_at: None,
        notify_error: None,
        reading: None,
    };
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &url, courier(Some(hook), None)).await;
    m.coordination.put_alerts(&[left]).await.unwrap();
    let both: &[&str] = &["ChainSlow", "PartsHigh"];
    for (ms, p, l, fires) in [
        (NOW, Some(400.0), Some(0.6), &both[..1]),
        (NOW + 600_000, Some(400.0), Some(0.6), both),
        (NOW + 610_000, None, None, both),
        (NOW + 620_000, Some(87.0), Some(0.16), &[]),
    ] {
        let mut g = collect(ms, ms);
        (g.p, g.l) = (p, l);
        row::upsert(db.postgres(), &g).await.unwrap();
        m.tick(at(ms)).await;
        assert_eq!(firing(&db).await, fires, "at {ms}");
        assert!(idle(&m.courier), "a post of a warning at {ms}");
    }
    assert_eq!(
        stored_row(&db, "ChainSlow").await.since,
        Some(at(NOW - 60_000))
    );
    let last = NOW + 630_000;
    ticks(&db, last, 0, 120).await;
    m.tick(at(last)).await;
    assert_eq!(doc(&got.recv().await.unwrap()).alert, "ClockOffset");
    assert!(got.try_recv().is_err());
    unlock(m).await;
}

// alerts::a_failed_statistic_wakes_nobody. Property: what a run left in the position of its job is in the status row of a
// maintain that starts after it, with the table that waits for it; 2 h after the first failure `StatisticFailed` fires, and
// nothing is posted; when a run took it away the list is empty and the warning ends. Source of truth:
// docs/spec/statistics.md#failed, docs/spec/flow.md#failed-statistic, the position written here, the rows by SQL.
#[tokio::test]
async fn a_failed_statistic_wakes_nobody() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let since = NOW - 2 * HOUR + 5_000;
    let noted = serde_json::json!({ "day": { "since_ms": since, "tries": 3, "tried_ms": NOW - HOUR, "why": "memory",
        "reason": "there was not enough memory for it", "waits_for": null } });
    db.postgres()
        .execute(
            "INSERT INTO job (name, state, checkpoint) VALUES ('failed:author_day', 'done', $1::text::jsonb)",
            &[&noted.to_string()],
        )
        .await
        .unwrap();
    let (hook, _got) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &url, courier(Some(hook), None)).await;
    let mut tick = async |ms: i64| {
        row::upsert(db.postgres(), &collect(ms, ms)).await.unwrap();
        m.tick(at(ms)).await;
        assert!(idle(&m.courier), "a post of a warning at {ms}");
        let roles = m.coordination.role_statuses().await.unwrap();
        let own = roles
            .into_iter()
            .find(|r| r.role == Role::Maintain)
            .unwrap();
        let failed = own.fields[status::FAILED].clone();
        let failed: Vec<FailedTable> = serde_json::from_value(failed).unwrap();
        let named = failed.into_iter().map(|f| (f.table, f.waits_for));
        (named.collect::<Vec<_>>(), firing(&db).await)
    };
    let (failed, fires) = tick(NOW).await;
    assert_eq!(failed[0], ("author_day".to_owned(), None));
    let waits = ("active_authors".to_owned(), Some("author_day".to_owned()));
    assert!(failed.contains(&waits), "{failed:?}");
    assert_eq!(fires, [""; 0]);
    tick(NOW + 10_000).await;
    assert_eq!(tick(NOW + 20_000).await.1, ["StatisticFailed"]);
    let made = "UPDATE job SET checkpoint = '{}' WHERE name = 'failed:author_day'";
    db.postgres().execute(made, &[]).await.unwrap();
    assert_eq!(tick(NOW + 30_000).await.0, []);
    assert_eq!(tick(NOW + 40_000).await.1, [""; 0]);
    unlock(m).await;
}

// Property: the next try of a failed table is the time from which its own job is due, and there is none while that job
// runs, when it is no next job; a job of another role says its own. Source of truth: docs/spec/statistics.md#failed.
#[test]
fn the_next_try_is_that_of_the_job() {
    let failed = || {
        Standing {
        job: "monthly",
        table: serde_json::from_value(serde_json::json!({
            "table": "overlap", "waits_for": null, "why": "time", "reason": "it took longer than it may",
            "months": ["2026-11"], "since_ms": NOW, "tries": 1, "tried_ms": NOW, "next_ms": null
        }))
        .unwrap(),
    }
    };
    let next = |job: &str, at_ms| NextJob {
        job: job.to_owned(),
        at_ms,
    };
    let jobs = [next("statistics", NOW), next("monthly", NOW + HOUR)];
    assert_eq!(tried_at(failed(), &jobs).next_ms, Some(NOW + HOUR));
    assert_eq!(tried_at(failed(), &jobs[..1]).next_ms, None);
    let mut of_census = failed();
    (of_census.job, of_census.table.next_ms) = ("discovery", Some(NOW + 5));
    assert_eq!(tried_at(of_census, &jobs).next_ms, Some(NOW + 5));
}

// Property: with no run that has its keys, a run of the ranking that failed is the state of the ranking, with the time from
// which the new one is due; a ranking in force stays `ready`. Source of truth: docs/spec/statistics.md#failed.
#[test]
fn a_failed_run_is_the_state_of_no_ranking() {
    let failed = |table: &str| -> FailedTable {
        serde_json::from_value(serde_json::json!({
            "table": table, "waits_for": null, "why": "time", "reason": "it took longer than it may",
            "months": [], "since_ms": NOW, "tries": 1, "tried_ms": NOW, "next_ms": null
        }))
        .unwrap()
    };
    let state = |state: RankSurface, table: &str| {
        let rank = RankStatus {
            state,
            in_force: None,
            last: None,
            over: None,
            due_ms: Some(NOW),
        };
        let rank = ranked(rank, &[failed(table)]);
        (rank.state, rank.due_ms)
    };
    for none in [
        RankSurface::NoConvergedRun,
        RankSurface::ComputedAnew,
        RankSurface::OverTheMemoryBound,
    ] {
        assert_eq!(state(none, "rank"), (RankSurface::Failed, Some(NOW)));
        assert_eq!(state(none, "overlap").0, none);
    }
    assert_eq!(state(RankSurface::Ready, "rank").0, RankSurface::Ready);
}

// alerts::restarts_of_maintain_stop_the_heartbeat. Property: after 4 starts of maintain in 10 min, each after a run
// with no clean stop, maintain itself fires `RoleDown` at its first tick (one that dies within 10 s of each start has
// no second tick), posts it once and sends no heartbeat, as `status` says `fail` on the same rows; the next maintain
// goes on with it, with no second post and no heartbeat; when only 3 starts are left in the 10 min it ends, with one
// post, and the heartbeat goes. Source of truth: docs/spec/flow.md#alerts (`RoleDown`; the heartbeat goes "while the
// status verdict is not `fail`"), the requests the receivers read.
#[tokio::test]
async fn restarts_of_maintain_stop_the_heartbeat() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let put = async |ms: i64, part_ms: i64| {
        row::upsert(db.postgres(), &collect(ms, part_ms))
            .await
            .unwrap();
    };
    // Four starts of maintain after a run with no clean stop.
    let starts: Vec<SystemTime> = [440, 300, 200, 100].map(|s| at(NOW - s * 1_000)).into();
    let sql = "INSERT INTO role_start (role, unclean) VALUES ('maintain', $1)";
    db.postgres().execute(sql, &[&starts]).await.unwrap();
    let again = Some("maintain restarted 4 times in 10 min");

    put(NOW - 3_000, NOW - 3_000).await;
    let rows = crate::status::read(&mut Coordination::connect(&url).await.unwrap(), at(NOW))
        .await
        .unwrap();
    let view = crate::status::build(&rows, &derived().limits(), NOW).unwrap();
    assert_eq!(view.doc.verdict.reason.as_deref(), Some("RoleDown"));
    let targets = || courier(Some(hook.clone()), Some(beats.clone()));
    let mut m = maintain(&db, &url, targets()).await;
    m.tick(at(NOW)).await;
    assert_eq!(firing(&db).await, ["RoleDown"]);
    assert!(stored(&db).await.iter().all(|r| r.alert != "heartbeat"));
    let d = doc(&got.recv().await.unwrap());
    assert_eq!(
        (d.alert.as_str(), d.kind, Some(d.value.as_str())),
        ("RoleDown", Kind::Firing, again)
    );
    assert_eq!(d.verdict, bigbrotr_core::doc::VerdictState::Fail);
    answered(&mut m).await;
    m.stop(at(NOW + 5_000)).await;
    unlock(m).await;

    let mut m = maintain(&db, &url, targets()).await;
    m.since = at(NOW + 110_000);
    let second = NOW + 120_000;
    put(second, second).await;
    m.tick(at(second)).await;
    assert_eq!(stored_row(&db, "RoleDown").await.value.as_deref(), again);
    assert_eq!(firing(&db).await, ["RoleDown"]);
    assert!(idle(&m.courier), "a second post");
    // A request counts in this row before it goes.
    assert_eq!(m.courier.heartbeat_row(), None, "a heartbeat in `fail`");

    // The first of the four is 601 s old.
    let third = NOW + 161_000;
    put(third, third).await;
    m.tick(at(third)).await;
    let d = doc(&got.recv().await.unwrap());
    assert_eq!((d.alert.as_str(), d.kind), ("RoleDown", Kind::Resolved));
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    unlock(m).await;
}

// Property: a maintain that has no call ends once ClickHouse no longer syncs each insert, as after a `migrate` beside it,
// and goes on until then. Source of truth: the setting of the table, changed here as `migrate` does.
#[tokio::test]
async fn ends_without_a_sync_of_either_form() {
    let mut db = TempDb::with_views().await;
    db.sync_each_insert().await.unwrap();
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    // The second tick reads the sync that the first one started.
    let mut now = NOW;
    let mut ends = async |m: &mut Maintain<'_>| {
        for _ in 0..2 {
            m.tick(at(now)).await;
            now += 10_000;
            while m.sync.as_ref().is_some_and(|runs| !runs.is_finished()) {
                tokio::task::yield_now().await;
            }
        }
        m.ends.take()
    };
    assert!(ends(&mut m).await.is_none());
    let off =
        "ALTER TABLE by_arrival MODIFY SETTING fsync_after_insert = 0, fsync_part_directory = 0";
    db.clickhouse().query(off).execute().await.unwrap();
    assert!(matches!(
        ends(&mut m).await,
        Some(Error::NotSynced { tables }) if tables == ["by_arrival"]
    ));
}

// alerts::a_prune_is_no_alert. Property: while a prune has collect wait, whose last tick is 6 min old, no rule of a role
// fires, nothing is posted and the heartbeat goes, because the process of collect lives; once that process is gone, in
// the same prune, `RoleDown` is posted at the next tick and no heartbeat goes. Source of truth: docs/spec/flow.md
// #late-role and #alerts, the locks held here on their own sessions, the requests the receivers read.
#[tokio::test]
async fn a_prune_is_no_alert() {
    let db = TempDb::with_views().await;
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let targets = courier(Some(hook), Some(beats));
    let mut m = maintain(&db, &db.postgres_url(), targets).await;
    row::upsert(db.postgres(), &collect(NOW, NOW))
        .await
        .unwrap();
    m.tick(at(NOW)).await;
    beat.recv().await.unwrap();

    db.postgres()
        .execute("SELECT pg_advisory_lock(hashtext('prune_pause'))", &[])
        .await
        .unwrap();
    let life = Waiting::open(db.store(), "collect").await.unwrap();
    // The first tick of the prune: the last row of collect, with its live open, is still new.
    m.tick(at(NOW + 10_000)).await;
    assert_eq!(firing(&db).await, Vec::<String>::new());
    let during = NOW + 6 * 60_000;
    m.tick(at(during)).await;
    beat.recv().await.unwrap();
    assert_eq!(firing(&db).await, Vec::<String>::new());
    assert!(idle(&m.courier) && got.try_recv().is_err());

    drop(life);
    while db
        .store()
        .roles_alive()
        .await
        .unwrap()
        .1
        .live
        .contains_key("collect")
    {
        tokio::task::yield_now().await;
    }
    m.tick(at(during + 6 * 60_000)).await;
    let d = doc(&got.recv().await.unwrap());
    assert_eq!((d.alert.as_str(), d.kind), ("RoleDown", Kind::Firing));
    assert_eq!(d.value, "collect status row 720 s old");
    assert_eq!(
        m.courier.heartbeat_row().unwrap().notified_at,
        Some(at(during))
    );
    unlock(m).await;
}

// alerts::a_prune_that_stands_is_told. Property: a prune that has collect wait and has moved nothing for an hour is
// `PruneStands`, with how long; one that moved less than an hour ago is not, however long it runs, and the end of the
// prune ends the alert. Source of truth: the clock of PostgreSQL and the statements that the session with the lock
// `prune` sends here; docs/spec/flow.md#alerts (`PruneStands`: 1 h).
#[tokio::test]
async fn a_prune_that_stands_is_told() {
    let db = TempDb::with_views().await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let (lock, pause) = (db.postgres_beside().await, db.postgres_beside().await);
    for (session, key) in [(&lock, "prune"), (&pause, "prune_pause")] {
        let take = format!("SELECT pg_advisory_lock(hashtext('{key}'))");
        session.batch_execute(&take).await.unwrap();
    }
    let stands = async || -> bool { firing(&db).await.contains(&"PruneStands".to_owned()) };
    let of_postgres = async || -> i64 {
        let sql = "SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    let last = async || {
        let (_, sessions) = db.store().roles_alive().await.unwrap();
        sessions.live.get("prune_pause").copied()
    };
    let before = last().await;
    lock.batch_execute("SELECT 1").await.unwrap();
    assert!(last().await > before, "{before:?}");
    let (minute, moved) = (60_000, of_postgres().await);
    m.tick(at(moved + 59 * minute)).await;
    assert!(!stands().await);
    m.tick(at(moved + 62 * minute)).await;
    assert!(stands().await);
    let value = stored_row(&db, "PruneStands").await.value.unwrap();
    assert!(
        value.starts_with("the prune has moved nothing for 1 h"),
        "{value}"
    );
    drop((lock, pause));
    while last().await.is_some() {
        tokio::task::yield_now().await;
    }
    m.tick(at(moved + 63 * minute)).await;
    assert!(!stands().await);
    unlock(m).await;
}

// alerts::a_migrate_holds_the_alerts. Property: while a `migrate` is announced, a tick of maintain and its clean stop
// write the `role_status` row and nothing else (`alert_state`, `status_hour`, `job`, the epoch number of a stopped import
// and the repair checkpoint stay as they were, also on a new UTC day, at the first sight of a backup target and after a start of the host, and the record
// tables keep their engine refusal), and send no post and no heartbeat: not for `DiskLow` that ends, not for
// `ClockOffset` that starts, not for the paused collect whose row gets old. After it, maintain ticks before collect,
// on the old row: it posts nothing yet. With the first tick of collect each change that still holds is posted once and
// stored, with the time of the tick that saw it, `RoleDown` never, and the heartbeat goes: by the same maintain when
// the `migrate` gave up, and by a new one, which knows only the tables, when Compose replaced it. Source of truth:
// docs/spec/deploy.md#upgrade (step 2: "with no write but the `role_status` row of its tick") and
// docs/spec/flow.md#alerts (one post when an alert starts and when it ends), the requests the receivers read, the rows
// read here by SQL.
#[tokio::test]
async fn a_migrate_holds_the_alerts() {
    tokio::join!(migrate_under(false), migrate_under(true));
}

/// A `migrate` under maintain; with `replaced`, a new maintain comes after it.
async fn migrate_under(replaced: bool) {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let pg = db.postgres();
    let put = async |g: row::Governor| row::upsert(pg, &g).await.unwrap();
    // Every row of these tables, as text.
    let written = async || -> Vec<String> {
        let sql = "SELECT 'alert_state ' || t::text FROM alert_state t \
                   UNION ALL SELECT 'status_hour ' || t::text FROM status_hour t \
                   UNION ALL SELECT 'job ' || t::text FROM job t \
                   UNION ALL SELECT 'open_epoch ' || t::text FROM open_epoch t ORDER BY 1";
        let rows = pg.query(sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    let of = |rows: &[String], table: &str| rows.iter().filter(|r| r.starts_with(table)).count();
    let refusal = DiskFreeMin::Bytes(20_000_000_000);
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let targets = || courier(Some(hook.clone()), Some(beats.clone()));
    let low = Alert {
        alert: "DiskLow".to_owned(),
        severity: alert_state::Severity::Warn,
        state: alert_state::State::Firing,
        since: Some(at(NOW - 60_000)),
        value: Some("disk free".to_owned()),
        resolved_at: None,
        notified_at: Some(at(NOW - 60_000)),
        notify_error: None,
        reading: None,
    };
    let mut m = maintain(&db, &url, targets()).await;
    m.coordination.put_alerts(&[low]).await.unwrap();
    let mut g = collect(NOW, NOW);
    g.disk_free = 18_000_000_000;
    put(g).await;
    m.tick(at(NOW)).await;
    assert_eq!(firing(&db).await, ["DiskLow"]);
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    answered(&mut m).await;
    let stopped = "INSERT INTO open_epoch VALUES (11, 'import:1')";
    pg.batch_execute(stopped).await.unwrap();
    let before = written().await;
    assert_eq!((of(&before, "status_hour"), of(&before, "job")), (1, 0));
    let beaten = m.courier.heartbeat_row();

    // The key of `migrate` ("bbmigrat") held by a session that began before the row.
    pg.batch_execute(
        "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
         INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())",
    )
    .await
    .unwrap();
    let next = NOW + DAY_MS;
    let facts = |m: &mut Maintain<'_>| {
        (m.target, m.disk_free_min) = (Some("file"), refusal);
        m.boot_id = Some("another boot".to_owned());
    };
    facts(&mut m);
    ticks(&db, next, 0, 120).await;
    for now in [next, next + 40_000] {
        m.tick(at(now)).await;
        assert!(m.lock.is_none());
        assert!(idle(&m.courier), "a post at {now}");
        assert_eq!(m.courier.heartbeat_row(), beaten, "a heartbeat at {now}");
        let mut reader = Coordination::connect(&url).await.unwrap();
        let roles = reader.snapshot(0).await.unwrap().roles;
        let own = roles.iter().find(|r| r.role == Role::Maintain).unwrap();
        assert_eq!((own.at, own.state), (at(now), State::Idle));
    }
    if replaced {
        m.stop(at(next + 45_000)).await;
        m = maintain(&db, &url, targets()).await;
        facts(&mut m);
    }
    assert_eq!(written().await, before);

    pg.batch_execute(
        "DELETE FROM migration_announce; SELECT pg_advisory_unlock(x'62626d6967726174'::bigint)",
    )
    .await
    .unwrap();
    // The refusal that no tick wrote is still to write.
    let tables = disk::apply_engine_setting(db.store(), refusal)
        .await
        .unwrap();
    assert!(!tables.is_empty(), "the engine refusal was written");
    m.tick(at(next + 50_000)).await;
    assert!(m.lock.is_some());
    assert!(idle(&m.courier), "a post before collect ticked");
    assert_eq!(firing(&db).await, ["DiskLow"]);
    let after = next + 60_000;
    ticks(&db, after, 0, 120).await;
    m.tick(at(after)).await;
    let mut posts = Vec::new();
    for _ in 0..2 {
        let d = doc(&got.recv().await.unwrap());
        posts.push((d.alert, d.kind));
    }
    posts.sort_by(|a, b| a.0.cmp(&b.0));
    let changes = [
        ("ClockOffset".to_owned(), Kind::Firing),
        ("DiskLow".to_owned(), Kind::Resolved),
    ];
    assert_eq!(posts, changes, "replaced: {replaced}");
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    for _ in 0..3 {
        answered(&mut m).await;
    }
    ticks(&db, after + 10_000, 0, 120).await;
    m.tick(at(after + 10_000)).await;
    assert!(idle(&m.courier) && got.try_recv().is_err(), "a third post");

    let rows = written().await;
    assert_eq!(of(&rows, "status_hour"), 2);
    assert!(of(&rows, "job") > 0);
    assert_eq!(of(&rows, "open_epoch"), 0);
    let r = stored_row(&db, "DiskLow").await;
    assert_eq!(
        (r.since, r.resolved_at),
        (Some(at(NOW - 60_000)), Some(at(after)))
    );
    let r = stored_row(&db, "ClockOffset").await;
    assert_eq!((r.since, r.notified_at), (Some(at(after)), Some(at(after))));
    assert_eq!(stored_row(&db, "RoleDown").await.since, None);
    unlock(m).await;
}

// alerts::no_governor_row_waits. Property: at the first tick of a maintain on a database with no `governor` row (collect
// never ran, or its table was made new), no rule is evaluated: nothing is posted, no heartbeat goes and the stored rows
// stay as they were. When the row comes, the change that an earlier maintain did not deliver is posted with its own
// `since`, and the heartbeat goes. Source of truth: docs/spec/flow.md#alerts (the alert state; the heartbeat only on a
// verdict), the rows planted here, the requests the receivers read.
#[tokio::test]
async fn no_governor_row_waits() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let left = Alert {
        alert: "ClockOffset".to_owned(),
        severity: alert_state::Severity::Warn,
        state: alert_state::State::Firing,
        since: Some(at(NOW - 60_000)),
        value: Some("clock offset 120 s".to_owned()),
        resolved_at: None,
        notified_at: None,
        notify_error: None,
        reading: None,
    };
    let mut m = maintain(&db, &url, courier(Some(hook), Some(beats))).await;
    let left = [left];
    m.coordination.put_alerts(&left).await.unwrap();
    m.tick(at(NOW)).await;
    assert!(idle(&m.courier), "a post with no evaluation");
    assert!(beat.try_recv().is_err(), "a heartbeat with no verdict");
    assert_eq!(stored(&db).await, left);

    let next = NOW + 10_000;
    ticks(&db, next, 0, 120).await;
    m.tick(at(next)).await;
    let d = doc(&got.recv().await.unwrap());
    assert_eq!(
        (d.alert.as_str(), d.kind, d.since.as_deref()),
        ("ClockOffset", Kind::Firing, Some("2027-05-12T08:53:03Z"))
    );
    assert_eq!(beat.recv().await.unwrap().method, "GET");
    assert_eq!(
        stored_row(&db, "ClockOffset").await.since,
        Some(at(NOW - 60_000))
    );
    unlock(m).await;
}

/// Ten relays more that collect asks and that give nothing: `SeenOnNoOtherHigh` exists from ten on.
async fn others(db: &TempDb) {
    for n in 0..10 {
        let url = canonical(&format!("wss://quiet{n}.example.org")).unwrap();
        db.store().relay_id(&url, "operator").await.unwrap();
    }
}

// alerts::an_old_share_starts_nothing. Property: the share of before a `relay block` starts no `SeenOnNoOtherHigh` when
// the relay is `active` again and its new actor has written no row yet: with a collect that ran through the block, while
// a collect that stopped before the block is still down, and with one that started after the block. The first share of
// the new actor above 25% fires it. Source of truth: docs/spec/flow.md#seen-on-no-other (only a running actor has a
// share; the alert reads the shares while the part of collect is fresh), docs/spec/census.md#life-cycle (`relay
// unblock`), the rows that the tick of collect writes.
#[tokio::test]
async fn an_old_share_starts_nothing() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    others(&db).await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let flood = canonical("wss://flood.example.net").unwrap();
    let id = async |url| db.store().relay_id(url, "operator").await.unwrap().0;
    let flood_id = i32::try_from(id(&flood).await).unwrap();
    let other = canonical("wss://other.example.org").unwrap();
    let other_id = i32::try_from(id(&other).await).unwrap();
    let clock = bigbrotr_store::chain::Wall;
    let cli = Coordination::connect(&db.postgres_url()).await.unwrap();
    let block = async || cli.relay_block(&flood, &clock).await.unwrap();
    // `relay unblock`, then the census finds the relay well.
    let active = async || {
        cli.relay_unblock(&flood, &clock).await.unwrap();
        let sql = "UPDATE relay SET state = 'active' WHERE id = $1";
        pg.execute(sql, &[&flood_id]).await.unwrap();
    };
    // A tick of collect with an actor for each of `relays` (`None`: no tick), then one of maintain.
    let mut both = async |c: Option<&Collecting>, relays: &[i32], now: i64| {
        if let Some(c) = c {
            let sample = c.tick(relays, at(now)).await;
            let mut g = collect(now, now);
            g.stages["collect"]["no_other"] = serde_json::to_value(sample).unwrap();
            row::upsert(pg, &g).await.unwrap();
        }
        m.tick(at(now)).await;
        let r = stored_row(&db, "SeenOnNoOtherHigh").await;
        (r.state, r.since.map(unix_ms))
    };
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);
    let all = [flood_id, other_id];

    let c = Collecting::start(&db).await;
    c.live(&[flood_id], 100_000, at(NOW));
    let t = NOW;
    assert_eq!(both(Some(&c), &all, t).await, (firing, Some(t)));
    block().await;
    c.stopped(flood_id);
    assert_eq!(both(Some(&c), &all[1..], t + 10_000).await.0, resolved);
    active().await;
    assert_eq!(
        both(None, &[], t + 20_000).await,
        (resolved, Some(t)),
        "a collect that ran through the block"
    );
    let t = NOW + 30_000;
    assert_eq!(both(Some(&c), &all, t).await, (firing, Some(t)));

    // collect stops. The block comes while its last part is fresh, `active` once it is old.
    drop(c);
    block().await;
    assert_eq!(both(None, &[], t + 10_000).await.0, resolved);
    active().await;
    assert_eq!(
        both(None, &[], t + 40_000).await,
        (resolved, Some(t)),
        "a collect that is down"
    );

    // The next collect starts while the relay is blocked, and has a sample of its own before the relay is back.
    block().await;
    let c = Collecting::start(&db).await;
    let t = NOW + 100_000;
    // No relay is alone on a body.
    c.live(&all, 100_000, at(t));
    assert_eq!(both(Some(&c), &all[1..], t).await.0, resolved);
    active().await;
    assert_eq!(
        both(Some(&c), &all[1..], t + 10_000).await.0,
        resolved,
        "a collect that started after the block"
    );
    unlock(m).await;
}

// alerts::a_block_ends_it_whatever_collect_does. Property: whatever collect does, a tick that does not know the share of
// the relay that fired `SeenOnNoOtherHigh` keeps the alert with its `since`, and `relay block` ends it at the next tick:
// a collect that runs; one with a new sample, before and after its first rows are all written; one that is down, with
// the rows of its last tick. Source of truth: docs/spec/flow.md#seen-on-no-other (when the alert ends), the rows
// planted here.
#[tokio::test]
async fn a_block_ends_it_whatever_collect_does() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    others(&db).await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let flood = canonical("wss://flood.example.net").unwrap();
    let other = canonical("wss://other.example.org").unwrap();
    let mut ids = Vec::new();
    for url in [&flood, &other] {
        let id = db.store().relay_id(url, "operator").await.unwrap();
        ids.push(i32::try_from(id.0).unwrap());
    }
    // The rows at `now`, the part of collect `part_age` ms old, then a tick of maintain.
    let tick = async |m: &mut Maintain<'_>, now: i64, state: (i64, bool, [Option<f32>; 2])| {
        let (part_age, enough, shares) = state;
        let rows: Vec<_> = ids
            .iter()
            .zip(shares)
            .map(|(relay, share)| relay_status::Tick {
                seen_on_no_other: share,
                ..relay_status::Tick::new(*relay)
            })
            .collect();
        relay_status::upsert_changed(pg, at(now), &rows)
            .await
            .unwrap();
        let mut g = collect(now, now - part_age);
        g.stages["collect"]["no_other"] =
            serde_json::json!({ "since_ms": now - part_age - HOUR, "enough": enough });
        row::upsert(pg, &g).await.unwrap();
        m.tick(at(now)).await;
        let r = stored_row(&db, "SeenOnNoOtherHigh").await;
        (r.state, r.since.map(unix_ms))
    };
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);
    let clock = bigbrotr_store::chain::Wall;
    let runs = (0, true, [Some(0.61), Some(0.0)]);
    let mut now = NOW;
    for (what, state) in [
        ("runs", runs),
        ("has a new sample", (0, false, [None, None])),
        (
            "wrote its first rows, not its part",
            (0, true, [None, None]),
        ),
        ("writes its first rows", (0, true, [None, Some(0.0)])),
        ("is down", (40_000, true, [Some(0.61), Some(0.0)])),
    ] {
        let since = now;
        assert_eq!(tick(&mut m, now, runs).await, (firing, Some(since)));
        // Past the 30 s that maintain gives a role after its own start.
        now += 40_000;
        let kept = tick(&mut m, now, state).await;
        assert_eq!(kept, (firing, Some(since)), "collect {what}");
        m.coordination.relay_block(&flood, &clock).await.unwrap();
        now += 10_000;
        let ended = tick(&mut m, now, state).await;
        assert_eq!(ended, (resolved, Some(since)), "collect {what}");
        let sql = "UPDATE relay SET state = 'active' WHERE id = $1";
        pg.execute(sql, &[&ids[0]]).await.unwrap();
        now += 10_000;
    }
    unlock(m).await;
}

// alerts::seen_on_no_other_ends. Property: `SeenOnNoOtherHigh` ends when the share of its relay is known and no known
// share is above 25%. A NULL share of a sample that is new (a start of collect), and NULL shares beside a
// part that still says "enough ids" (the first tick of a new collect wrote the rows and not yet its part), keep it, with
// its `since`; NULL with a sample of 24 h ends it (the flood is over, and a small installation gets too few ids for a
// share). A relay that collect no longer asks ends it too, though its row keeps the last share: `relay block`, the `fix`
// of the alert, and a list that lacks the relay. A share of 25% ends it, and one above fires it again. Source of truth:
// docs/spec/flow.md#seen-on-no-other (when a share is known) and #alerts (above 25%), the rows planted here.
#[tokio::test]
async fn seen_on_no_other_ends() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    others(&db).await;
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let mut ids = Vec::new();
    for url in ["wss://flood.example.net", "wss://other.example.org"] {
        let url = canonical(url).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        ids.push((url, i32::try_from(id.0).unwrap()));
    }
    let [(flood, flood_id), (other, other_id)] = &ids[..] else {
        panic!("two relays");
    };
    let mut now = NOW;
    let mut tick = async |m: &mut Maintain<'_>, share: Option<f32>, age_h: i64, enough: bool| {
        now += 10_000;
        let of = |relay: i32, share: Option<f32>| relay_status::Tick {
            seen_on_no_other: share,
            ..relay_status::Tick::new(relay)
        };
        let rows = [of(*flood_id, share), of(*other_id, share.map(|_| 0.0))];
        relay_status::upsert_changed(pg, at(now), &rows)
            .await
            .unwrap();
        let mut g = collect(now, now);
        g.stages["collect"]["no_other"] =
            serde_json::json!({ "since_ms": now - age_h * HOUR, "enough": enough });
        row::upsert(pg, &g).await.unwrap();
        m.tick(at(now)).await;
        let r = stored_row(&db, "SeenOnNoOtherHigh").await;
        (r.state, r.since.map(unix_ms), now)
    };
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);

    // Below the floor and young: nothing starts.
    assert_eq!(tick(&mut m, None, 1, false).await.0, resolved);
    let (state, since, at_ms) = tick(&mut m, Some(0.61), 2, true).await;
    assert_eq!((state, since), (firing, Some(at_ms)));
    for (age_h, enough) in [(0, false), (23, false), (30, true)] {
        let r = tick(&mut m, None, age_h, enough).await;
        assert_eq!((r.0, r.1), (firing, since), "{age_h} h, enough: {enough}");
    }
    assert_eq!(tick(&mut m, None, 24, false).await.0, resolved);

    assert_eq!(tick(&mut m, Some(0.61), 30, true).await.0, firing);
    assert_eq!(tick(&mut m, Some(0.25), 30, true).await.0, resolved);

    assert_eq!(tick(&mut m, Some(0.61), 30, true).await.0, firing);
    let quiet = (0..10).map(|n| format!("wss://quiet{n}.example.org/"));
    m.listed = Some(quiet.chain([other.as_str().to_owned()]).collect());
    assert_eq!(tick(&mut m, Some(0.61), 30, true).await.0, resolved);
    m.listed = None;

    assert_eq!(tick(&mut m, Some(0.61), 30, true).await.0, firing);
    let clock = bigbrotr_store::chain::Wall;
    // The last block leaves no relay to ask, so none is above.
    for (url, state) in [(other, firing), (flood, resolved)] {
        m.coordination.relay_block(url, &clock).await.unwrap();
        let r = tick(&mut m, Some(0.61), 30, true).await;
        assert_eq!(r.0, state, "after the block of {url:?}");
    }
    unlock(m).await;
}

// alerts::two_relays_above. Property: while a second relay is above 25%, `SeenOnNoOtherHigh` goes on with its `since`,
// posts nothing and names the relay with the higher share: when the share of the first falls to 25%, and when the first
// is blocked. The block of the last one above ends it, with one post. Source of truth:
// docs/spec/flow.md#seen-on-no-other (when the alert ends) and #alerts (a post when it starts and when it ends), the
// rows planted here, the bodies that the receiver reads.
#[tokio::test]
async fn two_relays_above() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    others(&db).await;
    let mut m = maintain(&db, &db.postgres_url(), courier_of_all(Some(hook), None)).await;
    let mut ids = Vec::new();
    for url in ["wss://one.example.net", "wss://two.example.org"] {
        let url = canonical(url).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        ids.push((url, i32::try_from(id.0).unwrap()));
    }
    let [(one, a), (two, b)] = &ids[..] else {
        panic!("two relays");
    };
    let mut now = NOW;
    let mut tick = async |m: &mut Maintain<'_>, of_one: f32, of_two: f32| {
        now += 10_000;
        let rows = [(*a, of_one), (*b, of_two)].map(|(relay, share)| relay_status::Tick {
            seen_on_no_other: Some(share),
            ..relay_status::Tick::new(relay)
        });
        relay_status::upsert_changed(pg, at(now), &rows)
            .await
            .unwrap();
        let mut g = collect(now, now);
        g.stages["collect"]["no_other"] =
            serde_json::json!({ "since_ms": now - 30 * HOUR, "enough": true });
        row::upsert(pg, &g).await.unwrap();
        m.tick(at(now)).await;
        let r = stored_row(&db, "SeenOnNoOtherHigh").await;
        (r.state, r.since.map(unix_ms), r.value.unwrap_or_default())
    };
    let since = Some(NOW + 10_000);
    let goes_on = |relay: &i32, share: &str| {
        let host = if relay == a { one.host() } else { two.host() };
        let value = format!("{host} (relay {relay}): seen on no other {share}%");
        (alert_state::State::Firing, since, value)
    };
    let clock = bigbrotr_store::chain::Wall;

    assert_eq!(tick(&mut m, 0.5, 0.375).await, goes_on(a, "50.0"));
    assert_eq!(doc(&got.recv().await.unwrap()).kind, Kind::Firing);
    answered(&mut m).await;
    assert_eq!(tick(&mut m, 0.25, 0.375).await, goes_on(b, "37.5"));
    assert!(idle(&m.courier), "a post while the second is above");
    assert_eq!(tick(&mut m, 0.5, 0.375).await, goes_on(a, "50.0"));
    m.coordination.relay_block(one, &clock).await.unwrap();
    assert_eq!(tick(&mut m, 0.5, 0.375).await, goes_on(b, "37.5"));
    assert!(idle(&m.courier), "a post at the block of the first");
    m.coordination.relay_block(two, &clock).await.unwrap();
    let (state, ..) = tick(&mut m, 0.5, 0.375).await;
    assert_eq!(state, alert_state::State::Resolved);
    assert_eq!(doc(&got.recv().await.unwrap()).kind, Kind::Resolved);
    unlock(m).await;
}

// alerts::no_actor_ends_the_alert. Property: `SeenOnNoOtherHigh` ends, with one post, at the first tick after collect
// dropped the actor of its relay for the 403 rule: the relay has no share for as long as the rule holds its host, which
// can be weeks. The rule alone does not end it: the relay whose socket is open keeps its actor and its share. Nor does a
// NULL share beside a pause of 24 h that the relay asked for: collect asks it again after the pause. Source of truth:
// docs/spec/flow.md#seen-on-no-other (when the alert ends), docs/spec/collect.md#backoff (rule 7), the pauses as the
// census and collect write them, the rows that the tick of collect writes, the bodies that the receiver reads.
#[tokio::test]
async fn no_actor_ends_the_alert() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    others(&db).await;
    let mut m = maintain(&db, &db.postgres_url(), courier_of_all(Some(hook), None)).await;
    let mut ids = Vec::new();
    for url in ["wss://flood.example.net", "wss://other.example.org"] {
        let url = canonical(url).unwrap();
        ids.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    let all: Vec<i32> = ids.iter().map(|r| i32::try_from(r.0).unwrap()).collect();
    let (flood, others) = (all[0], &all[1..]);
    let sql = "SELECT host FROM relay WHERE id = $1";
    let host: i32 = pg.query_one(sql, &[&flood]).await.unwrap().get(0);
    let host = u32::try_from(host).unwrap();
    let census = db.store().census_lock().await.unwrap();
    let c = Collecting::start(&db).await;
    c.live(&[flood], 100_000, at(NOW));
    // A tick of collect with an actor for each of `relays`, then one of maintain.
    let both = async |m: &mut Maintain<'_>, relays: &[i32], now: i64| {
        let sample = c.tick(relays, at(now)).await;
        let mut g = collect(now, now);
        g.stages["collect"]["no_other"] = serde_json::to_value(sample).unwrap();
        row::upsert(pg, &g).await.unwrap();
        m.tick(at(now)).await;
        let r = stored_row(&db, "SeenOnNoOtherHigh").await;
        (r.state, r.since.map(unix_ms))
    };
    let (firing, resolved) = (alert_state::State::Firing, alert_state::State::Resolved);
    assert_eq!(both(&mut m, &all, NOW).await, (firing, Some(NOW)));
    assert_eq!(doc(&got.recv().await.unwrap()).kind, Kind::Firing);
    answered(&mut m).await;

    let own = (at(NOW), at(NOW + 24 * HOUR));
    let collect = Coordination::connect(&db.postgres_url()).await.unwrap();
    collect
        .pause_host(ids[0], own.0, own.1, 86_400)
        .await
        .unwrap();
    c.stopped(flood);
    let r = both(&mut m, others, NOW + 10_000).await;
    assert_eq!(r, (firing, Some(NOW)), "its own pause");

    census.pause_403(host, at(NOW + 20_000)).await.unwrap();
    let r = both(&mut m, &all, NOW + 20_000).await;
    assert_eq!(r, (firing, Some(NOW)), "its socket is open");
    assert!(idle(&m.courier), "a post while the alert goes on");

    c.stopped(flood);
    let r = both(&mut m, others, NOW + 30_000).await;
    assert_eq!(r, (resolved, Some(NOW)));
    assert_eq!(doc(&got.recv().await.unwrap()).kind, Kind::Resolved);
    answered(&mut m).await;
    let r = both(&mut m, others, NOW + 40_000).await;
    assert_eq!(r, (resolved, Some(NOW)));
    assert!(idle(&m.courier), "a second post");
    unlock(m).await;
}

/// The lines of the log that this thread wrote since the last call, at `info` and above; the first call sets the
/// subscriber of the process. A test here runs on one thread, so they are the lines of its ticks.
pub(in crate::maintain) fn log_lines() -> Vec<String> {
    use std::cell::RefCell;
    use std::io::Write;
    use std::sync::Once;

    thread_local!(static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
    struct ThreadLog;
    impl Write for ThreadLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            LOG.with_borrow_mut(|log| log.write(bytes))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    static SET: Once = Once::new();
    SET.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(|| ThreadLog);
        tracing::subscriber::set_global_default(subscriber.finish()).unwrap();
    });
    let log = String::from_utf8(LOG.take()).unwrap();
    log.lines().map(str::to_owned).collect()
}

// Property: a tick in which no alert changes writes no row of `alert_state`, also the first one of another maintain, while
// `evaluated_ms` of the status row goes on, by which a reader knows that the rules were looked at. A change writes the row
// of its rule alone, and a row that is gone comes back whole. Source of truth: docs/spec/flow.md#alerts ("The alert
// state"); `xmin` of each row, which names the transaction that wrote it.
#[tokio::test]
async fn a_tick_writes_only_the_alerts_that_change() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    let tick = async |m: &mut Maintain<'_>, n: i64, p: f32| {
        let now = NOW + n * 10_000;
        let mut g = collect(now, now);
        g.p = Some(p);
        row::upsert(db.postgres(), &g).await.unwrap();
        m.tick(at(now)).await;
        let sql =
            "SELECT (fields->>'evaluated_ms')::bigint FROM role_status WHERE role = 'maintain'";
        let evaluated: i64 = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
        assert_eq!(evaluated, now);
        let sql = "SELECT alert, xmin::text || ' ' || a::text FROM alert_state AS a";
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        rows.iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect::<BTreeMap<String, String>>()
    };
    let changed = |a: &BTreeMap<String, String>, b: &BTreeMap<String, String>| -> Vec<String> {
        let names = b.iter().filter(|(name, row)| a.get(*name) != Some(row));
        names.map(|(name, _)| name.clone()).collect()
    };
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let first = tick(&mut m, 0, 87.0).await;
    assert!(first.len() > 20, "{first:?}");
    assert_eq!(tick(&mut m, 1, 87.0).await, first);
    unlock(m).await;

    let mut m = maintain(&db, &url, courier(None, None)).await;
    assert_eq!(tick(&mut m, 2, 87.0).await, first);
    // `PartsHigh` fires after 10 min of it.
    assert_eq!(tick(&mut m, 3, 400.0).await, first);
    let fires = tick(&mut m, 63, 400.0).await;
    assert_eq!(changed(&first, &fires), ["PartsHigh"]);
    assert_eq!(firing(&db).await, ["PartsHigh"]);
    assert_eq!(tick(&mut m, 64, 400.0).await, fires);

    db.postgres()
        .execute("DELETE FROM alert_state WHERE alert = 'PartsHigh'", &[])
        .await
        .unwrap();
    let back = tick(&mut m, 65, 400.0).await;
    assert_eq!(changed(&fires, &back), ["PartsHigh"]);
    assert_eq!(back.len(), fires.len());
    unlock(m).await;
}

// Property: a tick reads no URL of the registry, though the rules judge each active relay: it asks for ids. Source of
// truth: the log, in which each read of the registry names a stored URL that the URL rules refuse, as the read of the
// census does here.
#[tokio::test]
async fn a_tick_reads_no_registry() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    db.postgres()
        .batch_execute(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES (1, 'h.example', 'clearnet'); \
             INSERT INTO relay (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             SELECT n, 'no url ' || n, 1, 1, 'clearnet', state, 'unknown', now(), now(), 'import:1' \
             FROM (SELECT n, CASE n WHEN 11 THEN 'dormant' ELSE 'active' END FROM generate_series(1, 11) n) AS r (n, state); \
             INSERT INTO relay_status (relay, at, socket, attempts, seen_on_no_other) VALUES (1, now(), 'connected', 0, 0.3)",
        )
        .await
        .unwrap();
    let reads = || -> usize {
        let lines = log_lines();
        let named = lines
            .iter()
            .filter(|l| l.contains("that the URL rules refuse"));
        named.count()
    };
    reads();
    db.store().census_relays().await.unwrap();
    assert_eq!(reads(), 11);
    let mut m = maintain(&db, &url, courier(None, None)).await;
    for n in 0..2 {
        let now = NOW + n * 10_000;
        let mut g = collect(now, now);
        g.stages["collect"]["no_other"] =
            serde_json::json!({ "since_ms": now - 30 * HOUR, "enough": true });
        row::upsert(db.postgres(), &g).await.unwrap();
        m.tick(at(now)).await;
    }
    assert_eq!(reads(), 0);
    // The ticks did judge the relay: a tick whose rules were not evaluated reads nothing either.
    let share = stored_row(&db, "SeenOnNoOtherHigh").await;
    assert_eq!(share.state, alert_state::State::Firing);
    unlock(m).await;
}

/// The `open_epoch` rows by number, and the token of the collect fence.
async fn open_and_token(db: &TempDb) -> (Vec<(i64, String)>, String) {
    let pg = db.postgres();
    let open = pg
        .query("SELECT epoch, writer FROM open_epoch ORDER BY epoch", &[])
        .await
        .unwrap();
    let token = pg
        .query_one("SELECT token::text FROM collect_fence", &[])
        .await
        .unwrap();
    let open = open.iter().map(|r| (r.get(0), r.get(1))).collect();
    (open, token.get(0))
}

// maintain::tick_frees_stopped_imports. Property: with open rows of two stopped imports (one twice, one whose job is
// done) and of one that runs, the release of one tick deletes the rows of the stopped ones and leaves the row of the
// running one; the next tick logs one line for each of them, and the one after it none. Source of truth: the rows planted
// here, `open_epoch` by SQL, the lines of the log.
#[tokio::test]
async fn tick_frees_stopped_imports() {
    let db = TempDb::with_views().await;
    let first = Default::default();
    let running = db.store().import(3.try_into().unwrap(), &first);
    let running = running.await.unwrap();
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch VALUES (11, 'import:1'), (12, 'import:3'), (13, 'import:2'), (14, 'import:1'); \
             INSERT INTO job (name, state) VALUES ('import:1', 'running'), ('import:2', 'done')",
        )
        .await
        .unwrap();
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let released = || -> Vec<String> {
        let mut lines = log_lines();
        lines.retain(|l| l.contains("released"));
        lines
    };
    released();
    m.tick(at(NOW)).await;
    release_ends(&m).await;
    let (open, _) = open_and_token(&db).await;
    assert_eq!(open, [(12, "import:3".to_owned())]);
    m.tick(at(NOW + 10_000)).await;
    let lines = released();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].ends_with("writer=import:1 numbers=2"), "{lines:?}");
    assert!(lines[1].ends_with("writer=import:2 numbers=1"), "{lines:?}");
    release_ends(&m).await;
    m.tick(at(NOW + 20_000)).await;
    assert_eq!(released(), Vec::<String>::new());
    assert_eq!(open_and_token(&db).await.0, open);
    release_ends(&m).await;
    running.finish().await.unwrap();
    unlock(m).await;
}

/// Waits, without a clock, for the release that the last tick of `m` started.
async fn release_ends(m: &Maintain<'_>) {
    while m.release.as_ref().is_some_and(|r| !r.is_finished()) {
        tokio::task::yield_now().await;
    }
}

// Property: a release that takes long, here one whose delete waits for a lock of this test, holds no tick: two
// ticks end and evaluate the rules, and the numbers go once the lock is free. Source of truth: the lock of this test,
// `open_epoch` by SQL.
#[tokio::test]
async fn a_release_that_waits_holds_no_tick() {
    let db = TempDb::with_views().await;
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch VALUES (11, 'import:1'); INSERT INTO job (name, state) VALUES ('import:1', 'running')",
        )
        .await
        .unwrap();
    // The lock of this session holds the delete of the release, which is on another connection.
    db.postgres()
        .batch_execute(
            "SELECT pg_advisory_lock(4711); \
             CREATE FUNCTION held() RETURNS trigger LANGUAGE plpgsql AS \
               $$ BEGIN PERFORM pg_advisory_xact_lock(4711); RETURN OLD; END $$; \
             CREATE TRIGGER held BEFORE DELETE ON open_epoch FOR EACH ROW EXECUTE FUNCTION held()",
        )
        .await
        .unwrap();
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    for n in [0, 10_000] {
        ticks(&db, NOW + n, 0, 0).await;
        // A tick that waits for the release has no end here: the lock goes only after both.
        tokio::time::timeout(Duration::from_secs(60), m.tick(at(NOW + n)))
            .await
            .expect("a tick waits for the release");
        assert_eq!(m.evaluated_ms, Some(NOW + n));
    }
    assert!(m.releases());
    assert_eq!(open_and_token(&db).await.0.len(), 1);
    db.postgres()
        .batch_execute("SELECT pg_advisory_unlock(4711)")
        .await
        .unwrap();
    release_ends(&m).await;
    assert_eq!(open_and_token(&db).await.0, []);
    unlock(m).await;
}

/// The key of the collect lock, "bbcollec" (docs/spec/data.md#postgresql).
const COLLECT: &str = "x'6262636f6c6c6563'::bigint";

/// Whether another session can take the collect lock now.
async fn collect_is_free(db: &TempDb) -> bool {
    db.postgres().query_one(
        &format!(
            "SELECT CASE WHEN pg_try_advisory_lock({COLLECT}) THEN pg_advisory_unlock({COLLECT}) ELSE false END"
        ),
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

// maintain::tick_frees_a_dead_collect. Property: an open row of a lane of collect stays, and the fence token with it,
// while a session holds the collect lock, or while the heartbeat of collect is at most 10 min old. With the lock free
// and a heartbeat 11 min old, in a `governor` row that is new, one tick deletes the row and replaces the token, and the
// writer that had lost its session ends with `collect-fenced` at its next take of the lock. A database with no
// `governor` row has no heartbeat, so its row goes too. Source of truth: the heartbeats and the row written here,
// `open_epoch` and `collect_fence` by SQL, docs/spec/flow.md#epoch-number, rule 3.
#[tokio::test]
async fn tick_frees_a_dead_collect() {
    const MINUTE: i64 = 60_000;
    let db = TempDb::with_views().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut writer = db.store().collect_writers(lock).await.unwrap().live;
    let open = "INSERT INTO open_epoch VALUES (21, 'live')";
    db.postgres().batch_execute(open).await.unwrap();
    let held = open_and_token(&db).await;
    assert_eq!(held.0, [(21, "live".to_owned())]);
    let mut m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let mut now = NOW;
    let mut tick = async |heartbeat_age: i64| {
        now += 10_000;
        row::upsert(db.postgres(), &collect(now, now - heartbeat_age))
            .await
            .unwrap();
        m.tick(at(now)).await;
        release_ends(&m).await;
        open_and_token(&db).await
    };
    assert_eq!(tick(11 * MINUTE).await, held);

    db.postgres()
        .batch_execute(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = {COLLECT}"
        ))
        .await
        .unwrap();
    while !collect_is_free(&db).await {}
    assert_eq!(tick(MINUTE).await, held);
    assert_eq!(tick(10 * MINUTE).await, held);
    let (none, token) = tick(11 * MINUTE).await;
    assert_eq!(none, []);
    assert_ne!(token, held.1);

    let mut epoch = testkit::epoch(21);
    testkit::seal(&mut epoch, NOW, NOW);
    // The first request can still go to the connection that ended.
    let ended = match writer.commit(&epoch).await {
        Err(bigbrotr_store::Error::Postgres { .. }) => writer.commit(&epoch).await,
        answer => answer,
    };
    let ended = ended.unwrap_err();
    assert_eq!(ended.problem().kind, "/docs/problems#collect-fenced");

    db.postgres()
        .batch_execute(&format!("DELETE FROM governor; {open}"))
        .await
        .unwrap();
    m.tick(at(now + 10_000)).await;
    release_ends(&m).await;
    let (none, last) = open_and_token(&db).await;
    assert_eq!(none, []);
    assert_ne!(last, token);
    unlock(m).await;
}

// status::keep_announcement. Property: the `queued` row `keep` of `job`, which the round of `keep` writes, is
// `maintain.keep` of `status` after the next tick, valid under the committed schema, and the text has its line: the
// month, the time left, or `now` once it has passed, and the value of the key; stranger text in the row prints inert.
// With no such row, with one that is done and with one of another shape it is `null` and there is no line. Source of
// truth: docs/spec/api.md#res-status (`maintain.keep` and "keep removes 2025-06 in 23 h (keep = 18 months)"),
// crates/core/schemas/status-1.json, the rows written here.
#[tokio::test]
async fn keep_announcement() {
    let db = TempDb::with_views().await;
    let m = maintain(&db, &db.postgres_url(), courier(None, None)).await;
    let schema = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../core/schemas/status-1.json"
    ))
    .unwrap();
    let schema: serde_json::Value = serde_json::from_str(&schema).unwrap();
    row::upsert(db.postgres(), &governor(NOW, Some(part(NOW))))
        .await
        .unwrap();
    let shown = async |state: &str, args: serde_json::Value| {
        db.postgres()
            .batch_execute("DELETE FROM job")
            .await
            .unwrap();
        db.postgres()
            .execute(
                "INSERT INTO job (name, args, state) VALUES ('keep', $1::text::jsonb, $2)",
                &[&args.to_string(), &state],
            )
            .await
            .unwrap();
        m.status(at(NOW), State::Idle).await.unwrap();
        let view = crate::status::view(
            &Engines::of_postgres(db.postgres_url()),
            &derived().limits(),
            crate::status::tests::no_file(),
            NOW,
        )
        .await;
        let doc = view.ok().unwrap().doc;
        let json = serde_json::to_value(&doc).unwrap();
        let mut errors = Vec::new();
        schema::validate(&schema, &schema, &json, "$", &mut errors);
        assert_eq!(errors, Vec::<String>::new());
        let text = render::status::status(&doc, &TTY);
        let line = text.lines().find(|l| l.contains("keep removes"));
        (
            json["roles"]["maintain"]["keep"].clone(),
            line.map(|l| l.trim_start().to_owned()),
        )
    };
    let args = |month: &str, at_ms: i64| {
        let keep = "18 months";
        serde_json::json!({ "month": month, "at_ms": at_ms, "keep": keep })
    };
    for (at_ms, line) in [
        (
            NOW + 23 * HOUR,
            "keep removes 2025-06 in 23 h (keep = 18 months)",
        ),
        (NOW, "keep removes 2025-06 now (keep = 18 months)"),
    ] {
        let row = args("2025-06", at_ms);
        assert_eq!(
            shown("queued", row.clone()).await,
            (row, Some(line.to_owned()))
        );
    }
    let (_, line) = shown("queued", args("\u{1b}[31m\n", NOW)).await;
    assert_eq!(
        line.unwrap(),
        "keep removes \\u{001b}[31m\\u{000a} now (keep = 18 months)"
    );
    for (state, row) in [
        ("done", args("2025-06", NOW)),
        ("queued", serde_json::json!({ "month": "2025-06" })),
        ("queued", serde_json::Value::Null),
    ] {
        assert_eq!(
            shown(state, row).await,
            (serde_json::Value::Null, None),
            "{state}"
        );
    }
}

// alerts::setup_gaps_do_not_set_verdict. Property: maintain on an installation with no backup target and no alert files
// leaves the four gaps for `status`, whose verdict is `ok` and whose `setup` line names them; `BackupLate` is not
// evaluated; and `doctor`, which reads the gaps from its own environment, prints the same line, with no warning and no
// problem for them. With every part set neither prints a line. Source of truth: docs/spec/deploy.md#setup-gaps ("a gap
// never sets the verdict") and docs/spec/cli.md#doctor (`setup`).
#[tokio::test]
async fn setup_gaps_do_not_set_verdict() {
    let db = TempDb::with_views().await;
    let url = db.postgres_url();
    row::upsert(db.postgres(), &collect(NOW, NOW))
        .await
        .unwrap();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    m.tick(at(NOW)).await;
    unlock(m).await;
    let v = crate::status::view(
        &Engines::of_postgres(&url),
        &derived().limits(),
        crate::status::tests::no_file(),
        NOW,
    )
    .await
    .ok()
    .unwrap();
    assert_eq!(v.doc.verdict.state, VerdictState::Ok);
    assert_eq!(v.doc.alerts, Some(Vec::new()));
    assert!(stored(&db).await.iter().all(|r| r.alert != "BackupLate"));
    // The gaps can take two lines of a terminal; the page that says how to close them comes last.
    let line = |text: String| {
        let (_, setup) = text.split_once("setup")?;
        let (gaps, page) = setup.split_once("how: ").unwrap();
        let page = page.split_whitespace().next().unwrap();
        let gaps = gaps.split_whitespace().collect::<Vec<_>>().join(" ");
        Some(format!("{gaps} how: {page}"))
    };
    let doctor = async |setup| {
        let facts = Facts {
            setup: Some(setup),
            ..Facts::default()
        };
        let doc = doctor::run(db.store(), false, &facts).await.unwrap();
        (doc.summary.warn, doc.summary.fail, doc)
    };
    let (gaps, _) = crate::config::setup_gaps(|_| None, false);
    let (warn, fail, with_gaps) = doctor(gaps).await;
    let (no_warn, no_fail, whole) = doctor(Vec::new()).await;
    assert_eq!((warn, fail), (no_warn, no_fail));
    for style in [&PIPE, &TTY] {
        let shown = line(render::doctor::doctor(&with_gaps, style)).unwrap();
        let status = line(render::status::status(&v.doc, style)).unwrap();
        assert_eq!(shown, status);
        for gap in ["backup none", "notify off", "heartbeat off", "ranking off"] {
            assert!(shown.contains(gap), "{shown}");
        }
        assert_eq!(line(render::doctor::doctor(&whole, style)), None);
    }
}
