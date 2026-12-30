#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs::Permissions;
use std::num::{NonZeroU16, NonZeroUsize};
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use bigbrotr_core::doc::{FailedTable, HeavyState};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::rank::Stop;
use bigbrotr_core::sign::{Nip85Secret, SecretKey};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, KindRuns, Level, Method, PubKey, RelayId, verify,
};
use bigbrotr_jobs::nip85::Publishing;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_replay::fixtures::{keys, received, signed, synthetic_at};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::lookup::{self, LookupError};
use bigbrotr_store::migrations::{self, CLICKHOUSE, Files, Migration, Options};
use bigbrotr_store::ops::backup::read_by_backup;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::prune::{self, Action, Poorer, PruneDoc};
use bigbrotr_store::ops::restore;
use bigbrotr_store::pg::rows::alert_state;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::role_status::{self, Role, RoleStatus, State};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{Block, Checkpoint, ImportSighting};
use prometheus_client::registry::Registry;

use super::*;
use crate::alerts::notify::tests::courier;
use crate::config::ARRIVALS;
use crate::logs;
use crate::maintain::tick::Maintain;
use crate::maintain::tick::tests::held::behind;
use crate::maintain::tick::tests::{
    BACKUP_DAYS, break_a_part, checked, log_lines, maintain, stored_row, unlock,
};
use crate::status::tests::{NOW, at, derived_of, governor, part};

const TICK_MS: i64 = 10_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// The default quiet hour, 03:00 UTC.
const QUIET_MS: i64 = 3 * HOUR_MS;
/// 2027-05-12, the UTC day of `NOW`.
const TODAY: i64 = NOW / DAY_MS;
/// The hour of the daily backup of that day.
const HOUR: i64 = TODAY * DAY_MS + QUIET_MS;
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
    keeping(db, facts, Keep::default()).await
}

/// `working` with the value `keep` of its key.
async fn keeping<'a>(db: &'a TempDb, facts: Facts, keep: Keep) -> Maintain<'a> {
    let url = db.postgres_url();
    let mut m = maintain(db, &url, courier(None, None)).await;
    m.target = facts.backup_url.is_some().then_some("file");
    m.jobs = Jobs::new(
        &TABLE,
        db.store_as(&name(db)).await,
        url,
        checked(),
        facts,
        Settings {
            keep,
            arrivals: ARRIVALS,
            ..Settings::default()
        },
    );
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

/// Writes the row of a collect that ticks now, on a calm engine, with a live that is `late` or in time.
async fn live_is_late(db: &TempDb, late: bool) {
    let mut g = governor(unix_ms(SystemTime::now()), Some(part(NOW)));
    if late {
        g.bulk = Bulk::Pause;
        g.stages["store"]["gives_way"] = Bulk::MayStart.as_str().into();
    }
    row::upsert(db.postgres(), &g).await.unwrap();
}

/// `work` with the go-ahead of a collect that ticks: a row written once is none 30 s later.
async fn with_go_ahead<T>(db: &TempDb, work: impl Future<Output = T>) -> T {
    beside_live(db, false, work).await
}

/// `work` beside a collect that ticks, with a live that is `late` or in time.
async fn beside_live<T>(db: &TempDb, late: bool, work: impl Future<Output = T>) -> T {
    live_is_late(db, late).await;
    let ticks = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            live_is_late(db, late).await;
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
    import_at(db, NOW, blocks).await;
}

/// `import` on the insert day of `at_ms`.
async fn import_at(db: &TempDb, at_ms: i64, blocks: impl IntoIterator<Item = Block>) {
    let first = Checkpoint::new();
    let writer = db.store().import(NonZeroU16::MIN, &first).await.unwrap();
    let writer = writer.with_clock(Arc::new(Manual::new(at_ms)));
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
/// The engine removes the parts that a rewrite replaced after 1 s, in place of 480 s: a compaction waits for that. The
/// cleanup takes its period at the start of the table, so the table is loaded again.
async fn repeats(db: &TempDb) {
    for sql in [
        "ALTER TABLE events MODIFY SETTING old_parts_lifetime = 1, cleanup_delay_period = 1, \
         max_cleanup_delay_period = 1, cleanup_delay_period_random_add = 0",
        "DETACH TABLE events SYNC",
        "ATTACH TABLE events",
    ] {
        db.clickhouse().query_raw(sql).execute().await.unwrap();
    }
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
    let copies = std::env::temp_dir().join(format!("{}-install", db.name()));
    std::fs::create_dir(&copies).unwrap();
    for name in bigbrotr_store::ops::backup::COPIED {
        std::fs::write(copies.join(name), "").unwrap();
    }
    let credentials = copies.join("backup_credentials");
    std::fs::write(&credentials, KEYS).unwrap();
    std::fs::set_permissions(&credentials, Permissions::from_mode(0o600)).unwrap();
    S3 {
        facts: Facts {
            backup_url: Some(url),
            credentials,
            copies,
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
        std::fs::remove_dir_all(&self.facts.copies).unwrap();
    }
}

/// The ClickHouse user of maintain in the test of `db`, whose end drops it.
fn name(db: &TempDb) -> String {
    db.own("admin")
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

/// Writes a job row `rebuild:<tbl>` that waits, as a prune does.
async fn queue(db: &TempDb, tbl: Locator) {
    let sql = "INSERT INTO job (name, state) VALUES ($1, 'queued')";
    let name = format!("rebuild:{}", tbl.as_str());
    db.postgres().execute(sql, &[&name]).await.unwrap();
}

/// The states of the job rows `rebuild:<tbl>`, by id.
async fn rebuilds(db: &TempDb, tbl: Locator) -> Vec<String> {
    let sql = "SELECT state FROM job WHERE name = $1 ORDER BY id";
    let name = format!("rebuild:{}", tbl.as_str());
    let rows = db.postgres().query(sql, &[&name]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

/// Empties `id_index`, as the loss of its parts does.
async fn lose_id_index(db: &TempDb) {
    let sql = "TRUNCATE TABLE id_index";
    db.clickhouse().query(sql).execute().await.unwrap();
    assert!(unfound(db).await > 0);
}

/// The events with no row in `id_index`.
async fn unfound(db: &TempDb) -> u64 {
    let sql = "SELECT count() FROM events WHERE left(id, 8) NOT IN (SELECT id8 FROM id_index)";
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// Marks the insert day `TODAY` of `tbl`, as the chain does when it skips an insert.
async fn mark(db: &TempDb, tbl: Locator) {
    let ins = i32::try_from(TODAY).unwrap();
    marked_day::mark(db.postgres(), tbl, ins, at(NOW))
        .await
        .unwrap();
}

/// The locators with a marked day.
async fn marked(db: &TempDb) -> Vec<Locator> {
    let marks = marked_day::list(db.postgres()).await.unwrap();
    marks.into_iter().map(|m| m.tbl).collect()
}

/// The answer to an id on `db`: `found`, `incomplete` or `not found`.
async fn answer(db: &TempDb, id: EventId) -> &'static str {
    match lookup::event(db.store(), &Input::Event(id), None, NOW).await {
        Ok(_) => "found",
        Err(LookupError::IndexIncomplete(_)) => "incomplete",
        Err(LookupError::NotFound) => "not found",
        Err(e) => panic!("{e}"),
    }
}

/// The status row of maintain.
async fn status(db: &TempDb) -> RoleStatus {
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut roles = reader.snapshot(0).await.unwrap().roles;
    roles.retain(|r| r.role == Role::Maintain);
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
/// kind, and the start and the end in µs.
async fn logged(db: &TempDb, of: &str) -> Vec<(String, i64, i64)> {
    logged_as(db, "query_kind", of).await
}

/// `logged` with `what`, a column of the log, in place of the kind. A last statement of the user of maintain shows that
/// the log holds each one before it.
async fn logged_as(db: &TempDb, what: &str, of: &str) -> Vec<(String, i64, i64)> {
    let mark = MARKS.fetch_add(1, Ordering::Relaxed);
    let last = format!("SELECT 'mark {mark} of the test'");
    let user = name(db);
    let ch = db.clickhouse_as(&user);
    ch.query_raw(&last).execute().await.unwrap();
    let sql = format!(
        "SELECT if(query = $${last}$$, 'mark', {what}), \
                toInt64(toUnixTimestamp64Micro(query_start_time_microseconds)), \
                toInt64(toUnixTimestamp64Micro(event_time_microseconds)) FROM system.query_log \
         WHERE current_database = ? AND user = '{user}' AND event_date >= yesterday() AND type != 'QueryStart' \
           AND ({of} OR query = $${last}$$) ORDER BY 2"
    );
    within("the log of the statements of maintain", async {
        loop {
            let mut rows: Vec<(String, i64, i64)> = db.query_log(&sql, 1).await;
            let (own, found) = rows.drain(..).partition::<Vec<_>, _>(|r| r.0 == "mark");
            if !own.is_empty() {
                return found;
            }
        }
    })
    .await
}

/// The heavy statements: a rewrite, a backup, the restore of a verify step, a fill of a locator or a statistics table.
const HEAVY: &str = "query_kind IN ('Optimize', 'Backup', 'Restore', 'Insert')";
/// The mark of a collect that stopped clean: the days before the running one are closed.
async fn clean_stop(db: &TempDb) {
    let sql = "UPDATE collect_stop SET clean = true";
    db.postgres().batch_execute(sql).await.unwrap();
}

/// How often `logged` ran in this process, so each of its marks is another statement.
static MARKS: AtomicU64 = AtomicU64::new(0);

// maintain::no_heavy_step_without_go_ahead. Property: with a backup, its verify, the rebuild of a locator and of a marked
// day of another one, the statistics tables of a closed day and of the month end, a compaction and a scrub due, no heavy
// statement of maintain reaches the engine while a collect runs and its `governor` row is missing, is 31 s old, or
// gives `pause` or `stop`; the relay map and the part snapshot, which need no go-ahead, are written. With a fresh
// go-ahead each due job runs once, one after the other, but the compaction, whose second run finds no other partition, and
// no two heavy statements overlap. The daily backup has no tag, so it does not take the place of a tagged one in the kept
// set (docs/spec/deploy.md#backup), and it keeps to the days of the key `backups` (docs/spec/config.md#backups). Source of
// truth: docs/spec/flow.md#give-up-order (step 3) and #governor (a row older than 30 s), `system.query_log` of the engine.
#[tokio::test]
async fn no_heavy_step_without_go_ahead() {
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let yesterday = [seen(&synthetic_at(5, JANUARY - 1000), relay)];
    Box::pin(import_at(&db, NOW - DAY_MS, yesterday)).await;
    events(&db, JANUARY, 200).await;
    repeats(&db).await;
    queue(&db, Locator::Tags).await;
    mark(&db, Locator::ByTime).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let epoch = "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES ($1, 'live', now(), $2, 0, 1), ($1 + 1, 'bulk', now(), $2, 0, 1)";
    let today = i32::try_from(TODAY).unwrap();
    db.postgres()
        .execute(epoch, &[&(NOW - HOUR_MS), &today])
        .await
        .unwrap();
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
            None => &["relay_map", "keep", "compaction"],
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
            "statistics",
            "backup",
            "backup_verify",
            "marked_days",
            "locators",
            "rebuilds",
            "monthly",
            "compaction",
            "compaction",
            "scrub"
        ]
    );
    let heavy = logged(&db, HEAVY).await;
    for kind in ["Optimize", "Backup", "Restore", "Insert"] {
        assert!(heavy.iter().any(|h| h.0 == kind), "no {kind}: {heavy:?}");
    }
    for pair in heavy.windows(2) {
        assert!(pair[0].2 <= pair[1].1, "two at once: {pair:?}");
    }
    let ids = s3.target.children("backups").await.unwrap();
    assert_eq!(ids.len(), 1, "{ids:?}");
    // The rows of maintain are `daily`, by which a busy command names it; `by` stays the command.
    let by: Vec<(String, bool)> = db
        .postgres()
        .query(
            "SELECT args ->> 'by', (args ->> 'daily')::boolean FROM job \
             WHERE name = 'backup' AND args IS NOT NULL ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let daily = |by: &str| (by.to_owned(), true);
    assert_eq!(by, [daily("backup run"), daily("backup verify")]);
    let manifest = format!("backups/{}/BACKUP.json", ids[0]);
    let manifest = s3.target.get(&manifest).await.unwrap().unwrap();
    let manifest: Value = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(manifest["tag"], Value::Null);
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let room = c.backup_status(SystemTime::now()).await.unwrap().room;
    assert_eq!(room.unwrap().kept_days, Some(BACKUP_DAYS));
    s3.clean().await;
}

// maintain::jobs_go_between_two_partitions. Property: with two partitions to compact, a job that is before the compaction in
// the table and becomes due while the first one is rewritten runs before the second one; then the second one is
// rewritten too. Source of truth: docs/spec/data.md#compaction, the counters in `repeats`, which a rewrite resets.
#[tokio::test]
async fn jobs_go_between_two_partitions() {
    const JOBS: [Job; 2] = [
        Job {
            every: Every::Needed,
            ..daily("marked_days", Work::MarkedDays)
        },
        Job {
            go_ahead: false,
            ..daily("compaction", Work::Compaction)
        },
    ];
    let db = TempDb::new().await;
    admin(&db, 0).await;
    events(&db, JANUARY, 20).await;
    events(&db, JANUARY - 1_000, 20).await;
    repeats(&db).await;
    let december = "INSERT INTO repeats (tbl, part, rows) VALUES ('events', 202412, 1000)";
    db.postgres().batch_execute(december).await.unwrap();
    let left = async || -> i64 {
        let sql = "SELECT count(*) FROM repeats WHERE rows > 0";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_table(&db, &no_target(), &JOBS, 1).await;
    Box::pin(with_go_ahead(&db, async {
        assert_eq!(step(&mut m, NOW).await, Some("compaction"));
        assert_eq!(left().await, 1);
        mark(&db, Locator::ByTime).await;
        assert_eq!(step(&mut m, NOW + TICK_MS).await, Some("marked_days"));
        assert_eq!(left().await, 1);
        // The replaced parts of the first one can be on disk still: the job then comes again a minute after the tick that
        // took its end, so some ticks start nothing.
        let mut now = NOW + TICK_MS;
        let second = within("the second partition is rewritten", async {
            while left().await > 0 {
                now += MINUTE_MS;
                assert_ne!(step(&mut m, now).await, Some("marked_days"));
            }
        });
        second.await;
    }))
    .await;
}

// Property: a marked day does not wait behind a job that waits for a late live: its rebuild goes between two steps of the
// statistics of the day, which stand still, and the locator has its rows again. Source of truth: docs/spec/flow.md#jobs-wait,
// the `governor` row written here, the rows of `marked_day`, and a count of `events` against `id_index`.
#[tokio::test]
async fn a_marked_day_goes_beside_a_job_that_waits() {
    const DAY: &[Job] = &[
        Job {
            every: Every::Checks,
            turns: true,
            ..daily("statistics", Work::Statistics)
        },
        Job {
            every: Every::Needed,
            ..daily("marked_days", Work::MarkedDays)
        },
    ];
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let of_day = [seen(&synthetic_at(5, JANUARY), relay)];
    Box::pin(import_at(&db, NOW - DAY_MS, of_day)).await;
    events(&db, JANUARY, 5).await;
    let _lock = db.store().collect_lock().await.unwrap();
    clean_stop(&db).await;
    let mut m = with_table(&db, &no_target(), DAY, 1).await;
    let with = Arc::clone(&m.jobs.with);
    // The statistics wait for their first block until live is late.
    let turn = with.turns.take().await;
    live_is_late(&db, false).await;
    m.tick(at(NOW)).await;
    assert_eq!(running(&m), ["statistics"]);
    lose_id_index(&db).await;
    mark(&db, Locator::IdIndex).await;
    let beside = Box::pin(beside_live(&db, true, async {
        drop(turn);
        m.tick(at(NOW + TICK_MS)).await;
        assert_eq!(running(&m), ["statistics", "marked_days"]);
        within("the marked day is rebuilt", async {
            while !marked(&db).await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        // The five of the insert day before, which has no mark.
        assert_eq!(unfound(&db).await, 5);
        assert!(!m.jobs.running[0].task.is_finished());
    }));
    beside.await;
    m.stop(at(NOW + TICK_MS)).await;
}

// Property: a compaction that finds a late live is due again a minute after its end, and one that a pause of the engine
// stopped an hour after it. Source of truth: docs/spec/flow.md#jobs-wait, docs/spec/code.md#maintain-jobs, the
// `governor` row written here.
#[tokio::test]
async fn a_compaction_comes_back_soon_after_a_late_live() {
    const JOBS: [Job; 1] = [Job {
        go_ahead: false,
        ..daily("compaction", Work::Compaction)
    }];
    let db = TempDb::new().await;
    admin(&db, 0).await;
    events(&db, JANUARY, 20).await;
    repeats(&db).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_table(&db, &no_target(), &JOBS, 1).await;
    let mut now = NOW;
    for (late, wait) in [(true, MINUTE_MS), (false, HOUR_MS)] {
        if late {
            live_is_late(&db, true).await;
        } else {
            collect(&db, 0, Bulk::Pause, NOW).await;
        }
        assert_eq!(step(&mut m, now).await, Some("compaction"), "{late}");
        now += TICK_MS;
        assert_eq!(step(&mut m, now).await, None, "{late}");
        assert_eq!(next(&db).await, [("compaction".to_owned(), now + wait)]);
        let of = json!([{ "job": "compaction", "for": "live" }]);
        let of = if late { of } else { json!([]) };
        assert_eq!(status(&db).await.fields["waiting"], of);
        now += wait;
    }
}

// Property: a verify of the backup that finds a late live is due again a minute after its end, and one that a pause of the
// engine stopped an hour after it; the part of the day is done once it has the go-ahead. Source of truth:
// docs/spec/flow.md#jobs-wait, docs/spec/code.md#maintain-jobs, the `governor` row written here.
#[tokio::test]
async fn a_verify_comes_back_soon_after_a_late_live() {
    const JOBS: [Job; 2] = [
        daily("backup", Work::Backup),
        Job {
            go_ahead: false,
            ..daily("backup_verify", Work::BackupVerify)
        },
    ];
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    events(&db, JANUARY, 20).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_table(&db, &s3.facts, &JOBS, 1).await;
    let mut now = NOW;
    assert_eq!(with_go_ahead(&db, step(&mut m, now)).await, Some("backup"));
    let verify = |now| ("backup_verify".to_owned(), now);
    for (late, wait) in [(true, MINUTE_MS), (false, HOUR_MS)] {
        now += TICK_MS;
        if late {
            live_is_late(&db, true).await;
        } else {
            collect(&db, 0, Bulk::Pause, NOW).await;
        }
        assert_eq!(step(&mut m, now).await, Some("backup_verify"), "{late}");
        now += TICK_MS;
        assert_eq!(step(&mut m, now).await, None, "{late}");
        assert!(next(&db).await.contains(&verify(now + wait)), "{late}");
        let of = json!([{ "job": "backup_verify", "for": "live" }]);
        let of = if late { of } else { json!([]) };
        assert_eq!(status(&db).await.fields["waiting"], of);
        now += wait;
    }
    let (ran, now) = until_idle_with(&db, &mut m, now).await;
    assert_eq!(ran, ["backup_verify"]);
    assert!(next(&db).await.iter().all(|(_, at)| *at > now + HOUR_MS));
    m.stop(at(now)).await;
    s3.clean().await;
}

// Property: a due backup waits for the job that runs up to an hour after its own hour, however late the last one started,
// so it never moves from day to day; the first one, one after a failure, and one after a run that a clock a year ahead
// dated, wait for nothing. Source of truth: docs/spec/flow.md#jobs-wait, the times written here.
#[test]
fn how_long_a_backup_waits() {
    let last = |started_ms, again_at_ms| {
        Some(Last {
            started_ms,
            again_at_ms,
            bad: None,
            no_room: None,
        })
    };
    let end = HOUR + HOUR_MS;
    let waits = |last, now_ms| backup_waits(last, now_ms, QUIET_MS);
    for late in [0, HOUR_MS, 5 * HOUR_MS] {
        let last = last(HOUR - DAY_MS + late, None);
        assert!(waits(last, HOUR) && waits(last, end - 1), "{late}");
        assert!(!waits(last, end), "{late}");
    }
    assert!(!waits(None, HOUR));
    assert!(!waits(last(HOUR - DAY_MS, Some(HOUR)), HOUR));
    assert!(!waits(last(HOUR + 365 * DAY_MS, None), HOUR));
}

// maintain::tick_never_waits_for_a_job. Property: during a backup that takes more than 100 s, each of ten ticks, 10 s
// apart on the clock of the test, writes the status row (`running`, with no backup in `next`) and `alert_state` (the
// age of the row of a collect that went away). A go-ahead that ends does not stop the job, and no other heavy job
// starts beside it. A clean stop writes `stopped`, and no statement of the job runs after it; the next maintain starts
// the backup again. The row of the backup says that it moves, and its statement reads on. Source of truth:
// docs/spec/code.md#maintain-jobs, the bandwidth of the user made here, `system.processes`, the rows read here.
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
    // Each sign of life of the backup is a step that ended, or that its statement read on.
    let of = db.store_as(&name(&db)).await;
    let first = read_by_backup(&of).await.unwrap();
    within("the copy reads on", async {
        while read_by_backup(&of).await.unwrap() <= first {}
    })
    .await;
    let row = "SELECT (checkpoint ->> 'moved_ms')::bigint >= floor(extract(epoch FROM started) * 1000) \
               FROM job WHERE name = 'backup' AND state = 'running'";
    let moved: Option<bool> = db.postgres().query_one(row, &[]).await.unwrap().get(0);
    assert_eq!(moved, Some(true));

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

/// maintain on `db` with the jobs `table` alone and the engine refusal at `min`.
async fn with_table<'a>(
    db: &'a TempDb,
    facts: &Facts,
    table: &'static [Job],
    min: u64,
) -> Maintain<'a> {
    let mut m = working(db, facts.clone()).await;
    m.jobs = Jobs::new(
        table,
        db.store_as(&name(db)).await,
        db.postgres_url(),
        Checked {
            disk_free_min: DiskFreeMin::Bytes(min),
            ..checked()
        },
        facts.clone(),
        Settings::default(),
    );
    m
}

// maintain::backup_between_months. Property: a backup that becomes due while a rebuild of several months runs, of a
// locator or of the statistics tables, starts beside it and goes between two of its steps: some fills of the rebuild
// ended before the first `BACKUP`, none runs until the last one has ended, and the others come after it. The rebuild
// goes on where it was: it empties its table once and ends whole in the same run. No third heavy job starts beside the
// two. Sources of truth: the statements of maintain in the log of the engine with their times, the job row of the
// rebuild, the events with no row in the locator, and the manifest at the target.
#[tokio::test]
async fn backup_between_months() {
    const LOCATORS: &[Job] = &[
        Job {
            every: Every::Needed,
            turns: true,
            ..daily("locators", Work::Locators)
        },
        daily("backup", Work::Backup),
        daily("scrub", Work::Scrub),
    ];
    const REBUILDS: &[Job] = &[
        Job {
            every: Every::Checks,
            turns: true,
            ..daily("rebuilds", Work::Rebuilds)
        },
        daily("backup", Work::Backup),
        daily("scrub", Work::Scrub),
    ];
    let filled_index = "SELECT count() > 0 FROM id_index";
    // The rows of a step are in `<table>_next`, then in the table: before the rebuild no table of the statistics has one.
    // `day_…` is a working table, not one of them.
    let filled_next = "SELECT count() > 0 FROM system.parts WHERE database = currentDatabase() AND active AND rows > 0 \
                       AND match(table, '_(next|day|month)$') AND NOT startsWith(table, 'day_')";
    let of_index = "startsWith(query, 'INSERT INTO id_index ')";
    let of_next = "match(query, '^INSERT INTO [a-z_]+_next ')";
    for (table, filled, fills) in [
        (LOCATORS, filled_index, of_index),
        (REBUILDS, filled_next, of_next),
    ] {
        let long = table[0].name;
        let db = TempDb::new().await;
        let s3 = s3(&db).await;
        admin(&db, 0).await;
        let relay = relay(&db, "a").await;
        for month in 0..5 {
            let of_month = [seen(&synthetic_at(5, JANUARY - month * 32 * 86_400), relay)];
            Box::pin(import_at(&db, NOW - DAY_MS, of_month)).await;
        }
        let _lock = db.store().collect_lock().await.unwrap();
        clean_stop(&db).await;
        if long == "locators" {
            lose_id_index(&db).await;
            queue(&db, Locator::IdIndex).await;
        }
        let mut m = with_table(&db, &s3.facts, table, 1).await;
        let with = Arc::clone(&m.jobs.with);
        let turn = with.turns.take().await;
        with_go_ahead(&db, async {
            m.tick(at(NOW)).await;
            assert_eq!(running(&m), [long]);
            // The first that asks for a turn gets it, so this loop lets the rebuild do one step at a time.
            let turn = within("a fill of the rebuild", async {
                let mut turn = turn;
                let ch = db.clickhouse();
                while !ch.query(filled).fetch_one::<bool>().await.unwrap() {
                    drop(turn);
                    turn = with.turns.take().await;
                }
                turn
            })
            .await;
            for tick in 1..3 {
                m.tick(at(NOW + tick * TICK_MS)).await;
                assert_eq!(running(&m), [long, "backup"]);
            }
            drop(turn);
            ended(&mut m).await;
        })
        .await;
        let heavy = logged(&db, HEAVY).await;
        let (backups, others): (Vec<_>, Vec<_>) = heavy.iter().partition(|h| h.0 == "Backup");
        let first = backups.iter().map(|h| h.1).min().unwrap();
        let last = backups.iter().map(|h| h.2).max().unwrap();
        let apart = others.iter().all(|h| h.2 <= first || h.1 >= last);
        assert!(apart, "{long}: {heavy:?}");
        let fills = logged(&db, fills).await;
        let (before, after) = (fills[0].2 <= first, fills[fills.len() - 1].1 >= last);
        assert!(before && after, "{long}: {fills:?}, {heavy:?}");
        if long == "locators" {
            assert_eq!(fills.len(), 5, "{fills:?}");
            assert_eq!(
                logged(&db, "query LIKE 'TRUNCATE TABLE id_index%'")
                    .await
                    .len(),
                1
            );
            assert_eq!(rebuilds(&db, Locator::IdIndex).await, ["done"]);
            assert_eq!(unfound(&db).await, 0);
        } else {
            let tables = ["relay_day", "kind_day", "current"];
            assert_eq!(done(&db, &tables).await, [TODAY - 1; 3]);
        }
        let ids = s3.target.children("backups").await.unwrap();
        assert_eq!(ids.len(), 1, "{ids:?}");
        let manifest = format!("backups/{}/BACKUP.json", ids[0]);
        assert!(s3.target.get(&manifest).await.unwrap().is_some());
        m.stop(at(NOW + HOUR_MS)).await;
        s3.clean().await;
    }
}

// Property: under a disk guard, which gives bulk work no go-ahead, the daily backup runs and ends with a manifest, and
// no other heavy job starts: neither its verify, which restores on that disk, nor a scrub. With no disk guard a `pause`
// holds the backup back too (`no_heavy_step_without_go_ahead`). Source of truth: docs/spec/deploy.md#backup, the
// `governor` row and the engine refusal written here, over the free space of any disk, and the target.
#[tokio::test]
async fn backup_under_a_disk_guard() {
    const JOBS: &[Job] = &[
        daily("backup", Work::Backup),
        daily("backup_verify", Work::BackupVerify),
        daily("scrub", Work::Scrub),
    ];
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    events(&db, JANUARY, 20).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_table(&db, &s3.facts, JOBS, u64::MAX / 4).await;
    collect(&db, 0, Bulk::Stop, NOW).await;
    let (started, _) = until_idle(&mut m, NOW).await;
    assert_eq!(started, ["backup"]);
    let ids = s3.target.children("backups").await.unwrap();
    assert_eq!(ids.len(), 1, "{ids:?}");
    let manifest = format!("backups/{}/BACKUP.json", ids[0]);
    assert!(s3.target.get(&manifest).await.unwrap().is_some());
    m.stop(at(NOW + HOUR_MS)).await;
    s3.clean().await;
}

// Property: past the history guard the daily statistics end, for the free space holds them above the collection guard, and
// the ranking of the same day waits for free space. A ranking that runs when the guard comes ends its run and gives its
// place to the statistics. With no room above the collection guard they wait too: `status` names them and the space that
// is missing, and they are due an hour later; with room they run then. Source of truth: docs/spec/code.md#maintain-jobs
// and docs/spec/flow.md#disk (4/3 and 5/3 of `disk_free_min`), the free space of `system.disks`, `derived`, `rank_runs`.
#[tokio::test]
async fn daily_statistics_go_on_past_the_history_guard() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let day = |n: i64| JUNE + n * DAY_MS;
    let bring = async |n: i64| {
        let follows = list(0, u64::try_from(day(n) / 1000).unwrap(), &[1, 2]);
        let noon = day(n) + 12 * HOUR_MS;
        Box::pin(import_at(&db, noon, [seen(&[follows], relay)])).await;
    };
    bring(-1).await;
    let mut m = ranking_alone(&db, day(0) + MINUTE_MS).await;
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(seed(0));
    let disk = |m: &mut Maintain<'_>, min: u64| {
        Arc::get_mut(&mut m.jobs.with).unwrap().config.disk_free_min = DiskFreeMin::Bytes(min);
    };
    let free: u64 = (db.clickhouse())
        .query("SELECT min(free_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    let runs = async || {
        let sql = "SELECT count() FROM rank_runs FINAL";
        db.clickhouse().query(sql).fetch_one::<u64>().await.unwrap()
    };

    // With no collect the go-ahead is that of the disk itself: the free space is 3/2 of the value.
    disk(&mut m, free / 3 * 2);
    bring(0).await;
    let tables = ["author_counts", "list_span"];
    let mut now = day(1) + 4 * HOUR_MS;
    let mut started = Vec::new();
    within("the day past the guard", async {
        while done(&db, &tables).await != [day(0) / DAY_MS; 2] {
            started.extend(step(&mut m, now).await);
            now += TICK_MS;
        }
    })
    .await;
    started.extend(until_idle(&mut m, now).await.0);
    assert!(
        started.iter().all(|job| *job == "statistics"),
        "{started:?}"
    );
    assert_eq!(runs().await, 0);

    // A collect that ticks from here on: a ranking that runs, and then the guard.
    let _lock = db.store().collect_lock().await.unwrap();
    clean_stop(&db).await;
    disk(&mut m, 1);
    let with = Arc::clone(&m.jobs.with);
    let turn = with.turns.take().await;
    let mut now = day(1) + 5 * HOUR_MS;
    collect(&db, 0, Bulk::MayStart, NOW).await;
    while running(&m) != ["rank"] {
        ended(&mut m).await;
        m.tick(at(now)).await;
        now += TICK_MS;
    }
    collect(&db, 0, Bulk::Days, NOW).await;
    drop(turn);
    ended(&mut m).await;
    drop(with);
    assert_eq!(runs().await, 0);

    bring(1).await;
    // 1 EB and more: no disk of a test has room for the day above the collection guard.
    let min = 3_000_000_000_000_000_000;
    disk(&mut m, min);
    let wait = async || status(&db).await.fields["waits_for_space"].clone();
    let now = day(2) + 4 * HOUR_MS;
    collect(&db, 0, Bulk::Days, NOW).await;
    assert_eq!(step(&mut m, now).await, None);
    m.tick(at(now + TICK_MS)).await;
    let waits = wait().await;
    assert_eq!(waits["table"], json!("statistics"), "{waits}");
    let total: u64 = (db.clickhouse())
        .query("SELECT max(total_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    let guard = min / 3 * 4 + min / 15 + waits["need_bytes"].as_u64().unwrap();
    let missing = waits["missing_free_bytes"].as_u64().unwrap();
    assert!((guard - total..=guard).contains(&missing), "{waits}");
    disk(&mut m, 1);
    collect(&db, 0, Bulk::Days, NOW).await;
    assert_eq!(step(&mut m, now + 50 * MINUTE_MS).await, None);
    collect(&db, 0, Bulk::Days, NOW).await;
    let again = now + HOUR_MS + TICK_MS;
    assert_eq!(step(&mut m, again).await, Some("statistics"));
    assert_eq!(done(&db, &tables).await, [day(1) / DAY_MS; 2]);
    m.tick(at(again + TICK_MS)).await;
    assert_eq!(wait().await, json!(null));
    assert_eq!(runs().await, 0);
}

// Property: a collection guard that comes while a pass of the statistics goes on holds the pass before its next block, for as
// long as it lasts, and holds back no backup: the daily one starts beside the pass and ends with a manifest. So does it
// beside each job that waits in its run for the go-ahead. Source of truth: docs/spec/code.md#maintain-jobs and
// docs/spec/deploy.md#backup, the `governor` row written here, over the free space of any disk, and the target.
#[tokio::test]
async fn a_disk_guard_in_a_pass_holds_back_no_backup() {
    let in_turns = TABLE.iter().filter(|j| j.turns).map(|j| j.name);
    let waits = [
        "statistics",
        "rank",
        "nip85",
        "locators",
        "rebuilds",
        "monthly",
    ];
    assert_eq!(in_turns.collect::<Vec<_>>(), waits);

    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let of_day = [seen(&synthetic_at(5, JANUARY), relay)];
    Box::pin(import_at(&db, NOW - DAY_MS, of_day)).await;
    let _lock = db.store().collect_lock().await.unwrap();
    clean_stop(&db).await;
    let mut m = with_table(&db, &s3.facts, &TABLE, u64::MAX / 4).await;
    let with = Arc::clone(&m.jobs.with);
    // The pass waits for its first block until the guard is there.
    let turn = with.turns.take().await;
    let mut now = NOW;
    loop {
        collect(&db, 0, Bulk::MayStart, NOW).await;
        m.tick(at(now)).await;
        now += TICK_MS;
        if running(&m) == ["statistics"] {
            break;
        }
        ended(&mut m).await;
    }
    collect(&db, 0, Bulk::Stop, NOW).await;
    drop(turn);
    m.tick(at(now)).await;
    assert_eq!(running(&m), ["statistics", "backup"]);
    let backup = &mut m.jobs.running[1].task;
    let ran = within("the backup beside the pass", backup).await.unwrap();
    assert_eq!(ran.end, End::Done);
    assert!(!m.jobs.running[0].task.is_finished(), "the pass ended");
    let ids = s3.target.children("backups").await.unwrap();
    assert_eq!(ids.len(), 1, "{ids:?}");
    let manifest = format!("backups/{}/BACKUP.json", ids[0]);
    assert!(s3.target.get(&manifest).await.unwrap().is_some());
    m.jobs.running.remove(1);
    m.stop(at(NOW + HOUR_MS)).await;
    s3.clean().await;
}

/// A maintain with a closed day that the statistics lack and a daily backup, both due at `HOUR`; the last backup started an
/// hour late.
async fn in_the_day<'a>(db: &'a TempDb, facts: &Facts, min: u64) -> Maintain<'a> {
    const DAY: &[Job] = &[
        Job {
            every: Every::Checks,
            turns: true,
            ..daily("statistics", Work::Statistics)
        },
        daily("backup", Work::Backup),
    ];
    let relay = relay(db, "a").await;
    let of_day = [seen(&synthetic_at(5, JANUARY), relay)];
    Box::pin(import_at(db, NOW - DAY_MS, of_day)).await;
    clean_stop(db).await;
    let mut m = with_table(db, facts, DAY, min).await;
    let done = Last {
        started_ms: HOUR - DAY_MS + HOUR_MS,
        again_at_ms: None,
        bad: None,
        no_room: None,
    };
    m.jobs.last.insert("backup", done);
    m
}

// Property: one heavy job works at a time: a daily backup that is due while the statistics of the day run waits for their
// end, up to an hour after its own hour, also when the last one started late; then it starts beside them. A wait for live
// names the job that runs and the first one that is due, and no other. `waiting` of the status row says each wait. Source
// of truth: docs/spec/flow.md#jobs-wait, the last run and the `governor` row written here.
#[tokio::test]
async fn a_due_backup_waits_for_the_day() {
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = in_the_day(&db, &s3.facts, 1).await;
    let with = Arc::clone(&m.jobs.with);
    let waiting = async || status(&db).await.fields["waiting"].clone();
    let turn = with.turns.take().await;
    live_is_late(&db, true).await;
    m.tick(at(HOUR)).await;
    assert_eq!(running(&m), Vec::<&str>::new());
    assert_eq!(
        waiting().await,
        json!([{ "job": "statistics", "for": "live" }])
    );
    live_is_late(&db, false).await;
    m.tick(at(HOUR)).await;
    assert_eq!(running(&m), ["statistics"]);
    let for_day = json!([{ "job": "backup", "for": "statistics" }]);
    for now in [HOUR + TICK_MS, HOUR + HOUR_MS - 1] {
        live_is_late(&db, false).await;
        m.tick(at(now)).await;
        assert_eq!(running(&m), ["statistics"], "{now}");
        assert_eq!(waiting().await, for_day, "{now}");
    }
    live_is_late(&db, false).await;
    m.tick(at(HOUR + HOUR_MS)).await;
    assert_eq!(running(&m), ["statistics", "backup"]);
    assert_eq!(waiting().await, json!([]));
    drop(turn);
    m.stop(at(HOUR + HOUR_MS)).await;
    s3.clean().await;
}

// Property: a due backup does not wait for a job that stands still: beside statistics that wait for live, and beside
// statistics under the collection guard, it starts in its own hour. Past the history guard they go on, and it waits. Each
// job that waits for live is named, until no job runs. Source of truth: docs/spec/flow.md#jobs-wait, the `governor` row
// written here, over the free space of any disk.
#[tokio::test]
async fn a_backup_does_not_wait_for_a_job_that_stands_still() {
    for (guard, starts) in [
        (None, true),
        (Some(Bulk::Stop), true),
        (Some(Bulk::Days), false),
    ] {
        let db = TempDb::new().await;
        let s3 = s3(&db).await;
        admin(&db, 0).await;
        let _lock = db.store().collect_lock().await.unwrap();
        let min = if guard.is_some() { u64::MAX / 4 } else { 1 };
        let mut m = in_the_day(&db, &s3.facts, min).await;
        let with = Arc::clone(&m.jobs.with);
        let turn = with.turns.take().await;
        live_is_late(&db, false).await;
        m.tick(at(HOUR)).await;
        assert_eq!(running(&m), ["statistics"]);
        match guard {
            Some(bulk) => collect(&db, 0, bulk, NOW).await,
            None => live_is_late(&db, true).await,
        }
        m.tick(at(HOUR + TICK_MS)).await;
        let both = ["statistics", "backup"];
        let runs = if starts { &both[..] } else { &both[..1] };
        assert_eq!(running(&m), runs, "{guard:?}");
        if guard.is_none() {
            live_is_late(&db, true).await;
            m.tick(at(HOUR + 2 * TICK_MS)).await;
            let waiting = both.map(|job| json!({ "job": job, "for": "live" }));
            assert_eq!(status(&db).await.fields["waiting"], json!(waiting));
        }
        drop(turn);
        m.stop(at(HOUR + HOUR_MS)).await;
        // No job runs any more, so none waits.
        assert_eq!(status(&db).await.fields["waiting"], json!([]));
        s3.clean().await;
    }
}

// Property: the daily backup of a running maintain holds the two files of the installation as they are at its time: the
// one of the next day, those that were renamed into their places after the first. Sources of truth: the bytes that the
// test wrote, the objects of the target, docs/spec/deploy.md#install-files.
#[tokio::test]
async fn nightly_copies_the_install_files() {
    const TABLE: &[Job] = &[daily("backup", Work::Backup)];
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    let mut m = with_table(&db, &s3.facts, TABLE, 1).await;
    for (day, since) in [(0, "3d"), (1, "4d")] {
        let files = [
            ("bigbrotr.toml", format!("since = \"{since}\" # mine")),
            ("env", format!("BIGBROTR_INSTANCE='day {day}'")),
        ];
        for (name, text) in &files {
            let new = s3.facts.copies.join("new");
            std::fs::write(&new, text).unwrap();
            std::fs::rename(&new, s3.facts.copies.join(name)).unwrap();
        }
        let ran = with_go_ahead(&db, step(&mut m, NOW + day * DAY_MS)).await;
        assert_eq!(ran, Some("backup"));
        // The object store still lists the folder of a removed backup, with nothing in it.
        let mut ids = Vec::new();
        for id in s3.target.children("backups").await.unwrap() {
            let manifest = format!("backups/{id}/BACKUP.json");
            if s3.target.get(&manifest).await.unwrap().is_some() {
                ids.push(id);
            }
        }
        assert_eq!(ids.len(), 1, "{ids:?}");
        for (name, text) in files {
            let path = format!("backups/{}/config/{name}", ids[0]);
            let copied = s3.target.get(&path).await.unwrap();
            assert_eq!(copied, Some(text.into_bytes()), "day {day}: {name}");
        }
        // The id of a backup is the minute of the real clock, so the next one can have this name.
        s3.target.remove("backups").await.unwrap();
    }
    m.stop(at(NOW + 2 * DAY_MS)).await;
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
    m.jobs = Jobs::new(&[], store, url, checked(), no_target(), Settings::default());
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

/// A new pair with the record of `a`, by a backup at `kept` and its restore.
async fn on_a_new_host(a: &TempDb, kept: &S3) -> TempDb {
    let facts = Facts {
        config: Some(Box::new(checked())),
        users: Vec::new(),
        restored: std::env::temp_dir().join(format!("{}-restored.toml", a.name())),
        ..kept.facts.clone()
    };
    let cmd = OpsCmd::Backup(BackupCmd::Run {
        take_over: false,
        tag: None,
        facts: facts.clone(),
    });
    Box::pin(cmd.run(a.store())).await.unwrap();
    let id = kept.target.children("backups").await.unwrap().remove(0);
    let b = TempDb::unmigrated().await;
    let cmd = OpsCmd::Restore(Box::new(restore::Args {
        id: id.clone(),
        confirm: Some(id),
        from: None,
        dry_run: false,
        facts: facts.clone(),
    }));
    Box::pin(cmd.run(b.store())).await.unwrap();
    std::fs::remove_file(&facts.restored).unwrap();
    let b = b.with_own_users().await;
    admin(&b, 0).await;
    b
}

// maintain::locators_after_a_restore. Property: a restore into new engines leaves the five locators open: an event of an
// insert day before the backup, and an id that no event has, answer "index incomplete". The ticks of a maintain with a
// go-ahead rebuild them with no command, `id_index` first: the event is then found and the unknown id is "not found",
// while the four others wait. A backup that is due goes between two of them. At the end each is `ok` and no day is
// marked, those that the restore and the backup marked included. Source of truth: docs/spec/deploy.md#restore (step 8),
// docs/spec/code.md#maintain-jobs (the order of the table), the events written here, the rows of `derived` and
// `marked_day`.
#[tokio::test]
async fn locators_after_a_restore() {
    let a = TempDb::new().await;
    let kept = s3(&a).await;
    let old = synthetic_at(1, JANUARY);
    // 2026-12-10, before the insert day on which the backup starts.
    let old_day = 20_797 * DAY_MS;
    Box::pin(import_at(&a, old_day, [block(&old)])).await;
    // An event of a day after that start, for which the restore marks the day of each locator.
    events(&a, FEBRUARY, 1).await;
    mark(&a, Locator::Tags).await;
    let b = on_a_new_host(&a, &kept).await;
    assert!(marked(&b).await.contains(&Locator::Tags));
    let unknown = EventId([0xab; 32]);
    assert_eq!(answer(&b, old[0].id).await, "incomplete");
    assert_eq!(answer(&b, unknown).await, "incomplete");

    let _lock = b.store().collect_lock().await.unwrap();
    // The backup of the first day is done: the next one is due at the hour for heavy jobs of the day after.
    let new_host = s3(&b).await;
    let mut m = working(&b, new_host.facts.clone()).await;
    let ran = Ran {
        started_ms: NOW,
        end: End::Done,
    };
    let session = m.jobs.with.session().await.unwrap();
    session
        .set_position("maintain:backup", &ran.row())
        .await
        .unwrap();
    let open = async || -> Vec<String> {
        let sql = "SELECT tbl FROM derived WHERE state != 'ok' ORDER BY tbl";
        let rows = b.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    let first = with_go_ahead(&b, async {
        let mut names = Vec::new();
        while names.last() != Some(&"locators") {
            let now = NOW + i64::try_from(names.len()).unwrap() * TICK_MS;
            names.push(step(&mut m, now).await.unwrap());
        }
        names
    });
    assert_eq!(first.await, ["relay_map", "keep", "locators"]);
    assert_eq!(open().await, ["by_arrival", "by_author", "by_time", "tags"]);
    assert_eq!(answer(&b, old[0].id).await, "found");
    assert_eq!(answer(&b, unknown).await, "not found");

    let tomorrow = (TODAY + 1) * DAY_MS + QUIET_MS;
    let (started, _) = with_go_ahead(&b, until_idle(&mut m, tomorrow)).await;
    assert_eq!(
        started,
        [
            "relay_map",
            "keep",
            "backup",
            "backup_verify",
            "locators",
            "locators",
            "locators",
            "locators",
            "monthly",
            "compaction",
            "scrub"
        ]
    );
    assert_eq!(open().await, Vec::<String>::new());
    assert_eq!(marked(&b).await, []);
    assert_eq!(next(&b).await.iter().find(|(j, _)| j == "locators"), None);
    // The setting of a user holds for every database of the server: maintain changed that of the pair, no shared one.
    let sql = "SELECT DISTINCT extract(query, '^ALTER USER `([^`]+)` MODIFY SETTINGS') AS altered \
               FROM system.query_log WHERE current_database = ? AND event_date >= yesterday() \
               AND type = 'QueryFinish' AND altered != ''";
    let altered: Vec<String> = b.query_log(sql, 1).await;
    assert_eq!(altered, [b.user("collect")]);
    kept.clean().await;
    new_host.clean().await;
}

// maintain::a_stopped_prune_ends_at_a_tick. Property: the first tick that finds a removal of an author that a kill stopped
// starts the job that ends it, also while bulk work has no go-ahead, and no table has a row of the author then; while a
// process holds the lock of the removals no job starts. Source of truth: docs/spec/data.md#stays-removed; the rows of
// `prune_log`, `events` and `author_kind`.
#[tokio::test]
async fn a_stopped_prune_ends_at_a_tick() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let stored = synthetic_at(5, JANUARY);
    Box::pin(import(&db, [block(&stored)])).await;
    let author = stored[0].pubkey;
    let key = hex::encode(author.0);
    let of_author = format!("unhex('{key}')");
    let counted = format!(
        "INSERT INTO author_kind (pubkey, kind, n, first_ca, last_ca, first_ins) VALUES ({of_author}, 1, 5, 1, 2, {TODAY})"
    );
    db.clickhouse().query(&counted).execute().await.unwrap();
    let mut m = working(&db, no_target()).await;
    let (started, now) = until_idle(&mut m, NOW).await;
    assert!(!started.contains(&"prune"), "{started:?}");
    let stopped = prune::apply_with(db.store(), Action::Author(author), Hooks::killed(1)).await;
    stopped.unwrap();

    // Of the process that runs it, as far as maintain can see.
    let runs = |function: &str| format!("SELECT {function}(hashtext('prune')::bigint)");
    let pg = db.postgres();
    pg.batch_execute(&runs("pg_advisory_lock")).await.unwrap();
    assert_eq!(step(&mut m, now).await, None);
    pg.batch_execute(&runs("pg_advisory_unlock")).await.unwrap();
    let ended = async {
        let mut now = now + TICK_MS;
        while step(&mut m, now).await != Some("prune") {
            now += TICK_MS;
        }
    };
    within("the job of a stopped prune", ended).await;
    let left = format!(
        "SELECT assumeNotNull((SELECT count() FROM events WHERE pubkey = {of_author})), \
                assumeNotNull((SELECT count() FROM author_kind WHERE pubkey = {of_author})), \
                assumeNotNull((SELECT countIf(state = 'running') FROM prune_log FINAL))"
    );
    let left: (u64, u64, u64) = db.clickhouse().query(&left).fetch_one().await.unwrap();
    assert_eq!(left, (0, 0, 0));
}

// maintain::queued_locator_is_rebuilt. Property: a queued job row `rebuild:id_index` waits while bulk work has no
// go-ahead, and with one it runs once: `id_index` has the row of each event again and the row is `done`. While another
// process holds the lock of that rebuild, as `bigbrotr rebuild id_index` does, the row waits and is tried again a minute
// later. A maintain that stops in the middle of the rebuild leaves the row `running` and the state `rebuilding`, so an
// id answers "index incomplete"; the maintain that starts next runs the rebuild again, whole, and so it does with a row
// that was queued while none ran. Source of truth:
// docs/spec/code.md#maintain-jobs, docs/spec/statistics.md#rebuild ("A rebuild that stops is started again from step
// 1"), the rows of `job` and `derived`, and a count of `events` against `id_index`.
#[tokio::test]
async fn queued_locator_is_rebuilt() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let stored = synthetic_at(5, JANUARY);
    Box::pin(import(&db, [block(&stored)])).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    let (started, now) = with_go_ahead(&db, until_idle(&mut m, NOW)).await;
    assert_eq!(
        started,
        ["relay_map", "keep", "monthly", "compaction", "scrub"]
    );

    lose_id_index(&db).await;
    queue(&db, Locator::IdIndex).await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let (started, now) = until_idle(&mut m, now).await;
    assert!(started.is_empty(), "{started:?}");
    assert_eq!(rebuilds(&db, Locator::IdIndex).await, ["queued"]);
    let (started, now) = with_go_ahead(&db, until_idle(&mut m, now)).await;
    assert_eq!(started, ["locators"]);
    assert_eq!(rebuilds(&db, Locator::IdIndex).await, ["done"]);
    assert_eq!(unfound(&db).await, 0);

    lose_id_index(&db).await;
    queue(&db, Locator::IdIndex).await;
    let person = m.jobs.with.session().await.unwrap();
    assert!(person.try_lock("rebuild:id_index").await.unwrap());
    let (started, after) = with_go_ahead(&db, until_idle(&mut m, now)).await;
    assert_eq!(started, ["locators"]);
    assert_eq!(rebuilds(&db, Locator::IdIndex).await, ["done", "queued"]);
    person.unlock("rebuild:id_index").await.unwrap();
    // The tick that took the result is `after` less one tick.
    let again = after - TICK_MS + MINUTE_MS;
    assert_eq!(
        with_go_ahead(&db, step(&mut m, again - TICK_MS)).await,
        None
    );
    let started = with_go_ahead(&db, step(&mut m, again)).await;
    assert_eq!(started, Some("locators"));
    assert_eq!(rebuilds(&db, Locator::IdIndex).await, ["done", "done"]);
    assert_eq!(unfound(&db).await, 0);

    // A collect whose go-ahead ends when a rebuild has begun: the rebuild waits before its first month.
    collect(&db, 0, Bulk::MayStart, NOW).await;
    db.postgres()
        .batch_execute(
            "ALTER TABLE governor RENAME TO governor_row; \
             CREATE VIEW governor AS SELECT id, now() AS at, credit, cap, live, \
               CASE WHEN EXISTS (SELECT 1 FROM derived WHERE state = 'rebuilding') THEN 'pause' ELSE bulk END AS bulk, \
               guard, p, m, l, delayed, rejected, disk_free, wanted, reason, stages FROM governor_row",
        )
        .await
        .unwrap();
    queue(&db, Locator::IdIndex).await;
    let now = again + TICK_MS;
    m.tick(at(now)).await;
    assert_eq!(running(&m), ["locators"]);
    within("the emptied id_index", async {
        while unfound(&db).await < 5 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    m.tick(at(now + TICK_MS)).await;
    assert_eq!(running(&m), ["locators"]);
    m.stop(at(now + 2 * TICK_MS)).await;
    unlock(m).await;
    let left = rebuilds(&db, Locator::IdIndex).await;
    assert_eq!(left, ["done", "done", "running"]);
    assert_eq!(answer(&db, stored[0].id).await, "incomplete");
    db.postgres()
        .batch_execute("DROP VIEW governor; ALTER TABLE governor_row RENAME TO governor")
        .await
        .unwrap();

    // The end of the session frees the lock of the stopped rebuild some moments after the stop.
    within("the lock of the stopped rebuild", async {
        while !person.try_lock("rebuild:id_index").await.unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    person.unlock("rebuild:id_index").await.unwrap();
    let mut m = working(&db, no_target()).await;
    let (started, now) = with_go_ahead(&db, until_idle(&mut m, now + HOUR_MS)).await;
    assert_eq!(started, ["locators"]);
    let left = rebuilds(&db, Locator::IdIndex).await;
    assert_eq!(left, ["done", "done", "done"]);
    assert_eq!(unfound(&db).await, 0);
    assert_eq!(answer(&db, stored[0].id).await, "found");

    // A row that was queued while no maintain ran.
    m.stop(at(now)).await;
    unlock(m).await;
    lose_id_index(&db).await;
    queue(&db, Locator::IdIndex).await;
    let mut m = working(&db, no_target()).await;
    let (started, _) = with_go_ahead(&db, until_idle(&mut m, now + HOUR_MS)).await;
    assert_eq!(started, ["locators"]);
    let left = rebuilds(&db, Locator::IdIndex).await;
    assert_eq!(left, ["done", "done", "done", "done"]);
    assert_eq!(unfound(&db).await, 0);
}

// Property: a locator whose rebuild fails each time (its table is not there) does not hold back the next one, which the
// same run rebuilds, nor the marked day of a third one, which `marked_days` closes; its own mark stays. It is tried
// again an hour later, not before, also when another process holds the lock of the next one, as `bigbrotr rebuild tags`
// does. Source of truth: docs/spec/code.md#maintain-jobs, the rows of `job` and `marked_day` read here.
#[tokio::test]
async fn a_failing_locator_stops_no_other() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    Box::pin(import(&db, [block(&synthetic_at(5, JANUARY))])).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    let (_, now) = with_go_ahead(&db, until_idle(&mut m, NOW)).await;

    lose_id_index(&db).await;
    let rename = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    rename("RENAME TABLE id_index TO id_index_away").await;
    queue(&db, Locator::IdIndex).await;
    queue(&db, Locator::Tags).await;
    let (started, after) = with_go_ahead(&db, until_idle(&mut m, now)).await;
    assert_eq!(started, ["locators"]);
    assert_eq!(rebuilds(&db, Locator::Tags).await, ["done"]);
    assert_eq!(rebuilds(&db, Locator::IdIndex).await, ["running"]);

    // The tick that took the result is `after` less one tick.
    let again = after - TICK_MS + HOUR_MS;
    let early = with_go_ahead(&db, step(&mut m, again - TICK_MS)).await;
    assert_ne!(early, Some("locators"));
    queue(&db, Locator::Tags).await;
    let person = m.jobs.with.session().await.unwrap();
    assert!(person.try_lock("rebuild:tags").await.unwrap());
    let started = with_go_ahead(&db, step(&mut m, again)).await;
    assert_eq!(started, Some("locators"));
    assert_eq!(rebuilds(&db, Locator::Tags).await, ["done", "queued"]);
    let both = [Locator::ByTime, Locator::IdIndex];
    for tbl in both {
        mark(&db, tbl).await;
    }
    let (started, _) = with_go_ahead(&db, until_idle(&mut m, again + TICK_MS)).await;
    assert!(started.contains(&"marked_days"), "{started:?}");
    // Many times the minute after a lock that is taken, and before the hour after a failure.
    let (later, _) = with_go_ahead(&db, until_idle(&mut m, again + HOUR_MS / 2)).await;
    for names in [started, later] {
        assert!(!names.contains(&"locators"), "{names:?}");
    }
    assert_eq!(marked(&db).await, [Locator::IdIndex]);

    person.unlock("rebuild:tags").await.unwrap();
    rename("RENAME TABLE id_index_away TO id_index").await;
    let (started, _) = with_go_ahead(&db, until_idle(&mut m, again + 2 * HOUR_MS)).await;
    let whole = started.iter().filter(|n| **n == "locators").count();
    assert_eq!(whole, 2, "{started:?}");
    assert_eq!(unfound(&db).await, 0);
    assert_eq!(marked(&db).await, []);
}

// Property: a rebuild that failed waits an hour, but not once a damaged part has left its table: then it goes at the next
// tick, also when it had begun before the part left and failed after it. With no other part gone, the one after it waits
// its hour again. Source of truth: the starts of the job, and the events with no row in `id_index`.
#[tokio::test]
async fn a_rebuild_goes_on_once_a_damaged_part_is_out() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    Box::pin(import(&db, [block(&synthetic_at(5, JANUARY))])).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    let (_, mut now) = with_go_ahead(&db, until_idle(&mut m, NOW)).await;

    // Without the table each run fails, as on a part that no read can take.
    lose_id_index(&db).await;
    let rename = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    rename("RENAME TABLE id_index TO id_index_away").await;
    queue(&db, Locator::IdIndex).await;
    for part_leaves in ["after the end", "in the run", "never"] {
        ended(&mut m).await;
        with_go_ahead(&db, m.tick(at(now))).await;
        assert_eq!(running(&m), ["locators"], "{part_leaves}");
        now += TICK_MS;
        if part_leaves == "in the run" {
            m.jobs.part_is_out(now);
        }
        ended(&mut m).await;
        if part_leaves == "after the end" {
            m.jobs.reap(now).await;
            m.jobs.part_is_out(now);
        }
    }
    let early = with_go_ahead(&db, step(&mut m, now)).await;
    assert_ne!(early, Some("locators"));
    m.jobs.part_is_out(now);
    rename("RENAME TABLE id_index_away TO id_index").await;
    let (started, _) = with_go_ahead(&db, until_idle(&mut m, now + TICK_MS)).await;
    assert!(started.contains(&"locators"), "{started:?}");
    assert_eq!(unfound(&db).await, 0);
}

// maintain::marked_days_close. Property: the mark of an insert day stays while bulk work has no go-ahead; then one run
// gives the locator the rows of the day and removes the mark, before the whole rebuild of another locator starts. When
// the chain marks the day again and again, the compaction and the scrub of a week later still run. A live that is late
// holds the whole rebuild, not that of the day. Source of truth: docs/spec/code.md#maintain-jobs,
// docs/spec/flow.md#jobs-wait, docs/spec/data.md#locators, the rows of `marked_day`, and a count of `events` against
// `id_index`.
#[tokio::test]
async fn marked_days_close() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    events(&db, JANUARY, 5).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    let (_, now) = with_go_ahead(&db, until_idle(&mut m, NOW)).await;

    lose_id_index(&db).await;
    let both = [Locator::IdIndex, Locator::Tags];
    for tbl in both {
        mark(&db, tbl).await;
    }
    collect(&db, 0, Bulk::Pause, NOW).await;
    let (started, now) = until_idle(&mut m, now).await;
    assert!(started.is_empty(), "{started:?}");
    assert_eq!(marked(&db).await, both);
    queue(&db, Locator::ByTime).await;
    let (started, now) = with_go_ahead(&db, until_idle(&mut m, now)).await;
    assert_eq!(started, ["marked_days", "locators"]);
    assert_eq!(marked(&db).await, []);
    assert_eq!(unfound(&db).await, 0);

    lose_id_index(&db).await;
    mark(&db, Locator::IdIndex).await;
    queue(&db, Locator::ByTime).await;
    let now = now + MINUTE_MS;
    let (started, now) = beside_live(&db, true, until_idle(&mut m, now)).await;
    assert_eq!(started, ["marked_days"]);
    assert_eq!(unfound(&db).await, 0);
    let (started, _) = with_go_ahead(&db, until_idle(&mut m, now)).await;
    assert_eq!(started, ["locators"]);

    let mut now = (TODAY + 7) * DAY_MS + QUIET_MS;
    let started = with_go_ahead(&db, async {
        let mut names = Vec::new();
        while names.last() != Some(&"scrub") {
            mark(&db, Locator::ByTime).await;
            names.push(step(&mut m, now).await.unwrap());
            now += TICK_MS;
        }
        names
    });
    assert_eq!(
        started.await,
        [
            "relay_map",
            "keep",
            "marked_days",
            "monthly",
            "compaction",
            "scrub"
        ]
    );
}

// maintain::daily_jobs. Property: a maintain that starts at 08:54 UTC runs each daily job and the weekly scrub at once:
// the relay map with one alias is loaded, the part snapshot written and the old weeks of `by_arrival` gone. Over the 24
// h after it, each daily job runs once, at 03:00 UTC, and the scrub not: the part snapshot is replaced in one
// transaction, and the relay map, which has no change, is not loaded again. The job of the statistics runs at 00:15
// UTC, once, for the checks of the insert day that ended, and after it the rebuilds of the statistics tables, which
// have no row yet. At its next check it writes the headlines of this first day, which the rebuilds opened. Source of
// truth: docs/spec/code.md#maintain-jobs, docs/spec/statistics.md#day-job (the times) and #headline-log,
// the `xmin` of the rows of
// `part_snapshot`, `invariant_day`, the `SYSTEM RELOAD DICTIONARY` statements of `system.query_log`.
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
    clean_stop(&db).await;
    events(&db, JANUARY, 10).await;
    let checked_days = async || -> Vec<i32> {
        let sql = "SELECT DISTINCT ins FROM invariant_day";
        let rows = db.postgres().query(sql, &[]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    const RELOAD: &str = "startsWith(query, 'SYSTEM RELOAD DICTIONARY')";

    let old = "INSERT INTO by_arrival VALUES (1, 'aaaaaaaa', 1, 1, 'aaaa')";
    db.clickhouse().query(old).execute().await.unwrap();

    let mut m = working(&db, no_target()).await;
    let (started, _) = until_idle(&mut m, NOW).await;
    assert_eq!(
        started,
        ["relay_map", "keep", "monthly", "compaction", "scrub"]
    );
    let arrivals = "SELECT countIf(epoch = 1), uniqExact(id8) FROM by_arrival";
    let arrivals: (u64, u64) = db.clickhouse().query(arrivals).fetch_one().await.unwrap();
    assert_eq!(arrivals, (0, 10));
    assert_eq!(logged(&db, RELOAD).await.len(), 1);
    let first = snapshots(&db).await;
    assert_eq!(first.len(), 1);
    assert_eq!(checked_days().await, Vec::<i32>::new());

    events(&db, FEBRUARY, 10).await;
    let midnight = (TODAY + 1) * DAY_MS;
    let mut daily = Vec::new();
    let minutes = [
        -900, -600, -300, -1, 0, 14, 15, 16, 19, 20, 60, 120, 179, 180, 181, 300, 530,
    ];
    for minute in minutes {
        for name in until_idle(&mut m, midnight + minute * MINUTE_MS).await.0 {
            daily.push((minute, name));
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
        [
            (15, "statistics"),
            (15, "rebuilds"),
            (20, "statistics"),
            (180, "relay_map"),
            (180, "keep"),
            (180, "monthly"),
            (180, "compaction")
        ]
    );
    assert_eq!(logged(&db, RELOAD).await.len(), 1);
}

// Property: a refetch that waits runs in steps, one at a tick and beside the other jobs: it goes on while the bulk work
// pauses, no job after it is held back, and with no refetch it is no job of the status row. The record is empty, so its
// job ends at its first step; one with a row in `refetch` goes on until the row is gone. Source of truth:
// docs/spec/code.md#maintain-jobs, and the `job` rows by SQL.
#[tokio::test]
async fn a_refetch_goes_in_steps() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let mut m = working(&db, no_target()).await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let (started, now) = until_idle(&mut m, NOW).await;
    assert!(!started.contains(&"refetch"), "{started:?}");
    assert!(next(&db).await.iter().all(|(job, _)| job != "refetch"));
    db.postgres()
        .batch_execute(
            r#"INSERT INTO job (name, args, state) VALUES ('refetch:7', '{"level":"full","since":0}', 'queued');
               INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source)
                 VALUES ('wss://r1', 1, 'clearnet', 'active', now(), now(), 'operator');
               INSERT INTO refetch (job, id, relays) SELECT j.id, decode(repeat('ab', 32), 'hex'), ARRAY[r.id] FROM relay r, job j WHERE j.name = 'refetch:7'"#,
        )
        .await
        .unwrap();
    let state = async || -> String {
        let sql = "SELECT state FROM job WHERE name = 'refetch:7'";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    for n in 0..3 {
        assert_eq!(step(&mut m, now + n * TICK_MS).await, Some("refetch"));
        assert_eq!(state().await, "running");
    }
    db.postgres()
        .batch_execute("DELETE FROM refetch")
        .await
        .unwrap();
    assert_eq!(step(&mut m, now + 3 * TICK_MS).await, Some("refetch"));
    assert_eq!(state().await, "done");
    assert_eq!(step(&mut m, now + 4 * TICK_MS).await, None);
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
    let all = [
        "relay_map",
        "keep",
        "backup",
        "monthly",
        "compaction",
        "scrub",
    ];
    assert_eq!(started, all);
    // The tick that took the result of the backup, the third one started, is 30 s after the first.
    let failed = NOW + 3 * TICK_MS;
    let due = |rows: Vec<(String, i64)>| rows.into_iter().find(|(j, _)| j == "backup").unwrap().1;
    assert_eq!(due(next(&db).await), failed + HOUR_MS);
    let row = stored_row(&db, "BackupLate").await;
    assert_eq!(row.state, alert_state::State::Resolved);
    assert!(after < failed + HOUR_MS);
    let again = failed + HOUR_MS;
    assert_eq!(step(&mut m, again - TICK_MS).await, None);
    assert_eq!(step(&mut m, again).await, Some("backup"));
}

// Property: each start of a job is counted beside its last run that ended, whose wrong rows stay, until a run ends or
// maintain stops clean: so the count less one is how often maintain was killed in it. Source of truth: the rows written
// here, docs/spec/code.md#maintain-jobs.
#[tokio::test]
async fn starts_count_the_kills() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let m = working(&db, no_target()).await;
    let with = Arc::clone(&m.jobs.with);
    let session = with.session().await.unwrap();
    let job = TABLE.iter().find(|job| job.name == "statistics").unwrap();
    let row = async || session.position(&job.row()).await.unwrap().unwrap();
    begin(&session, job).await.unwrap();
    assert_eq!(row().await, json!({ "starts": 1 }));

    let end = Ran {
        started_ms: NOW,
        end: End::Scrubbed(3),
    }
    .row();
    session.set_position(&job.row(), &end).await.unwrap();
    for starts in 1..=3 {
        begin(&session, job).await.unwrap();
        let row = row().await;
        assert_eq!(row["starts"], json!(starts));
        assert_eq!(Last::of_row(&row), Last::of_row(&end));
    }
    with.uncount(&[job.row()]).await;
    assert_eq!(row().await, end);
}

// Property: the starts of runs that were killed count no more once nothing is left of their work, as after a
// `bigbrotr rebuild` of a person, so `DerivedLag` ends though no run of the job does. Source of truth: the starts written
// here, docs/spec/code.md#maintain-jobs.
#[tokio::test]
async fn starts_end_with_their_work() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let mut m = working(&db, no_target()).await;
    let (_, after) = until_idle(&mut m, NOW).await;
    let session = m.jobs.with.session().await.unwrap();
    let jobs = ["statistics", "rebuilds"].map(|name| TABLE.iter().find(|job| job.name == name));
    for job in jobs.iter().flatten() {
        begin(&session, job).await.unwrap();
        begin(&session, job).await.unwrap();
    }
    let (started, _) = until_idle(&mut m, after + 5 * MINUTE_MS).await;
    for job in jobs.iter().flatten() {
        assert!(!started.contains(&job.name), "{started:?}");
        let row = session.position(&job.row()).await.unwrap().unwrap();
        assert_eq!(row[STARTS], Value::Null, "{row}");
    }
}

// Property: a wrong row in the weekly scrub raises `ScrubFailed` at the tick after it, and a maintain that starts again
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
    assert!(started.is_empty(), "{started:?}");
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
    assert_eq!(
        started,
        ["relay_map", "keep", "monthly", "compaction", "scrub"]
    );
    assert_eq!(snapshots(&db).await, Vec::<String>::new());
    job.unlock("maintain:heavy").await.unwrap();

    let (started, after) = until_idle(&mut first, after).await;
    assert_eq!(started, ["monthly", "compaction", "scrub"]);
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
// closed days; at once for a job that waits for work; a job that never ran or missed its day is due at once; a run that
// is not done, at the time that it gave;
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
            no_room: None,
        })
    };
    for (every, last, now, expected) in [
        (Every::Days(1), None, minute(179), minute(180 - 1440)),
        (Every::Days(1), None, minute(180), minute(180)),
        (
            Every::Days(1),
            ran(minute(180)),
            minute(180),
            minute(180 + 1440),
        ),
        (
            Every::Days(1),
            ran(minute(180) - 1),
            minute(179),
            minute(180),
        ),
        (
            Every::Days(1),
            ran(minute(180) - 1),
            minute(180),
            minute(180),
        ),
        (
            Every::Days(1),
            ran(minute(-3000)),
            minute(100),
            minute(180 - 1440),
        ),
        (Every::Checks, None, minute(14), minute(15)),
        (Every::Checks, None, minute(15), minute(15)),
        (Every::Checks, ran(minute(15)), minute(16), minute(20)),
        (Every::Checks, ran(minute(-2)), minute(4), minute(15)),
        (Every::Checks, ran(minute(1438)), minute(1439), minute(1443)),
        (Every::Needed, None, minute(14), minute(14)),
        (Every::Needed, ran(minute(14)), minute(14), minute(14)),
        (
            Every::Days(1),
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
            Every::Days(1),
            ran(minute(260)),
            minute(200),
            minute(180 + 1440),
        ),
        (
            Every::Days(1),
            ran(minute(260) + 1),
            minute(200),
            minute(180),
        ),
        // A weekly job keeps its day: a run at 14:00 is due again at the hour of the same day of the next week.
        (Every::Days(7), None, minute(179), minute(180 - 1440)),
        (
            Every::Days(7),
            ran(minute(840)),
            minute(900),
            minute(180 + 7 * 1440),
        ),
        (
            Every::Days(7),
            ran(minute(840 - 6 * 1440)),
            minute(900),
            minute(180 + 1440),
        ),
        (
            Every::Days(7),
            ran(minute(840 - 7 * 1440)),
            minute(179),
            minute(180),
        ),
        (
            Every::Days(7),
            ran(minute(840 - 9 * 1440)),
            minute(179),
            minute(180 - 1440),
        ),
    ] {
        assert_eq!(
            due(every, last, now, QUIET_MS),
            expected,
            "{every:?} {last:?} {now}"
        );
    }
    // Another quiet hour, 03:00 at 9 h east of UTC: a day job waits for it, and the checks do not know it.
    let night = QuietHour::parse("03:00+09:00").unwrap().utc_ms();
    for (every, last, now, expected) in [
        (
            Every::Days(1),
            ran(minute(1080)),
            minute(1081),
            minute(1080 + 1440),
        ),
        (
            Every::Days(1),
            ran(minute(1079)),
            minute(1080),
            minute(1080),
        ),
        (
            Every::Days(1),
            ran(minute(1080 - 1440)),
            minute(180),
            minute(1080),
        ),
        (Every::Checks, None, minute(14), minute(15)),
    ] {
        assert_eq!(
            due(every, last, now, night),
            expected,
            "{every:?} {last:?} {now}"
        );
    }
    for every in [Every::Days(1), Every::Checks, Every::Needed] {
        let last = Some(Last {
            started_ms: minute(1),
            again_at_ms: Some(minute(7)),
            bad: None,
            no_room: None,
        });
        assert_eq!(due(every, last, minute(500), QUIET_MS), minute(7));
        // A run that began at the right time and failed while the clock was ahead.
        let last = last.map(|l| Last {
            again_at_ms: Some(minute(365 * 1440)),
            ..l
        });
        assert!(due(every, last, minute(500), QUIET_MS) <= minute(500));
    }
}

/// 2027-06-01 00:00 UTC, and minutes after it.
const JUNE: i64 = 1_811_808_000_000;

/// A block of `events`, each seen on `relay`.
fn seen(events: &[Event], relay: RelayId) -> Block {
    let mut block = block(events);
    for e in events {
        block.push_sighting(ImportSighting {
            id: e.id,
            created_at: e.created_at,
            kind: e.kind,
            relay,
            method: Method::Import,
            access: Access::Anon,
            first_seen_ms: i64::try_from(e.created_at).unwrap() * 1000,
        });
    }
    block
}

/// The number of the relay `name`.example.com.
async fn relay(db: &TempDb, name: &str) -> RelayId {
    let url = canonical(&format!("wss://{name}.example.com")).unwrap();
    db.store().relay_id(&url, "operator").await.unwrap()
}

/// The last insert day of each table of `tables` in `derived`.
async fn done(db: &TempDb, tables: &[&str]) -> Vec<i64> {
    let sql = "SELECT done_ins FROM derived WHERE tbl = ANY($1) ORDER BY tbl";
    let rows = db.postgres().query(sql, &[&tables]).await.unwrap();
    rows.iter().map(|r| i64::from(r.get::<_, i32>(0))).collect()
}

/// The months that `monthly:<table>` has run.
async fn months_of(db: &TempDb, table: &str) -> Vec<String> {
    let sql = "SELECT k FROM job, jsonb_object_keys(checkpoint) k WHERE name = $1 ORDER BY k";
    let name = format!("monthly:{table}");
    let rows = db.postgres().query(sql, &[&name]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// maintain::statistics_jobs. Property: with no `derived` row the day job checks the first closed day, 2027-05-31, at 00:15
// UTC, and the rebuilds then make the statistics tables; at its next check it writes the headlines of this day and ends
// it. On the next day the day job runs once, at 00:15, and brings the tables to 2027-06-01; at the checks after it
// nothing is due and no job of the tables runs. A day that an import holds open runs at the first
// check after its end, and on a day with no closed one the job does not run. The monthly runner computes May on
// 2027-06-02, the day on which 2027-06-01 is closed, and not on the day before, and the day job then writes the headlines
// of its tables; it and `keep` run once a day, at the hour for heavy jobs. The status row lists each job. Source of
// truth: docs/spec/statistics.md#day-job, #monthly (the times) and #headline-log, docs/spec/code.md#maintain-jobs,
// `derived` and the `job` rows read here.
#[tokio::test]
async fn statistics_jobs() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let may = u64::try_from(JUNE / 1000).unwrap() - 20 * 86_400;
    let day = |n: i64| JUNE + n * DAY_MS;
    let bring = async |from: u64, at_ms: i64| {
        let events = synthetic_at(5, may + from);
        Box::pin(import_at(&db, at_ms, [seen(&events, relay)])).await;
    };
    bring(0, day(-1) + 12 * HOUR_MS).await;

    let mut m = working(&db, no_target()).await;
    until_idle(&mut m, day(-1) + 13 * HOUR_MS).await;
    let ours = ["statistics", "rebuilds", "monthly", "keep"];
    // The starts of the four jobs at these minutes after `from`.
    let watch = async |m: &mut Maintain<'_>, from: i64, minutes: &[i64]| {
        let mut starts = Vec::new();
        for &minute in minutes {
            let (names, _) = until_idle(m, from + minute * MINUTE_MS).await;
            let names = names.into_iter().filter(|n| ours.contains(n));
            starts.extend(names.map(|n| (minute, n)));
        }
        starts
    };
    let minutes = [0, 14, 15, 20, 60, 179, 180, 185, 300, 1430];
    let tables = ["relay_day", "kind_day", "current"];
    let first = watch(&mut m, JUNE, &minutes).await;
    let hour = [(180, "keep"), (180, "monthly")];
    let made = [(15, "statistics"), (15, "rebuilds"), (20, "statistics")];
    assert_eq!(first, [&made[..], &hour].concat());
    let of_first = "SELECT toInt64(min(insert_day)), toInt64(max(insert_day)) FROM headline_log";
    let of_first: (i64, i64) = db.clickhouse().query(of_first).fetch_one().await.unwrap();
    assert_eq!(of_first, (JUNE / DAY_MS - 1, JUNE / DAY_MS - 1));
    assert_eq!(done(&db, &tables).await, [JUNE / DAY_MS - 1; 3]);
    assert_eq!(months_of(&db, "overlap").await, Vec::<String>::new());

    bring(100, day(0) + 12 * HOUR_MS).await;
    let second = watch(&mut m, day(1), &minutes).await;
    let of_months = (185, "statistics");
    assert_eq!(
        second,
        [&[(15, "statistics")][..], &hour, &[of_months]].concat()
    );
    assert_eq!(done(&db, &tables).await, [JUNE / DAY_MS; 3]);
    for table in ["overlap", "replication_month", "author_volume_month"] {
        assert_eq!(months_of(&db, table).await, ["202705"], "{table}");
    }

    // An import that writes on 2027-06-02 and ends on the next day, at 00:22.
    let start = Checkpoint::new();
    let writer = db.store().import(NonZeroU16::MIN, &start).await.unwrap();
    let writer = writer.with_clock(Arc::new(Manual::new(day(1) + 23 * HOUR_MS)));
    let late = seen(&synthetic_at(5, may + 200), relay);
    Box::pin(writer.block(late, |_| Checkpoint::new()))
        .await
        .unwrap();
    assert_eq!(watch(&mut m, day(2), &[0, 15, 20]).await, []);
    writer.finish().await.unwrap();
    let third = watch(&mut m, day(2), &[23, 25, 30, 60]).await;
    assert_eq!(third, [(25, "statistics")]);
    assert_eq!(done(&db, &tables).await, [JUNE / DAY_MS + 1; 3]);

    let listed: Vec<String> = next(&db).await.into_iter().map(|(job, _)| job).collect();
    for job in ours {
        assert!(listed.iter().any(|l| l == job), "{job}: {listed:?}");
    }
}

// maintain::a_failed_month_holds_back_no_other. Property: of three months that wait, the oldest fails for one table at each
// try: the other two are made at once, one run after the other, and not one in each hour, and `status` names the month that
// failed with a try in an hour. Source of truth: docs/spec/statistics.md#monthly, the constraint and the months here.
#[tokio::test]
async fn a_failed_month_holds_back_no_other() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let day = |n: i64| JUNE + n * DAY_MS;
    let bring = async |days: i64, at_ms: i64| {
        let from = u64::try_from(day(-days) / 1000).unwrap();
        let block = seen(&synthetic_at(5, from), relay);
        Box::pin(import_at(&db, at_ms, [block])).await;
    };
    bring(20, day(-1) + 12 * HOUR_MS).await;
    let mut m = working(&db, no_target()).await;
    until_idle(&mut m, day(0) + 15 * MINUTE_MS).await;
    // days of January, February and March, after the rebuild that counted every month that had ended
    for days in [140, 110, 80] {
        bring(days, day(0) + 12 * HOUR_MS).await;
    }
    let none = "ALTER TABLE author_volume_month ADD CONSTRAINT none CHECK month != '2027-01-01'";
    db.clickhouse().query(none).execute().await.unwrap();
    until_idle(&mut m, day(1) + 15 * MINUTE_MS).await;
    let hour = day(1) + 3 * HOUR_MS;
    // until the next try is not one of the next ticks
    let mut now = hour;
    let failed = loop {
        (_, now) = until_idle(&mut m, now).await;
        let failed = status(&db).await.fields["failed"].clone();
        let failed: Vec<FailedTable> = serde_json::from_value(failed).unwrap();
        if failed
            .iter()
            .all(|f| f.next_ms.is_some_and(|next| next > now))
        {
            break failed;
        }
        assert!(now < hour + HOUR_MS / 2, "{failed:?}");
    };
    let made = months_of(&db, "author_volume_month").await;
    assert_eq!(made, ["202702", "202703", "202705"]);
    let [failed] = &failed[..] else {
        panic!("{failed:?}");
    };
    assert_eq!(
        (&*failed.table, &failed.months[..]),
        ("author_volume_month", &["2027-01".to_owned()][..])
    );
    assert!(failed.next_ms.unwrap() <= now + HOUR_MS, "{failed:?}");
}

// maintain::month_end_waits_for_space. Property: when the disk has no room for the run of a table at a month end, that run
// does not start and its table stays as it is; `status` names the table, the space that it needs, 110 B for each of the
// three rows of the lists, and what is missing up to the history guard, also when another table fails in the same run; the
// job is due again an hour later. With room the run works, and `status` names nothing. Source of truth: docs/spec/statistics.md#lists-once and docs/spec/flow.md#disk
// (5/3 of `disk_free_min`), `derived`.
#[tokio::test]
async fn month_end_waits_for_space() {
    static MONTHLY: [Job; 1] = [daily("monthly", Work::Monthly)];
    let db = TempDb::new().await;
    admin(&db, 0).await;
    // The day on which May ended, and the one before it as the last run of the table.
    let day = JUNE / DAY_MS;
    let row = |table: &str, done: i64| {
        format!(
            "INSERT INTO derived (tbl, done_ins, epoch, canon, state, updated) VALUES ('{table}', {done}, 1, 1, 'ok', now());"
        )
    };
    let table = whole::TABLES.into_iter().find(|t| t.name == "author_dist");
    let reads = table.unwrap().reads.iter().map(|read| row(read, day));
    let rows = reads.chain([
        row("author_dist", day - 1),
        row("author_day", day),
        row("author_cohort", day - 1),
    ]);
    let rows: String = rows.collect();
    db.postgres().batch_execute(&rows).await.unwrap();
    let rename = async |from: &str, to: &str| {
        let sql = format!("RENAME TABLE {from} TO {to}");
        db.clickhouse().query(&sql).execute().await.unwrap();
    };
    // The run of `author_cohort` reads it.
    rename("author_day", "away").await;
    let lists = "INSERT INTO list_span SELECT 3, toFixedString(if(number = 0, '', toString(number)), 32), \
                 toFixedString('a', 32), 1, toFixedString('l', 32), 18446744073709551615, 1, 1, 1, 0 FROM numbers(3)";
    db.clickhouse().query(lists).execute().await.unwrap();
    let state = async || status(&db).await.fields["waits_for_space"].clone();

    let _lock = db.store().collect_lock().await.unwrap();
    // 3 EB: more than any disk of a test.
    let min = 3_000_000_000_000_000_000;
    let mut m = with_files(&db, Files::BINARY, DiskFreeMin::Bytes(min)).await;
    m.jobs.table = &MONTHLY;
    let (started, now) = until_idle_with(&db, &mut m, JUNE + DAY_MS + 3 * HOUR_MS).await;
    assert_eq!(started, ["monthly"]);
    let total: u64 = (db.clickhouse())
        .query("SELECT max(total_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    let wait = state().await;
    assert_eq!(
        (&wait["table"], &wait["need_bytes"]),
        (&json!("author_dist"), &json!(330))
    );
    let guard = min / 3 * 5 + 330;
    let missing = wait["missing_free_bytes"].as_u64().unwrap();
    assert!((guard - total..=guard).contains(&missing), "{wait}");
    let (_, again) = next(&db).await.remove(0);
    assert!(again > now && again <= now + HOUR_MS, "{again}");
    assert_eq!(done(&db, &["author_dist"]).await, [day - 1]);

    rename("away", "author_day").await;
    let with = Arc::get_mut(&mut m.jobs.with).unwrap();
    with.config.disk_free_min = DiskFreeMin::Bytes(1);
    let (started, _) = until_idle_with(&db, &mut m, again).await;
    assert_eq!(started, ["monthly"]);
    assert_eq!(done(&db, &["author_dist"]).await, [day]);
    assert_eq!(state().await, json!(null));
    let mutual = "SELECT sum(authors) FROM author_dist WHERE metric = 'mutual'";
    let follows: u64 = db.clickhouse().query(mutual).fetch_one().await.unwrap();
    assert_eq!(follows, 2);
}

/// A kind 3 list of the test key `author` that names the test keys `follows`.
fn list(author: usize, created_at: u64, follows: &[usize]) -> Event {
    let keys = keys();
    let of = |key: usize| hex::encode(keys[key].x_only_public_key().0.to_byte_array());
    let tags = follows
        .iter()
        .map(|&key| vec!["p".to_owned(), of(key)])
        .collect();
    signed(&keys[author], created_at, Kind(3), tags, String::new())
}

/// The ranking from the test key `seed`, with room for every graph of a test.
fn seed(seed: usize) -> View {
    View {
        seeds: vec![PubKey(keys()[seed].x_only_public_key().0.to_byte_array())],
        publish: None,
        bound: 1 << 30,
        threads: NonZeroUsize::MIN,
        stop: Stop::RUN,
    }
}

// maintain::the_last_word_on_the_ranking_stands. Property: until this maintain has read the runs, as while a `migrate`
// holds the schema lock, the status row keeps what the last one said of the ranking, a run in force too; then it says what
// the runs say. With no seeds it says nothing. Source of truth: docs/spec/api.md#res-meta; the row written here, and a
// record with no run.
#[tokio::test]
async fn the_last_word_on_the_ranking_stands() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let last = json!({ "run": 412, "as_of": "2027-06-01", "passes": 84, "converged": true });
    let said =
        json!({ "state": "ready", "in_force": 412, "last": last, "over": null, "due_ms": null });
    let before = RoleStatus {
        role: Role::Maintain,
        at: at(NOW - TICK_MS),
        state: State::Idle,
        since: at(NOW - DAY_MS),
        fields: [("rank".to_owned(), said.clone())].into_iter().collect(),
    };
    role_status::upsert(db.postgres(), &before).await.unwrap();
    let migrate = "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
                   INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())";
    db.postgres().batch_execute(migrate).await.unwrap();
    let mut m = with_table(&db, &no_target(), &[], 1).await;
    let shown = async |m: &mut Maintain<'_>, seeds: Option<View>, now: i64| {
        Arc::get_mut(&mut m.jobs.with).unwrap().rank = seeds;
        m.tick(at(now)).await;
        status(&db).await.fields["rank"].clone()
    };
    assert_eq!(shown(&mut m, Some(seed(0)), NOW).await, said);
    assert_eq!(shown(&mut m, None, NOW + TICK_MS).await, Value::Null);
    let done =
        "DELETE FROM migration_announce; SELECT pg_advisory_unlock(x'62626d6967726174'::bigint)";
    db.postgres().batch_execute(done).await.unwrap();
    let read = json!({ "state": "no_converged_run", "in_force": null, "last": null, "over": null, "due_ms": null });
    let now = NOW + 2 * TICK_MS;
    assert_eq!(shown(&mut m, Some(seed(0)), now).await, read);
}

/// `working` at `now` with the day job, the ranking and its signing alone, and with only the two tables that a run of the
/// ranking reads, whole up to the last closed insert day: the other tables would cost the test most of its time.
async fn ranking_alone(db: &TempDb, now: i64) -> Maintain<'_> {
    let url = db.postgres_url();
    let mut m = maintain(db, &url, courier(None, None)).await;
    let jobs = TABLE
        .into_iter()
        .filter(|job| ["statistics", "rank", "nip85"].contains(&job.name));
    m.jobs = Jobs::new(
        jobs.collect::<Vec<Job>>().leak(),
        db.store_as(&name(db)).await,
        url,
        checked(),
        no_target(),
        Settings::default(),
    );
    graph_tables(&m.jobs.with, now).await;
    m
}

// maintain::a_broken_run_is_dropped. Property: a run of the ranking that lost a part on disk is dropped whole at the
// next tick, its follows too, with one line in the log that names it. The same tick says `computed_anew`, never the run
// that is gone, and no time while no look has found a new run due. The next look of the job starts it, not the quiet
// hour, and says since when; then it is in force. Source of truth: docs/spec/data.md#unclean-stop, step 2, and
// docs/spec/statistics.md#rank ("The job"); the part cut here on the disk of the engine.
#[tokio::test]
async fn a_broken_run_is_dropped() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let day = |n: i64| JUNE + n * DAY_MS;
    let follows = list(0, u64::try_from(day(-1) / 1000).unwrap(), &[1, 2]);
    let written = import_at(&db, day(-1) + 12 * HOUR_MS, [seen(&[follows], relay)]);
    Box::pin(written).await;
    let mut m = ranking_alone(&db, day(0) + MINUTE_MS).await;
    m.boot_id = Some("a".to_owned());
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(seed(0));
    let shown = async || -> RankStatus {
        serde_json::from_value(status(&db).await.fields["rank"].clone()).unwrap()
    };
    let runs = async |table: &str| -> Vec<u32> {
        let sql = format!("SELECT DISTINCT run FROM {table} ORDER BY run");
        db.clickhouse().query(&sql).fetch_all().await.unwrap()
    };
    let looked = day(0) + 15 * MINUTE_MS;
    let (started, _) = until_idle(&mut m, looked).await;
    assert!(started.contains(&"rank"), "{started:?}");
    let before = shown().await;
    assert_eq!(
        (before.state, before.in_force),
        (RankSurface::Ready, Some(1))
    );

    break_a_part(&db, "rank").await;
    m.boot_id = Some("b".to_owned());
    log_lines();
    let now = looked + 2 * MINUTE_MS;
    assert_eq!(step(&mut m, now).await, None);
    let lost = shown().await;
    assert_eq!(
        (lost.state, lost.in_force, lost.due_ms),
        (RankSurface::ComputedAnew, None, None)
    );
    assert_eq!(lost.last.unwrap().run, 1);
    assert_eq!(
        (runs("rank").await, runs("rank_edges").await),
        (vec![], vec![])
    );
    assert_eq!(runs("rank_runs").await, [1]);
    assert_eq!(step(&mut m, now + TICK_MS).await, None);
    let said = log_lines();
    let said: Vec<&String> = said
        .iter()
        .filter(|l| l.contains("dropped whole"))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("runs={\"1\"}"), "{said:?}");

    let next = now + 5 * MINUTE_MS;
    assert_eq!(step(&mut m, next).await, Some("rank"));
    assert_eq!(shown().await.due_ms, Some(next));
    assert_eq!(step(&mut m, next + TICK_MS).await, None);
    let after = shown().await;
    assert_eq!(
        (after.state, after.in_force, after.due_ms),
        (RankSurface::Ready, Some(2), None)
    );
    assert_eq!(
        (runs("rank").await, runs("rank_edges").await),
        (vec![2], vec![2])
    );
}

/// Makes the tables that a run of the ranking reads whole up to the last insert day that is closed at `now`. The rebuild
/// also counts that day for what it does not write, here its checks alone, so the day job has nothing left to do for it.
async fn graph_tables(with: &With, now: i64) {
    let reads = ["list_span", "author_kind", "author_counts"];
    let made = rebuild::run(
        with.job(&with.store),
        &reads,
        Removed::Keep,
        at(now),
        with.k(),
    );
    let made = Box::pin(made).await.unwrap().unwrap();
    assert!(made.failed.is_empty() && made.beside.is_empty(), "{made:?}");
    assert!(
        day::closed_days(&with.store, at(now))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!day::due(with.job(&with.store), at(now)).await.unwrap());
}

// maintain::backup_between_steps_of_the_ranking. Property: a backup that becomes due while the ranking runs starts beside
// it and goes between two of its steps: the followed keys of the graph were written before the first `BACKUP`, no
// statement of the run writes until the last one has ended, and the scores and the keys of the run come after it. The
// run goes on where it was and ends whole. Sources of truth: the statements of maintain in the log of the engine with
// their times, the rows of `rank_runs` and `rank`, and the manifest at the target.
#[tokio::test]
async fn backup_between_steps_of_the_ranking() {
    const JOBS: &[Job] = &[
        Job {
            every: Every::Checks,
            turns: true,
            ..daily("rank", Work::Rank)
        },
        daily("backup", Work::Backup),
    ];
    let db = TempDb::new().await;
    let s3 = s3(&db).await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let follows = list(0, u64::try_from(JUNE / 1000).unwrap() - 1, &[1, 2]);
    Box::pin(import_at(&db, JUNE - DAY_MS, [seen(&[follows], relay)])).await;
    let now = JUNE + 4 * HOUR_MS;
    let mut m = with_table(&db, &s3.facts, JOBS, 1).await;
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(seed(0));
    graph_tables(&m.jobs.with, now).await;

    let with = Arc::clone(&m.jobs.with);
    let mut turn = with.turns.take().await;
    m.tick(at(now)).await;
    assert_eq!(running(&m), ["rank"]);
    // The first that asks for a turn gets it, so this loop lets the run do one step at a time.
    let ch = db.clickhouse();
    let targets = "SELECT count() FROM rank_targets";
    let turn = within("the followed keys", async {
        while ch.query(targets).fetch_one::<u64>().await.unwrap() == 0 {
            drop(turn);
            turn = with.turns.take().await;
        }
        turn
    })
    .await;
    m.tick(at(now + TICK_MS)).await;
    assert_eq!(running(&m), ["rank", "backup"]);
    drop(turn);
    ended(&mut m).await;

    let heavy = logged(&db, HEAVY).await;
    let (backups, others): (Vec<_>, Vec<_>) = heavy.iter().partition(|h| h.0 == "Backup");
    let first = backups.iter().map(|h| h.1).min().unwrap();
    let last = backups.iter().map(|h| h.2).max().unwrap();
    let apart = others.iter().all(|h| h.2 <= first || h.1 >= last);
    assert!(apart, "{heavy:?}");
    let of = |table: &str| format!("query_kind = 'Insert' AND query LIKE '%INSERT INTO {table}%'");
    for (table, is_before) in [
        ("rank_targets_slice", true),
        ("rank_scores ", false),
        ("rank_slice", false),
    ] {
        let fills = logged(&db, &of(table)).await;
        assert_eq!(fills.len(), 1, "{table}: {fills:?}");
        let before = fills[0].2 <= first;
        assert_eq!(before, is_before, "{table}: {fills:?}, {heavy:?}");
    }
    let sql = "SELECT toUInt64(converged), assumeNotNull((SELECT count() FROM rank)) FROM rank_runs FINAL";
    let runs: Vec<(u64, u64)> = ch.query(sql).fetch_all().await.unwrap();
    assert_eq!(runs, [(1, 3)]);
    let ids = s3.target.children("backups").await.unwrap();
    assert_eq!(ids.len(), 1, "{ids:?}");
    let manifest = format!("backups/{}/BACKUP.json", ids[0]);
    assert!(s3.target.get(&manifest).await.unwrap().is_some());
    m.stop(at(now + HOUR_MS)).await;
    s3.clean().await;
}

// maintain::rank_daily_after_follow_span. Property: the ranking runs once for each closed insert day, after the step of
// the day in `list_span`, at the first check of the quiet hour; that of a view with no run, or with another bound, starts at the next check.
// No run starts while the governor says stop, and it starts when that ends. The status
// row says which run is in force, and with a bound below its graph the job loads nothing and the line of `status` has
// the nodes, the edges, the need and the bound. Without seeds it is no job. Source of truth:
// docs/spec/statistics.md#rank ("The job"), docs/spec/api.md#res-status (`maintain.rank`), docs/spec/cli.md#status; 4
// bytes an edge and 24 a node.
#[tokio::test]
async fn rank_daily_after_follow_span() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let day = |n: i64| JUNE + n * DAY_MS;
    let bring = async |event: Event, n: i64| {
        Box::pin(import_at(
            &db,
            day(n) + 12 * HOUR_MS,
            [seen(&[event], relay)],
        ))
        .await;
    };
    let second = |n: i64| u64::try_from(day(n) / 1000).unwrap();
    bring(list(0, second(-1), &[1, 2]), -1).await;

    let mut m = ranking_alone(&db, day(0) + MINUTE_MS).await;
    until_idle(&mut m, day(0) + MINUTE_MS).await;
    assert!(next(&db).await.iter().all(|(job, _)| job != "rank"));
    let with = Arc::get_mut(&mut m.jobs.with).unwrap();
    with.rank = Some(seed(0));
    let watch = async |m: &mut Maintain<'_>, from: i64| {
        let mut starts = Vec::new();
        // The check of minute 179 comes before the quiet hour, the next one 5 minutes later.
        for minute in [14, 15, 25, 179, 184, 1430] {
            let (names, _) = until_idle(m, from + minute * MINUTE_MS).await;
            starts.extend(names.into_iter().map(|name| (minute, name)));
        }
        starts
    };
    let runs = async || {
        let sql = "SELECT toInt64(as_of), toUInt64(nodes), edges FROM rank_runs FINAL ORDER BY run";
        let rows: Vec<(i64, u64, u64)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
        rows
    };
    assert_eq!(watch(&mut m, day(0)).await, [(15, "rank")]);
    let one = (day(-1) / DAY_MS, 3, 2);
    assert_eq!(runs().await, [one]);

    bring(list(1, second(0), &[0]), 0).await;
    let quiet = [(15, "statistics"), (184, "rank")];
    assert_eq!(watch(&mut m, day(1)).await, quiet);
    let two = (day(0) / DAY_MS, 3, 3);
    assert_eq!(runs().await, [one, two]);

    // The third day: the governor stops the bulk work at the quiet hour.
    bring(list(2, second(1), &[0]), 1).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let epoch = "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
                 VALUES ($1, 'live', now(), $2, 0, 1), ($1 + 1, 'bulk', now(), $2, 0, 1)";
    let today = i32::try_from(day(2) / DAY_MS).unwrap();
    db.postgres()
        .execute(epoch, &[&(NOW + 400 * DAY_MS), &today])
        .await
        .unwrap();
    let from = day(2) + 15 * MINUTE_MS;
    let started = with_go_ahead(&db, step(&mut m, from)).await;
    assert_eq!(started, Some("statistics"));
    let from = day(2) + 180 * MINUTE_MS;
    collect(&db, 0, Bulk::Stop, NOW).await;
    assert_eq!(step(&mut m, from + TICK_MS).await, None);
    assert_eq!(runs().await, [one, two]);
    let started = with_go_ahead(&db, step(&mut m, from + 2 * TICK_MS)).await;
    assert_eq!(started, Some("rank"));
    let three = (day(1) / DAY_MS, 3, 4);
    assert_eq!(runs().await, [one, two, three]);

    let shown = async |m: &mut Maintain<'_>, now: i64| -> RankStatus {
        ended(m).await;
        m.tick(at(now)).await;
        let fields = status(&db).await.fields;
        serde_json::from_value(fields["rank"].clone()).unwrap()
    };
    let last = RankRun {
        run: 3,
        as_of: "2027-06-02".to_owned(),
        passes: 0,
        converged: true,
    };
    let now = from + 3 * TICK_MS;
    let mut ready = shown(&mut m, now).await;
    ready.last.as_mut().unwrap().passes = 0;
    assert_eq!(
        ready,
        RankStatus {
            state: RankSurface::Ready,
            in_force: Some(3),
            last: Some(last),
            over: None,
            due_ms: None
        }
    );

    ended(&mut m).await;
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(View {
        bound: 87,
        ..seed(1)
    });
    let started = with_go_ahead(&db, until_idle(&mut m, now + 5 * MINUTE_MS))
        .await
        .0;
    assert_eq!(started, ["rank"]);
    let over = shown(&mut m, now + 6 * MINUTE_MS).await;
    assert_eq!(over.in_force, Some(3));
    let need = RankOver {
        as_of: "2027-06-02".to_owned(),
        nodes: 3,
        edges: 4,
        need_bytes: 88,
        bound_bytes: 87,
    };
    assert_eq!(over.over, Some(need));
    assert_eq!(runs().await.len(), 3);
}

// maintain::the_due_time_stands. Property: `due_ms` says since when a run of the ranking waits: from the first look that
// found it due, also after a run that failed, which is tried again an hour later, and after a restart of maintain; with
// the run in force it is gone. A run that failed is the state of the ranking, and it is in the list of the failed tables
// with its tries and the next one until a run is made. Source of truth: docs/spec/statistics.md#rank ("The job"), the times of the looks here.
#[tokio::test]
async fn the_due_time_stands() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let day = |n: i64| JUNE + n * DAY_MS;
    let follows = list(0, u64::try_from(day(-1) / 1000).unwrap(), &[1, 2]);
    let written = import_at(&db, day(-1) + 12 * HOUR_MS, [seen(&[follows], relay)]);
    Box::pin(written).await;
    let ranking = async |now: i64| {
        let mut m = ranking_alone(&db, now).await;
        Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(seed(0));
        m
    };
    let shown = async || -> (RankSurface, Option<i64>) {
        let rank = status(&db).await.fields["rank"].clone();
        let rank: RankStatus = serde_json::from_value(rank).unwrap();
        (rank.state, rank.due_ms)
    };
    let run = async |sql: &str| db.clickhouse().query(sql).execute().await.unwrap();
    let looked = day(0) + 15 * MINUTE_MS;
    let mut m = ranking(looked - MINUTE_MS).await;
    let (started, _) = until_idle(&mut m, looked).await;
    assert!(started.contains(&"rank"), "{started:?}");
    assert_eq!(shown().await, (RankSurface::Ready, None));

    // The keys go, and no run can write its follows.
    for sql in [
        "TRUNCATE TABLE rank",
        "TRUNCATE TABLE rank_edges",
        "RENAME TABLE rank_edges TO away",
    ] {
        run(sql).await;
    }
    m.jobs.lost_a_run();
    let due = looked + 10 * MINUTE_MS;
    // the runs that failed, each with the time from which it is tried again
    let failed = async || -> Vec<FailedTable> {
        serde_json::from_value(status(&db).await.fields["failed"].clone()).unwrap()
    };
    let waits = (RankSurface::Failed, Some(due));
    for (now, tries) in [(due, 1), (due + HOUR_MS + MINUTE_MS, 2)] {
        assert_eq!(step(&mut m, now).await, Some("rank"));
        // the tick that sees the failure
        assert_eq!(step(&mut m, now + TICK_MS).await, None);
        assert_eq!(shown().await, waits);
        let [failed] = &failed().await[..] else {
            panic!("the ranking alone failed");
        };
        assert_eq!((failed.table.as_str(), failed.tries), ("rank", tries));
        assert!(failed.next_ms.unwrap() > now + TICK_MS, "{failed:?}");
    }
    let start = due + 2 * HOUR_MS;
    m.stop(at(start)).await;
    unlock(m).await;
    let mut m = ranking(start).await;
    assert_eq!(step(&mut m, start).await, Some("rank"));
    assert_eq!(step(&mut m, start + TICK_MS).await, None);
    assert_eq!(shown().await, waits);

    run("RENAME TABLE away TO rank_edges").await;
    let again = start + HOUR_MS + MINUTE_MS;
    assert_eq!(step(&mut m, again).await, Some("rank"));
    assert_eq!(step(&mut m, again + TICK_MS).await, None);
    assert_eq!(shown().await, (RankSurface::Ready, None));
    assert_eq!(failed().await, []);
}

// maintain::statistics_after_a_restore (#2744). Property: a restore on a later day than its backup leaves each
// statistics table empty, with no day and in the state `rebuilding`. The day job comes first and writes into none of
// them, nothing into `headline_log`, and the ranking does not start: `status` says that it is computed anew, with the
// last run and none in force. The rebuilds then make each table of the whole record, and only then the ranking runs,
// before the quiet hour, and the log gets the rows of the last closed day, which these tables show; the next day has its
// rows too. The job tries the row of `deletion_log` at each check: it waits for `id_index`, which no job here builds. The
// marked events are not known before `deletion` is built: `prune --marked` is refused, and after it finds the one that is
// written here. Source of truth: docs/spec/statistics.md#rebuild (the row "a restore") and #headline-log,
// docs/spec/data.md#marked-level, the number of events and the list written here, a second rebuild of each table.
#[tokio::test]
async fn statistics_after_a_restore() {
    let day = |n: i64| JUNE + n * DAY_MS;
    let second = |n: i64| u64::try_from(day(n) / 1000).unwrap();
    let bring = async |db: &TempDb, relay: RelayId, n: i64, more: Vec<Event>| {
        let from = second(-20) + u64::try_from(n + 1).unwrap() * 100;
        let mut events = synthetic_at(5, from);
        events.extend(more);
        Box::pin(import_at(db, day(n) + 12 * HOUR_MS, [seen(&events, relay)])).await;
    };
    let jobs: &'static [Job] = TABLE
        .into_iter()
        .filter(|job| ["statistics", "rank", "rebuilds"].contains(&job.name))
        .collect::<Vec<Job>>()
        .leak();
    let a = TempDb::new().await;
    let kept = s3(&a).await;
    admin(&a, 0).await;
    let seen_on = relay(&a, "a").await;
    // The author of an event of the first day asks to delete it.
    let old = synthetic_at(5, second(-20));
    let old = old.iter().find(|e| ![5, 62].contains(&e.kind.0)).unwrap();
    let keys = keys();
    let author = keys
        .iter()
        .position(|key| key.x_only_public_key().0.to_byte_array() == old.pubkey.0)
        .unwrap();
    let request = signed(
        &keys[author],
        second(-2),
        Kind(5),
        vec![vec!["e".to_owned(), hex::encode(old.id.0)]],
        String::new(),
    );
    let more = vec![list(0, second(-1), &[1, 2]), request];
    bring(&a, seen_on, -1, more).await;
    let mut m = with_table(&a, &no_target(), jobs, 1).await;
    let (made, _) = until_idle(&mut m, day(0) + 15 * MINUTE_MS).await;
    assert_eq!(made, ["statistics", "rebuilds"]);
    let first = JUNE / DAY_MS - 1;
    assert_eq!(done(&a, &["kind_day", "list_span"]).await, [first; 2]);
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(seed(0));
    // the headlines of the first day are in the backup too
    let (made, _) = until_idle(&mut m, day(0) + 25 * MINUTE_MS).await;
    assert_eq!(made, ["statistics", "rank"]);

    let b = on_a_new_host(&a, &kept).await;
    kept.clean().await;
    // before maintain runs there
    for (db, word) in [(&a, "ready"), (&b, "computed_anew")] {
        assert_eq!(status(db).await.fields["rank"]["state"], word);
    }
    let names = tables::names().unwrap();
    let held = async |state: &str| -> Vec<String> {
        let sql = "SELECT tbl FROM derived WHERE state = $1 AND tbl = ANY($2) ORDER BY tbl";
        let rows = b.postgres().query(sql, &[&state, &names]).await.unwrap();
        rows.iter().map(|r| r.get(0)).collect()
    };
    let logged_days = async || -> Vec<i64> {
        let sql = "SELECT DISTINCT toInt64(insert_day) AS d FROM headline_log ORDER BY d";
        b.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let runs = async || -> Vec<(i64, u64)> {
        let sql = "SELECT toInt64(as_of), toUInt64(nodes) FROM rank_runs FINAL ORDER BY run";
        b.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let marked = async || -> Result<PruneDoc, bigbrotr_store::Error> {
        let plan = prune::apply(b.store(), Action::Marked(Poorer::Lean), None, true);
        Box::pin(plan).await
    };
    let lost = held("rebuilding").await;
    assert!(lost.contains(&"author_counts".to_owned()), "{lost:?}");
    bring(&b, relay(&b, "a").await, 0, Vec::new()).await;
    let mut m = with_table(&b, &no_target(), jobs, 1).await;
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(seed(0));
    let now = day(1) + 15 * MINUTE_MS;
    assert_eq!(step(&mut m, now).await, Some("statistics"));
    assert_eq!(held("rebuilding").await, lost);
    assert_eq!(held("ok").await, Vec::<String>::new());
    assert_eq!(done(&b, &["kind_day", "list_span"]).await, [0; 2]);
    assert_eq!(
        (logged_days().await, runs().await),
        (vec![first], vec![(first, 3)])
    );
    let ranking = async || -> RankStatus {
        serde_json::from_value(status(&b).await.fields["rank"].clone()).unwrap()
    };
    let r = ranking().await;
    assert_eq!(
        (r.state, r.in_force, r.last.unwrap().run, r.due_ms),
        (RankSurface::ComputedAnew, None, 1, None)
    );
    let refused = marked().await.unwrap_err();
    assert!(
        matches!(refused, bigbrotr_store::Error::PruneIndexIncomplete { .. }),
        "{refused}"
    );

    let mut started = Vec::new();
    for minutes in [0, 10, 20] {
        let from = now + minutes * MINUTE_MS + TICK_MS;
        started.extend(until_idle(&mut m, from).await.0);
    }
    assert_eq!(started, ["rebuilds", "statistics", "rank", "statistics"]);
    assert_eq!(held("rebuilding").await, Vec::<String>::new());
    assert_eq!(runs().await, [(first, 3), (first + 1, 3)]);
    let r = ranking().await;
    assert_eq!((r.state, r.in_force), (RankSurface::Ready, Some(2)));
    assert_eq!(logged_days().await, [first, first + 1]);
    let plan = marked().await.unwrap();
    assert_eq!((plan.events, plan.marked.unwrap().deleted), (Some(1), 1));
    let events = "SELECT toUInt64(sum(n)) FROM kind_day";
    let events: u64 = b.clickhouse().query(events).fetch_one().await.unwrap();
    assert_eq!(events, 12);
    // The tables of the census have no day here.
    let ok = held("ok").await;
    assert!(lost.iter().all(|table| ok.contains(table)), "{ok:?}");
    let made = names.iter().copied();
    let made: Vec<&str> = made.filter(|n| ok.iter().any(|t| t == n)).collect();
    let mut before = Vec::new();
    for table in &made {
        before.push(table_rows(&b, table).await);
    }
    let job = m.jobs.with.job(b.store());
    let again = tables::run(job, &made, tables::Removed::Keep, at(now), m.jobs.with.k());
    let again = Box::pin(again).await.unwrap().unwrap();
    assert!(again.failed.is_empty(), "{:?}", again.failed);
    for (table, before) in made.iter().zip(before) {
        assert_eq!(table_rows(&b, table).await, before, "{table}");
    }

    bring(&b, relay(&b, "a").await, 1, Vec::new()).await;
    let (started, _) = until_idle(&mut m, day(2) + 3 * HOUR_MS).await;
    assert_eq!(started, ["statistics", "rank"]);
    assert_eq!(logged_days().await, [first, first + 1, first + 2]);
}

/// Every byte that a signing leaves in the database and in the status row, as text and in hex.
async fn left_by_signing(db: &TempDb) -> String {
    let sql = "SELECT concat_ws(' ', \
                 (SELECT string_agg(o::text || convert_from(event, 'UTF8'), ' ') FROM own_events o), \
                 (SELECT string_agg(j::text, ' ') FROM job j), \
                 (SELECT string_agg(r::text, ' ') FROM role_status r))";
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

// maintain::nip85_after_converged_run_only, nip85_derived_not_logged. Property: with the publication on, the events of
// the view are there right after a run that converged, and none before; while the clock of the host is off by more than
// the bound nothing is signed, and the run is signed when the clock is right again; a run that does not converge signs
// nothing, the run before stays in force, the status row says both, and no alert fires. The derived secret and the one
// of the file are in no event, no row, no line of the log. Source of truth: docs/spec/nip85.md#signing,
// docs/spec/nip66.md#enable (60 s), the fourth row of the derivation vectors, `own_events` read with SQL.
#[tokio::test]
async fn nip85_after_converged_run_only() {
    let vectors = include_str!("../../../../core/tests/data/nip85-derivation.json");
    let vectors: Value = serde_json::from_str(vectors).unwrap();
    let vector = &vectors["rows"][3];
    let bytes = |text: &Value| -> [u8; 32] {
        hex::decode(text.as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    };
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let day = |n: i64| JUNE + n * DAY_MS;
    let second = |n: i64| u64::try_from(day(n) / 1000).unwrap();
    let bring = async |event: Event, n: i64| {
        Box::pin(import_at(
            &db,
            day(n) + 12 * HOUR_MS,
            [seen(&[event], relay)],
        ))
        .await;
    };
    let view = |stop: Stop| {
        let seeds = vector["seeds"].as_array().unwrap().iter();
        View {
            seeds: seeds.map(|seed| PubKey(bytes(seed))).collect(),
            publish: Some(Publishing {
                secret: Nip85Secret::from_bytes(bytes(&vector["nip85_key"])),
                relays: vec![canonical("wss://out.example.com").unwrap()],
                controller: None,
                name: None,
                kinds: KindPolicy::all(Level::Full),
            }),
            bound: 1 << 30,
            threads: NonZeroUsize::MIN,
            stop,
        }
    };
    let clock = async |now: i64, offset_s: i64| {
        let row = RoleStatus {
            role: Role::Census,
            at: at(now),
            state: State::Running,
            since: at(now),
            fields: json!({ "clock_offset_s": offset_s })
                .as_object()
                .unwrap()
                .clone(),
        };
        role_status::upsert(db.postgres(), &row).await.unwrap();
    };
    let signed = async || -> (i64, i64) {
        let sql = "SELECT count(*), coalesce(max(created_at), 0) FROM own_events";
        let row = db.postgres().query_one(sql, &[]).await.unwrap();
        (row.get(0), row.get(1))
    };
    log_lines();
    bring(list(0, second(-1), &[1, 2]), -1).await;
    let mut m = ranking_alone(&db, day(0) + MINUTE_MS).await;
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(view(Stop::RUN));

    let now = day(0) + 15 * MINUTE_MS;
    clock(now, -61).await;
    assert_eq!(until_idle(&mut m, now).await.0, ["rank"]);
    assert_eq!(signed().await, (0, 0));
    let now = now + 6 * MINUTE_MS;
    clock(now, 60).await;
    assert_eq!(until_idle(&mut m, now).await.0, ["nip85"]);
    let one = signed().await;
    assert_eq!(one.1, day(0) / 1000);
    let keys = "SELECT count(*) FROM own_events WHERE pubkey = $1 AND addr <> '0:'";
    let service = bytes(&vector["service_key"]);
    let row = db
        .postgres()
        .query_one(keys, &[&&service[..]])
        .await
        .unwrap();
    // The two seeds share a score far above 1/n; the three keys of the list have none.
    assert_eq!((row.get::<_, i64>(0), one.0), (2, 3));

    bring(list(1, second(0), &[0]), 0).await;
    ended(&mut m).await;
    let never = Stop {
        below: 0.0,
        passes: 1,
    };
    Arc::get_mut(&mut m.jobs.with).unwrap().rank = Some(view(never));
    let now = day(1) + 3 * HOUR_MS;
    clock(now, 0).await;
    let (ran, now) = until_idle(&mut m, now).await;
    assert_eq!(ran, ["statistics", "rank"]);
    let (ran, _) = until_idle(&mut m, now + 6 * MINUTE_MS).await;
    assert_eq!(ran, Vec::<&str>::new());
    assert_eq!(signed().await, one);
    let rank: RankStatus =
        serde_json::from_value(status(&db).await.fields["rank"].clone()).unwrap();
    assert_eq!((rank.state, rank.in_force), (RankSurface::Ready, Some(1)));
    let last = rank.last.unwrap();
    assert_eq!((last.run, last.passes, last.converged), (2, 1, false));
    let firing = "SELECT string_agg(alert, ' ') FROM alert_state WHERE resolved_at IS NULL";
    let firing: Option<String> = db.postgres().query_one(firing, &[]).await.unwrap().get(0);
    assert!(!firing.unwrap_or_default().contains("ank"));

    let text = left_by_signing(&db).await + &log_lines().join("\n");
    assert!(
        text.contains("the assertions of the ranking are signed"),
        "{text}"
    );
    for secret in ["secret", "nip85_key"] {
        let secret = bytes(&vector[secret]);
        let nsec = nip19::nsec::encode(&SecretKey::from_bytes(secret).unwrap());
        for byte_form in [hex::encode(secret), nsec] {
            assert!(!text.to_lowercase().contains(&byte_form));
        }
    }
}

/// The rows of the statistics table `table` as a reader sees them, without the day of their last write.
async fn table_rows(db: &TempDb, table: &str) -> Vec<String> {
    let read = async |sql: &str| -> Vec<String> {
        db.clickhouse()
            .query(sql)
            .bind(table)
            .fetch_all()
            .await
            .unwrap()
    };
    let columns = "SELECT name FROM system.columns WHERE database = currentDatabase() AND table = ? \
                   AND name != 'as_of' ORDER BY position";
    let columns = read(columns).await.join(", ");
    let engine = "SELECT engine FROM system.tables WHERE database = currentDatabase() AND name = ?";
    let whole = if read(engine).await == ["MergeTree"] {
        ""
    } else {
        "FINAL"
    };
    let sql = format!(
        "SELECT toValidUTF8(toString(({columns}, 0))) AS r FROM {table} {whole} ORDER BY r"
    );
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

// maintain::day_of_the_census. Property: the statistics job writes the health of the relays for an ended day of the census,
// also with no closed insert day, and has no work once the day is written. Source of truth: docs/spec/data.md#census-derived
// and the table of docs/spec/code.md#maintain-jobs; the one round written here, which ends after the day.
#[tokio::test]
async fn day_of_the_census() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let round = JUNE + DAY_MS - MINUTE_MS;
    for sql in [
        format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status) VALUES \
             (1, 1, fromUnixTimestamp64Milli({round}), fromUnixTimestamp64Milli({round} + 300000), 'ok', 'ok')"
        ),
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ms) VALUES \
             ('open', 1, 1, fromUnixTimestamp64Milli({round}), 1, 1, 1, 'ok', 40), \
             ('read', 1, 1, fromUnixTimestamp64Milli({round}), 1, 1, 1, 'ok', 60)"
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let mut m = working(&db, no_target()).await;
    let quarter = JUNE + DAY_MS + 15 * MINUTE_MS;
    let (started, _) = until_idle(&mut m, quarter).await;
    assert!(started.contains(&"statistics"), "{started:?}");
    let rows = "SELECT concat(toString(relay), ' ', toString(day), ' ', toString(rounds), ' ', toString(answered)) \
                FROM relay_health_day FINAL";
    let rows: Vec<String> = db.clickhouse().query(rows).fetch_all().await.unwrap();
    assert_eq!(rows, ["1 2027-06-01 1 1"]);
    let (started, _) = until_idle(&mut m, quarter + HOUR_MS).await;
    assert!(!started.contains(&"statistics"), "{started:?}");
}

// maintain::jobs_without_collect. Property: on a new database where collect never ran, with no row in `governor`, the
// day of an import closes with no collect: the statistics tables are built, and the day job brings them the day of the
// next import. Each of its tables then has the rows that a rebuild from the record gives. Source of truth:
// docs/spec/statistics.md#day-job ("A database where collect never ran"), the rebuild of the same tables, whose path
// reads the record month by month and not day by day.
#[tokio::test]
async fn jobs_without_collect() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let (a, b) = (relay(&db, "a").await, relay(&db, "b").await);
    let may = u64::try_from(JUNE / 1000).unwrap() - 20 * 86_400;
    let first = [
        seen(&synthetic_at(20, may), a),
        seen(&synthetic_at(10, may), b),
    ];
    Box::pin(import_at(&db, JUNE, first)).await;
    let governor = "SELECT count(*) FROM governor";
    let governor: i64 = db.postgres().query_one(governor, &[]).await.unwrap().get(0);
    assert_eq!(governor, 0);
    let mut m = working(&db, no_target()).await;
    let quarter = 15 * MINUTE_MS;
    let (started, _) = until_idle(&mut m, JUNE + DAY_MS + quarter).await;
    assert!(started.contains(&"rebuilds"), "{started:?}");
    // A copy on another relay of an event that is there, new events, and a month before.
    let second = [
        seen(&synthetic_at(15, may), b),
        seen(&synthetic_at(5, may + 1000), a),
        seen(&synthetic_at(3, JANUARY), a),
    ];
    Box::pin(import_at(&db, JUNE + DAY_MS, second)).await;
    let now = JUNE + 2 * DAY_MS + quarter;
    let (started, _) = until_idle(&mut m, now).await;
    assert!(started.contains(&"statistics"), "{started:?}");
    assert!(!started.contains(&"rebuilds"), "{started:?}");
    // The tables of the monthly runner count a month at the day of its last run (docs/spec/statistics.md#monthly).
    let monthly = monthly::tables().unwrap().map(|t| t.name);
    let monthly = [&monthly[..], &whole::TABLES.map(|t| t.name)].concat();
    let sql = "SELECT tbl FROM derived WHERE done_ins = $1 AND state = 'ok' ORDER BY tbl";
    let day = i32::try_from(JUNE / DAY_MS + 1).unwrap();
    let rows = db.postgres().query(sql, &[&day]).await.unwrap();
    let reached: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let names = tables::names().unwrap();
    let names: Vec<&str> = names
        .into_iter()
        .filter(|n| reached.iter().any(|r| r == n) && !monthly.contains(n))
        .collect();
    for table in [
        "relay_day",
        "kind_day",
        "author_kind",
        "current",
        "replication",
    ] {
        assert!(names.contains(&table), "{table}: {names:?}");
    }
    let mut before = Vec::new();
    for table in &names {
        before.push(table_rows(&db, table).await);
    }
    assert!(before.iter().any(|rows| rows.len() > 1));
    let job = m.jobs.with.job(db.store());
    let removed = tables::Removed::Keep;
    let report = Box::pin(tables::run(job, &names, removed, at(now), m.jobs.with.k())).await;
    assert!(report.unwrap().unwrap().failed.is_empty());
    for (table, before) in names.iter().zip(before) {
        assert_eq!(table_rows(&db, table).await, before, "{table}");
    }
}

// maintain::slice_size_from_shares. Property: the jobs get K = a third of the ClickHouse share ÷ 400 B, of the share that
// `memory` of the file gives. Source of truth: docs/spec/statistics.md#slices (5.8 M rows at "11GB", 1.2 M at "3GB"), and
// the arithmetic of this test on the derived shares.
#[tokio::test]
async fn slice_size_from_shares() {
    let db = TempDb::new().await;
    let seeds = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/example.toml");
    let example = std::fs::read_to_string(seeds).unwrap();
    for (memory, about) in [("11GB", 5_800_000_u64), ("3GB", 1_200_000)] {
        let path = std::env::temp_dir().join(format!("{}-{memory}.toml", db.name()));
        let lines = example.lines().filter(|l| !l.starts_with("memory ="));
        let mut file: Vec<String> = lines.map(str::to_owned).collect();
        let at = file.iter().position(|l| l == "[resources]");
        let at = at.unwrap_or_else(|| {
            file.push("[resources]".to_owned());
            file.len() - 1
        });
        file.insert(at + 1, format!("memory = \"{memory}\""));
        std::fs::write(&path, file.join("\n")).unwrap();
        let split = derived_of(&path).split;
        std::fs::remove_file(&path).unwrap();
        let config = Checked {
            clickhouse_share: split.clickhouse,
            ..checked()
        };
        let store = db.store_as("census").await;
        let jobs = Jobs::new(
            &[],
            store,
            db.postgres_url(),
            config,
            no_target(),
            Settings::default(),
        );
        let k = jobs.with.k();
        assert_eq!(k, split.clickhouse / 3 / 400, "{memory}");
        assert!(k.abs_diff(about) < 100_000, "{memory}: {k}");
    }
}

/// `keep = "<n> months"`.
fn keep_months(n: u32) -> Keep {
    Keep {
        written: format!("{n} months"),
        limit: keep::Limit::Months(n),
    }
}

/// June of 2026: a month goes only when it is one of the past by the clock of the host too.
const JUNE_2026: i64 = JUNE - 365 * DAY_MS;

/// Five events in each month from 2026-01 to 2026-05.
async fn five_months(db: &TempDb) {
    let start = |days: i64| u64::try_from(JUNE_2026 / 1000 - days * 86_400).unwrap();
    let blocks = [140, 110, 80, 50, 20].map(|days| block(&synthetic_at(5, start(days))));
    Box::pin(import_at(db, JUNE_2026, blocks)).await;
}

/// The `job` rows of `keep`, for the message of a failure.
async fn keep_rows(db: &TempDb) -> Vec<String> {
    let sql = "SELECT name || ' ' || state || ' ' || coalesce(checkpoint::text, '') FROM job WHERE name LIKE '%keep'";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// Property: a round of `keep` that starts seconds after 03:00 UTC announces the oldest month, and the first tick at
// 03:00 of the next day removes it, though that tick is a little less than 24 h after the round before. It announces the
// next one: one month goes a day, also with a collect that gives no go-ahead to start. The three newest months stay.
// Source of truth: docs/spec/config.md#keep, the months planted here, `system.parts`.
#[tokio::test]
async fn keep_removes_a_month_a_day() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    five_months(&db).await;
    let held = async || -> Vec<String> {
        let sql = "SELECT DISTINCT partition FROM system.parts WHERE active AND database = currentDatabase() \
                   AND table = 'events' ORDER BY 1";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let all = ["202601", "202602", "202603", "202604", "202605"];
    let mut m = keeping(&db, no_target(), keep_months(3)).await;
    let hour = JUNE_2026 + DAY_MS + QUIET_MS;
    for (now, left) in [
        (hour + 7_000, &all[..]),
        (hour + DAY_MS, &all[1..]),
        (hour + 2 * DAY_MS + 3_000, &all[2..]),
        (hour + 3 * DAY_MS, &all[2..]),
    ] {
        let (started, _) = until_idle(&mut m, now).await;
        assert_eq!(started.iter().filter(|n| **n == "keep").count(), 1);
        assert_eq!(held().await, left, "{:?}", keep_rows(&db).await);
    }
}

// Property: a maintain that starts with another `keep` than the one of the announcement runs the round at its first
// tick, though the round of the day is done: with `"off"` and with a duration that keeps the month the announcement
// goes, and `status` has `null`; with one that still removes the month, the month and its time stay, with the new value.
// A start with the same `keep` runs no round, and no start removes a month. Source of truth: docs/spec/config.md#keep,
// docs/spec/data.md#postgresql ("The `keep` announcement"), the months planted here.
#[tokio::test]
async fn a_changed_keep_runs_at_start() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    five_months(&db).await;
    for (day, last) in [(1, Keep::default()), (2, keep_months(6))] {
        let hour = JUNE_2026 + day * DAY_MS + QUIET_MS;
        let announced =
            |keep: &str| json!({"month": "2026-01", "at_ms": hour + DAY_MS, "keep": keep});
        let mut m = keeping(&db, no_target(), keep_months(3)).await;
        until_idle(&mut m, hour + 7_000).await;
        assert_eq!(status(&db).await.fields["keep"], announced("3 months"));
        for (i, (keep, runs, shown)) in [
            (keep_months(3), false, announced("3 months")),
            (keep_months(4), true, announced("4 months")),
            (last, true, Value::Null),
        ]
        .into_iter()
        .enumerate()
        {
            // 08:00 UTC and later.
            let now = hour + (5 + i64::try_from(i).unwrap()) * HOUR_MS;
            let written = keep.written.clone();
            m = keeping(&db, no_target(), keep).await;
            assert_eq!(step(&mut m, now).await == Some("keep"), runs, "{written}");
            let (later, _) = until_idle(&mut m, now + TICK_MS).await;
            assert!(!later.contains(&"keep"), "{written}: {later:?}");
            assert_eq!(status(&db).await.fields["keep"], shown, "{written}");
        }
    }
    let sql = "SELECT uniqExact(partition) FROM system.parts WHERE active AND database = currentDatabase() \
               AND table = 'events'";
    let held: u64 = db.clickhouse().query(sql).fetch_one().await.unwrap();
    assert_eq!(held, 5);
}

/// A heavy file of a test, `n` after the files of this binary.
fn heavy(n: u32, name: &'static str, sql: &'static str) -> Migration {
    Migration {
        version: CLICKHOUSE.last().unwrap().version + n,
        name,
        sql,
    }
}

/// A table of the old form with 10 rows, x from 0 to 9, in each partition of `parts`, one part each. The engine removes
/// a part that a rewrite replaced after `lifetime` seconds: its cleanup runs each second, where the default is 30 s to
/// 300 s.
async fn old_form(db: &TempDb, table: &str, parts: &[u32], lifetime: u32) {
    for sql in [
        format!(
            "CREATE TABLE {table} (p UInt32 CODEC(LZ4), x UInt32 CODEC(LZ4)) ENGINE = MergeTree \
             PARTITION BY p ORDER BY x SETTINGS old_parts_lifetime = {lifetime}, cleanup_delay_period = 1, \
             cleanup_delay_period_random_add = 0, max_cleanup_delay_period = 1"
        ),
        format!(
            "INSERT INTO {table} SELECT arrayJoin({parts:?}), number FROM numbers(10) SETTINGS max_threads = 1"
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

/// `bigbrotr migrate` of a binary with `heavy` after its files, with `--confirm=<confirm>`; the files for `with_files`.
async fn migrated(db: &TempDb, heavy: &[Migration], confirm: Option<&str>) -> Files<'static> {
    let clickhouse: Vec<Migration> = CLICKHOUSE.iter().chain(heavy).copied().collect();
    let files = Files {
        clickhouse: clickhouse.leak(),
        ..Files::BINARY
    };
    let o = Options {
        files,
        confirm,
        ..Options::new()
    };
    migrations::run(db.store(), &o).await.unwrap();
    files
}

/// `working` as the binary of `files`, whose refusal of a full disk is `disk_free_min`.
async fn with_files<'a>(
    db: &'a TempDb,
    files: Files<'static>,
    disk_free_min: DiskFreeMin,
) -> Maintain<'a> {
    let mut m = working(db, no_target()).await;
    let with = Arc::get_mut(&mut m.jobs.with).unwrap();
    with.files = files;
    with.config.disk_free_min = disk_free_min;
    m
}

/// `maintain.migration` as the status row says it at `now`, one tick after its read.
async fn migration(db: &TempDb, m: &mut Maintain<'_>, now: i64) -> Option<HeavyMigration> {
    ended(m).await;
    collect(db, 0, Bulk::Pause, NOW).await;
    m.tick(at(now)).await;
    m.tick(at(now + 1)).await;
    serde_json::from_value(status(db).await.fields["migration"].clone()).unwrap()
}

/// Ticks from `now`, a minute apart, with a go-ahead for each, until `done` holds of `maintain.migration`: that value
/// and the time after the last tick. Without a go-ahead no tick between them starts a rewrite.
async fn rewrite_until(
    db: &TempDb,
    m: &mut Maintain<'_>,
    mut now: i64,
    done: impl Fn(Option<&HeavyMigration>) -> bool,
) -> (Option<HeavyMigration>, i64) {
    let wait = async {
        loop {
            let row = migration(db, m, now).await;
            assert!(!running(m).contains(&"migration"), "with bulk = pause");
            if done(row.as_ref()) {
                return row;
            }
            collect(db, 0, Bulk::MayStart, NOW).await;
            now += MINUTE_MS;
            step(m, now).await;
            now += MINUTE_MS;
        }
    };
    let row = within("the rewrite", wait).await;
    (row, now)
}

/// The states and the last partitions done of the `job` rows of heavy migrations, by id.
async fn rewrites(db: &TempDb) -> Vec<(String, Option<String>)> {
    let sql = "SELECT state, checkpoint #>> '{done,partition}' FROM job WHERE starts_with(name, 'migrate:') ORDER BY id";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| (r.get(0), r.get(1))).collect()
}

/// The mutations of `db` that are not done.
async fn unfinished(db: &TempDb) -> u64 {
    let sql =
        "SELECT count() FROM system.mutations WHERE database = currentDatabase() AND NOT is_done";
    db.clickhouse().query(sql).fetch_one().await.unwrap()
}

/// The rewrites that maintain sent, from the log of the engine: the table and the partition of each.
async fn sent(db: &TempDb) -> Vec<String> {
    let what =
        "extract(query, 'TABLE (\\\\w+)') || ' ' || extract(query, 'PARTITION ID .(\\\\d+)')";
    let of = "query_kind = 'Alter' AND match(query, 'TABLE (first|second) ')";
    let rows = logged_as(db, what, of).await;
    rows.into_iter().map(|(text, ..)| text).collect()
}

const FIRST_FORM: &str = "-- heavy\n\
    ALTER TABLE first ADD COLUMN IF NOT EXISTS v UInt8 DEFAULT x % 2 CODEC(LZ4);\n\
    -- rewrite\n\
    ALTER TABLE first MATERIALIZE COLUMN v IN PARTITION ID {partition:String};\n";
const SECOND_FORM: &str = "-- heavy\n\
    ALTER TABLE second ADD COLUMN IF NOT EXISTS v UInt8 DEFAULT 1 CODEC(LZ4);\n\
    -- rewrite\n\
    ALTER TABLE second MATERIALIZE COLUMN v IN PARTITION ID {partition:String};\n";

// maintain::runs_confirmed_rewrite. Property: of two confirmed heavy migrations the lower number runs first, whichever
// was confirmed first; the log of the engine has one rewrite per partition, in their order; none starts without a
// go-ahead (`rewrite_until` gives one tick each), nor while the parts that the last one replaced are on disk; each
// partition has the new column in its parts after it, and the rows end `done`, with `migration` null. Two tables with
// the go-ahead of a collect whose row is a pause between two ticks. Source of truth: docs/spec/cli.md#migrate and
// data.md#replaced-parts, `system.query_log` and `system.parts_columns` of the engine.
#[tokio::test]
async fn runs_confirmed_rewrite() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    old_form(&db, "first", &[202501, 202502, 202503], 3600).await;
    old_form(&db, "second", &[202501], 0).await;
    let files = [
        heavy(1, "first_form", FIRST_FORM),
        heavy(2, "second_form", SECOND_FORM),
    ];
    migrated(&db, &files, Some(&files[1].full_name())).await;
    let files = migrated(&db, &files, Some(&files[0].full_name())).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_files(&db, files, DiskFreeMin::Bytes(1)).await;

    let (row, now) = rewrite_until(&db, &mut m, NOW, |r| r.unwrap().partitions_done == 1).await;
    let row = row.unwrap();
    assert_eq!(row.name, files.clickhouse[CLICKHOUSE.len()].full_name());
    assert_eq!(
        (row.state, row.partitions, row.missing_free_bytes),
        (HeavyState::Running, 3, None)
    );
    assert!(row.bytes > 0);
    // The parts that the first rewrite replaced stay on disk: the job starts, and rewrites nothing.
    let mut now = now;
    let mut waits = 0;
    while waits < 2 {
        collect(&db, 0, Bulk::MayStart, NOW).await;
        now += 2 * MINUTE_MS;
        waits += u8::from(step(&mut m, now).await == Some("migration"));
    }
    assert_eq!(sent(&db).await, ["first 202501"]);
    let gone = "ALTER TABLE first MODIFY SETTING old_parts_lifetime = 0";
    db.clickhouse().query(gone).execute().await.unwrap();
    let (_, now) = rewrite_until(&db, &mut m, now + MINUTE_MS, |r| r.is_none()).await;

    assert_eq!(
        sent(&db).await,
        [
            "first 202501",
            "first 202502",
            "first 202503",
            "second 202501"
        ]
    );
    let done = |p: &str| ("done".to_owned(), Some(p.to_owned()));
    assert_eq!(rewrites(&db).await, [done("202501"), done("202503")]);
    let new_form: Vec<(String, u64, u64)> = db
        .clickhouse()
        .query(
            "SELECT table, uniqExact(partition_id), uniqExactIf(partition_id, column = 'v') FROM system.parts_columns \
             WHERE active AND database = currentDatabase() AND table IN ('first', 'second') GROUP BY table ORDER BY table",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        new_form,
        [("first".to_owned(), 3, 3), ("second".to_owned(), 1, 1)]
    );
    assert_eq!(unfinished(&db).await, 0);
    assert!(next(&db).await.iter().all(|(job, _)| job != "migration"));
    m.stop(at(now)).await;
}

const REFUSED_FORM: &str = "-- heavy\n\
    ALTER TABLE first ADD COLUMN IF NOT EXISTS v UInt8 DEFAULT 1 CODEC(LZ4);\n\
    -- rewrite\n\
    ALTER TABLE first UPDATE v = throwIf(x = 13) IN PARTITION ID {partition:String} WHERE 1;\n";

// maintain::failed_rewrite_leaves_no_mutation. Property: a statement that the engine refuses, here for one row of the
// second partition, ends the row `failed` with the error, and `migration` says it, with the partition done before; no
// mutation of it is left that is not done, so a `DELETE` on the table works; with that row gone `--confirm` adds
// a row that goes on after the partition done and ends `done`. Source of truth: docs/spec/cli.md#migrate,
// `system.mutations`, and the engine's own `DELETE`, which fails while a failed mutation is open (measured).
#[tokio::test]
async fn failed_rewrite_leaves_no_mutation() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    old_form(&db, "first", &[202501, 202502, 202503], 0).await;
    let bad = "INSERT INTO first VALUES (202502, 13)";
    db.clickhouse().query(bad).execute().await.unwrap();
    let files = [heavy(1, "refused_form", REFUSED_FORM)];
    let name = files[0].full_name();
    let known = migrated(&db, &files, Some(&name)).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(1)).await;

    let failed = |r: Option<&HeavyMigration>| r.unwrap().state == HeavyState::Failed;
    let (row, now) = rewrite_until(&db, &mut m, NOW, failed).await;
    assert_eq!(row.unwrap().partitions_done, 1);
    let end = |state: &str, p: &str| (state.to_owned(), Some(p.to_owned()));
    assert_eq!(rewrites(&db).await, [end("failed", "202501")]);
    let sql = "SELECT checkpoint ->> 'error' FROM job WHERE starts_with(name, 'migrate:')";
    let error: String = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
    assert!(error.contains("throwIf"), "{error}");
    assert_eq!(unfinished(&db).await, 0);
    // A mutation reads the rows that a `DELETE` only masked: a merge takes the row off the disk.
    for sql in [
        "DELETE FROM first WHERE x = 13",
        "OPTIMIZE TABLE first PARTITION ID '202502' FINAL",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    // A failed row is no work: no tick sends the statement again.
    let (_, now) = until_idle_with(&db, &mut m, now).await;
    assert_eq!(sent(&db).await, ["first 202501", "first 202502"]);

    migrated(&db, &files, Some(&name)).await;
    let (_, now) = rewrite_until(&db, &mut m, now, |r| r.is_none()).await;
    assert_eq!(
        rewrites(&db).await,
        [end("failed", "202501"), end("done", "202503")]
    );
    assert_eq!(
        sent(&db).await,
        [
            "first 202501",
            "first 202502",
            "first 202502",
            "first 202503"
        ]
    );
    m.stop(at(now)).await;
}

/// `until_idle` with the go-ahead of a collect that ticks.
async fn until_idle_with(db: &TempDb, m: &mut Maintain<'_>, now: i64) -> (Vec<&'static str>, i64) {
    with_go_ahead(db, until_idle(m, now)).await
}

// maintain::rewrite_waits. Property: with `bulk` = `pause`, and with a go-ahead but no room above the history guard, no
// rewrite reaches the engine and the row stays `queued`; `migration` gives the bytes that the next partition misses,
// 5/3 × `disk_free_min` + 1.4 × the partition less the free space, and none of them while there is room; the job is due
// again an hour later. Source of truth: docs/spec/cli.md#migrate, the numbers of `disk_free_min` and `system.parts`,
// `system.query_log`.
#[tokio::test]
async fn rewrite_waits() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    old_form(&db, "first", &[202501], 0).await;
    let files = [heavy(1, "first_form", FIRST_FORM)];
    let known = migrated(&db, &files, Some(&files[0].full_name())).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(1)).await;
    for i in 0..3 {
        let row = migration(&db, &mut m, NOW + i * MINUTE_MS).await.unwrap();
        assert_eq!(
            (row.state, row.missing_free_bytes),
            (HeavyState::Queued, None)
        );
        assert!(!running(&m).contains(&"migration"));
    }
    m.stop(at(NOW + 3 * MINUTE_MS)).await;
    unlock(m).await;

    // 3 EB: more than any disk of a test.
    let min = 3_000_000_000_000_000_000;
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(min)).await;
    let (ran, now) = until_idle_with(&db, &mut m, NOW + 4 * MINUTE_MS).await;
    assert_eq!(ran.iter().filter(|n| **n == "migration").count(), 1);
    let (_, again) = next(&db)
        .await
        .into_iter()
        .find(|(job, _)| job == "migration")
        .unwrap();
    assert!(again > now && again <= now + HOUR_MS, "{again}");
    let row = migration(&db, &mut m, now).await.unwrap();
    assert_eq!((row.state, row.partitions_done), (HeavyState::Queued, 0));
    let total: u64 = db
        .clickhouse()
        .query("SELECT max(total_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    let needs = min / 3 * 5 + row.bytes * 7 / 5;
    let missing = row.missing_free_bytes.unwrap();
    assert!((needs - total..=needs).contains(&missing), "{missing}");
    assert_eq!(rewrites(&db).await, [("queued".to_owned(), None)]);
    assert_eq!(sent(&db).await, Vec::<String>::new());
    m.stop(at(now)).await;
}

// maintain::announce_ends_rewrite. Property: a `migrate` that announces itself while a rewrite runs, held here by
// `SYSTEM STOP MERGES`, leaves no mutation of it at the end of that tick and gets the schema lock; the row stays
// `running`. After the announcement goes, maintain rewrites that partition again; a clean stop ends that rewrite too,
// and the next maintain ends `done`. The `DELETE` that another client has open on the table is never ended. Source of
// truth: docs/spec/cli.md#migrate and docs/spec/deploy.md#upgrade (step 2), `system.mutations`, a take of the schema
// lock as a `migrate` takes it.
#[tokio::test]
async fn announce_ends_rewrite() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    admin(&db, 0).await;
    old_form(&db, "first", &[202501, 202502], 0).await;
    let files = [heavy(1, "first_form", FIRST_FORM)];
    let known = migrated(&db, &files, Some(&files[0].full_name())).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(1)).await;
    let done = |n: u64| move |r: Option<&HeavyMigration>| r.unwrap().partitions_done == n;
    let (_, now) = rewrite_until(&db, &mut m, NOW, done(1)).await;
    let merges = async |on: &str| {
        let sql = format!("SYSTEM {on} MERGES first");
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    };
    // Ticks until the engine has the mutation of the job.
    let held = async |m: &mut Maintain<'_>, mut now: i64| {
        within("the mutation of the rewrite", async {
            while unfinished(&db).await < 2 {
                let mut jobs = m.jobs.running.iter();
                if !jobs.any(|r| r.job.name == "migration" && !r.task.is_finished()) {
                    ended(m).await;
                    collect(&db, 0, Bulk::MayStart, NOW).await;
                    now += MINUTE_MS;
                    m.tick(at(now)).await;
                }
            }
            now
        })
        .await
    };
    merges("STOP").await;
    let other = "DELETE FROM first WHERE x = 1 SETTINGS lightweight_deletes_sync = 0";
    db.clickhouse().query(other).execute().await.unwrap();
    assert_eq!(unfinished(&db).await, 1);
    let now = held(&mut m, now).await;

    pg.batch_execute(
        "SELECT pg_advisory_lock(x'62626d6967726174'::bigint); \
         INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_next', now())",
    )
    .await
    .unwrap();
    m.tick(at(now + TICK_MS)).await;
    assert_eq!(unfinished(&db).await, 1, "the DELETE alone");
    assert!(m.lock.is_none());
    let took = "SELECT pg_try_advisory_lock(x'6262736368656d61'::bigint)";
    let free: bool = pg.query_one(took, &[]).await.unwrap().get(0);
    assert!(free, "maintain holds the schema lock");
    let at_first = [("running".to_owned(), Some("202501".to_owned()))];
    assert_eq!(rewrites(&db).await, at_first);
    pg.batch_execute("DELETE FROM migration_announce; SELECT pg_advisory_unlock_all()")
        .await
        .unwrap();

    let now = held(&mut m, now + HOUR_MS).await;
    m.stop(at(now + TICK_MS)).await;
    unlock(m).await;
    assert_eq!(unfinished(&db).await, 1, "the DELETE alone");
    assert_eq!(rewrites(&db).await, at_first);
    merges("START").await;
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(1)).await;
    let (_, now) = rewrite_until(&db, &mut m, now + HOUR_MS, |r| r.is_none()).await;
    assert_eq!(
        rewrites(&db).await,
        [("done".to_owned(), Some("202502".to_owned()))]
    );
    let rows: u64 = db
        .clickhouse()
        .query("SELECT count() FROM first")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 18, "the DELETE went on");
    m.stop(at(now)).await;
}

// Property: while no read of ClickHouse works, the status row keeps the `migration` that it had, at each tick of the
// maintain that read it and of one that starts then, which has read none; and no job of a rewrite is due. Source of
// truth: docs/spec/cli.md#migrate ("While ClickHouse does not answer, maintain keeps the value of its last row"), a
// store whose every ClickHouse request the server refuses.
#[tokio::test]
async fn migration_stays_with_clickhouse_down() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    old_form(&db, "first", &[202501, 202502], 0).await;
    let files = [heavy(1, "first_form", FIRST_FORM)];
    let known = migrated(&db, &files, None).await;
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(1)).await;
    let waits = migration(&db, &mut m, NOW).await.unwrap();
    assert_eq!(
        (waits.state, waits.partitions, waits.partitions_done),
        (HeavyState::Waiting, 2, 0)
    );
    migrated(&db, &files, Some(&files[0].full_name())).await;
    let none = TempDb::postgres_only().await;
    let down = none
        .store_on(&none.user("maintain"), &db.postgres_url())
        .await;
    assert!(bulk::cancel(&down).await.is_err(), "the engine answers");
    m.store = &down;
    let still = migration(&db, &mut m, NOW + MINUTE_MS).await;
    assert_eq!(still.as_ref(), Some(&waits));
    unlock(m).await;
    let mut m = with_files(&db, known, DiskFreeMin::Bytes(1)).await;
    m.store = &down;
    let still = migration(&db, &mut m, NOW + 2 * MINUTE_MS).await;
    assert_eq!(still, Some(waits));
    assert!(next(&db).await.iter().all(|(job, _)| job != "migration"));
    m.stop(at(NOW + 3 * MINUTE_MS)).await;
}

// Property: with `[search] enabled` on, a maintain over an empty archive is `ready` at its first tick; over an archive
// it says `building` until the job `text_index`, which waits for the go-ahead of the governor, has built each
// partition, then `ready` with 100, and the job is none of the status row; with the key off the row has no text index
// and the engine no data of it. Source of truth: docs/spec/config.md#search, docs/spec/code.md#maintain-jobs, the
// status row and the sizes of the engine.
#[tokio::test]
async fn text_index_follows_the_key() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let with_key = async |m: &mut Maintain<'_>, search: Option<KindRuns>| {
        let store = db.store_as(&name(&db)).await;
        let settings = Settings {
            search,
            ..Settings::default()
        };
        let url = db.postgres_url();
        m.jobs = Jobs::new(&TABLE, store, url, checked(), no_target(), settings);
    };
    let shown = async || status(&db).await.fields["text_index"].clone();
    let bytes = async || -> u64 {
        let sql = "SELECT sum(data_compressed_bytes) FROM system.data_skipping_indices \
                   WHERE database = currentDatabase() AND name = 'search_text'";
        db.clickhouse().query(sql).fetch_one().await.unwrap()
    };
    let state = |state: &str, progress: u8| {
        let kinds = KindRuns::readable();
        json!({ "state": state, "progress": progress, "from": null, "kinds": kinds, "stop": null })
    };
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let (_, now) = until_idle(&mut m, NOW).await;
    assert_eq!(shown().await, Value::Null);
    with_key(&mut m, Some(KindRuns::readable())).await;
    let (started, now) = until_idle(&mut m, now).await;
    assert!(!started.contains(&"text_index"), "{started:?}");
    assert_eq!(shown().await, state("ready", 100));

    with_key(&mut m, None).await;
    let (_, now) = until_idle(&mut m, now).await;
    // An import beside collect waits for the go-ahead of its last tick.
    with_go_ahead(&db, async {
        events(&db, JANUARY, 20).await;
        events(&db, u64::try_from(JUNE / 1000).unwrap(), 20).await;
    })
    .await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    assert_eq!(bytes().await, 0);
    with_key(&mut m, Some(KindRuns::readable())).await;
    let (started, now) = until_idle(&mut m, now).await;
    assert!(started.contains(&"text_index"), "{started:?}");
    assert_eq!(shown().await, state("building", 0), "the governor pauses");
    assert_eq!(bytes().await, 0);
    // A maintain that starts again goes on after the months that the last one had built.
    let mut half = state("building", 50);
    half["from"] = json!(JUNE / 1_000);
    let sql = format!(
        "UPDATE role_status SET fields = jsonb_set(fields, '{{text_index}}', '{half}') WHERE role = 'maintain'"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    with_key(&mut m, Some(KindRuns::readable())).await;
    let (_, now) = until_idle(&mut m, now).await;
    assert_eq!(shown().await, half);
    let (_, now) = with_go_ahead(&db, until_idle(&mut m, now + MINUTE_MS)).await;
    assert_eq!(shown().await, state("ready", 100));
    assert!(bytes().await > 0);
    assert!(next(&db).await.iter().all(|(job, _)| job != "text_index"));

    with_key(&mut m, None).await;
    until_idle(&mut m, now).await;
    assert_eq!(shown().await, Value::Null);
    within("the data of the index goes", async {
        while bytes().await > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

// Property: the time of a build in the last status row holds only for an index that the engine still has: after a restore
// of a backup that was written during a build, and after a switch of the search that wrote no row, the build starts at the
// newest month again, and the row names no month before it. Source of truth: docs/spec/config.md#search ("On"), the state
// of the engine after the schema file, and the granules that the index leaves for a word of no event.
#[tokio::test]
async fn a_build_of_an_index_that_is_gone_starts_again() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let (_, now) = until_idle(&mut m, NOW).await;
    with_go_ahead(&db, async {
        events(&db, JANUARY, 20).await;
        events(&db, u64::try_from(JUNE / 1000).unwrap(), 20).await;
    })
    .await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let kinds = KindRuns::readable();
    let row = json!({
        "state": "building", "progress": 50, "from": JUNE / 1_000, "kinds": kinds, "stop": null
    });
    let sql = format!(
        "UPDATE role_status SET fields = jsonb_set(fields, '{{text_index}}', '{row}') WHERE role = 'maintain'"
    );
    db.postgres().batch_execute(&sql).await.unwrap();
    let settings = Settings {
        search: Some(kinds.clone()),
        ..Settings::default()
    };
    let store = db.store_as(&name(&db)).await;
    let url = db.postgres_url();
    m.jobs = Jobs::new(&TABLE, store, url, checked(), no_target(), settings);
    let (_, now) = until_idle(&mut m, now).await;
    let shown = status(&db).await.fields["text_index"].clone();
    let begins =
        json!({ "state": "building", "progress": 0, "from": null, "kinds": kinds, "stop": null });
    assert_eq!(shown, begins);
    with_go_ahead(&db, until_idle(&mut m, now + MINUTE_MS)).await;
    assert_eq!(status(&db).await.fields["text_index"]["state"], "ready");
    let plan: Vec<String> = db
        .clickhouse()
        .query(
            "EXPLAIN indexes = 1 SELECT id FROM events WHERE hasAllTokens(search_text, ['nobody'])",
        )
        .fetch_all()
        .await
        .unwrap();
    let index = plan.iter().skip_while(|l| l.trim() != "Name: search_text");
    let granules = index
        .map(|l| l.trim())
        .find(|l| l.starts_with("Granules: "));
    assert_eq!(granules, Some("Granules: 0/2"), "{plan:?}");
}

// maintain::search_memory_stop. Property: an insert of collect or a merge of `events` that fails on memory while the
// index is on takes the index out, as the key does, and the status row says which write failed and when; collect writes
// on; the stop stands over a restart with the key on, and goes with the key off or with other kinds, after which the old
// failure stops nothing. Source of truth: docs/spec/config.md#search-guard, the table of its test. The rows of the two
// failures are written into the logs of the engine as it writes them, each with an error that the engine counts; inserts
// that the engine refuses are in `search_failed_inserts` of the store.
#[tokio::test]
async fn search_memory_stop() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let with_key = async |m: &mut Maintain<'_>, search: Option<KindRuns>| {
        let store = db.store_as(&name(&db)).await;
        let settings = Settings {
            search,
            ..Settings::default()
        };
        let url = db.postgres_url();
        m.jobs = Jobs::new(&TABLE, store, url, checked(), no_target(), settings);
    };
    let shown = async || status(&db).await.fields["text_index"].clone();
    let reading = async || {
        let index = bigbrotr_store::ops::text_index::TextIndex::of(db.store());
        index.await.unwrap().read().await.unwrap()
    };
    let _lock = db.store().collect_lock().await.unwrap();
    let mut m = working(&db, no_target()).await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let mut now = NOW;
    for step in ["insert", "merge"] {
        with_key(&mut m, Some(KindRuns::readable())).await;
        (_, now) = until_idle(&mut m, now).await;
        assert_eq!(shown().await["state"], "ready", "an old failure is no stop");

        let sql = if step == "insert" {
            "INSERT INTO system.query_log (type, event_date, event_time, event_time_microseconds, query_kind, \
             current_database, query, exception_code) \
             SELECT 'ExceptionWhileProcessing', today(), now(), now64(6), 'Insert', currentDatabase(), \
             'INSERT INTO `events`(`kind`,`content`) FORMAT RowBinary', 241"
        } else {
            "INSERT INTO system.part_log (event_type, event_date, event_time, event_time_microseconds, database, \
             table, error) SELECT 'MergeParts', today(), now(), now64(6), currentDatabase(), 'events', 241"
        };
        db.clickhouse().query(sql).execute().await.unwrap();
        // The engine counts the failure, as it does with that of a write.
        let refused = db.clickhouse().query("SELECT count() FROM system.tables");
        let refused = refused.with_setting("max_memory_usage", "1").execute();
        let refused = refused.await.unwrap_err().to_string();
        assert!(refused.contains("Code: 241"), "{refused}");
        (_, now) = until_idle(&mut m, now).await;
        let stopped = shown().await;
        assert_eq!(stopped["state"], "disabled");
        assert_eq!(stopped["stop"]["reason"], "memory");
        assert_eq!(stopped["stop"]["step"], step);
        assert!(stopped["stop"]["at_ms"].as_i64().unwrap() > NOW / 1_000);
        assert!(reading().await.is_off());
        with_go_ahead(&db, events(&db, JANUARY, 20)).await;
        collect(&db, 0, Bulk::Pause, NOW).await;
        assert!(reading().await.is_off(), "an insert builds no index");

        with_key(&mut m, Some(KindRuns::readable())).await;
        (_, now) = until_idle(&mut m, now).await;
        assert_eq!(shown().await, stopped, "after a restart");
        assert!(reading().await.is_off());
        let alert = stored_row(&db, "TextIndexStopped").await;
        assert_eq!(alert.state, alert_state::State::Firing);

        let is_off = step == "insert";
        with_key(&mut m, (!is_off).then(KindRuns::all)).await;
        (_, now) = until_idle(&mut m, now).await;
        (_, now) = until_idle(&mut m, now).await;
        let index = shown().await;
        assert_eq!((index.is_null(), &index["stop"]), (is_off, &Value::Null));
        let alert = stored_row(&db, "TextIndexStopped").await;
        assert_eq!(alert.state, alert_state::State::Resolved);
        let empty = db.clickhouse().query("TRUNCATE TABLE events");
        empty.execute().await.unwrap();
    }
}

/// The value of `bb_jobs_lag_seconds{job}` as a scrape shows it; `None` with no such series.
fn lag(registry: &Registry, job: &str) -> Option<f64> {
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, registry).unwrap();
    let series = format!("bb_jobs_lag_seconds{{job=\"{job}\"}} ");
    let value = text.lines().find_map(|l| l.strip_prefix(&series))?;
    Some(value.parse().unwrap())
}

/// `working` with the jobs of `table` only, and the registry of its lag.
async fn lagging<'a>(db: &'a TempDb, table: &'static [Job]) -> (Maintain<'a>, Registry) {
    let mut m = working(db, no_target()).await;
    m.jobs.table = table;
    let mut registry = Registry::default();
    m.lag = crate::maintain::lag::register(&mut registry);
    (m, registry)
}

/// The age `ms` as the metric shows it.
#[allow(clippy::as_conversions)] // 2^53 ms are 285,000 years.
fn age(ms: i64) -> Option<f64> {
    Some(ms as f64 / 1000.0)
}

// maintain::lag_stats. Property: with no statistics table in `derived`, but a name that this build does not know, there
// is no series. With two closed insert days and the statistics done for the first, the lag is the time since the end of
// the second; after the job it is 0, also for a clock that goes back before the days that are done. A table in
// `rebuilding` whose `done_ins` is 3 days behind gives the time since the end of the first of those 3 days; one whose
// first build runs holds no day and changes nothing, and with only such tables there is no series. Source of
// truth: docs/spec/flow.md#metrics, the days written here: 2027-05-31, 2027-06-01, and the tick on 2027-06-02.
#[tokio::test]
async fn lag_stats() {
    const JOBS: [Job; 2] = [
        Job {
            every: Every::Checks,
            ..daily("statistics", Work::Statistics)
        },
        Job {
            every: Every::Checks,
            ..daily("rebuilds", Work::Rebuilds)
        },
    ];
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let relay = relay(&db, "a").await;
    let may = u64::try_from(JUNE / 1000).unwrap() - 20 * 86_400;
    let day = |n: i64| JUNE + n * DAY_MS;
    let bring = async |from: u64, at_ms: i64| {
        let events = synthetic_at(5, may + from);
        Box::pin(import_at(&db, at_ms, [seen(&events, relay)])).await;
    };
    let pg = db.postgres();
    pg.batch_execute(
        "INSERT INTO derived (tbl, done_ins, epoch, canon, kept_months, rolled, state, updated) \
         VALUES ('unknown_table', 7, 0, 0, '{}', 0, 'ok', now())",
    )
    .await
    .unwrap();
    bring(0, day(-1) + 12 * HOUR_MS).await;

    let (mut m, registry) = lagging(&db, &JOBS).await;
    assert_eq!(step(&mut m, day(0) + MINUTE_MS).await, None);
    assert_eq!(lag(&registry, "stats"), None);
    // The first build of each table, with ticks beside it.
    let now = day(0) + 15 * MINUTE_MS;
    m.tick(at(now)).await;
    // The day job counts the checks of the first closed day, and then the tables are made.
    assert_eq!(running(&m), ["statistics"]);
    while running(&m) != ["rebuilds"] {
        m.tick(at(now)).await;
    }
    while !running(&m).is_empty() {
        m.tick(at(now)).await;
        let lag = lag(&registry, "stats");
        assert!(lag.is_none_or(|s| s <= 900.0), "{lag:?}");
    }
    until_idle(&mut m, now).await;
    assert_eq!(lag(&registry, "stats"), Some(0.0));

    bring(100, day(0) + 12 * HOUR_MS).await;
    assert_eq!(step(&mut m, day(1) + MINUTE_MS).await, None);
    assert_eq!(lag(&registry, "stats"), Some(60.0));
    let (names, now) = until_idle(&mut m, day(1) + 15 * MINUTE_MS).await;
    assert_eq!(names, ["statistics"]);
    assert_eq!(lag(&registry, "stats"), Some(0.0));

    let behind =
        "UPDATE derived SET state = 'rebuilding', done_ins = done_ins - 3 WHERE tbl = 'kind_day'";
    pg.batch_execute(behind).await.unwrap();
    m.jobs.table = &[];
    m.tick(at(now)).await;
    assert_eq!(lag(&registry, "stats"), age(now - day(-1)));
    let first = "UPDATE derived SET state = 'rebuilding', done_ins = 0 WHERE tbl = 'author_day'";
    pg.batch_execute(first).await.unwrap();
    m.tick(at(now)).await;
    assert_eq!(lag(&registry, "stats"), age(now - day(-1)));
    let all =
        "CREATE TABLE days AS SELECT tbl, done_ins FROM derived; UPDATE derived SET done_ins = 0";
    pg.batch_execute(all).await.unwrap();
    m.tick(at(now)).await;
    assert_eq!(lag(&registry, "stats"), None);
    let back = "UPDATE derived d SET done_ins = b.done_ins FROM days b WHERE b.tbl = d.tbl";
    pg.batch_execute(back).await.unwrap();
    m.tick(at(day(-3))).await;
    assert_eq!(lag(&registry, "stats"), Some(0.0));
}

// maintain::lag_compact. Property: a job row of an earlier version, with no `waits_since`, gives 0. A run that the
// governor pauses leaves the pruned partition: from then on the lag counts from the end of that run, also after a
// second run that leaves it and after a restart of maintain. An end that a clock ahead wrote gives 0 and not less, and
// the next run that leaves the partition counts from its own end. The run that rewrites the partition gives 0, and the
// checkpoint names the rewrite. Source of truth: docs/spec/flow.md#metrics, docs/spec/data.md#compaction, the clock of
// the host around each run.
#[tokio::test]
async fn lag_compact() {
    const JOBS: [Job; 1] = [Job {
        go_ahead: false,
        ..daily("compaction", Work::Compaction)
    }];
    let db = TempDb::new().await;
    admin(&db, 0).await;
    events(&db, JANUARY, 20).await;
    repeats(&db).await;
    let pg = db.postgres();
    pg.batch_execute(
        "UPDATE repeats SET rows = 0, pruned_at = now(); \
         INSERT INTO job (name, state, checkpoint) \
         VALUES ('compact', 'done', '{\"table\": \"events\", \"part\": 202412, \"end_s\": 1}')",
    )
    .await
    .unwrap();
    let since = async || -> Option<i64> {
        let sql = "SELECT (checkpoint ->> 'waits_since')::int8 FROM job WHERE name = 'compact'";
        pg.query_one(sql, &[]).await.unwrap().get(0)
    };
    let _lock = db.store().collect_lock().await.unwrap();
    // One paused run at `now`, then the tick after it: the time of that tick.
    let paused = async |m: &mut Maintain<'_>, now: i64| {
        collect(&db, 0, Bulk::Pause, now).await;
        let (names, end) = until_idle(m, now).await;
        assert_eq!(names, ["compaction"]);
        end - TICK_MS
    };
    let again = HOUR_MS + MINUTE_MS;

    let (mut m, registry) = lagging(&db, &JOBS).await;
    let before = unix_ms(SystemTime::now());
    let last = paused(&mut m, NOW).await;
    let first = since().await.unwrap();
    assert!((before..=unix_ms(SystemTime::now())).contains(&first));
    assert_eq!(lag(&registry, "compact"), age(last - first));

    let last = paused(&mut m, NOW + again).await;
    assert_eq!(since().await, Some(first));
    assert_eq!(lag(&registry, "compact"), age(last - first));
    unlock(m).await;
    let (mut m, registry) = lagging(&db, &JOBS).await;
    assert_eq!(lag(&registry, "compact"), None);
    // The row of the last run has the time of the host, months before `NOW`, so the job is due at once.
    let last = paused(&mut m, last + TICK_MS).await;
    assert_eq!(since().await, Some(first));
    assert_eq!(lag(&registry, "compact"), age(last - first));

    let ahead = "UPDATE job SET checkpoint = jsonb_set(checkpoint, '{waits_since}', to_jsonb($1::int8)) \
                 WHERE name = 'compact'";
    let year = 365 * DAY_MS;
    pg.execute(ahead, &[&(NOW + year)]).await.unwrap();
    m.tick(at(last + 2 * TICK_MS)).await;
    assert_eq!(lag(&registry, "compact"), Some(0.0));
    let before = unix_ms(SystemTime::now());
    let last = paused(&mut m, NOW + 2 * again).await;
    let own = since().await.unwrap();
    assert!((before..=unix_ms(SystemTime::now())).contains(&own));
    assert_eq!(lag(&registry, "compact"), age(last - own));

    let (names, _) = with_go_ahead(&db, until_idle(&mut m, NOW + 3 * again)).await;
    assert_eq!(names, ["compaction", "compaction"]);
    assert_eq!(since().await, None);
    assert_eq!(lag(&registry, "compact"), Some(0.0));
    let sql = "SELECT checkpoint ->> 'part' FROM job WHERE name = 'compact'";
    let part: String = pg.query_one(sql, &[]).await.unwrap().get(0);
    assert_eq!(part, "202501");
}

// maintain::lag_backup. Property: a backup that started 3 h ago gives 3 h, whatever it took; a run that failed since,
// a verify, and a backup whose end is later than now by a clock that was ahead change nothing; without a target, and
// with one but no backup yet, there is no series. Source of truth: docs/spec/flow.md#metrics, docs/spec/data.md#postgresql
// ("Backup runs"), the rows planted here by SQL.
#[tokio::test]
async fn lag_backup() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let (mut m, registry) = lagging(&db, &[]).await;
    m.target = Some("file");
    m.tick(at(NOW)).await;
    assert_eq!(lag(&registry, "backup"), None);
    let sql = "INSERT INTO job (name, args, state, started, ended) \
               VALUES ('backup', jsonb_build_object('by', $1::text), $2, $3, $4)";
    for (by, state, started, ended) in [
        ("backup run", "done", NOW - 30 * HOUR_MS, NOW - 29 * HOUR_MS),
        ("backup run", "done", NOW - 3 * HOUR_MS, NOW - 2 * HOUR_MS),
        ("backup run", "failed", NOW - HOUR_MS, NOW - MINUTE_MS),
        ("backup verify", "done", NOW - HOUR_MS, NOW - MINUTE_MS),
        ("backup run", "done", NOW - MINUTE_MS, NOW + HOUR_MS),
    ] {
        let row = db.postgres();
        row.execute(sql, &[&by, &state, &at(started), &at(ended)])
            .await
            .unwrap();
    }
    m.tick(at(NOW)).await;
    assert_eq!(lag(&registry, "backup"), Some(10_800.0));
    m.target = None;
    m.tick(at(NOW)).await;
    assert_eq!(lag(&registry, "backup"), None);
}

// maintain::a_spill_is_told. Property: when a job ends, the log names each step of the jobs with a statement that wrote to
// the disk since the last look, once, with its statements and its bytes; a step that stayed in its memory and an end with
// nothing new give no line. Source of truth: docs/spec/statistics.md#spills, and the rows of `system.query_log` that the
// test writes.
#[tokio::test]
async fn a_spill_is_told() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let mut m = working(&db, no_target()).await;
    collect(&db, 0, Bulk::Pause, NOW).await;
    let (_guard, lines) = logs::tests::capture();
    let row = |step: &str, n: u64, bytes: u64| {
        format!(
            "INSERT INTO system.query_log (type, event_date, event_time, event_time_microseconds, query_id, ProfileEvents) \
             SELECT 'QueryFinish', toDate(at), at, at, 'bulk:{}:{step}.{n:016x}', \
             map('ExternalProcessingCompressedBytesTotal', {bytes}) FROM (SELECT now64(6) - 1 AS at)",
            db.name()
        )
    };
    m.jobs.spills_told = SystemTime::now() - Duration::from_secs(60);
    for (step, n, bytes) in [
        ("month_events", 1, 700),
        ("month_events", 2, 42),
        ("month_events", 3, 0),
        ("overlap", 4, 0),
    ] {
        db.clickhouse()
            .query(&row(step, n, bytes))
            .execute()
            .await
            .unwrap();
    }
    let (ran, now) = until_idle(&mut m, NOW).await;
    assert!(ran.len() > 1, "{ran:?}");
    let told = || -> Vec<(Value, Value, Value, Value)> {
        let lines: Vec<Value> = lines();
        let told = lines
            .iter()
            .filter(|l| l["bytes"].is_number() && l["step"].is_string());
        told.map(|l| {
            (
                l["step"].clone(),
                l["statements"].clone(),
                l["of"].clone(),
                l["bytes"].clone(),
            )
        })
        .collect()
    };
    let one = [("month_events".into(), 2.into(), 3.into(), 742.into())];
    assert_eq!(told(), one);
    until_idle(&mut m, now + DAY_MS).await;
    assert_eq!(told(), one);
}

// maintain::a_job_that_ended_holds_no_tick. Property: beside a ClickHouse that takes connections and never answers, the
// tick that takes the result of a job ends and writes its status row; what the job wrote to the disk is told at the first
// tick that the engine answers. Source of truth: docs/spec/flow.md#alerts (`EngineDown` comes from the ticks beside such an
// engine), docs/spec/statistics.md#spills, the row of `system.query_log` that the test writes.
#[tokio::test]
async fn a_job_that_ended_holds_no_tick() {
    let db = TempDb::new().await;
    admin(&db, 0).await;
    let (hold, held) = tokio::sync::watch::channel(false);
    let (store, own) = tokio::join!(behind(&db, held.clone()), behind(&db, held));
    let mut m = working(&db, no_target()).await;
    m.store = &store;
    let settings = Settings {
        arrivals: ARRIVALS,
        ..Settings::default()
    };
    m.jobs = Jobs::new(
        &TABLE,
        own,
        db.postgres_url(),
        checked(),
        no_target(),
        settings,
    );
    collect(&db, 0, Bulk::Pause, NOW).await;
    assert!(step(&mut m, NOW).await.is_some());
    m.jobs.spills_told = SystemTime::now() - Duration::from_secs(60);
    let row = format!(
        "INSERT INTO system.query_log (type, event_date, event_time, event_time_microseconds, query_id, ProfileEvents) \
         SELECT 'QueryFinish', toDate(at), at, at, 'bulk:{}:month_events.{:016x}', \
         map('ExternalProcessingCompressedBytesTotal', 700) FROM (SELECT now64(6) - 1 AS at)",
        db.name(),
        1
    );
    db.clickhouse().query(&row).execute().await.unwrap();
    let (_guard, lines) = logs::tests::capture();
    let told = || {
        let lines: Vec<Value> = lines();
        lines.iter().filter(|l| l["step"] == "month_events").count()
    };

    hold.send(true).unwrap();
    m.answer_wait = Duration::from_millis(100);
    let held = NOW + TICK_MS;
    within("a tick beside a held engine", m.tick(at(held))).await;
    assert_eq!(status(&db).await.at, at(held));
    assert_eq!(told(), 0);

    hold.send(false).unwrap();
    m.answer_wait = Duration::from_secs(86_400);
    step(&mut m, held + TICK_MS).await;
    assert_eq!(told(), 1);
}
