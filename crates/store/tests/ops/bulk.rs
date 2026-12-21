//! The bulk statements of the operations and their cancel (`ops::bulk`, docs/spec/deploy.md#upgrade, step 2): each
//! `BACKUP` and `RESTORE` of a backup, each step of a verify, the inserts of a rebuild and of the repair of a marked
//! day, and the reads of a scrub carry a bulk id of their record database, and `bulk::cancel` cancels the bulk
//! statements of its user and database, then returns when none runs. A throttled maintain is a user of the test whose
//! `BACKUP` and `RESTORE` read slowly (`Slow`). The truths: `system.processes`, `system.query_log` and
//! `system.backups` read as the admin user of the tests, the job and proof rows, and the target's own listing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::ops::backup::run;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, SAMPLE, Scope, Verify};
use bigbrotr_store::ops::{bulk, rebuild, repair, scrub};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::testkit::TempDb;

use super::backup::{DEC, clean, files, id_of, insert, plan, start, target};
use super::doctor::within;
use super::governor::with_go_ahead;
use super::record;

/// The bytes per second that each `BACKUP` and `RESTORE` of `Slow` reads (`max_backup_bandwidth`).
const BANDWIDTH: u64 = 20_000;

/// A user of the test whose `BACKUP` and `RESTORE` read at most `BANDWIDTH` bytes per second, by the settings
/// profile of its own name, with the grants of `admin` that `backup run`, `backup verify` and `bulk::cancel` use in
/// the database of the test and its two scratch databases. User and profile are `<database>_slow`, dropped when the
/// test ends, passed or failed.
struct Slow {
    name: String,
    ch: clickhouse::Client,
}

impl Slow {
    async fn new(db: &TempDb) -> Slow {
        let slow = Slow {
            name: format!("{}_slow", db.name()),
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
            format!("GRANT ALL ON {d}_piece.* TO {name}"),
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

// Property (race): a cancel that lands on the `RESTORE` with which a backup reads the rows of an increment is no damage
// of its chain: the run stops with the cancel (code 394) and sends no `BACKUP` of a new base after it, so it never
// copies a partition again past the cancel (crates/store/src/ops/backup/mod.rs, `PieceReader::rows`). Source of truth:
// `system.backups` as the admin user (the increment is the one `BACKUP` of the second run), the job rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_piece_read_starts_no_base() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2_000, 0).await;
    let t0 = start();
    run(db.store(), &target, plan(t0)).await.unwrap();
    insert(&db, DEC, 200, 10_000).await;
    let slow = Slow::new(&db).await;
    let store = slow.store(&db).await;
    let work = Box::pin(run(&store, &target, plan(t0 + 60)));
    let (ended, found, left) = Box::pin(cancel_during(&db, &store, "restore", work)).await;
    assert_eq!((found, left), (1, Vec::new()));
    let error = text(ended);
    assert!(error.contains("QUERY_WAS_CANCELLED"), "{error}");
    let second = id_of(&db, t0 + 60).await;
    let sent: Vec<(String, String)> = backups(&db, &target)
        .await
        .into_iter()
        .filter(|(name, _)| name.contains(&second))
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1, "BACKUP_CREATED", "{sent:?}");
    assert_eq!(backup_jobs(&db).await, ["done", "failed"]);
    clean(&target).await;
}

// Property (race): a cancel that lands on the `RESTORE` of a verify step proves nothing about the piece: the step
// stops with the cancel (code 394), writes no proof row and marks no chain, and the next verify proves the partition.
// A failed proof would raise `BackupVerifyFailed` and make the next backup a new base (docs/spec/deploy.md#backup-verify).
// Source of truth: the `backup_proof` rows, and the verify of the same backup after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_verify_step_proves_nothing() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2_000, 0).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    let slow = Slow::new(&db).await;
    let store = slow.store(&db).await;
    let step = v();
    let work = Box::pin(verify::run(&store, &target, None, Scope::Next, &step));
    let (ended, found, left) = Box::pin(with_go_ahead(
        &db,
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
    if query.starts_with("BACKUP TABLE") {
        Some("backup")
    } else if query.starts_with("RESTORE TABLE") && query.contains("_piece`") {
        Some("restore")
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
// carries a bulk id `bulk:<database>:<kind>.<16 hex digits>` of the record database, so `bulk::cancel` finds it; no
// such statement runs without one. Source of truth: `system.query_log` as the admin user, each statement of the test
// database and its scratch databases, sorted by its text into the kinds of the commands that send it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_bulk_statement_has_an_id() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    record(&db, &synthetic(20)).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    with_go_ahead(&db, async {
        verify::run(db.store(), &target, None, Scope::All, &v())
            .await
            .unwrap()
            .into_doc()
            .unwrap();
        rebuild::run(db.store(), Locator::Tags, &mut |_| {})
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
    assert_eq!(repair::rebuild_marked(db.store()).await.unwrap().len(), 1);
    let doc = scrub::sample(db.store(), std::num::NonZeroU64::new(5).unwrap())
        .await
        .unwrap();
    assert_eq!(doc.checked, 5);
    clean(&target).await;

    let logged: Vec<(String, String)> = db
        .query_log(
            "SELECT query_id, query FROM system.query_log WHERE type = 'QueryStart' \
             AND startsWith(current_database, ?) ORDER BY event_time_microseconds",
            1,
        )
        .await;
    let start = prefix(&db);
    let mut kinds = std::collections::BTreeSet::new();
    for (id, query) in &logged {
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
        kinds.insert(kind);
    }
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        ["backup", "rebuild", "repair", "restore", "scrub", "verify"]
    );
}
