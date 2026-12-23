#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs::Permissions;
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind, KindPolicy, Level, verify};
use bigbrotr_replay::fixtures::{keys, received, signed, synthetic_at};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::pg::rows::alert_state;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::role_status::{RoleStatus, State};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{Block, Checkpoint};

use super::*;
use crate::alerts::notify::tests::courier;
use crate::maintain::tick::Maintain;
use crate::maintain::tick::tests::{checked, maintain, stored_row, unlock};
use crate::status::tests::{NOW, at, governor, part};

const TICK_MS: i64 = 10_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// 2027-05-12, the UTC day of `NOW`.
const TODAY: i64 = NOW / DAY_MS;
/// The longest wait of a test for an engine: only a broken product reaches it.
const WAIT_MAX: Duration = Duration::from_secs(900);
/// The bytes per second that a slow `BACKUP` reads: the 2.5 MB of `slow_record` in more than 100 s.
const BANDWIDTH: u64 = 20_000;

/// The output of `wait`, or a panic that says `what` did not happen.
async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT_MAX, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in {WAIT_MAX:?}"))
}

/// maintain on `db` with every job, as the ClickHouse user of `admin`, which the test made, and with the backup target
/// of `facts`.
async fn working<'a>(db: &'a TempDb, facts: Facts) -> Maintain<'a> {
    let url = db.postgres_url();
    let mut m = maintain(db, &url, courier(None, None)).await;
    m.target = facts.backup_url.is_some();
    m.jobs = Jobs::new(&TABLE, db.store_as(&name(db)).await, url, checked(), facts);
    m
}

/// The facts of an installation with no backup target.
fn no_target() -> Facts {
    Facts {
        backup_url: None,
        ..Facts::default()
    }
}

/// The names of the jobs that run.
fn running(m: &Maintain<'_>) -> Vec<&'static str> {
    m.jobs.running.iter().map(|r| r.job.name).collect()
}

/// Waits for the end of each job that runs; the next tick takes the results.
async fn ended(m: &mut Maintain<'_>) {
    for r in &mut m.jobs.running {
        let ran = within(r.job.name, &mut r.task).await.unwrap();
        r.task = tokio::spawn(async move { ran });
        while !r.task.is_finished() {
            tokio::task::yield_now().await;
        }
    }
}

/// The tick at `now` with no job from before, and the job that it starts, to its end.
async fn step(m: &mut Maintain<'_>, now: i64) -> Option<&'static str> {
    ended(m).await;
    m.tick(at(now)).await;
    let started = running(m);
    assert!(started.len() < 2, "one tick started {started:?}");
    ended(m).await;
    started.first().copied()
}

/// Ticks from `now` until one starts nothing: the jobs in the order of their starts, and the time after that tick.
async fn until_idle(m: &mut Maintain<'_>, mut now: i64) -> (Vec<&'static str>, i64) {
    let mut names = Vec::new();
    loop {
        let started = step(m, now).await;
        now += TICK_MS;
        match started {
            Some(name) => names.push(name),
            None => return (names, now),
        }
    }
}

/// Writes the row of a collect that ticked `age_ms` ago and gives bulk work `bulk`; `part_ms` is the time of its part
/// for the alert rules, on the clock of the test.
async fn collect(db: &TempDb, age_ms: i64, bulk: Bulk, part_ms: i64) {
    let mut g = governor(unix_ms(SystemTime::now()) - age_ms, Some(part(part_ms)));
    g.bulk = bulk;
    row::upsert(db.postgres(), &g).await.unwrap();
}

/// `work` with the go-ahead of a collect that ticks: a row written once is none 30 s later.
async fn with_go_ahead<T>(db: &TempDb, work: impl Future<Output = T>) -> T {
    collect(db, 0, Bulk::MayStart, NOW).await;
    let ticks = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            collect(db, 0, Bulk::MayStart, NOW).await;
        }
    };
    tokio::select! {
        out = work => out,
        () = ticks => unreachable!("collect ticks on"),
    }
}

/// Writes `blocks` through the import writer, a door to `events` that needs no relay, on the insert day `TODAY`: each
/// block is one part.
async fn import(db: &TempDb, blocks: impl IntoIterator<Item = Block>) {
    let first = Checkpoint::new();
    let writer = db.store().import(NonZeroU16::MIN, &first).await.unwrap();
    let writer = writer.with_clock(Arc::new(Manual::new(NOW)));
    for block in blocks {
        writer.block(block, |_| Checkpoint::new()).await.unwrap();
    }
    writer.finish().await.unwrap();
}

/// A block of `events`, each admitted at level `full`.
fn block(events: &[Event]) -> Block {
    let mut block = Block::default();
    for e in events {
        let copy = received(e.to_json()).unwrap();
        let policy = KindPolicy::all(Level::Full);
        block.push_body(&verify::admit(&copy, &policy, 512 << 10, |_| None).unwrap());
    }
    block
}

/// `n` events in the partition of the month that begins at `month`.
async fn events(db: &TempDb, month: u64, n: usize) {
    Box::pin(import(db, [block(&synthetic_at(n, month))])).await;
}

/// The record of a slow backup: 2.5 MB in 50 parts, so in files that each take 2.5 s. The engine ends a `BACKUP` that
/// it cancels between two files.
async fn slow_record(db: &TempDb) {
    let stop = format!("SYSTEM STOP MERGES {}.events", db.name());
    db.clickhouse().query_raw(&stop).execute().await.unwrap();
    let mut x = 1_u64;
    // 6 random bits in each byte: a codec makes the 70 kB no smaller than 52 kB.
    let mut noise = || {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        char::from(b'0' + u8::try_from(x >> 58).unwrap())
    };
    let large: Vec<Block> = (0..50)
        .map(|i| {
            let content = (0..70_000).map(|_| noise()).collect();
            block(&[signed(
                &keys()[0],
                JANUARY + i,
                Kind(1),
                Vec::new(),
                content,
            )])
        })
        .collect();
    Box::pin(import(db, large)).await;
}

/// 2025-01-01 and 2025-02-01, 00:00 UTC.
const JANUARY: u64 = 1_735_689_600;
const FEBRUARY: u64 = 1_738_368_000;

/// The known repeats that make January of `events` due for compaction (docs/spec/data.md#compaction, rule 2).
/// The engine removes the parts that a rewrite replaced after 1 s, in place of 480 s: a compaction waits for that.
async fn repeats(db: &TempDb) {
    let soon = "ALTER TABLE events MODIFY SETTING old_parts_lifetime = 1, cleanup_delay_period = 1, \
                max_cleanup_delay_period = 1, cleanup_delay_period_random_add = 0";
    db.clickhouse().query_raw(soon).execute().await.unwrap();
    let sql = "INSERT INTO repeats (tbl, part, rows) VALUES ('events', 202501, 1000)";
    db.postgres().batch_execute(sql).await.unwrap();
}

fn compose(args: &[&str]) -> Output {
    Command::new("docker")
        .args(["compose", "-f"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml"))
        .args(args)
        .output()
        .unwrap()
}

/// The backup target of `db`: a folder of its own in the bucket of the service s3 of compose.yaml, with the key and
/// the bucket of `crates/store/tests/ops/backup.rs`, since ClickHouse keeps them in one collection of the server.
struct S3 {
    facts: Facts,
    target: Target,
}

async fn s3(db: &TempDb) -> S3 {
    const KEYS: &str = "bigbrotr-test bigbrotr-test-secret";
    let up = compose(&["up", "-d", "--wait", "--no-recreate", "s3"]);
    assert!(up.status.success(), "{up:?}");
    // Exit 1 when an earlier test made it.
    let bucket = "echo 's3.bucket.create -name bigbrotr-test' | weed shell";
    compose(&["exec", "-T", "s3", "sh", "-c", bucket]);
    let url = format!(
        "s3://bigbrotr-test/{}?endpoint=http://127.0.0.1:18333",
        db.name()
    );
    let target = Target::parse(&url, || Ok(KEYS.to_owned())).unwrap();
    // The server answers its health URL before it takes a write; a PUT waits for that.
    let mut ready = false;
    for _ in 0..4 {
        ready = ready || target.put("backups/ready", b"ready".to_vec()).await.is_ok();
    }
    assert!(ready, "the test S3 takes no object write");
    target.delete("backups/ready").await.unwrap();
    let credentials = std::env::temp_dir().join(format!("{}-backup_credentials", db.name()));
    std::fs::write(&credentials, KEYS).unwrap();
    std::fs::set_permissions(&credentials, Permissions::from_mode(0o600)).unwrap();
    S3 {
        facts: Facts {
            backup_url: Some(url),
            credentials,
            ..Facts::default()
        },
        target,
    }
}

impl S3 {
    /// Removes what the test wrote to the target.
    async fn clean(self) {
        for folder in ["backups", "pieces"] {
            self.target.remove(folder).await.unwrap();
        }
        std::fs::remove_file(&self.facts.credentials).unwrap();
    }
}

/// The ClickHouse user of maintain in the test of `db`. The end of `db` drops it: its name starts with that of the
/// database.
fn name(db: &TempDb) -> String {
    format!("{}_admin", db.name())
}

/// Makes the user `name(db)`, with the grants of the admin of the test engine, which has no user `admin`. Each `BACKUP`
/// of it reads at most `bandwidth` bytes per second; 0 is no limit. And `canon_loader`, the user that the dictionary
/// `canon` logs in as (docs/spec/security.md#secrets), which an installation has from its `users.d`.
async fn admin(db: &TempDb, bandwidth: u64) {
    let (name, password) = (name(db), db.clickhouse_password());
    for sql in [
        format!(
            "CREATE USER {name} IDENTIFIED WITH sha256_password BY '{password}' \
             SETTINGS max_backup_bandwidth = {bandwidth}"
        ),
        format!("GRANT CURRENT GRANTS ON *.* TO {name}"),
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

/// The ids of the bulk statements of `db` that the engine runs now.
async fn statements(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query("SELECT query_id FROM system.processes WHERE startsWith(query_id, ?) ORDER BY 1")
        .bind(format!("bulk:{}:", db.name()))
        .fetch_all()
        .await
        .unwrap()
}

/// Ticks from `now`, a minute apart, until the backup runs, each job before it to its end: the time of the last tick,
/// and the id of its `BACKUP`, once the engine runs it.
async fn backing_up(db: &TempDb, m: &mut Maintain<'_>, mut now: i64) -> (i64, String) {
    while !running(m).contains(&"backup") {
        ended(m).await;
        now += MINUTE_MS;
        m.tick(at(now)).await;
    }
    let id = within("the BACKUP of the backup job", async {
        loop {
            assert!(!m.jobs.running[0].task.is_finished(), "the backup ended");
            if let Some(id) = statements(db).await.pop() {
                return id;
            }
        }
    });
    (now, id.await)
}

/// The status row of maintain.
async fn status(db: &TempDb) -> RoleStatus {
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut roles = reader.snapshot(0).await.unwrap().roles;
    assert_eq!(roles.len(), 1);
    roles.remove(0)
}

/// The jobs in `next` of the status row, with their times.
async fn next(db: &TempDb) -> Vec<(String, i64)> {
    let fields = status(db).await.fields;
    let next: Vec<NextJob> = serde_json::from_value(fields["next"].clone()).unwrap();
    next.into_iter().map(|n| (n.job, n.at_ms)).collect()
}

/// The transactions that wrote the rows of `part_snapshot`.
async fn snapshots(db: &TempDb) -> Vec<String> {
    let sql = "SELECT DISTINCT xmin::text FROM part_snapshot";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

/// The statements of maintain in `db` that `of`, an SQL condition, takes, from the log of the engine, oldest first: the
/// kind, and the start and the end in µs. A last statement of its user shows that the log holds each one before it.
async fn logged(db: &TempDb, of: &str) -> Vec<(String, i64, i64)> {
    let mark = MARKS.fetch_add(1, Ordering::Relaxed);
    let last = format!("SELECT 'mark {mark} of the test'");
    let user = name(db);
    let ch = db.clickhouse_as(&user);
    ch.query_raw(&last).execute().await.unwrap();
    let sql = format!(
        "SELECT query_kind, toInt64(toUnixTimestamp64Micro(query_start_time_microseconds)), \
                toInt64(toUnixTimestamp64Micro(event_time_microseconds)) FROM system.query_log \
         WHERE current_database = ? AND user = '{user}' AND event_date >= yesterday() AND type != 'QueryStart' \
           AND ({of} OR query = $${last}$$) ORDER BY 2"
    );
    within("the log of the statements of maintain", async {
        loop {
            let mut rows: Vec<(String, i64, i64)> = db.query_log(&sql, 1).await;
            let (own, found) = rows.drain(..).partition::<Vec<_>, _>(|r| r.0 == "Select");
            if !own.is_empty() {
                return found;
            }
        }
    })
    .await
}

/// The heavy statements: a rewrite, a backup, the restore of a verify step, a rebuild of a locator.
const HEAVY: &str = "query_kind IN ('Optimize', 'Backup', 'Restore') \
                     OR match(query, '^INSERT INTO (id_index|tags|by_time|by_author) ')";
/// How often `logged` ran in this process, so each of its marks is another statement.
static MARKS: AtomicU64 = AtomicU64::new(0);

// maintain::no_heavy_step_without_go_ahead. Property: with a backup, its verify, a compaction and a scrub due, no heavy
// statement of maintain reaches the engine while a collect runs and its `governor` row is missing, is 31 s old, or
// gives `pause` or `stop`; the relay map and the part snapshot, which need no go-ahead, are written. With a fresh
// go-ahead each due job runs once, one after the other, and no two heavy statements overlap. The daily backup has no
// tag, so it does not take the place of a tagged one in the kept set (docs/spec/deploy.md#backup). Source of truth:
// docs/spec/flow.md#give-up-order (step 3) and #governor (a row older than 30 s), `system.query_log` of the engine.
#[tokio::test]
async fn no_heavy_step_without_go_ahead() {
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    events(&db, JANUARY, 200).await;
    repeats(&db).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, s3.facts.clone()).await;
    let mut now = NOW;
    for row in [
        None,
        Some((31_000, Bulk::MayStart)),
        Some((0, Bulk::Pause)),
        Some((0, Bulk::Stop)),
    ] {
        if let Some((age_ms, bulk)) = row {
            collect(&db, age_ms, bulk, now).await;
        }
        let (started, _) = until_idle(&mut m, now).await;
        let free: &[&str] = match row {
            None => &["relay_map", "compaction"],
            Some(_) => &["compaction"],
        };
        assert_eq!(started, free, "{row:?}");
        assert_eq!(snapshots(&db).await.len(), 1, "{row:?}");
        // A compaction that the governor stopped is due again an hour after its end.
        now += HOUR_MS + MINUTE_MS;
    }
    assert_eq!(logged(&db, HEAVY).await, []);

    let (started, _) = with_go_ahead(&db, until_idle(&mut m, now)).await;
    assert_eq!(
        started,
        [
            "day_checks",
            "backup",
            "backup_verify",
            "compaction",
            "scrub"
        ]
    );
    let heavy = logged(&db, HEAVY).await;
    for kind in ["Optimize", "Backup", "Restore"] {
        assert!(heavy.iter().any(|h| h.0 == kind), "no {kind}: {heavy:?}");
    }
    for pair in heavy.windows(2) {
        assert!(pair[0].2 <= pair[1].1, "two at once: {pair:?}");
    }
    let ids = s3.target.children("backups").await.unwrap();
    assert_eq!(ids.len(), 1, "{ids:?}");
    let manifest = format!("backups/{}/BACKUP.json", ids[0]);
    let manifest = s3.target.get(&manifest).await.unwrap().unwrap();
    let manifest: Value = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(manifest["tag"], Value::Null);
    s3.clean().await;
}

// maintain::tick_never_waits_for_a_job. Property: during a backup that takes more than 100 s, each of ten ticks, 10 s
// apart on the clock of the test, writes the status row (`running`, with no backup in `next`) and `alert_state` (the
// age of the row of a collect that went away). A go-ahead that ends does not stop the job, and no other heavy job
// starts beside it. A clean stop writes `stopped`, and no statement of the job runs after it; the next maintain starts
// the backup again. Source of truth: docs/spec/code.md#maintain-jobs, the bandwidth of the user made here,
// `system.processes`, the rows read here.
#[tokio::test]
async fn tick_never_waits_for_a_job() {
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, BANDWIDTH).await;
    slow_record(&db).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, s3.facts.clone()).await;
    let (start, backup) = with_go_ahead(&db, backing_up(&db, &mut m, NOW)).await;

    let mut alert = stored_row(&db, "RoleDown").await;
    for i in 1..=10 {
        let now = start + i * TICK_MS;
        let bulk = if i < 6 { Bulk::MayStart } else { Bulk::Pause };
        collect(&db, 0, bulk, NOW).await;
        m.tick(at(now)).await;
        let row = status(&db).await;
        assert_eq!((row.at, row.state), (at(now), State::Running));
        assert!(next(&db).await.iter().all(|(job, _)| job != "backup"));
        let before = std::mem::replace(&mut alert, stored_row(&db, "RoleDown").await);
        assert_eq!(alert.state, alert_state::State::Firing);
        assert_ne!(alert, before, "alert_state did not change at {now}");
        assert_eq!(running(&m), ["backup"]);
    }
    assert_eq!(statements(&db).await, [backup.as_str()]);

    let stop = start + 11 * TICK_MS;
    m.stop(at(stop)).await;
    assert_eq!(statements(&db).await, Vec::<String>::new());
    assert_eq!(status(&db).await.state, State::Stopped);
    unlock(m).await;

    let mut m = working(&db, s3.facts.clone()).await;
    let (_, again) = with_go_ahead(&db, backing_up(&db, &mut m, stop)).await;
    assert_ne!(again, backup);
    m.stop(at(stop + HOUR_MS)).await;
    s3.clean().await;
}

// maintain::announce_cancels_bulk. Property: at the first tick after a `migrate` announced itself during a backup, the
// statement of the backup ends in the engine and the schema lock is free for the `migrate`; no job starts while the row
// is there, also with a go-ahead; after the row goes, maintain takes the lock and the backup runs again. Source of
// truth: docs/spec/deploy.md#upgrade (step 2), `system.processes`, a take of the schema lock as a `migrate` takes it.
#[tokio::test]
async fn announce_cancels_bulk() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let s3 = s3(&db).await;
    admin(&db, BANDWIDTH).await;
    slow_record(&db).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, s3.facts.clone()).await;
    let (now, backup) = with_go_ahead(&db, backing_up(&db, &mut m, NOW)).await;

    // The lock of `migrate` ("bbmigrat") held by a session that began before the row.
    pg.batch_execute(
        "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
         INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())",
    )
    .await
    .unwrap();
    m.tick(at(now + TICK_MS)).await;
    assert_eq!(statements(&db).await, Vec::<String>::new());
    assert!(m.lock.is_none());
    // The schema lock ("bbschema"), which a `migrate` takes alone.
    let took = "SELECT pg_try_advisory_lock(x'6262736368656d61'::bigint)";
    let free: bool = pg.query_one(took, &[]).await.unwrap().get(0);
    assert!(free, "maintain holds the schema lock");
    with_go_ahead(&db, async {
        for i in 2..5 {
            assert_eq!(step(&mut m, now + i * TICK_MS).await, None);
        }
    })
    .await;

    pg.batch_execute("DELETE FROM migration_announce; SELECT pg_advisory_unlock_all()")
        .await
        .unwrap();
    let later = now + HOUR_MS;
    let (_, again) = with_go_ahead(&db, backing_up(&db, &mut m, later)).await;
    assert!(m.lock.is_some());
    assert_ne!(again, backup);
    m.stop(at(later + HOUR_MS)).await;
    s3.clean().await;
}

// Property: a schema lock whose session ended while no job runs costs no more than its tick: the next one has the lock
// again and evaluates the rules, also when ClickHouse takes no cancel (the user of this store may send none that finds
// a statement). Source of truth: docs/spec/code.md#roles (with ClickHouse down the alerts that read PostgreSQL rows still
// fire), the rows read here.
#[tokio::test]
async fn a_lost_lock_holds_back_no_alert() {
    let db = TempDb::new().await;
    let url = db.postgres_url();
    let mut m = maintain(&db, &url, courier(None, None)).await;
    let store = db.store_as("census").await;
    assert!(bulk::cancel(&store).await.is_err());
    m.jobs = Jobs::new(&[], store, url, checked(), no_target());
    collect(&db, 0, Bulk::MayStart, NOW).await;
    m.tick(at(NOW)).await;
    let row = stored_row(&db, "RoleDown").await;
    assert_eq!(row.state, alert_state::State::Resolved);
    let end = "SELECT pg_terminate_backend(l.pid, 60000) FROM pg_locks l WHERE l.locktype = 'advisory' \
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND ((l.classid::bigint << 32) | l.objid::bigint) = x'6262736368656d61'::bigint";
    let ended: bool = db.postgres().query_one(end, &[]).await.unwrap().get(0);
    assert!(ended);
    let later = NOW + 60_000;
    m.tick(at(later)).await;
    assert!(m.lock.is_none());
    m.tick(at(later + TICK_MS)).await;
    assert!(m.lock.is_some());
    // The 30 s after a take of the lock are over.
    m.tick(at(later + 5 * TICK_MS)).await;
    let row = stored_row(&db, "RoleDown").await;
    assert_eq!(row.state, alert_state::State::Firing);
}

// maintain::daily_jobs. Property: a maintain that starts at 08:54 UTC runs each daily job at once: the relay map with
// one alias is loaded and the part snapshot written. Over the 24 h after it, each daily job runs once, at 03:00 UTC:
// the part snapshot is replaced in one transaction, and the relay map, which has no change, is not loaded again. The
// checks of the insert day that ended run first at 00:15 UTC, once. Source of truth: docs/spec/code.md#maintain-jobs
// and docs/spec/statistics.md#day-job (the times), the `xmin` of the rows of `part_snapshot`, `invariant_day`, the
// `SYSTEM RELOAD DICTIONARY` statements of `system.query_log`.
#[tokio::test]
async fn daily_jobs() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let mut relays = Vec::new();
    for name in ["a", "b"] {
        let url = canonical(&format!("wss://{name}.example.com")).unwrap();
        relays.push(i32::try_from(db.store().relay_id(&url, "operator").await.unwrap().0).unwrap());
    }
    let sql =
        "UPDATE relay SET state = 'alias', alias_of = $2, alias_method = 'import' WHERE id = $1";
    db.postgres()
        .execute(sql, &[&relays[0], &relays[1]])
        .await
        .unwrap();
    db.postgres()
        .batch_execute("UPDATE collect_stop SET clean = true")
        .await
        .unwrap();
    events(&db, JANUARY, 10).await;
    let checked_days = async || -> Vec<i32> {
        let sql = "SELECT DISTINCT ins FROM invariant_day";
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    const RELOAD: &str = "startsWith(query, 'SYSTEM RELOAD DICTIONARY')";

    let mut m = working(&db, no_target()).await;
    let (started, _) = until_idle(&mut m, NOW).await;
    assert_eq!(started, ["relay_map", "day_checks", "compaction", "scrub"]);
    assert_eq!(logged(&db, RELOAD).await.len(), 1);
    let first = snapshots(&db).await;
    assert_eq!(first.len(), 1);
    assert_eq!(checked_days().await, Vec::<i32>::new());

    events(&db, FEBRUARY, 10).await;
    let midnight = (TODAY + 1) * DAY_MS;
    let mut daily = Vec::new();
    let mut checks = Vec::new();
    let minutes = [
        -900, -600, -300, -1, 0, 14, 15, 16, 19, 20, 60, 120, 179, 180, 181, 300, 530,
    ];
    for minute in minutes {
        for name in until_idle(&mut m, midnight + minute * MINUTE_MS).await.0 {
            match name {
                "day_checks" => checks.push(minute),
                _ => daily.push((minute, name)),
            }
        }
        let written = snapshots(&db).await;
        assert_eq!(written.len(), 1, "a snapshot of two transactions");
        assert_eq!(written == first, minute < 180, "minute {minute}");
        let closed: &[i64] = if minute < 15 { &[] } else { &[TODAY] };
        assert_eq!(
            checked_days()
                .await
                .iter()
                .map(|d| i64::from(*d))
                .collect::<Vec<_>>(),
            closed
        );
    }
    assert_eq!(
        daily,
        [(180, "relay_map"), (180, "compaction"), (180, "scrub")]
    );
    assert_eq!(
        checks,
        [-900, -600, -300, -1, 15, 20, 60, 120, 179, 300, 530]
    );
    assert_eq!(logged(&db, RELOAD).await.len(), 1);
}

// Property: a backup that fails each time (its credentials file is not there) stops neither the tick nor the other
// jobs: they run after it, the alert rules are evaluated, and the backup is tried again an hour after each failure,
// not before. Source of truth: docs/spec/code.md#maintain-jobs, the status row and `alert_state` read here.
#[tokio::test]
async fn a_failing_job_stops_no_other() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let facts = Facts {
        backup_url: Some("s3://none/none?endpoint=http://127.0.0.1:9".to_owned()),
        credentials: "/nonexistent/backup_credentials".into(),
        ..Facts::default()
    };
    let mut m = working(&db, facts).await;
    let (started, after) = until_idle(&mut m, NOW).await;
    let all = ["relay_map", "day_checks", "backup", "compaction", "scrub"];
    assert_eq!(started, all);
    // The tick that took the result of the backup, the third one started, is 30 s after the first.
    let failed = NOW + 3 * TICK_MS;
    let due = |rows: Vec<(String, i64)>| rows.into_iter().find(|(j, _)| j == "backup").unwrap().1;
    assert_eq!(due(next(&db).await), failed + HOUR_MS);
    let row = stored_row(&db, "BackupLate").await;
    assert_eq!(row.state, alert_state::State::Resolved);
    assert!(after < failed + HOUR_MS);
    let again = failed + HOUR_MS;
    assert_eq!(step(&mut m, again - TICK_MS).await, Some("day_checks"));
    assert_eq!(step(&mut m, again).await, Some("backup"));
}

// Property: a wrong row in the daily scrub raises `ScrubFailed` at the tick after it, and a maintain that starts again
// on that day repeats no daily job and keeps the alert. Source of truth: docs/spec/flow.md#alerts (`ScrubFailed`),
// docs/spec/code.md#maintain-jobs, the three rows with no signature written here.
#[tokio::test]
async fn a_wrong_row_raises_scrub_failed() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    // A source can state a `lean` event: with no content its id cannot be checked. These three have no signature.
    let mut unsigned = Block::default();
    for mut e in synthetic_at(3, JANUARY) {
        e.sig = [0; 64];
        unsigned.push_stated(&e, Poorer::Lean, 0);
    }
    Box::pin(import(&db, [unsigned])).await;
    let mut m = working(&db, no_target()).await;
    let (_, after) = until_idle(&mut m, NOW).await;
    let fires = async || {
        let row = stored_row(&db, "ScrubFailed").await;
        assert_eq!(row.state, alert_state::State::Firing);
        let value = "3 events of the scrub sample do not verify";
        assert_eq!(row.value.as_deref(), Some(value));
    };
    fires().await;
    m.stop(at(after)).await;
    unlock(m).await;

    let written = snapshots(&db).await;
    let mut m = working(&db, no_target()).await;
    let (started, _) = until_idle(&mut m, after + 5 * MINUTE_MS).await;
    assert_eq!(started, ["day_checks"]);
    assert_eq!(snapshots(&db).await, written);
    fires().await;
}

// Property: of two maintains on one database, the second starts no heavy job while one of the first runs, and does not
// repeat what the first did on that day. Source of truth: docs/spec/code.md#maintain-jobs (one heavy job at a time),
// the `xmin` of the rows of `part_snapshot`.
#[tokio::test]
async fn two_maintains_run_one_heavy_job() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    events(&db, JANUARY, 3).await;
    let mut first = working(&db, no_target()).await;
    let mut second = working(&db, no_target()).await;
    // The first maintain in the middle of a heavy job.
    let job = first.jobs.with.session().await.unwrap();
    assert!(job.try_lock("maintain:heavy").await.unwrap());
    let (started, after) = until_idle(&mut second, NOW).await;
    assert_eq!(started, ["relay_map", "day_checks", "compaction", "scrub"]);
    assert_eq!(snapshots(&db).await, Vec::<String>::new());
    job.unlock("maintain:heavy").await.unwrap();

    let (started, after) = until_idle(&mut first, after).await;
    assert_eq!(started, ["day_checks", "compaction", "scrub"]);
    let written = snapshots(&db).await;
    assert_eq!(written.len(), 1);
    until_idle(&mut second, after + 5 * MINUTE_MS).await;
    assert_eq!(snapshots(&db).await, written);
    let tomorrow = (TODAY + 1) * DAY_MS + 3 * HOUR_MS;
    assert!(
        next(&db)
            .await
            .contains(&("compaction".to_owned(), tomorrow))
    );
}

// Property: the time from which a job is due, on both sides of each edge. Source of truth: the table of
// docs/spec/code.md#maintain-jobs: 03:00 UTC for a daily job; from 00:15 UTC, then every 5 min, for the checks of the
// closed days; a job that never ran or missed its day is due at once; a run that is not done, at the time that it gave;
// a run more than an hour later than the clock, made while the clock was ahead, counts as none.
#[test]
fn due_times() {
    let midnight = TODAY * DAY_MS;
    let minute = |m: i64| midnight + m * MINUTE_MS;
    let ran = |at_ms: i64| {
        Some(Last {
            started_ms: at_ms,
            again_at_ms: None,
            bad: None,
        })
    };
    for (every, last, now, expected) in [
        (Every::Day, None, minute(179), minute(180 - 1440)),
        (Every::Day, None, minute(180), minute(180)),
        (
            Every::Day,
            ran(minute(180)),
            minute(180),
            minute(180 + 1440),
        ),
        (Every::Day, ran(minute(180) - 1), minute(179), minute(180)),
        (Every::Day, ran(minute(180) - 1), minute(180), minute(180)),
        (
            Every::Day,
            ran(minute(-3000)),
            minute(100),
            minute(180 - 1440),
        ),
        (Every::Checks, None, minute(14), minute(15)),
        (Every::Checks, None, minute(15), minute(15)),
        (Every::Checks, ran(minute(15)), minute(16), minute(20)),
        (Every::Checks, ran(minute(-2)), minute(4), minute(15)),
        (Every::Checks, ran(minute(1438)), minute(1439), minute(1443)),
        (
            Every::Day,
            ran(minute(365 * 1440)),
            minute(200),
            minute(180),
        ),
        (
            Every::Checks,
            ran(minute(365 * 1440)),
            minute(200),
            minute(15),
        ),
        // Both sides of the hour: a step of the clock, and a clock that was ahead.
        (
            Every::Day,
            ran(minute(260)),
            minute(200),
            minute(180 + 1440),
        ),
        (Every::Day, ran(minute(260) + 1), minute(200), minute(180)),
    ] {
        assert_eq!(due(every, last, now), expected, "{every:?} {last:?} {now}");
    }
    for every in [Every::Day, Every::Checks] {
        let last = Some(Last {
            started_ms: minute(1),
            again_at_ms: Some(minute(7)),
            bad: None,
        });
        assert_eq!(due(every, last, minute(500)), minute(7));
        // A run that began at the right time and failed while the clock was ahead.
        let last = last.map(|l| Last {
            again_at_ms: Some(minute(365 * 1440)),
            ..l
        });
        assert!(due(every, last, minute(500)) <= minute(500));
    }
}
