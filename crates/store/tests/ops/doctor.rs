//! `doctor` (docs/spec/cli.md#doctor): the five invariants of docs/spec/data.md#write-chain, the document and its
//! committed schema.

use std::time::{Duration, SystemTime};

use bigbrotr_store::ops::OpsReport;
use bigbrotr_store::ops::doctor::{
    Args, Day, DoctorDoc, closed_days, off_days, put_checks, run_with,
};
use bigbrotr_store::pg::rows::invariant_day::Invariant;
use bigbrotr_store::testkit::TempDb;

use super::COPY;

/// Returns when a backend of this database other than the test's own waits on a lock.
pub(crate) async fn waiting(db: &TempDb) {
    waiting_n(db, 1).await;
}

/// Returns when `n` backends of this database other than the test's own wait on a lock.
async fn waiting_n(db: &TempDb, n: i64) {
    loop {
        let waiters: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if waiters >= n {
            return;
        }
    }
}

/// No bound on doctor's wait for the epoch in flight: it ends only by its two events, the epoch acknowledged or
/// the lock gone, so a slow disk makes a test slow and never red. The bound is tested with a wait of 0
/// (`epoch_in_flight_past_the_wait_is_exit_1`).
const NO_BOUND: Duration = Duration::MAX;

/// The end of each wait of a test for doctor or for the lock. A doctor that misses one of the two events waits for
/// ever under `NO_BOUND`; without this end the regression hangs `cargo test` and never turns the gate red. The seven
/// tests of doctor take 14 s together and the worst stall of the dev disk seen is 120 s; this is far above both.
const TEST_WAIT_MAX: Duration = Duration::from_secs(1_800);

/// The output of `wait`, or a panic that says `what` did not happen when `TEST_WAIT_MAX` ends first.
pub(crate) async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(TEST_WAIT_MAX, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in {TEST_WAIT_MAX:?}"))
}

/// One UTC day in milliseconds.
pub(super) const DAY_MS: i64 = 86_400_000;

/// `doctor` on the insert day `today` with no bound on the wait, as `--full` when `full`; its exit code and document.
pub(super) async fn doctor_on(db: &TempDb, today: Day, full: bool) -> (u8, DoctorDoc) {
    let doc = run_with(
        db.store(),
        Args {
            today,
            full,
            ..Args::waiting(NO_BOUND)
        },
    )
    .await
    .unwrap();
    (OpsReport::Doctor(Box::new(doc.clone())).exit_code(), doc)
}

/// Stores the checks of the insert day `day` by a count of the tests, in the place of the day job.
async fn check(db: &TempDb, day: Day) {
    let of_day = u16::try_from(day).unwrap();
    let off = off_days(db.store(), (of_day, of_day)).await.unwrap() == [of_day];
    let mut found = Vec::new();
    for (name, faults) in [
        (
            Invariant::CopiesWithoutEvent,
            format!(
                "SELECT count() FROM (SELECT created_at, id FROM copy_changes GROUP BY created_at, id HAVING min(insert_day) = {day}) \
                 WHERE (created_at, id) NOT IN (SELECT created_at, id FROM events)"
            ),
        ),
        (
            Invariant::EventsWithoutCopy,
            format!(
                "SELECT uniqExact(created_at, id) FROM events WHERE insert_day = {day} AND NOT {off} \
                   AND (created_at, id) NOT IN (SELECT created_at, id FROM copy_changes) \
                   AND (insert_day, created_at, id) NOT IN (SELECT insert_day, created_at, id FROM prune_kept) \
                   AND _partition_id NOT IN (SELECT toString(arrayJoin(JSONExtract(arg, 'Array(UInt32)'))) \
                                             FROM prune_log FINAL WHERE what = 'provenance')"
            ),
        ),
    ] {
        let n: u64 = db.clickhouse().query(&faults).fetch_one().await.unwrap();
        found.push((day, name, n));
    }
    put_checks(
        db.store(),
        day..=day,
        &found,
        SystemTime::now(),
        Duration::ZERO,
    )
    .await
    .unwrap();
}

/// Checks every day that `closed_days` gives at `today`; returns those days.
pub(super) async fn check_closed(db: &TempDb, today: Day) -> Vec<Day> {
    let days = closed_days(db.store(), today).await.unwrap();
    for &day in &days {
        check(db, day).await;
    }
    days
}

/// A PostgreSQL session of its own on the database of `db`; dropping it ends the session.
pub(super) async fn pg_session(db: &TempDb) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// The `config_log` row of a start of collect at `at_ms` with `provenance` (`all` or `off`).
pub(super) async fn config_start(db: &TempDb, at_ms: i64, provenance: &str) {
    db.clickhouse()
        .query(
            "INSERT INTO config_log (at, config_hash, provenance, levels) \
             VALUES (fromUnixTimestamp64Milli(?), '', ?, '{}')",
        )
        .bind(at_ms)
        .bind(provenance)
        .execute()
        .await
        .unwrap();
}

/// Breaks the first active part of `table` on disk and loads the table again, as a server start after a lost write
/// does: the engine sets the part aside in `detached/` with the reason `broken-on-start`. The part is a file of the
/// engine's own disk, so the test cuts it inside the ClickHouse container of compose.yaml, which its host name
/// names. Returns the reason that `system.detached_parts` gives.
pub(crate) async fn break_a_part(db: &TempDb, table: &str) -> String {
    let ch = db.clickhouse();
    let (host, path): (String, String) = ch
        .query(
            "SELECT hostName(), path FROM system.parts \
             WHERE database = currentDatabase() AND table = ? AND active ORDER BY name LIMIT 1",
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
    // SYNC: the DETACH returns only when no query holds the table. A read of `system.detached_parts`, as the doctor
    // or the repair of a parallel test makes, holds every MergeTree table of the server until it ends, whatever its
    // WHERE; an ATTACH in that time fails with code 57, "detached but still used by some query" (#1858).
    for sql in [
        format!("DETACH TABLE {table} SYNC"),
        format!("ATTACH TABLE {table}"),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    ch.query("SELECT assumeNotNull(reason) FROM system.detached_parts WHERE database = currentDatabase() AND table = ?")
        .bind(table)
        .fetch_one()
        .await
        .unwrap()
}

/// The token of `chain_token`, read here with SQL.
pub(crate) async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0)
}

/// The chain id of `table`, in the form of docs/spec/data.md#writer-stopped, built here.
pub(crate) fn chain_id(db: &TempDb, table: &str, token: &str) -> String {
    format!("chain:{}:{table}:live:{token}", db.name())
}

/// The id of an insert of the import run `run`, in the form of docs/spec/data.md#writer-stopped, built here.
pub(crate) fn import_id(db: &TempDb, run: u16, token: &str) -> String {
    format!("import:{}:{run}:1:{token}", db.name())
}

/// An insert of `ch` into `copy_changes` with the query id `id` whose client died: the engine goes on with it
/// (docs/spec/data.md#writer-stopped). 5 rows of the relay 99 from the second `created_at` on land at once, then empty
/// blocks keep it running for 1,800 s, as long as `within` waits, so only the test ends it.
pub(crate) async fn insert_of_a_dead_client(
    db: &TempDb,
    ch: clickhouse::Client,
    id: &str,
    created_at: u64,
) {
    let insert = tokio::spawn({
        let id = id.to_owned();
        async move {
            ch.query(&format!(
                "INSERT INTO copy_changes {COPY} \
                 SELECT ? + number, SHA256(toString(number)), 99, 'req', (20797, now64(3), ''), 1 FROM numbers(180000) \
                 WHERE number < 10 OR sleepEachRow(0.01) != 0"
            ))
            .bind(created_at)
            .with_setting("query_id", id)
            .with_setting("max_threads", "1")
            .with_setting("max_block_size", "5")
            .with_setting("min_insert_block_size_rows", "1")
            .with_setting("min_insert_block_size_bytes", "1")
            .execute()
            .await
        }
    });
    until_running(db, id).await;
    within("the first block of the insert lands", async {
        while db
            .clickhouse()
            .query("SELECT count() FROM copy_changes WHERE relay_url_id = 99")
            .fetch_one::<u64>()
            .await
            .unwrap()
            < 5
        {}
    })
    .await;
    insert.abort();
    assert!(insert.await.unwrap_err().is_cancelled());
    assert_eq!(running(db, id).await, 1);
}

/// The queries with the id `id` that run, as the admin user reads `system.processes`.
pub(crate) async fn running(db: &TempDb, id: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// Returns when a query with the id `id` runs: the server lists a query some time after its client sent it.
pub(crate) async fn until_running(db: &TempDb, id: &str) {
    within("the held query runs", async {
        while running(db, id).await == 0 {}
    })
    .await;
}

/// The reads of the chain inserts in `system.processes` that `user` has made in this database (doctor as `collect`,
/// the prune as the admin user), as the admin user reads `system.query_log` after it flushed the logs.
pub(crate) async fn processes_reads(db: &TempDb, user: &str) -> u64 {
    db.clickhouse()
        .query("SYSTEM FLUSH LOGS query_log")
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "SELECT count() FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND user = ? AND startsWith(query, 'SELECT count() FROM system.processes WHERE startsWith(query_id')",
        )
        .bind(db.name())
        .bind(db.user(user))
        .fetch_one()
        .await
        .unwrap()
}

/// Stops the query `id` that this test started, as the admin user, and waits for it to end.
pub(crate) async fn kill(db: &TempDb, id: &str) {
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id)
        .execute()
        .await
        .unwrap();
    assert_eq!(running(db, id).await, 0);
}
