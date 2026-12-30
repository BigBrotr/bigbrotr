//! The bulk statements of the operations and their cancel (`ops::bulk`, docs/spec/deploy.md#upgrade, step 2): each
//! `BACKUP` and `RESTORE` of a backup, each step of a verify, the inserts of a rebuild and of the repair of a marked
//! day, the reads of a scrub and of the check of a day carry a bulk id of their record database, and `bulk::cancel`
//! cancels the bulk statements of its user and database, then returns when none runs. A throttled maintain is a user of
//! the test whose `BACKUP` and `RESTORE` read slowly (`Slow`). The truths: `system.processes`, `system.query_log` and
//! `system.backups` read as the admin user of the tests, the job and proof rows, and the target's own listing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::discover::{Arrived, Cut, Events};
use bigbrotr_store::ops::backup::run;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, SAMPLE, Scope, Verify};
use bigbrotr_store::ops::{Hooks, bulk, rebuild, repair, scrub};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;
use clickhouse::insert_formatted::InsertFormatted;

use super::backup::{
    DEC, clean, entry, files, id_of, insert, manifest, plan, random_rows, restored, start, target,
};
use super::compact::ROOM;
use super::doctor::within;
use super::governor::with_go_ahead;
use super::record;

/// The bytes per second that each `BACKUP` and `RESTORE` of `Slow` reads (`max_backup_bandwidth`).
const BANDWIDTH: u64 = 20_000;

/// A user of the test whose `BACKUP` and `RESTORE` read at most `BANDWIDTH` bytes per second, by the settings
/// profile of its own name, with the grants of `admin` that `backup run`, `backup verify` and `bulk::cancel` use in
/// the database of the test and its two scratch databases. User and profile are `TempDb::own("slow")`, dropped when the
/// test ends, passed or failed.
struct Slow {
    name: String,
    ch: clickhouse::Client,
}

impl Slow {
    async fn new(db: &TempDb) -> Slow {
        let slow = Slow {
            name: db.own("slow"),
            ch: db.clickhouse().clone(),
        };
        let (name, d) = (&slow.name, db.name());
        for sql in [
            format!("CREATE SETTINGS PROFILE {name} SETTINGS max_backup_bandwidth = {BANDWIDTH}"),
            format!(
                "CREATE USER {name} IDENTIFIED WITH sha256_password BY '{}' SETTINGS PROFILE {name}",
                db.clickhouse_password()
            ),
            format!("GRANT ALL ON {d}.* TO {name}"),
            format!("GRANT ALL ON {d}_verify.* TO {name}"),
            format!(
                "GRANT SELECT ON system.parts, SELECT ON system.tables, SELECT ON system.disks, \
                 SELECT ON system.storage_policies, SELECT ON system.merge_tree_settings, SELECT ON system.backups, \
                 SELECT ON system.databases, SELECT ON system.processes, SELECT ON system.named_collections TO {name}"
            ),
            format!("GRANT READ, WRITE ON S3 TO {name}"),
            format!(
                "GRANT CREATE NAMED COLLECTION, ALTER NAMED COLLECTION, SHOW NAMED COLLECTIONS, NAMED COLLECTION \
                 ON bb_backup TO {name}"
            ),
        ] {
            slow.ch
                .query(&sql)
                .execute()
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        slow
    }

    async fn store(&self, db: &TempDb) -> Store {
        db.store_as(&self.name).await
    }
}

impl Drop for Slow {
    fn drop(&mut self) {
        let (name, ch) = (self.name.clone(), self.ch.clone());
        // Drop cannot await: the DROPs run on a thread with a runtime of its own.
        let dropped = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    for sql in [
                        format!("DROP USER IF EXISTS {name}"),
                        format!("DROP SETTINGS PROFILE IF EXISTS {name}"),
                    ] {
                        ch.query(&sql).execute().await?;
                    }
                    Ok::<(), clickhouse::error::Error>(())
                })
        })
        .join();
        if !matches!(dropped, Ok(Ok(()))) {
            eprintln!("user {}: not dropped", self.name);
        }
    }
}

/// The verify of a test: a guard of 1 byte, so the disk of the test engine always has room.
fn v() -> Verify {
    Verify {
        disk_free_min: bigbrotr_store::disk::DiskFreeMin::Bytes(1),
        lock_wait: Duration::from_secs(5),
        sample: SAMPLE,
        time: Duration::ZERO,
        daily: false,
    }
}

/// The start of the bulk ids of `db`.
fn prefix(db: &TempDb) -> String {
    format!("bulk:{}:", db.name())
}

/// `work`, and beside it: once a statement of `kind` of `db` runs, `bulk::cancel` of `store`, then the bulk
/// statements of `db` that still run. Returns the end of `work`, the count of the cancel and the ids left; panics when
/// `work` ends before a statement of `kind` ran.
async fn cancel_during<T: std::fmt::Debug>(
    db: &TempDb,
    store: &Store,
    kind: &str,
    work: impl Future<Output = T>,
) -> (T, u64, Vec<String>) {
    let start = format!("{}{kind}.", prefix(db));
    let done = AtomicBool::new(false);
    let (ended, cancelled) = within(&format!("the run or a statement {start}"), async {
        tokio::join!(
            async {
                let out = work.await;
                done.store(true, Ordering::SeqCst);
                out
            },
            async {
                loop {
                    let finished = done.load(Ordering::SeqCst);
                    let running: u64 = db
                        .clickhouse()
                        .query("SELECT count() FROM system.processes WHERE startsWith(query_id, ?)")
                        .bind(&start)
                        .fetch_one()
                        .await
                        .unwrap();
                    if running > 0 {
                        let found = bulk::cancel(store).await.unwrap();
                        return Some((found, bulk_running(db).await));
                    }
                    if finished {
                        return None;
                    }
                }
            }
        )
    })
    .await;
    let Some((found, left)) = cancelled else {
        panic!("the run ended before a statement {start} ran: {ended:?}");
    };
    (ended, found, left)
}

/// The statements of `db` that run with a bulk id or the id of an `OPTIMIZE` of compaction, by any user.
async fn bulk_running(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT query_id FROM system.processes \
             WHERE startsWith(query_id, ?) OR startsWith(query_id, ?) ORDER BY query_id",
        )
        .bind(prefix(db))
        .bind(format!("compact_{}_", db.name()))
        .fetch_all()
        .await
        .unwrap()
}

/// The `BACKUP` statements at the target of `db` as `system.backups` holds them: the piece and its status, in the
/// order of their start.
async fn backups(db: &TempDb, target: &Target) -> Vec<(String, String)> {
    let head = target.clickhouse("pieces/");
    db.clickhouse()
        .query(
            "SELECT name, toString(status) FROM system.backups WHERE startsWith(name, ?) \
             AND status IN ('CREATING_BACKUP', 'BACKUP_CREATED', 'BACKUP_FAILED', 'BACKUP_CANCELLED') \
             ORDER BY start_time, name",
        )
        .bind(head.trim_end_matches("')"))
        .fetch_all()
        .await
        .unwrap()
}

/// The states of the `job` rows `backup`, oldest first.
async fn backup_jobs(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT state FROM job WHERE name = 'backup' ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The engine's text of a failed run, which names its code.
fn text<T: std::fmt::Debug>(ended: Result<T, bigbrotr_store::Error>) -> String {
    match ended {
        Ok(done) => panic!("the run ended well: {done:?}"),
        Err(e) => e.to_string(),
    }
}

// Property (docs/spec/deploy.md#upgrade, step 2): `bulk::cancel` on a backup whose `BACKUP` of a piece runs slowly
// cancels it, and when it returns `system.processes` holds no bulk id of the database. The run stops with the engine's
// cancel (code 394) and sends no other `BACKUP`: one statement at the target, ended; the job row is `failed` and no
// manifest is written, so the next expiry removes the piece. Source of truth: `system.processes` and
// `system.backups` as the admin user, the job row, the listing of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_a_throttled_backup() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2_000, 0).await;
    let slow = Slow::new(&db).await;
    let store = slow.store(&db).await;
    let t0 = start();
    let work = Box::pin(run(&store, &target, plan(t0)));
    let (ended, found, left) = Box::pin(cancel_during(&db, &store, "backup", work)).await;
    assert_eq!((found, left), (1, Vec::new()));
    let error = text(ended);
    assert!(error.contains("QUERY_WAS_CANCELLED"), "{error}");
    let sent = backups(&db, &target).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_ne!(sent[0].1, "CREATING_BACKUP", "{sent:?}");
    assert_eq!(backup_jobs(&db).await, ["failed"]);
    let run_id = id_of(&db, t0).await;
    let manifests: Vec<String> = files(&target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| p.starts_with(&format!("backups/{run_id}/BACKUP.json")))
        .collect();
    assert_eq!(manifests, Vec::<String>::new());
    clean(&target).await;
}

// Property (race): the rows of a piece are known also when its `BACKUP` takes longer than a replaced part stays in
// `system.parts`, while rows come into the partition all the time: parts come between the first read and the `BACKUP`,
// are merged while it runs, and are gone at its end. The partition is copied once, and the piece restores to its
// `rows`. Sources of truth: `system.backups` and ClickHouse's RESTORE of the piece. A replaced part stays 5 s here, and
// the `BACKUP` of 4.8 MB takes 24 s by `max_backup_bandwidth`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_backup_beside_inserts_is_one_copy() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let slow = Slow::new(&db).await;
    let sql = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
    sql(format!(
        "ALTER SETTINGS PROFILE {} SETTINGS max_backup_bandwidth = 200000",
        slow.name
    ))
    .await;
    sql(
        "ALTER TABLE events MODIFY SETTING old_parts_lifetime = 5, cleanup_delay_period = 1, \
         max_cleanup_delay_period = 1, cleanup_delay_period_random_add = 0"
            .to_owned(),
    )
    .await;
    random_rows(&db, 150_000, 0).await;
    let store = slow.store(&db).await;
    let writer = async {
        let mut second = 1_000_000;
        loop {
            insert(&db, DEC, 1, second).await;
            second += 1;
        }
    };
    let done = tokio::select! {
        done = run(&store, &target, plan(start())) => done.unwrap(),
        () = writer => unreachable!("the writer goes on"),
    };
    let m = manifest(&target, &done.id).await;
    let e = entry(&m, "events", "202412");
    let copies: u64 = db
        .clickhouse()
        .query("SELECT count() FROM system.backups WHERE position(name, ?) > 0")
        .bind(format!("{}/{}", db.name(), e.piece))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(copies, 1);
    assert_eq!(restored(&db, &e.piece, "r_long").await, e.rows);
    clean(&target).await;
}

/// A statement of `client` with the query id `id` that runs until it is killed: 600 blocks of one row, each 0.1 s of
/// engine time, so the query of a failed test ends by itself.
fn hold(client: &clickhouse::Client, id: &str) -> tokio::task::JoinHandle<()> {
    let (ch, id) = (client.clone(), id.to_owned());
    tokio::spawn(async move {
        // Killed by the test or by the cancel: its error is the expected end.
        let _ = ch
            .query("SELECT count() FROM numbers(600) WHERE sleepEachRow(0.1) = 0 SETTINGS max_block_size = 1")
            .with_setting("query_id", id)
            .execute()
            .await;
    })
}

// Property (hostile ids): `bulk::cancel` cancels the statements of its user with a bulk id of its database or the id of
// an `OPTIMIZE` of compaction of its database (docs/spec/data.md#compaction), and no other: not the ids of the
// databases `<database>:x` and `<database>_x`, whose names start with this one's, and not a statement of another
// user with a bulk id of this database, which a user that may choose its query id can send. With none of its
// statements running it cancels 0, also after a `KILL QUERY` that finds no statement (an answer of no bytes). Source of
// truth: the ids started here, and `system.processes` as the admin user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_spares_other_statements() {
    let db = TempDb::new().await;
    let d = db.name();
    let admin = db.clickhouse();
    let collect = db.clickhouse_as("collect");
    assert_eq!(bulk::cancel(db.store()).await.unwrap(), 0);
    let ours = [format!("bulk:{d}:scrub.0"), format!("compact_{d}_events")];
    let theirs = [
        (admin, format!("bulk:{d}:x:scrub.0")),
        (admin, format!("compact_{d}_x_events")),
        (&collect, format!("bulk:{d}:scrub.1")),
    ];
    let mut held: Vec<_> = ours.iter().map(|id| hold(admin, id)).collect();
    held.extend(theirs.iter().map(|(client, id)| hold(client, id)));
    let all: Vec<&String> = ours.iter().chain(theirs.iter().map(|(_, id)| id)).collect();
    within("the held statements run", async {
        loop {
            let n: u64 = admin
                .query("SELECT count() FROM system.processes WHERE has(?, query_id)")
                .bind(&all)
                .fetch_one()
                .await
                .unwrap();
            if n == 5 {
                break;
            }
        }
    })
    .await;
    let found = bulk::cancel(db.store()).await.unwrap();
    let left: Vec<String> = admin
        .query("SELECT query_id FROM system.processes WHERE has(?, query_id) ORDER BY query_id")
        .bind(&all)
        .fetch_all()
        .await
        .unwrap();
    for (_, id) in &theirs {
        admin
            .query("KILL QUERY WHERE query_id = ? SYNC")
            .bind(id)
            .execute()
            .await
            .unwrap();
    }
    for h in held {
        h.await.unwrap();
    }
    let mut spared: Vec<String> = theirs.iter().map(|(_, id)| id.clone()).collect();
    spared.sort();
    assert_eq!((found, left), (2, spared));
}

// Property (restricted): a user without `SELECT` on `system.processes` gets the engine's `ACCESS_DENIED` from
// `bulk::cancel`, never a cancel of 0 statements. Source of truth: the grants of `reader` (docs/spec/deploy.md#monitoring:
// no grant on `system`), as the reader of this test.
#[tokio::test]
async fn cancel_needs_the_processes_grant() {
    let db = TempDb::new().await;
    let reader = db.store_as(&db.reader().await).await;
    let refused = text(bulk::cancel(&reader).await);
    assert!(refused.contains("ACCESS_DENIED"), "{refused}");
}

// Property (race): a cancel that lands on the `RESTORE` of a verify step proves nothing about the piece: the step
// stops with the cancel (code 394), writes no proof row and marks no chain, and the next verify proves the partition.
// A failed proof would raise `BackupVerifyFailed` and make the next backup a new base (docs/spec/deploy.md#backup-verify).
// Source of truth: the `backup_proof` rows, and the verify of the same backup after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_verify_step_proves_nothing() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    insert(&db, DEC, 2_000, 0).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    let slow = Slow::new(&db).await;
    let store = slow.store(&db).await;
    let step = v();
    let work = Box::pin(verify::run(&store, &target, None, Scope::Next, &step));
    let (ended, found, left) = Box::pin(with_go_ahead(
        &db,
        &collect,
        cancel_during(&db, &store, "verify", work),
    ))
    .await;
    assert_eq!((found, left), (1, Vec::new()));
    let error = text(ended);
    assert!(error.contains("QUERY_WAS_CANCELLED"), "{error}");
    let proofs: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM backup_proof", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(proofs, 0);
    let again = with_go_ahead(
        &db,
        &collect,
        verify::run(db.store(), &target, None, Scope::Next, &v()),
    )
    .await
    .unwrap()
    .into_doc()
    .unwrap();
    assert!(again.ok, "{again:?}");
    clean(&target).await;
}

/// The kind of a bulk statement by its text, as the code of each command writes it; `None` for any other statement.
fn kind_of(query: &str) -> Option<&'static str> {
    if query.starts_with("BACKUP TABLE") || query.starts_with("SELECT _part, countIf(_row_exists)")
    {
        Some("backup")
    } else if query.starts_with("RESTORE TABLE") || query.starts_with("CHECK TABLE") {
        Some("verify")
    } else if query.starts_with("INSERT INTO") && query.contains("FROM events") {
        Some(if query.contains("_partition_id = ") {
            "rebuild"
        } else {
            "repair"
        })
    } else if query.contains("FROM events FINAL") || query.contains("lower(hex(sig)) AS sig_hex") {
        Some("scrub")
    } else {
        None
    }
}

// Property: each bulk statement of a backup, a verify step, a rebuild, the repair of a marked day and a scrub sample
// carries a bulk id `bulk:<database>:<kind>.<16 hex digits>` of the record database, so `bulk::cancel` finds it; no such
// statement runs without one. Each one that reads rows runs in the workload `jobs`, and a `BACKUP` and a `RESTORE` keep
// the settings of `admin` (docs/spec/flow.md#jobs-limits). Source of truth: `system.query_log` as the admin user, each
// statement of the test database and its scratch databases, sorted by its text into the kinds of the commands that send
// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_bulk_statement_has_an_id() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let target = target(&db).await;
    record(&db, &synthetic(20)).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    with_go_ahead(&db, &collect, async {
        verify::run(db.store(), &target, None, Scope::All, &v())
            .await
            .unwrap()
            .into_doc()
            .unwrap();
        rebuild::run(db.store(), Locator::Tags, ROOM, &mut |_| {})
            .await
            .unwrap();
    })
    .await;
    let ins: i32 = db
        .clickhouse()
        .query("SELECT toInt32(max(ins)) FROM events")
        .fetch_one()
        .await
        .unwrap();
    marked_day::mark(db.postgres(), Locator::IdIndex, ins, SystemTime::now())
        .await
        .unwrap();
    assert_eq!(
        repair::rebuild_marked_with(db.store(), None, Hooks::default())
            .await
            .unwrap()
            .len(),
        1
    );
    let doc = scrub::sample(db.store(), std::num::NonZeroU64::new(5).unwrap())
        .await
        .unwrap();
    assert_eq!(doc.checked, 5);
    // A part under a lightweight `DELETE`: the backup reads its mask.
    db.clickhouse()
        .query("DELETE FROM sightings WHERE created_at = (SELECT min(created_at) FROM sightings)")
        .execute()
        .await
        .unwrap();
    run(db.store(), &target, plan(start() + 60)).await.unwrap();
    clean(&target).await;

    let logged: Vec<(String, String, String)> = db
        .query_log(
            "SELECT query_id, query, Settings['workload'] FROM system.query_log WHERE type = 'QueryStart' \
             AND startsWith(current_database, ?) ORDER BY event_time_microseconds",
            1,
        )
        .await;
    let start = prefix(&db);
    let mask = logged
        .iter()
        .filter(|(_, q, _)| q.starts_with("SELECT _part, "));
    assert_eq!(mask.count(), 1);
    let mut kinds = std::collections::BTreeSet::new();
    for (id, query, workload) in &logged {
        let Some(kind) = kind_of(query) else {
            continue;
        };
        let n = id
            .strip_prefix(&start)
            .and_then(|rest| rest.strip_prefix(kind))
            .and_then(|rest| rest.strip_prefix('.'));
        assert!(
            n.is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit())),
            "{kind} {id}: {query}"
        );
        let moves_parts = query.starts_with("BACKUP") || query.starts_with("RESTORE");
        let of_jobs = if moves_parts { "" } else { "jobs" };
        assert_eq!(workload, of_jobs, "{kind}: {query}");
        kinds.insert(kind);
    }
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        ["backup", "rebuild", "repair", "scrub", "verify"]
    );
}

/// A table `src` of the numbers 0 to 999 and an empty table `dst` of the same column, in the database of `db`.
async fn tables(db: &TempDb) {
    for sql in [
        "CREATE TABLE src (n UInt64) ENGINE = MergeTree ORDER BY n",
        "INSERT INTO src SELECT number FROM numbers(1000)",
        "CREATE TABLE dst (n UInt64) ENGINE = MergeTree ORDER BY n",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
}

/// The id and the rows written of each finished statement of `db` whose text starts with `start`, in the order of
/// their end, once there are `n`.
async fn finished(db: &TempDb, start: &str, n: usize) -> Vec<(String, u64)> {
    db.query_log(
        &format!(
            "SELECT query_id, written_rows FROM system.query_log WHERE type = 'QueryFinish' \
             AND current_database = ? AND startsWith(query, '{start}') ORDER BY event_time_microseconds"
        ),
        n,
    )
    .await
}

// Property (docs/spec/statistics.md#spills): of the statements of the jobs that ended in a time, `spills` gives each step
// with one that wrote to the disk, how many of its statements did, and the bytes; a step that stayed in its memory, a
// statement that no job sent, one of another database and one outside the time are in none. Source of truth: the test's own
// statements, with a bound that each one is under or over, and the counters of `system.query_log`.
#[tokio::test]
async fn a_step_that_spilled_is_told() {
    let (db, other) = tokio::join!(TempDb::new(), TempDb::new());
    let sort = async |db: &TempDb, kind: &str, bytes: u64| {
        let sql = format!(
            "SELECT length(groupArray(number)) FROM (SELECT number FROM numbers(300000) ORDER BY sipHash64(number)) \
             SETTINGS max_bytes_before_external_sort = {bytes}, max_bytes_ratio_before_external_sort = 0"
        );
        let rows = if kind.is_empty() {
            db.clickhouse().query(&sql).fetch_one::<u64>().await
        } else {
            let job = db.store().job_query(&sql, kind).unwrap();
            job.fetch_one::<u64>().await
        };
        assert_eq!(rows.unwrap(), 300_000);
    };
    // The engine logs a statement after its answer.
    let logged = async |db: &TempDb, n: usize| {
        let sql = "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                   AND startsWith(query, 'SELECT length(groupArray(number))')";
        assert_eq!(db.query_log::<String>(sql, n).await.len(), n);
    };
    sort(&db, "too_early", 1).await;
    logged(&db, 1).await;
    let from = SystemTime::now();
    assert_eq!(
        db.store().spills(from, SystemTime::now()).await.unwrap(),
        []
    );
    for (kind, bytes) in [
        ("month.one", 1),
        ("month.one", 1_000_000),
        ("month.one", 0),
        ("all_in_memory", 0),
        ("two", 1),
        ("", 1),
    ] {
        sort(&db, kind, bytes).await;
    }
    sort(&other, "of_another", 1).await;
    logged(&other, 1).await;
    logged(&db, 7).await;
    let to = SystemTime::now();
    sort(&db, "too_late", 1).await;

    let mut told = db.store().spills(from, to).await.unwrap();
    told.sort_by(|a, b| a.step.cmp(&b.step));
    let of: Vec<(&str, u64, u64)> = told
        .iter()
        .map(|s| (s.step.as_str(), s.statements, s.of))
        .collect();
    assert_eq!(of, [("month.one", 2, 3), ("two", 1, 1)]);
    let bytes: u64 = db
        .query_log::<u64>(
            &format!(
                "SELECT ProfileEvents['ExternalSortCompressedBytes'] FROM system.query_log WHERE type = 'QueryFinish' \
                 AND current_database = ? AND startsWith(query_id, '{}month.one.')",
                prefix(&db)
            ),
            3,
        )
        .await
        .iter()
        .sum();
    assert!(bytes > 0 && told[0].bytes == bytes, "{told:?} {bytes}");
}

/// True when `id` is a bulk id of `db` and `kind`: `bulk:<database>:<kind>.<16 hex digits>`.
fn bulk_id_of(db: &TempDb, kind: &str, id: &str) -> bool {
    id.strip_prefix(&format!("{}{kind}.", prefix(db)))
        .is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

// Property (docs/spec/flow.md#jobs-limits, the door is the one path from `crates/jobs` to ClickHouse): from outside the
// crate, an `INSERT … SELECT` through `Store::job_query`, with a value bound by the caller, runs with a bulk id of its
// database and its kind (`bulk:<database>:<kind>.<16 hex digits>`, which `bulk::cancel` finds) and writes the rows of
// its `SELECT`. Source of truth: `system.query_log` as the admin user, and the test's own count of the source rows that
// the `SELECT` names.
#[tokio::test]
async fn job_query_from_outside() {
    let db = TempDb::new().await;
    tables(&db).await;
    let own: u64 = db
        .clickhouse()
        .query("SELECT count() FROM src WHERE n % 3 = 0")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(own, 334);
    db.store()
        .job_query(
            "INSERT INTO dst SELECT n FROM src WHERE n % ? = 0",
            "day_pass.v-1",
        )
        .unwrap()
        .bind(3)
        .execute()
        .await
        .unwrap();
    let logged = finished(&db, "INSERT INTO dst", 1).await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    let (id, written) = &logged[0];
    assert!(bulk_id_of(&db, "day_pass.v-1", id), "{id}");
    assert_eq!(*written, own);
    let stored: u64 = db
        .clickhouse()
        .query("SELECT count() FROM dst")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(stored, own);
}

// Property: the bytes of a file that a caller sends through `Store::job_insert` are the rows of the table, and the
// insert runs with a bulk id of its kind; a kind that no id can hold is refused. Source of truth: the numbers sent, and
// `system.query_log` as the admin user.
#[tokio::test]
async fn job_insert_of_a_file() {
    let db = TempDb::new().await;
    tables(&db).await;
    let body = |mut insert: InsertFormatted| async {
        for part in ["7\n1", "1\n", "13\n"] {
            insert.send(part.into()).await?;
        }
        insert.end().await
    };
    let send = async |kind| {
        let store = db.store();
        store
            .job_insert("INSERT INTO dst FORMAT CSV", kind, body)
            .await
    };
    send("import.rows").await.unwrap();
    let stored: Vec<u64> = db
        .clickhouse()
        .query("SELECT n FROM dst ORDER BY n")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(stored, [7, 11, 13]);
    let logged = finished(&db, "INSERT INTO dst", 1).await;
    let [(id, written)] = &logged[..] else {
        panic!("{logged:?}")
    };
    assert!(bulk_id_of(&db, "import.rows", id), "{id}");
    assert_eq!(*written, 3);
    assert!(send("a b").await.is_err());
}

// Property: a `SELECT` through `Store::job_query` returns the rows that the test's own read of the same table
// gives, in the same order, and runs with a bulk id of its kind. Source of truth: the read of the test's client, and
// `system.query_log` as the admin user.
#[tokio::test]
async fn job_query_select() {
    let db = TempDb::new().await;
    tables(&db).await;
    let got: Vec<u64> = db
        .store()
        .job_query("SELECT n FROM src WHERE n >= ? ORDER BY n DESC", "read")
        .unwrap()
        .bind(990)
        .fetch_all()
        .await
        .unwrap();
    let own: Vec<u64> = db
        .clickhouse()
        .query("SELECT n FROM src WHERE n >= 990 ORDER BY n DESC")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(own, (990..1000).rev().collect::<Vec<u64>>());
    assert_eq!(got, own);
    let logged = finished(&db, "SELECT n FROM src WHERE n >= ", 2).await;
    let ids: Vec<&String> = logged
        .iter()
        .map(|(id, _)| id)
        .filter(|id| id.starts_with(&prefix(&db)))
        .collect();
    assert_eq!(ids.len(), 1, "{logged:?}");
    assert!(bulk_id_of(&db, "read", ids[0]), "{}", ids[0]);
}

// Property (docs/spec/flow.md#jobs-limits): a statement through `Store::job_query` runs in the workload `jobs` under
// the memory limit and the spill of the profile `bb_jobs`. Source of truth: the settings of the statement in
// `system.query_log`, against `system.settings_profile_elements`, both as the admin user.
#[tokio::test]
async fn job_query_in_workload() {
    let db = TempDb::new().await;
    let one: u8 = db
        .store()
        .job_query("SELECT 1 AS in_workload", "read")
        .unwrap()
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(one, 1);
    let logged: Vec<Vec<(String, String)>> = db
        .query_log(
            "SELECT arraySort(arrayFilter(s -> has(['workload', 'max_memory_usage', \
               'max_bytes_before_external_group_by', 'max_bytes_before_external_sort'], s.1), \
               CAST(Settings, 'Array(Tuple(String, String))'))) \
             FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND startsWith(query, 'SELECT 1 AS in_workload')",
            1,
        )
        .await;
    let profile: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull(setting_name) AS name, assumeNotNull(value) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_jobs' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(profile.len(), 4, "{profile:?}");
    assert_eq!(profile[3], ("workload".to_owned(), "jobs".to_owned()));
    assert_eq!(logged, [profile]);
}

// Property (docs/spec/flow.md#jobs-limits): the reads of a discovery pass run under the limits of a job as `census`, and
// as `reader`, the login of `relay discover`, which may take no other limits, under the fixed ones of its own; each
// with a bulk id. Source of truth: the answers, and the settings of the statements in `system.query_log` against those
// of the profiles in `system.settings_profile_elements`, both as the admin user.
#[tokio::test]
async fn discovery_limits_of_its_login() {
    let db = TempDb::new().await;
    let mut want = Vec::new();
    for (user, profile, workload) in [
        ("census".to_owned(), "bb_jobs", "jobs"),
        (db.reader().await, "bb_reader", "reads_operator"),
    ] {
        let store = db.store_as(&user).await;
        assert_eq!(store.first_day(&[Events::Links]).await.unwrap(), None);
        let arrived = Arrived {
            days: (20_000, 20_001),
            epochs: Some((1, 2)),
        };
        let cuts = store.arrived_of(&[Events::Links], arrived, 1).await;
        assert!(cuts.unwrap().is_empty());
        let cut = Cut {
            source: Events::Links,
            kinds: None,
            authors: (0, 255),
            events: 0,
        };
        let found = store.mentions(arrived, &cut).await.unwrap();
        assert_eq!((found.events, found.texts.len()), (0, 0));
        let memory: String = db
            .clickhouse()
            .query(
                "SELECT assumeNotNull(value) FROM system.settings_profile_elements \
                 WHERE profile_name = ? AND setting_name = 'max_memory_usage'",
            )
            .bind(profile)
            .fetch_one()
            .await
            .unwrap();
        // the first day, the count of what arrived and the mentions
        want.extend(vec![(workload.to_owned(), memory); 3]);
    }
    let logged: Vec<(String, String)> = db
        .query_log(
            "SELECT Settings['workload'], Settings['max_memory_usage'] FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? \
               AND startsWith(query_id, concat('bulk:', current_database, ':discover.')) ORDER BY ALL",
            6,
        )
        .await;
    assert_eq!(logged, want);
}

// Property (hostile): a statement that needs more memory than one of a job may take fails alone through the door, with
// code 241, and writes nothing: an `IN` set does not spill. Outside the door the same statement ends, with more memory
// than the limit. Source of truth: the answers, the rows of the table, and `system.query_log` as the admin user. The
// profile `bb_jobs` itself: `job_query_in_workload`, and `limits_follow_the_machine` for its values.
#[tokio::test]
async fn limit_enforced() {
    const LIMIT: u64 = 50_000_000;
    let db = TempDb::new().await;
    tables(&db).await;
    let store = db
        .store_limited(&format!("workload = 'jobs', max_memory_usage = {LIMIT}"))
        .await;
    // The set of the 5,000,000 numbers alone takes more: at least 8 B each, in a table at most half full.
    let sql = "INSERT INTO dst SELECT n FROM src WHERE n IN (SELECT number FROM numbers(5000000))";
    let refused = store
        .job_query(sql, "heavy")
        .unwrap()
        .execute()
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("Code: 241."), "{refused}");
    let rows = "SELECT count() FROM dst";
    let ch = db.clickhouse();
    assert_eq!(ch.query(rows).fetch_one::<u64>().await.unwrap(), 0);
    ch.query(sql).execute().await.unwrap();
    assert_eq!(ch.query(rows).fetch_one::<u64>().await.unwrap(), 1_000);
    let logged: Vec<(i32, String, bool)> = db
        .query_log(
            &format!(
                "SELECT exception_code, Settings['workload'], memory_usage > {LIMIT} FROM system.query_log \
                 WHERE type != 'QueryStart' AND current_database = ? AND startsWith(query, 'INSERT INTO dst') \
                 ORDER BY event_time_microseconds"
            ),
            2,
        )
        .await;
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert_eq!((logged[0].0, logged[0].1.as_str()), (241, "jobs"));
    assert_eq!(logged[1], (0, String::new(), true));
}

// Property (race): two statements of one kind at once each run with an id of their own; the engine refuses a query
// whose id runs (code 216), so with one id the second would fail. The first holds until the test kills it. Source of
// truth: `system.processes` and `system.query_log` as the admin user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_query_same_kind_at_once() {
    let db = TempDb::new().await;
    let start = format!("{}same.", prefix(&db));
    let first = db
        .store()
        .job_query(
            "SELECT count() FROM numbers(600) WHERE sleepEachRow(0.1) = 0 SETTINGS max_block_size = 1",
            "same",
        )
        .unwrap();
    let (held, (running, second)) = tokio::join!(first.fetch_one::<u64>(), async {
        let running: String = within("the first statement runs", async {
            loop {
                let ids: Vec<String> = db
                    .clickhouse()
                    .query("SELECT query_id FROM system.processes WHERE startsWith(query_id, ?)")
                    .bind(&start)
                    .fetch_all()
                    .await
                    .unwrap();
                if let Some(id) = ids.into_iter().next() {
                    break id;
                }
            }
        })
        .await;
        let second: u64 = db
            .store()
            .job_query("SELECT toUInt64(7)", "same")
            .unwrap()
            .fetch_one()
            .await
            .unwrap();
        db.clickhouse()
            .query("KILL QUERY WHERE query_id = ? SYNC")
            .bind(&running)
            .execute()
            .await
            .unwrap();
        (running, second)
    });
    assert_eq!(second, 7);
    let e = held.unwrap_err().to_string();
    assert!(e.contains("QUERY_WAS_CANCELLED"), "{e}");
    let logged = finished(&db, "SELECT toUInt64(7)", 1).await;
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(bulk_id_of(&db, "same", &running), "{running}");
    assert!(bulk_id_of(&db, "same", &logged[0].0), "{logged:?}");
    assert_ne!(logged[0].0, running);
}

// Property (hostile input): a kind with `:` (its ids would not be found by the cancel), an empty kind, a kind with a
// space, an upper-case letter, a `/` or a non-ASCII letter is refused before any statement exists, with an error that
// names the kind; no statement of the database runs with a bulk id but the one sent after them with a good kind. Source
// of truth: `system.query_log` as the admin user, read once the good statement is logged.
#[tokio::test]
async fn job_query_kind_refused() {
    let db = TempDb::new().await;
    for kind in ["a:b", "", "a b", "A", "a/b", "é"] {
        let Err(e) = db.store().job_query("SELECT 1", kind) else {
            panic!("kind {kind:?} taken");
        };
        assert!(e.to_string().contains(&format!("{kind:?}")), "{e}");
        assert_eq!(e.exit_code(), 1, "{e}");
    }
    let one: u8 = db
        .store()
        .job_query("SELECT 1", "ok")
        .unwrap()
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(one, 1);
    let ids: Vec<String> = db
        .query_log(
            "SELECT query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND startsWith(query_id, 'bulk:')",
            1,
        )
        .await;
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(bulk_id_of(&db, "ok", &ids[0]), "{ids:?}");
}

// Property (restricted): a store whose ClickHouse URL names no database runs in the default database of its user, whose
// name the store does not know, so the id of a job statement would name no database that the cancel reads: `job_query`
// refuses, as a configuration error (exit 2) that names the form of the URL. Source of truth: the URL of the test
// engine without its database.
#[tokio::test]
async fn job_query_needs_a_database() {
    let db = TempDb::new().await;
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let store = Store::connect(&ch, &db.postgres_url()).await.unwrap();
    let Err(e) = store.job_query("SELECT 1", "read") else {
        panic!("a store with no database took a job statement");
    };
    assert!(e.to_string().contains("names no database"), "{e}");
    assert_eq!(e.exit_code(), 2, "{e}");
}
