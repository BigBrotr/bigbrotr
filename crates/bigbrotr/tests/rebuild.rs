//! `bigbrotr rebuild <table>` through the binary on the engines of compose.yaml (docs/spec/cli.md#rebuild):
//! the refusal of a table that no rebuild takes and of a run without a checked file, a locator built again from
//! `events`, the guards of the file with collect stopped, a second runner while the job lock is held, and a statistics
//! table built again from the record, with and without its removed months. The record is written here with SQL, so the
//! chain wrote no locator row for it.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "common/record.rs"]
mod record;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use bigbrotr_core::Kind;
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_core::url::canonical;
use bigbrotr_jobs::stats::run::{Job, Session};
use bigbrotr_jobs::stats::{day, monthly, rebuild as statistics};
use bigbrotr_store::canon;
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::prune::{self, History, Month};
use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
use futures_util::{StreamExt as _, stream};
use serde_json::Value;

use common::role::DEADLINE;

const CLICKHOUSE: &str = "http://bigbrotr:bigbrotr@127.0.0.1:18123";
const POSTGRES: &str = "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres";

/// What `rebuild id_index` prints in a pipe before the first month (docs/spec/cli.md#rebuild and #output).
const FIRST_LINES: &str = "id_index · from events, one created_at month at a time\n\
     stop\tsafe\tthe same command, or maintain, starts the table again; until it ends, a read can miss a stored event\n";

/// The file of `-c` for the runs on `db`, with `disk_free_min` as written (`None`: no key, so `"auto"`). It passes its
/// check with the seed list of `command`, but for a malformed value.
fn config(db: &TempDb, disk_free_min: Option<&str>) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("rebuild");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}.toml", db.name()));
    let key = disk_free_min.map_or(String::new(), |v| format!("disk_free_min = \"{v}\"\n"));
    std::fs::write(
        &path,
        format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"8GB\"\n{key}"
        ),
    )
    .unwrap();
    path
}

/// `bigbrotr -c <file> <args>` on the test database `name`: a name, not the `TempDb`, so a run can go to a thread of
/// its own.
fn bigbrotr(name: &str, file: &Path, args: &[&str]) -> Output {
    command("bigbrotr", name, file, args).output().unwrap()
}

/// The command `bigbrotr -c <file> <args>` as the ClickHouse user `user`, which has the password of the admin URL (a
/// user that a migration or the pair made, as the test kit says).
fn command(user: &str, name: &str, file: &Path, args: &[&str]) -> Command {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| CLICKHOUSE.to_owned())
        .replacen("://bigbrotr:", &format!("://{user}:"), 1);
    let pg = std::env::var("BB_TEST_POSTGRES").unwrap_or_else(|_| POSTGRES.to_owned());
    let pg_base = pg.rsplit_once('/').unwrap().0;
    let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    command
        .arg("-c")
        .arg(file)
        .args(args)
        .env_remove("BIGBROTR_CONFIG")
        .env("BIGBROTR_SEEDS", common::seeds(3_000_000))
        .env(
            "BIGBROTR_CLICKHOUSE_URL",
            format!("{}/{name}", ch.trim_end_matches('/')),
        )
        .env("BIGBROTR_POSTGRES_URL", format!("{pg_base}/{name}"));
    command
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Body rows written with SQL in three months and both overflow partitions (docs/spec/data.md#partitions), as no relay
/// sends them: their months, oldest first, as a rebuild names them.
async fn record(db: &TempDb) -> Vec<&'static str> {
    for (byte, created_at) in [
        (0xa1_u8, 1_730_419_200_u64 + 100), // 2024-11-01
        (0xa2, 1_730_419_200 + 200),
        (0xb1, 1_733_011_200 + 100), // 2024-12-01
        (0xc1, 1_735_689_600 + 100), // 2025-01-01
        (0xd1, 1_500_000_000),       // 2017: before 2020
        (0xe1, 2_300_000_000),       // 2042: from 2040
    ] {
        db.clickhouse()
            .query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, unhex(repeat(?, 32)), ?, unhex(repeat(?, 32)), unhex(repeat('00', 64)), [], '', 0, \
                 'full', 20797",
            )
            .bind(format!("{:02x}", byte ^ 0xff))
            .bind(created_at)
            .bind(format!("{byte:02x}"))
            .execute()
            .await
            .unwrap();
    }
    vec!["before 2020", "2024-11", "2024-12", "2025-01", "from 2040"]
}

/// The rows that `id_index` must hold, built here from docs/spec/data.md#locators: the first 8 bytes of the id, the
/// time, the kind and the first 4 bytes of the pubkey of each row of `events`.
async fn expected(db: &TempDb) -> BTreeSet<String> {
    rows(
        db,
        "SELECT DISTINCT concat(hex(left(id, 8)), '/', toString(created_at), '/', toString(kind), '/', \
         hex(left(pubkey, 4))) FROM events",
    )
    .await
}

async fn id_index(db: &TempDb) -> BTreeSet<String> {
    rows(
        db,
        "SELECT DISTINCT concat(hex(id8), '/', toString(created_at), '/', toString(kind), '/', hex(pk4)) \
         FROM id_index FINAL",
    )
    .await
}

async fn rows(db: &TempDb, sql: &str) -> BTreeSet<String> {
    db.clickhouse()
        .query(sql)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// A row of `id_index` that no event has: a damaged locator.
async fn stray(db: &TempDb) -> String {
    db.clickhouse()
        .query(
            "INSERT INTO id_index (id8, created_at, kind, pk4) \
             SELECT unhex(repeat('77', 8)), 1, 1, unhex('77777777')",
        )
        .execute()
        .await
        .unwrap();
    format!("{}/1/1/77777777", "77".repeat(8).to_uppercase())
}

/// The rows of every table that a rebuild can change: the record, the locator, and the `derived` row of PostgreSQL.
async fn state(db: &TempDb) -> (BTreeSet<String>, BTreeSet<String>, Vec<String>) {
    let events = rows(db, "SELECT hex(id) FROM events").await;
    let derived = db
        .postgres()
        .query("SELECT tbl || '/' || state FROM derived ORDER BY tbl", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    (events, id_index(db).await, derived)
}

/// The `governor` row of collect with the go-ahead for bulk work.
fn go_ahead() -> Governor {
    Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 1,
        wanted: 0,
        reason: "test".to_owned(),
        stages: serde_json::json!({}),
    }
}

/// `bigbrotr <args>` with a checked file, as `beside_collect` runs it.
async fn with_go_ahead(
    db: &TempDb,
    collect: &CollectLock,
    args: &'static [&'static str],
) -> Output {
    let (name, file) = (db.name().to_owned(), config(db, None));
    let run = tokio::task::spawn_blocking(move || bigbrotr(&name, &file, args));
    beside_collect(db, collect, run).await.unwrap()
}

/// `work` while the test stands for collect: it holds the collect lock (with no session on it a job ticks itself and does
/// not read the row) and writes the `governor` row again each second, as collect's tick does: a row older than 30 s
/// is no go-ahead (docs/spec/flow.md#governor), and a job reads it before each step. The renewal is collect's tick, not a
/// wait: no assertion reads a clock.
async fn beside_collect<T>(
    db: &TempDb,
    _collect: &CollectLock,
    work: impl Future<Output = T>,
) -> T {
    row::upsert(db.postgres(), &go_ahead()).await.unwrap();
    tokio::pin!(work);
    loop {
        tokio::select! {
            out = &mut work => return out,
            () = tokio::time::sleep(Duration::from_secs(1)) => {
                row::upsert(db.postgres(), &go_ahead()).await.unwrap();
            }
        }
    }
}

// Property: `rebuild` of a record table (`events`, `sightings`, also with `--drop-removed`), of a name that
// is no table, of a name with SQL in it or of a locator in upper case exits 2 and names each table that a rebuild takes;
// so does a locator with `--drop-removed`, which has no removed month, and `--dry-run` or `--confirm` without
// `--drop-removed`. The record, `id_index` and the `derived` rows stay as they were. Source of truth:
// docs/spec/cli.md#rebuild ("A record table is refused with exit 2", "a locator has no removed month to drop"),
// docs/spec/cli.md#exit-codes and #rules; the tables of docs/spec/statistics.md#rebuild; the rows written here.
#[tokio::test]
async fn refuses_what_no_rebuild_takes() {
    let db = TempDb::new().await;
    record(&db).await;
    let planted = stray(&db).await;
    let before = state(&db).await;
    assert!(before.1.contains(&planted));
    let file = config(&db, None);
    for args in [
        &["rebuild", "events"][..],
        &["rebuild", "sightings", "--drop-removed"],
        &["rebuild", "nothing"],
        // Hostile: SQL in the name, and a locator in another case, are no table name.
        &["rebuild", "id_index; TRUNCATE TABLE events"],
        &["rebuild", "ID_INDEX"],
    ] {
        let out = bigbrotr(db.name(), &file, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        let said = stderr(&out);
        for table in [
            "id_index",
            "by_author",
            "relay_day",
            "active_authors",
            "overlap",
        ] {
            assert!(said.contains(table), "{args:?}: {said}");
        }
        assert_eq!(state(&db).await, before, "{args:?}");
    }
    for (args, reason) in [
        (
            &["rebuild", "id_index", "--drop-removed"][..],
            "a locator has no removed month to drop",
        ),
        (&["rebuild", "relay_day", "--dry-run"], "--drop-removed"),
        (
            &["rebuild", "relay_day", "--confirm=relay_day"],
            "--drop-removed",
        ),
    ] {
        let out = bigbrotr(db.name(), &file, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        assert!(stderr(&out).contains(reason), "{args:?}: {}", stderr(&out));
        assert_eq!(state(&db).await, before, "{args:?}");
    }
    // The refusal comes before the file and the engines: without the file and their addresses it is the same.
    let missing = file.with_extension("missing");
    let out = command(
        "bigbrotr",
        db.name(),
        &missing,
        &["rebuild", "events", "--json"],
    )
    .env_remove("BIGBROTR_CLICKHOUSE_URL")
    .env_remove("BIGBROTR_POSTGRES_URL")
    .output()
    .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#usage");
}

// Property (restricted): `rebuild id_index` with a file that does not exist, and with a file whose
// `disk_free_min` has no unit, exits 2 with the reason and the fix, before any engine: without the engine addresses the
// answer is the same. No `job` row and no `governor` row is written, and the record, `id_index` and `derived` stay as
// they were. Source of truth: docs/spec/cli.md#rebuild (the reason, word for word, and "before any engine is reached"),
// docs/spec/config.md#resources (`disk_free_min` is `"auto"`, a size or a percent), the rows by SQL.
#[tokio::test]
async fn refused_without_a_checked_file() {
    let db = TempDb::new().await;
    record(&db).await;
    stray(&db).await;
    let before = state(&db).await;
    let malformed = config(&db, Some("200"));
    for file in [malformed.with_extension("missing"), malformed] {
        for engines in [true, false] {
            let args = ["rebuild", "id_index", "--json"];
            let mut run = command("bigbrotr", db.name(), &file, &args);
            if !engines {
                run.env_remove("BIGBROTR_CLICKHOUSE_URL")
                    .env_remove("BIGBROTR_POSTGRES_URL");
            }
            let out = run.output().unwrap();
            assert_eq!(out.status.code(), Some(2), "{file:?}: {}", stderr(&out));
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(doc["type"], "/docs/problems#config", "{doc}");
            assert_eq!(
                doc["detail"],
                "rebuild needs disk_free_min of [resources], and the configuration file was not read or did \
                 not pass its check",
                "{doc}"
            );
            assert!(
                doc["fix"][0].as_str().unwrap().contains("-c <file>"),
                "{doc}"
            );
        }
    }
    let jobs: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM job", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(jobs, 0);
    assert_eq!(row::read(db.postgres()).await.unwrap(), None);
    assert_eq!(state(&db).await, before);
}

// Property: with no session on the collect lock, `rebuild id_index` asks for the go-ahead with a governor tick
// of its own under the `disk_free_min` of the file of `-c`: a value above the free space puts the tick under the
// collection guard, so the process writes a `governor` row with that guard, `bulk = stop` and no `collect` key, and
// rebuilds no month: the table is empty and the run has printed only its first line when the test ends the process. The
// guards of `"auto"` would let it run on this disk. Source of truth: docs/spec/flow.md#governor (the tick of a job, "the
// `disk_free_min` of the configuration file") and #disk (the collection guard at 4/3 of it), the free space of
// `system.disks` read here, the row and the table by SQL.
#[tokio::test]
async fn alone_ticks_with_the_file_value() {
    let db = TempDb::new().await;
    record(&db).await;
    stray(&db).await;
    assert!(!db.store().collect_locked().await.unwrap());
    assert_eq!(row::read(db.postgres()).await.unwrap(), None);
    let free: u64 = db
        .clickhouse()
        .query("SELECT min(free_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    let file = config(
        &db,
        Some(&format!("{}GB", free.div_ceil(1_000_000_000).max(1))),
    );
    let mut child = command("bigbrotr", db.name(), &file, &["rebuild", "id_index"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The row of the first tick, or nothing when the process ends without one.
    let row = tokio::time::timeout(DEADLINE, async {
        while child.try_wait().unwrap().is_none() {
            if let Some(row) = row::read(db.postgres()).await.unwrap() {
                return Some(row);
            }
        }
        None
    })
    .await;
    child.kill().unwrap();
    let out = child.wait_with_output().unwrap();
    let Ok(Some(row)) = row else {
        panic!("no governor row: {:?} {}", out.status, stderr(&out));
    };
    assert_eq!((row.guard, row.bulk), (Guard::Collection, Bulk::Stop));
    assert!(row.stages.get("collect").is_none(), "{}", row.stages);
    assert_eq!(String::from_utf8(out.stdout).unwrap(), FIRST_LINES);
    assert_eq!(id_index(&db).await, BTreeSet::new());
    assert_eq!(state(&db).await.2, ["id_index/rebuilding"]);
}

// Property: `rebuild id_index` on a record of three months and both overflow partitions, with a stray row in
// `id_index` and none for the record, prints its first lines, one line per month oldest first, then the last line with
// the count of months; exits 0; and `id_index` then equals the build from `events` by this test's SQL. `--json` prints
// one `bigbrotr.maintain.rebuild/1` with the same months. Source of truth: docs/spec/cli.md#rebuild,
// docs/spec/statistics.md#rebuild ("Locators"), the rows of docs/spec/data.md#locators built here with SQL.
#[tokio::test]
async fn command_at_the_top_level() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let months = record(&db).await;
    let planted = stray(&db).await;
    let want = expected(&db).await;
    assert_eq!(want.len(), 6);
    assert_eq!(id_index(&db).await, BTreeSet::from([planted]));

    let out = with_go_ahead(&db, &collect, &["rebuild", "id_index"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(id_index(&db).await, want);
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), months.len() + 3, "{text}");
    assert_eq!(format!("{}\n{}\n", lines[0], lines[1]), FIRST_LINES);
    for (line, month) in lines[2..].iter().zip(&months) {
        let cells: Vec<&str> = line.split('\t').collect();
        assert_eq!(cells[..2], [*month, "ok"], "{line}");
        assert!(cells[2].parse::<f64>().is_ok(), "{line}");
    }
    let last: Vec<&str> = lines[months.len() + 2].split('\t').collect();
    assert_eq!(last[..3], ["id_index", "rebuilt", "5"], "{text}");

    let out = with_go_ahead(&db, &collect, &["rebuild", "id_index", "--json"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let raw = String::from_utf8(out.stdout).unwrap();
    assert_eq!(raw.lines().count(), 1, "{raw}");
    assert!(
        raw.starts_with("{\"format\":\"bigbrotr.maintain.rebuild/1\",\"ok\":true,"),
        "{raw}"
    );
    let doc: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["table"], "id_index");
    assert_eq!(doc["statistics"], Value::Null);
    assert_eq!(
        (&doc["dry_run"], &doc["drop"]),
        (&Value::Bool(false), &Value::Null)
    );
    let named: Vec<&str> = doc["months"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["month"].as_str().unwrap())
        .collect();
    assert_eq!(named, months);
    assert_eq!(id_index(&db).await, want);
    let schema = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "json", "maintain.rebuild"])
        .output()
        .unwrap();
    assert_eq!(schema.status.code(), Some(0));
}

// Property (#2011): while another session holds the job lock `rebuild:by_arrival`, `rebuild by_arrival` exits 1 and
// changes no row of the table and no state. Once the lock is free it prints one line per month, oldest first, and the
// last line; the table then has one row per event, with the last epoch of its insert day, and the row that no event has
// is gone. Source of truth: docs/spec/cli.md#rebuild, docs/spec/data.md#locators (`by_arrival`: the last epoch of the
// insert day), the rows of `events` and `batch` written here.
#[tokio::test]
async fn by_arrival_at_the_top_level() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    let months = record(&db).await;
    // The record arrived on day 20797: its last epoch is 7.
    db.postgres()
        .batch_execute(
            "INSERT INTO batch SELECT epoch, 'live', now(), ins, 0, 0 \
             FROM (VALUES (3, 20796), (5, 20797), (7, 20797), (9, 20798)) AS b (epoch, ins); \
             SELECT pg_advisory_lock(hashtext('rebuild:by_arrival'))",
        )
        .await
        .unwrap();
    db.clickhouse()
        .query("INSERT INTO by_arrival SELECT 4, unhex(repeat('77', 8)), 1, 1, unhex('77777777')")
        .execute()
        .await
        .unwrap();
    let arrivals = async || {
        let row = "toString(epoch), '/', hex(id8), '/', toString(created_at), '/', toString(kind), '/', hex(pk4)";
        rows(&db, &format!("SELECT concat({row}) FROM by_arrival FINAL")).await
    };
    let before = (arrivals().await, state(&db).await);
    assert_eq!(before.0.len(), 1);
    let out = with_go_ahead(&db, &collect, &["rebuild", "by_arrival"]).await;
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let runs = "a rebuild of by_arrival runs in another process";
    assert!(stderr(&out).contains(runs), "{}", stderr(&out));
    assert_eq!((arrivals().await, state(&db).await), before);

    db.postgres()
        .batch_execute("SELECT pg_advisory_unlock(hashtext('rebuild:by_arrival'))")
        .await
        .unwrap();
    let out = with_go_ahead(&db, &collect, &["rebuild", "by_arrival"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8(out.stdout).unwrap();
    let cells: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(cells.len(), months.len() + 3, "{text}");
    for (line, month) in cells[2..].iter().zip(&months) {
        assert_eq!(line[..2], [*month, "ok"], "{text}");
    }
    assert_eq!(cells[months.len() + 2][..3], ["by_arrival", "rebuilt", "5"]);
    let want: BTreeSet<String> = expected(&db)
        .await
        .iter()
        .map(|r| format!("7/{r}"))
        .collect();
    assert_eq!(arrivals().await, want);
    assert_eq!(state(&db).await.2, ["by_arrival/ok"]);
}

// Property: SIGINT after the first month of `rebuild id_index` ends it with exit 130 and the text of what it wrote.
// While it runs and after the stop, the state of the table is `rebuilding`, `event` finds the event of that month, and
// for an event of a month not read yet, as for an id that no event has, it exits 1 with `index-incomplete` and the share
// of the months that are done, never 4. The
// same command then rebuilds the whole table: both events are found, and the unknown id exits 4. The governor holds the
// second month: the test plays its row with a view that gives the go-ahead to the first ask alone. Source of truth:
// docs/spec/cli.md#output (`stop`), #exit-codes and #rebuild, the rows of the locator built here with SQL.
#[tokio::test]
async fn interrupted_then_again() {
    let db = record::database().await;
    let collect = db.store().collect_lock().await.unwrap();
    let months = record(&db).await;
    row::upsert(db.postgres(), &go_ahead()).await.unwrap();
    db.postgres()
        .batch_execute(
            "ALTER TABLE governor RENAME TO governor_row; CREATE SEQUENCE asks; \
             CREATE VIEW governor AS SELECT id, now() AS at, credit, cap, live, \
               CASE WHEN nextval('asks') = 1 THEN bulk ELSE 'pause' END AS bulk, guard, p, m, l, delayed, \
               rejected, disk_free, wanted, reason, stages FROM governor_row",
        )
        .await
        .unwrap();
    let file = config(&db, None);
    let mut child = command("bigbrotr", db.name(), &file, &["rebuild", "id_index"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut shown = BufReader::new(child.stdout.take().unwrap());
    let mut lines = String::new();
    for _ in 0..3 {
        shown.read_line(&mut lines).unwrap();
    }
    let first = lines.strip_prefix(FIRST_LINES).unwrap();
    assert!(
        first.starts_with(&format!("{}\tok\t", months[0])),
        "{lines}"
    );
    // The event of 2017, in the first partition, one of 2024-11, and an id that no event has.
    let answers = || {
        ["d1", "a1", "99"].map(|byte| {
            let args = ["event", &byte.repeat(32), "--json"];
            let out = bigbrotr(db.name(), &config(&db, None), &args);
            let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
            let (kind, progress) = (doc["type"].clone(), doc["progress"].clone());
            (out.status.code().unwrap(), kind, progress)
        })
    };
    let found = (0, Value::Null, Value::Null);
    let reads = async |when: &str| {
        let kind = Value::from("/docs/problems#index-incomplete");
        let incomplete = (1, kind, Value::from(100 / months.len()));
        let want = [found.clone(), incomplete.clone(), incomplete];
        assert_eq!(answers(), want, "{when}");
        assert_eq!(state(&db).await.2, ["id_index/rebuilding"], "{when}");
    };
    reads("while it runs").await;
    let pid = child.id().to_string();
    let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(sent.success());
    let code = child.wait().unwrap().code();
    let mut said = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert_eq!(code, Some(130), "{said}");
    assert!(
        said.contains("rebuild id_index stopped: 1 month is in the table"),
        "{said}"
    );
    assert!(said.contains("bigbrotr rebuild id_index"), "{said}");
    reads("after the stop").await;

    db.postgres()
        .batch_execute("DROP VIEW governor; ALTER TABLE governor_row RENAME TO governor")
        .await
        .unwrap();
    let out = with_go_ahead(&db, &collect, &["rebuild", "id_index", "--json"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["stop"]["state"], "safe", "{doc}");
    assert_eq!(id_index(&db).await, expected(&db).await);
    assert_eq!(state(&db).await.2, ["id_index/ok"]);
    let unknown = (4, Value::from("/docs/problems#not-found"), Value::Null);
    assert_eq!(answers(), [found.clone(), found, unknown]);
}

// Property (race): while another session holds the job lock `rebuild:id_index`, `rebuild id_index` exits 1,
// says that a rebuild of the table runs, and changes no row of the record, of `id_index` or of `derived`; once the
// lock is free the same command runs. Source of truth: docs/spec/data.md#postgresql ("Job lock": a second runner
// exits), docs/spec/cli.md#exit-codes (1: a retry later can succeed); the lock taken here with the SQL of the spec.
#[tokio::test]
async fn second_runner_exits() {
    let db = TempDb::new().await;
    let collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    let planted = stray(&db).await;
    let held = db
        .postgres()
        .query_one(
            "SELECT pg_try_advisory_lock(hashtext('rebuild:id_index'))",
            &[],
        )
        .await
        .unwrap();
    assert!(held.get::<_, bool>(0));
    let before = state(&db).await;
    let out = with_go_ahead(&db, &collect, &["rebuild", "id_index", "--json"]).await;
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("a rebuild of id_index runs in another process"),
        "{}",
        stderr(&out)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#rebuild-running");
    assert_eq!(state(&db).await, before);
    assert!(id_index(&db).await.contains(&planted));

    db.postgres()
        .query_one(
            "SELECT pg_advisory_unlock(hashtext('rebuild:id_index'))",
            &[],
        )
        .await
        .unwrap();
    let out = with_go_ahead(&db, &collect, &["rebuild", "id_index"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(id_index(&db).await, expected(&db).await);
}

// Property (restricted): as the SQL user `census`, which may not write the locators or `derived_state`, `rebuild
// id_index` with a checked file exits 2 with the privilege problem (a retry without a change fails again), and
// `id_index` and the `derived` rows stay as they were. Source of truth: the grants of the migrations (the store test
// `rebuild_as_the_sql_users`), docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn restricted_user_changes_nothing() {
    let db = TempDb::new().await;
    let _collect = db.store().collect_lock().await.unwrap();
    record(&db).await;
    stray(&db).await;
    let before = state(&db).await;
    row::upsert(db.postgres(), &go_ahead()).await.unwrap();
    let out = command(
        &db.user("census"),
        db.name(),
        &config(&db, None),
        &["rebuild", "id_index", "--json"],
    )
    .output()
    .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["type"], "/docs/problems#store-privilege", "{doc}");
    assert_eq!(state(&db).await, before);
}

/// 2024-11-05, 2024-12-05 and 2025-01-05, 00:00 UTC: a day in each of three months.
const NOVEMBER: u64 = 1_730_764_800;
const DECEMBER: u64 = 1_733_356_800;
const JANUARY: u64 = 1_736_035_200;
/// The first insert day of the record of the statistics tests.
const INS: u64 = 20_200;

/// The relays 1 and 2, two addresses of one host.
const A: &str = "wss://a.example";
const B: &str = "wss://a.example/b";

/// A database with the relays 1, 2 and 3, a loaded relay map in which each is itself, and the event `n` of the author
/// `n % 2` on the relays `on`, each with its insert day, for each of six events in three months. Collect holds its lock,
/// and every day before today is closed.
async fn observed() -> (TempDb, CollectLock) {
    let db = record::database().await;
    let relays = [(1, A, 1), (2, B, 1), (3, "wss://c.example", 3)]
        .map(|(id, url, host)| record::R::active(id, url, host, "up"));
    record::registry(&db, &relays, record::now_ms()).await;
    for (n, at, on) in [
        (1, NOVEMBER, &[(1, INS), (2, INS + 1)][..]),
        (2, NOVEMBER + 60, &[(1, INS)]),
        (3, NOVEMBER + 86_400, &[(3, INS)]),
        (4, DECEMBER, &[(1, INS + 1), (1, INS + 2)]),
        (5, JANUARY, &[(1, INS), (2, INS)]),
        (6, JANUARY + 60, &[(2, INS + 2), (3, INS)]),
    ] {
        observe(&db, n, at, on).await;
    }
    let collect = db.store().collect_lock().await.unwrap();
    record::pg(&db, "UPDATE collect_stop SET clean = true").await;
    (db, collect)
}

async fn observe(db: &TempDb, n: u64, at: u64, on: &[(u32, u64)]) {
    let ins = on.iter().map(|&(_, ins)| ins).min().unwrap();
    record::ch(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
             VALUES (1, unhex('{}'), {at}, unhex('{}'), [], 1, 'full', {ins})",
            record::hex_of(0xaa, n % 2),
            record::hex_of(0xee, n)
        ),
    )
    .await;
    for (nth, (relay, ins)) in on.iter().enumerate() {
        let method = ["live", "req"][nth];
        record::ch(
            db,
            &format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 VALUES ({at}, unhex('{}'), {relay}, '{method}', 0, toDateTime64({ins} * 86400, 3, 'UTC'), {ins}, 1)",
                record::hex_of(0xee, n)
            ),
        )
        .await;
    }
}

/// The rows of `relay_day` that count something, as `relay day ins n`.
async fn relay_day(db: &TempDb) -> BTreeSet<String> {
    rows(
        db,
        "SELECT concat(toString(relay), ' ', toString(day), ' ', toString(ins), ' ', toString(n)) \
         FROM relay_day FINAL WHERE n != 0",
    )
    .await
}

/// `relay_day` built here from the record: each pair of an event and a relay `of` counts on the day of the event, on the
/// first insert day of the pair (docs/spec/statistics.md#rules).
async fn pairs(db: &TempDb, of: &str) -> BTreeSet<String> {
    rows(
        db,
        &format!(
            "SELECT concat(toString(r), ' ', toString(toDate(toDateTime(created_at, 'UTC'))), ' ', toString(first), ' ', \
                           toString(count())) \
             FROM (SELECT {of} AS r, created_at, id, min(ins) AS first FROM sightings GROUP BY r, created_at, id) \
             GROUP BY r, toDate(toDateTime(created_at, 'UTC')), first"
        ),
    )
    .await
}

/// The `derived` and the `job` rows, which every rebuild writes.
async fn traces(db: &TempDb) -> Vec<String> {
    let sql = "SELECT concat_ws(' ', tbl, epoch, done_ins, state) FROM derived \
               UNION ALL SELECT concat_ws(' ', id, name, state) FROM job ORDER BY 1";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", stderr(out)))
}

// Property: `rebuild relay_day` prints its first line with the next epoch and the last closed insert day, the line
// `stop`, one line per month oldest first, and the last line with the count of rows; it exits 0, and the table equals the
// build from the record by this test's SQL, though it held a row that no event has. A table made from another one is
// refused with the command that builds that one, and after it is made in one step, also when it gets no row. A monthly
// table says that its months change one by one. Before the first insert day is closed the command says so and writes
// nothing. Source of truth: docs/spec/cli.md#rebuild, docs/spec/statistics.md#rebuild, the record written here.
#[tokio::test]
async fn statistics_from_the_record() {
    let empty = TempDb::new().await;
    let out = bigbrotr(
        empty.name(),
        &config(&empty, None),
        &["rebuild", "relay_day"],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("no day is closed yet"),
        "{}",
        stderr(&out)
    );
    assert_eq!(traces(&empty).await, Vec::<String>::new());

    let (db, collect) = observed().await;
    record::ch(
        &db,
        "INSERT INTO relay_day (relay, day, ins, n) VALUES (2, '2024-11-20', 20200, 99)",
    )
    .await;
    let want = pairs(&db, "relay").await;
    assert_eq!(want.len(), 8, "{want:?}");
    let out = with_go_ahead(&db, &collect, &["rebuild", "relay_day"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(relay_day(&db).await, want);
    let done: i32 = db
        .postgres()
        .query_one("SELECT done_ins FROM derived WHERE tbl = 'relay_day'", &[])
        .await
        .unwrap()
        .get(0);
    let day = rows(&db, &format!("SELECT toString(toDate({done}))")).await;
    let day = day.first().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 6, "{text}");
    assert_eq!(
        lines[..2],
        [
            format!("relay_day · version 0 → 1 · up to insert day {day} · 3 months"),
            "stop\tsafe\tthe old table answers until the last step; the same command starts the table again".to_owned()
        ]
    );
    for (line, month) in lines[2..5].iter().zip(["2024-11", "2024-12", "2025-01"]) {
        assert!(line.starts_with(&format!("{month}\tok\t")), "{text}");
    }
    assert!(lines[5].starts_with("relay_day\trebuilt\t3\t"), "{text}");
    assert!(lines[5].ends_with(&format!("\t1\t{day}\t8")), "{text}");

    let out = with_go_ahead(&db, &collect, &["rebuild", "active_authors", "--json"]).await;
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert_eq!(json(&out)["fix"][0], "bigbrotr rebuild author_day");
    let out = with_go_ahead(&db, &collect, &["rebuild", "author_day", "-q"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let out = with_go_ahead(&db, &collect, &["rebuild", "active_authors"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8(out.stdout).unwrap();
    // The refused run began too.
    assert!(text.contains(" · in one step\n"), "{text}");
    let count = rows(&db, "SELECT toString(count()) FROM active_authors").await;
    let end = format!("\t{day}\t{}\n", count.first().unwrap());
    assert!(text.ends_with(&end), "{text}");

    // The events of a month hold the causes of their removals, so a monthly table is made from three tables more.
    const MADE_FROM: [&[&str]; 3] = [
        &["rebuild", "current", "-q"],
        &["rebuild", "deletion", "-q"],
        &["rebuild", "write_relay_span", "-q"],
    ];
    for of in MADE_FROM {
        let out = with_go_ahead(&db, &collect, &["rebuild", "overlap", "--json"]).await;
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        assert_eq!(json(&out)["fix"][0], format!("bigbrotr rebuild {}", of[1]));
        let out = with_go_ahead(&db, &collect, of).await;
        assert_eq!(out.status.code(), Some(0), "{of:?}: {}", stderr(&out));
    }
    let out = with_go_ahead(&db, &collect, &["rebuild", "overlap", "--json"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    let detail = doc["stop"]["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("the old rows of a month answer"),
        "{doc}"
    );
    assert_eq!(doc["months"].as_array().unwrap().len(), 3, "{doc}");
    assert_eq!(doc["months"][0]["month"], "2024-11");
}

/// The view that stands for the `governor` row of collect, with the time `at` and the state `bulk`, and counts each read
/// of it in the sequence `asks`.
fn governor(at: &str, bulk: &str) -> String {
    format!(
        "CREATE OR REPLACE VIEW governor AS SELECT id, {at} AS at, credit, cap, live, \
           CASE WHEN nextval('asks') > 0 THEN {bulk} END AS bulk, guard, p, m, l, delayed, rejected, disk_free, \
           wanted, reason, stages FROM governor_row"
    )
}

/// Puts the view of `governor` in the place of the table.
async fn count_asks(db: &TempDb, at: &str, bulk: &str) {
    row::upsert(db.postgres(), &go_ahead()).await.unwrap();
    let table = "ALTER TABLE governor RENAME TO governor_row; CREATE SEQUENCE asks; ";
    record::pg(db, &format!("{table}{}", governor(at, bulk))).await;
}

async fn asks(db: &TempDb) -> i64 {
    let row = db
        .postgres()
        .query_one("SELECT last_value FROM asks", &[])
        .await;
    row.unwrap().get(0)
}

/// Waits until the process asked for the go-ahead `n` more times.
async fn asked_again(db: &TempDb, n: i64) {
    let from = asks(db).await;
    tokio::time::timeout(DEADLINE, async { while asks(db).await < from + n {} })
        .await
        .unwrap();
}

fn spawned(db: &TempDb, args: &[&str]) -> std::process::Child {
    command("bigbrotr", db.name(), &config(db, None), args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

// Property: while collect runs and its row says `pause`, or says `may_start` and is older than 30 s, `rebuild relay_day`
// says what it will do and starts no month, however often it asks: no working table gets a row and the table keeps the
// row that it has. With a fresh `may_start` it ends. Source of truth: docs/spec/flow.md#governor (a job reads the row
// before each step), the asks counted by the database, the tables by SQL.
#[tokio::test]
async fn statistics_wait_for_the_governor() {
    let (db, _collect) = observed().await;
    record::ch(
        &db,
        "INSERT INTO relay_day (relay, day, ins, n) VALUES (2, '2024-11-20', 20200, 99)",
    )
    .await;
    count_asks(&db, "now()", "'pause'").await;
    let mut child = spawned(&db, &["rebuild", "relay_day"]);
    let mut shown = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    shown.read_line(&mut first).unwrap();
    assert!(first.ends_with(" · 3 months\n"), "{first}");
    for (at, bulk) in [
        ("now()", "'pause'"),
        ("now() - interval '1 minute'", "'may_start'"),
    ] {
        record::pg(&db, &governor(at, bulk)).await;
        asked_again(&db, 3).await;
        let read = "SELECT toString(count()) FROM (SELECT 1 FROM day_pairs UNION ALL SELECT 1 FROM day_events)";
        assert_eq!(rows(&db, read).await, BTreeSet::from(["0".to_owned()]));
        assert_eq!(
            relay_day(&db).await,
            BTreeSet::from(["2 2024-11-20 20200 99".to_owned()])
        );
        assert!(child.try_wait().unwrap().is_none());
    }
    record::pg(&db, &governor("now()", "'may_start'")).await;
    let mut rest = String::new();
    shown.read_to_string(&mut rest).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!(rest.lines().count(), 5, "{rest}");
    assert_eq!(relay_day(&db).await, pairs(&db, "relay").await);
}

// Property: SIGINT between two months of `rebuild relay_day` ends it with exit 130 and says how many months it read;
// the table keeps every row that it had, its state is `rebuilding`, and no process holds its lock. The same command then
// builds the whole table. The governor holds the run in its middle: the go-ahead ends at half of the asks of a whole run,
// counted before. Source of truth: docs/spec/cli.md#output (`stop`) and #exit-codes, the rows before, the record.
#[tokio::test]
async fn statistics_interrupted_then_again() {
    let (db, _collect) = observed().await;
    count_asks(&db, "now()", "'may_start'").await;
    let whole = asks(&db).await;
    let args = ["rebuild", "relay_day"];
    let out = bigbrotr(db.name(), &config(&db, None), &args);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let half = whole + (asks(&db).await - whole) / 2;
    observe(&db, 7, DECEMBER + 120, &[(2, INS + 3)]).await;
    let before = relay_day(&db).await;

    let held = format!("CASE WHEN currval('asks') <= {half} THEN 'may_start' ELSE 'pause' END");
    let restart = "ALTER SEQUENCE asks RESTART; ";
    record::pg(&db, &format!("{restart}{}", governor("now()", &held))).await;
    let child = spawned(&db, &args);
    tokio::time::timeout(DEADLINE, async { while asks(&db).await < half + 2 {} })
        .await
        .unwrap();
    let pid = child.id().to_string();
    let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(sent.success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let months = text.lines().filter(|l| l.contains("\tok\t")).count();
    assert!((1..3).contains(&months), "{text}");
    let count = format!("rebuild relay_day stopped after {months} month");
    assert!(stderr(&out).contains(&count), "{}", stderr(&out));
    assert!(stderr(&out).contains("bigbrotr rebuild relay_day"));
    assert_eq!(relay_day(&db).await, before);
    let left = traces(&db).await;
    assert!(
        left.iter()
            .any(|row| row.starts_with("relay_day 2 ") && row.ends_with(" rebuilding")),
        "{left:?}"
    );

    record::pg(&db, &governor("now()", "'may_start'")).await;
    let out = bigbrotr(db.name(), &config(&db, None), &args);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let after = relay_day(&db).await;
    assert_eq!(after, pairs(&db, "relay").await);
    assert_ne!(after, before);
}

// Property: a person who asks for a table to be counted again without its removed months gets numbers of after the request,
// whatever a job of maintain says at that moment of what counts, and until then the numbers of before stand. Source of truth:
// the numbers of the statements before, the months of the events, and the rows of the other writer, written here.
#[tokio::test]
async fn a_request_holds_while_another_job_writes() {
    let (db, collect) = observed().await;
    for (n, at) in [(7, NOVEMBER), (8, JANUARY)] {
        for relay in [1, 2] {
            observe(&db, n, at, &[(relay, INS)]).await;
        }
    }
    count_asks(&db, "now()", "'may_start'").await;
    let run = |args: &[&str]| bigbrotr(db.name(), &config(&db, None), args);
    let out = run(&["rebuild", "arrival_spread"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let stand = "SELECT toString(arrayJoin(fills)) FROM counted FINAL WHERE state = 'stands'";
    let months = "SELECT DISTINCT toString(month) FROM bb_arrival_spread";
    let before = rows(&db, stand).await;
    assert!(rows(&db, months).await.contains("2024-11-01"));
    let _collect = prune_2024(&db, collect).await;

    record::pg(&db, &governor("now()", "'pause'")).await;
    let args = [
        "rebuild",
        "arrival_spread",
        "--drop-removed",
        "--confirm=arrival_spread",
    ];
    let child = spawned(&db, &args);
    asked_again(&db, 3).await;
    record::ch(
        &db,
        "INSERT INTO counted SELECT * REPLACE (at + 1 AS at) FROM counted FINAL WHERE state != 'asked'",
    )
    .await;
    assert_eq!(rows(&db, stand).await, before);
    record::pg(&db, &governor("now()", "'may_start'")).await;
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(before.is_disjoint(&rows(&db, stand).await));
    let left = BTreeSet::from(["2025-01-01".to_owned()]);
    assert_eq!(rows(&db, months).await, left);
}

/// `observed` with a whole `relay_day`, after `prune --before 2025-01`: the months 2024-11 and 2024-12 are gone from the
/// record.
async fn pruned() -> (TempDb, CollectLock) {
    let (db, collect) = observed().await;
    ran(&db, &collect, &["rebuild", "relay_day", "-q"]).await;
    let collect = prune_2024(&db, collect).await;
    (db, collect)
}

/// `with_go_ahead` of a command that ends well. Returns what it printed.
async fn ran(db: &TempDb, collect: &CollectLock, args: &'static [&'static str]) -> String {
    let out = with_go_ahead(db, collect, args).await;
    assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    String::from_utf8(out.stdout).unwrap()
}

/// `prune --before 2025-01` with collect stopped, and collect after it.
async fn prune_2024(db: &TempDb, collect: CollectLock) -> CollectLock {
    drop(collect);
    let month = Month::parse("2025-01").unwrap();
    prune::before(db.store(), month, History::LiveOnly, Some("2025-01"), false)
        .await
        .unwrap();
    let collect = db.store().collect_lock().await.unwrap();
    record::pg(db, "UPDATE collect_stop SET clean = true").await;
    collect
}

/// The whole command that a refusal prints.
const WAY_ON: &str = "bigbrotr rebuild relay_day --drop-removed --confirm=relay_day";
const FOR_GOOD: &str =
    "these numbers cannot be computed again: the record rows of these months are gone";

// Property: `rebuild relay_day --drop-removed` takes nothing without the name of the table. Outside a terminal with no
// `--confirm` it prints the plan and exits 2 with the whole command; a `--confirm` of another name, and another name or
// no name typed on a terminal, exit 2 too. `--dry-run` prints the two removed months and the rows of the table in them,
// and exits 0, with no `governor` row to wait for. After each of them the table, its checkpoint and the job rows are as
// before. Source of truth: docs/spec/cli.md#rebuild and #rules, and this test's SQL.
#[tokio::test]
async fn drop_removed_asks() {
    let (db, _collect) = pruned().await;
    record::pg(&db, "DELETE FROM governor").await;
    let before = (relay_day(&db).await, traces(&db).await);
    let gone =
        "SELECT toString(count()) FROM relay_day FINAL WHERE toYYYYMM(day) IN (202411, 202412)";
    let gone = rows(&db, gone).await;
    assert_eq!(gone, BTreeSet::from(["4".to_owned()]));
    let file = config(&db, None);
    let run = |args: &[&str]| {
        let args = [&["rebuild", "relay_day", "--drop-removed"], args].concat();
        bigbrotr(db.name(), &file, &args)
    };
    let plan = format!("plan\tdrop\trelay_day\t2024-11,2024-12\t4\n{FOR_GOOD}\n");

    let out = run(&[]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains(WAY_ON), "{}", stderr(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout), plan);
    let out = run(&["--confirm=relay_days", "--json"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert_eq!(json(&out)["fix"][0], WAY_ON);
    let out = run(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let shown = String::from_utf8_lossy(&out.stdout);
    assert_eq!(shown, format!("{plan}dry run: nothing was changed\n"));
    let out = run(&["--dry-run", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let doc = json(&out);
    assert_eq!(doc["drop"], plan_of(4));
    assert_eq!(
        (&doc["dry_run"], &doc["statistics"]),
        (&Value::Bool(true), &Value::Null)
    );
    for answer in ["relay_days\n", "\n", ""] {
        let (code, shown) = on_a_terminal(&db, "relay_day", answer);
        assert_eq!(code, Some(2), "{shown}");
        assert!(
            shown.contains("drop 2 months of relay_day · 4 rows · 2024-11 → 2024-12"),
            "{shown}"
        );
        assert!(shown.contains("Type the table to confirm: "), "{shown}");
        assert!(shown.contains(WAY_ON), "{shown}");
    }
    assert_eq!((relay_day(&db).await, traces(&db).await), before);
}

/// The `drop` of a document whose plan is the two removed months with `rows` rows, in a table that no other one loses
/// them with.
fn plan_of(rows: u64) -> Value {
    serde_json::json!({
        "months": ["2024-11", "2024-12"], "rows": rows, "tables": [], "not_counted": [], "made_from": [],
        "depends_on": null
    })
}

/// `rebuild <table> --drop-removed` on a terminal where a person types `answer`.
fn on_a_terminal(db: &TempDb, table: &str, answer: &str) -> (Option<i32>, String) {
    let file = config(db, None);
    let args = [
        "-c",
        file.to_str().unwrap(),
        "rebuild",
        table,
        "--drop-removed",
    ];
    let of_the_run = command("bigbrotr", db.name(), &file, &[]);
    common::terminal::run(&args, answer, |script| {
        script.env_remove("BIGBROTR_CONFIG");
        for (name, value) in of_the_run.get_envs() {
            if let Some(value) = value {
                script.env(name, value);
            }
        }
    })
}

// Property: a row of `delay_first` in a month that stays needs the other events of its burst, which can be in a removed
// month. So after `prune --before 2024-11` both forms of its rebuild say that rows of other months can go, the plan of
// `--drop-removed` though no row of October is in the table; with no month removed neither says so. A row of `relay_lag` or
// `relay_first` needs the relay list of its author, and the prune took that of October, which a list of January replaced,
// from the record alone: the row of December stays as it was after a rebuild of the lists and of both. Source of truth:
// docs/spec/statistics.md#delay-first, #write-relay-span and docs/spec/cli.md#rebuild.
#[tokio::test]
async fn rows_that_need_a_removed_month() {
    const OCTOBER: u64 = NOVEMBER - 31 * 86_400;
    const OTHERS: &str = "rows of other months can go or change too: a row needs the other events of its burst, which \
                          can be in a removed month\n";
    const LAG: &str =
        "SELECT concat(toString(month), ' ', toString(n)) FROM relay_lag FINAL WHERE n != 0";
    const FIRST: &str = "SELECT concat(toString(declared), ' ', toString(sum(arrived_live))) FROM relay_first FINAL \
                         WHERE toYYYYMM(month) = 202412 GROUP BY declared";
    let (db, collect) = observed().await;
    for (n, at) in [(99, OCTOBER), (98, JANUARY + 86_400)] {
        record::ch(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
                 VALUES (10002, unhex('{}'), {at}, unhex('{}'), [['r', '{A}']], 0, 'full', {INS})",
                record::hex_of(0xaa, 0),
                record::hex_of(0xee, n)
            ),
        )
        .await;
    }
    let of_author = async || rows(&db, LAG).await.contains("202412 1");
    let first = async || rows(&db, FIRST).await;
    for of in [
        &["rebuild", "current", "-q"],
        &["rebuild", "write_relay_span", "-q"],
    ] {
        ran(&db, &collect, of).await;
    }
    let shown = ran(&db, &collect, &["rebuild", "relay_lag"]).await;
    assert!(!shown.contains("other months"), "{shown}");
    assert!(of_author().await, "{:?}", rows(&db, LAG).await);
    let shown = ran(&db, &collect, &["rebuild", "relay_first"]).await;
    assert!(!shown.contains("other months"), "{shown}");
    let before = first().await;
    assert!(before.contains("yes 1"), "{before:?}");
    let shown = ran(&db, &collect, &["rebuild", "delay_first"]).await;
    assert!(!shown.contains("other months"), "{shown}");

    drop(collect);
    let month = Month::parse("2024-11").unwrap();
    prune::before(db.store(), month, History::LiveOnly, Some("2024-11"), false)
        .await
        .unwrap();
    let collect = db.store().collect_lock().await.unwrap();
    record::pg(&db, "UPDATE collect_stop SET clean = true").await;
    let args = &["rebuild", "delay_first", "--drop-removed", "--dry-run"];
    let shown = ran(&db, &collect, args).await;
    let nothing = "no removed month in delay_first: nothing to drop\n";
    assert_eq!(
        shown,
        format!("{nothing}{OTHERS}dry run: nothing was changed\n")
    );
    let shown = ran(&db, &collect, &["rebuild", "delay_first"]).await;
    assert!(shown.starts_with(OTHERS), "{shown}");
    let lists = "SELECT toString(count()) FROM events WHERE kind = 10002";
    assert_eq!(rows(&db, lists).await, BTreeSet::from(["1".to_owned()]));
    for of in [
        &["rebuild", "write_relay_span"],
        &["rebuild", "relay_lag"],
        &["rebuild", "relay_first"],
    ] {
        let shown = ran(&db, &collect, of).await;
        assert!(!shown.contains("other months"), "{shown}");
    }
    assert!(of_author().await, "{:?}", rows(&db, LAG).await);
    assert_eq!(first().await, before);
}

// Property: without `--drop-removed` a rebuild keeps the rows of the two removed months. With it and the name of the
// table, given by `--confirm` or typed on a terminal, no row of them is left, every other month equals its rows before,
// and the document names the months of the plan. With no removed month left it says so and rebuilds with no question,
// outside a terminal too. Source of truth: docs/spec/cli.md#rebuild, and the rows before.
#[tokio::test]
async fn drop_removed_confirmed() {
    let (db, collect) = pruned().await;
    let before = relay_day(&db).await;
    let january: BTreeSet<String> = before
        .iter()
        .filter(|r| r.contains(" 2025-01-"))
        .cloned()
        .collect();
    assert_eq!((before.len(), january.len()), (8, 4));
    let out = with_go_ahead(&db, &collect, &["rebuild", "relay_day", "--json"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["drop"], Value::Null);
    assert_eq!(relay_day(&db).await, before);
    let out = with_go_ahead(&db, &collect, &["rebuild", "kind_day", "-q"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let args = &[
        "rebuild",
        "relay_day",
        "--drop-removed",
        "--confirm=relay_day",
        "--json",
    ];
    let out = with_go_ahead(&db, &collect, args).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(relay_day(&db).await, january);
    let doc = json(&out);
    let months = serde_json::json!(["2024-11", "2024-12"]);
    assert_eq!(doc["drop"], plan_of(4));
    assert_eq!(doc["statistics"]["not_counted"], months);
    assert_eq!(doc["statistics"]["rows"], 4);
    let out = with_go_ahead(&db, &collect, &["rebuild", "relay_day", "--drop-removed"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.starts_with("no removed month in relay_day: nothing to drop\n"),
        "{text}"
    );
    assert_eq!(relay_day(&db).await, january);

    // `kind_day` was empty at the prune, so its two months are planted: rows that the record cannot give again.
    record::ch(
        &db,
        "INSERT INTO kind_day (day, kind, ins, n) VALUES ('2024-11-05', 1, 20200, 2), ('2024-12-05', 1, 20201, 1)",
    )
    .await;
    count_asks(&db, "now()", "'may_start'").await;
    let (code, shown) = on_a_terminal(&db, "kind_day", "kind_day\n");
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.contains("removed months that it counts no more: 2024-11 → 2024-12"),
        "{shown}"
    );
    let left = "SELECT concat(toString(day), ' ', toString(n)) FROM kind_day FINAL";
    assert_eq!(
        rows(&db, left).await,
        BTreeSet::from(["2025-01-05 2".to_owned()])
    );
}

// Property: a plain rebuild takes no removed month away that no plan named. `active_authors` and `author_cohort`, made
// from `author_day`, keep the two months after the prune. The plan of `author_day --drop-removed` names both in its text
// and in its document, and takes nothing without an answer. After the answer their plain rebuilds lose the months, and
// say so before they start and at their end; the next ones say nothing. Source of truth: docs/spec/cli.md#rebuild, the
// months of the tables by this test's SQL.
#[tokio::test]
async fn months_go_with_the_table_that_lost_them() {
    let (db, collect) = observed().await;
    let of_authors: [&[&str]; 2] = [
        &["rebuild", "active_authors"],
        &["rebuild", "author_cohort"],
    ];
    ran(&db, &collect, &["rebuild", "author_day", "-q"]).await;
    for args in of_authors {
        ran(&db, &collect, args).await;
    }
    let collect = prune_2024(&db, collect).await;
    let months = async || {
        let active =
            "SELECT toString(toYYYYMM(start)) FROM active_authors FINAL WHERE period = 'month'";
        let cohort = "SELECT toString(toYYYYMM(month)) FROM author_cohort WHERE class = 'days'";
        [rows(&db, active).await, rows(&db, cohort).await]
    };
    let every = BTreeSet::from(["202411", "202412", "202501"].map(str::to_owned));
    let will = "will count no more";
    for args in of_authors {
        let text = ran(&db, &collect, args).await;
        assert!(
            !text.contains(will) && !text.contains("not counted"),
            "{text}"
        );
    }
    assert_eq!(months().await, [every.clone(), every.clone()]);

    let asks = &["rebuild", "author_day", "--drop-removed"];
    let out = with_go_ahead(&db, &collect, asks).await;
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let with = "active_authors, relay_list_stats and author_cohort go with author_day: they lose these months \
                too, when they are counted again\n";
    assert!(text.contains(with), "{text}");
    let dry = &[
        "rebuild",
        "author_day",
        "--drop-removed",
        "--dry-run",
        "--json",
    ];
    let doc: Value = serde_json::from_str(&ran(&db, &collect, dry).await).unwrap();
    assert_eq!(
        doc["drop"]["tables"],
        serde_json::json!(["active_authors", "relay_list_stats", "author_cohort"])
    );
    let drop = &[
        "rebuild",
        "author_day",
        "--drop-removed",
        "--confirm=author_day",
    ];
    ran(&db, &collect, drop).await;
    assert_eq!(months().await, [every.clone(), every]);

    for args in of_authors {
        let text = ran(&db, &collect, args).await;
        let first = format!(
            "removed months that {} {will}: 2024-11 → 2024-12\n",
            args[1]
        );
        assert!(text.starts_with(&first), "{text}");
        assert!(text.ends_with("\nnot counted\t2024-11,2024-12\n"), "{text}");
    }
    let left = BTreeSet::from(["202501".to_owned()]);
    assert_eq!(months().await, [left.clone(), left.clone()]);
    for args in of_authors {
        let text = ran(&db, &collect, args).await;
        assert!(
            !text.contains(will) && !text.contains("not counted"),
            "{text}"
        );
    }
    assert_eq!(months().await, [left.clone(), left]);
}

// Property: while `author_day` has the removed months, `--drop-removed` of `active_authors` or `author_cohort` takes
// nothing for good, and neither the plan nor the refusal says so: they name `author_day`, also when that one has a removed
// month more, the time before 2020, which `author_cohort` never has. The next plain rebuild gives every row back. Once
// `author_day` lost the months, the plan says that they go for good. Source of truth: docs/spec/cli.md#rebuild, the rows
// before by this test's SQL.
#[tokio::test]
async fn months_still_in_the_source_come_back() {
    let (db, collect) = observed().await;
    observe(&db, 7, 1_500_000_000, &[(1, INS)]).await;
    ran(&db, &collect, &["rebuild", "author_day", "-q"]).await;
    ran(&db, &collect, &["rebuild", "active_authors", "-q"]).await;
    ran(&db, &collect, &["rebuild", "author_cohort", "-q"]).await;
    let collect = prune_2024(&db, collect).await;
    let every = async || {
        let active = "SELECT concat(toString(period), ' ', toString(start), ' ', toString(n)) FROM active_authors FINAL";
        let cohort = "SELECT concat(toString(class), ' ', toString(month), ' ', key, ' ', toString(sum(authors))) \
                      FROM author_cohort GROUP BY class, month, key";
        [rows(&db, active).await, rows(&db, cohort).await]
    };
    let before = every().await;
    assert!(before[0].iter().any(|row| row.contains(" 2017-")));
    assert!(!before[1].iter().any(|row| row.contains(" 2017-")));
    let of: [(&str, [&[&str]; 3]); 2] = [
        (
            "active_authors",
            [
                &["rebuild", "active_authors", "--drop-removed"],
                &[
                    "rebuild",
                    "active_authors",
                    "--drop-removed",
                    "--confirm=active_authors",
                ],
                &["rebuild", "active_authors", "-q"],
            ],
        ),
        (
            "author_cohort",
            [
                &["rebuild", "author_cohort", "--drop-removed"],
                &[
                    "rebuild",
                    "author_cohort",
                    "--drop-removed",
                    "--confirm=author_cohort",
                ],
                &["rebuild", "author_cohort", "-q"],
            ],
        ),
    ];
    for (nth, (table, [asks, drop, plain])) in of.into_iter().enumerate() {
        let out = with_go_ahead(&db, &collect, asks).await;
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        let said = String::from_utf8_lossy(&out.stdout).into_owned() + &stderr(&out);
        let again = format!(
            "these months are still in author_day: a later run of {table} counts them again\n"
        );
        assert!(said.contains(&again), "{said}");
        assert!(!said.contains("cannot be computed again"), "{said}");
        ran(&db, &collect, drop).await;
        assert_ne!(every().await[nth], before[nth], "{table}");
        ran(&db, &collect, plain).await;
        assert_eq!(every().await, before, "{table}");
    }

    let drop = &[
        "rebuild",
        "author_day",
        "--drop-removed",
        "--confirm=author_day",
        "-q",
    ];
    ran(&db, &collect, drop).await;
    for (_, [asks, ..]) in of {
        let out = with_go_ahead(&db, &collect, asks).await;
        assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.ends_with(&format!("{FOR_GOOD}\n")), "{text}");
    }
}

// Property: `author_kind` has no month in its rows, so every rebuild of it counts the record as it is, with no question:
// `--drop-removed` names the removed months before the run, and `--dry-run` alone; a plain rebuild names them too. None of
// them says that the rows stay, and each run ends with the months. A table made from it says which tables it counts.
// Source of truth: docs/spec/cli.md#rebuild, the events of the two authors written here.
#[tokio::test]
async fn a_table_with_no_month_says_what_goes() {
    let (db, collect) = observed().await;
    ran(&db, &collect, &["rebuild", "author_kind", "-q"]).await;
    let collect = prune_2024(&db, collect).await;
    let events = async || {
        let sql = "SELECT concat(toString(sum(n)), ' ', toString(toDate(toDateTime(min(first_ca), 'UTC')))) \
                   FROM author_kind GROUP BY pubkey";
        rows(&db, sql).await
    };
    let before = BTreeSet::from(["3 2024-11-05".to_owned()]);
    assert_eq!(events().await, before);
    let plan = "author_kind has no month in its rows: every rebuild counts the record as it is, without the removed \
                months 2024-11 → 2024-12, and what it counted of them cannot be computed again\n";
    let dry = &["rebuild", "author_kind", "--drop-removed", "--dry-run"];
    let text = ran(&db, &collect, dry).await;
    assert_eq!(text, format!("{plan}dry run: nothing was changed\n"));
    assert_eq!(events().await, before);
    let drop = &["rebuild", "author_kind", "--drop-removed"];
    let text = ran(&db, &collect, drop).await;
    assert!(text.starts_with(plan), "{text}");
    assert!(text.ends_with("\nnot counted\t2024-11,2024-12\n"), "{text}");
    let after = BTreeSet::from(["1 2025-01-05".to_owned()]);
    assert_eq!(events().await, after);
    let text = ran(&db, &collect, &["rebuild", "author_kind"]).await;
    let first = "removed months that author_kind will count no more: 2024-11 → 2024-12\n";
    assert!(text.starts_with(first), "{text}");
    assert_eq!(events().await, after);

    let dry = &["rebuild", "author_dist", "--drop-removed", "--dry-run"];
    let text = ran(&db, &collect, dry).await;
    let first = "author_dist has no month in its rows: it counts what author_kind, author_relay, list_span, current \
                 and author_counts hold now\n";
    assert!(text.starts_with(first), "{text}");
}

// Property: SIGINT after the new table went in the place of the old one ends `rebuild relay_day --drop-removed` with exit
// 130 and says so: the rows of the removed months are gone, and the state is `rebuilding`. The same command then has no
// month to ask for, and ends the rebuild. A trigger holds the run at the write of its last row, which comes after the
// exchange. Source of truth: docs/spec/cli.md#output (`stop`), the rows of the table by this test's SQL.
#[tokio::test]
async fn statistics_stopped_with_the_new_table_in_place() {
    const HOLD: &str = "SELECT pg_advisory_lock(7); \
        CREATE FUNCTION hold() RETURNS trigger LANGUAGE plpgsql AS \
          $$ BEGIN PERFORM pg_advisory_xact_lock(7); RETURN NEW; END $$; \
        CREATE TRIGGER hold BEFORE INSERT OR UPDATE ON derived FOR EACH ROW \
          WHEN (NEW.tbl = 'relay_day' AND NEW.state = 'ok') EXECUTE FUNCTION hold()";
    const HELD: &str = "FROM pg_locks WHERE locktype = 'advisory' AND objid = 7 AND NOT granted \
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    let (db, _collect) = pruned().await;
    let january = pairs(&db, "relay").await;
    count_asks(&db, "now()", "'may_start'").await;
    record::pg(&db, HOLD).await;
    let args = [
        "rebuild",
        "relay_day",
        "--drop-removed",
        "--confirm=relay_day",
    ];
    let child = spawned(&db, &args);
    let held = format!("SELECT 1 {HELD}");
    tokio::time::timeout(DEADLINE, async {
        while db.postgres().query(&held, &[]).await.unwrap().is_empty() {}
    })
    .await
    .unwrap();
    let pid = child.id().to_string();
    let sent = Command::new("kill").args(["-INT", &pid]).status().unwrap();
    assert!(sent.success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{}", stderr(&out));
    let said = "rebuild relay_day stopped at its last step: the new table is in place, without the removed months of the \
                plan";
    assert!(stderr(&out).contains(said), "{}", stderr(&out));
    assert!(!stderr(&out).contains("old table"), "{}", stderr(&out));
    assert_eq!(relay_day(&db).await, january);
    let left = traces(&db).await;
    assert!(
        left.iter()
            .any(|row| row.starts_with("relay_day ") && row.ends_with(" rebuilding")),
        "{left:?}"
    );

    // The session of the ended process waits on until it gets the lock.
    let free = format!(
        "SELECT pg_terminate_backend(pid) {HELD}; DROP TRIGGER hold ON derived; SELECT pg_advisory_unlock(7)"
    );
    record::pg(&db, &free).await;
    let args = ["rebuild", "relay_day", "--drop-removed"];
    let out = bigbrotr(db.name(), &config(&db, None), &args);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(relay_day(&db).await, january);
}

// Property: an event of a removed month that came again is no lost number: the record has it, and the rebuild counts it in
// `readded`. So after its months went, `rebuild relay_day --drop-removed` asks nothing, and says that there is no removed
// month; the row of that event stays. The same for `kind_day`, which counted only such an event. Source of truth:
// docs/spec/data.md#prune ("Re-added rows of a removed month"), the event written here.
#[tokio::test]
async fn events_that_came_again_ask_nothing() {
    let (db, collect) = pruned().await;
    observe(&db, 1, NOVEMBER, &[(1, INS + 5)]).await;
    let drop = &[
        "rebuild",
        "relay_day",
        "--drop-removed",
        "--confirm=relay_day",
        "--json",
    ];
    let doc: Value = serde_json::from_str(&ran(&db, &collect, drop).await).unwrap();
    assert_eq!(doc["drop"], plan_of(4));
    ran(&db, &collect, &["rebuild", "kind_day", "-q"]).await;
    let again = async || {
        let sql = "SELECT concat(toString(day), ' ', toString(n), ' ', toString(readded)) FROM relay_day FINAL \
                   WHERE day < '2025-01-01' \
                   UNION ALL SELECT concat('kind ', toString(day), ' ', toString(n), ' ', toString(readded)) \
                   FROM kind_day FINAL WHERE day < '2025-01-01'";
        rows(&db, sql).await
    };
    let want = BTreeSet::from(["2024-11-05 0 1", "kind 2024-11-05 0 1"].map(str::to_owned));
    assert_eq!(again().await, want);
    let of: [(&str, &[&str]); 2] = [
        ("relay_day", &["rebuild", "relay_day", "--drop-removed"]),
        ("kind_day", &["rebuild", "kind_day", "--drop-removed"]),
    ];
    for (table, args) in of {
        let text = ran(&db, &collect, args).await;
        let first = format!("no removed month in {table}: nothing to drop\n");
        assert!(text.starts_with(&first), "{text}");
    }
    assert_eq!(again().await, want);
}

// Property: after `relay alias` of b to a, `rebuild kind_day` leaves the relay map as it is, and `rebuild relay_day`
// writes the next version, loads it and counts the pairs of b under a, an event on both once. The next one finds no
// change and writes no version. Source of truth: docs/spec/data.md#canonical (trigger 3), the pairs by this test's SQL.
#[tokio::test]
async fn statistics_reload_the_relay_map() {
    let (db, collect) = observed().await;
    let out = with_go_ahead(&db, &collect, &["rebuild", "relay_day", "-q"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let [b, a] = [B, A].map(|url| canonical(url).unwrap());
    let decided = canon::alias(&co, &b, &a, &Wall).await.unwrap();
    assert_eq!(decided.exit_code(), 0, "{decided:?}");
    let map = async || {
        let sql = "SELECT concat(toString(version), ': ', toString(relay), ' is ', toString(canonical)) FROM relay_canon";
        rows(&db, sql).await
    };

    let out = with_go_ahead(&db, &collect, &["rebuild", "kind_day"]).await;
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(map().await, BTreeSet::new());
    assert_eq!(relay_day(&db).await, pairs(&db, "relay").await);
    for nth in ["the first", "the next"] {
        let out = with_go_ahead(&db, &collect, &["rebuild", "relay_day"]).await;
        assert_eq!(out.status.code(), Some(0), "{nth}: {}", stderr(&out));
        let text = String::from_utf8_lossy(&out.stdout);
        let loaded = text.starts_with("relay map · version 1 loaded · changes: 1\n");
        assert_eq!(loaded, nth == "the first", "{text}");
        assert_eq!(
            map().await,
            BTreeSet::from(["1: 2 is 1".to_owned()]),
            "{nth}"
        );
        assert_eq!(
            relay_day(&db).await,
            pairs(&db, "if(relay = 2, 1, relay)").await,
            "{nth}"
        );
    }
}

/// `bigbrotr <args>`, with collect stopped or inside `beside_collect`, which must exit 0: what it printed. It runs in a
/// directory of its own: an import writes its report below the current one. The run has a thread of its own, so another
/// installation goes on beside it.
async fn exits_0(db: &TempDb, args: &[&str]) -> String {
    let file = config(db, Some("1GB"));
    let dir = file.with_extension("dir");
    std::fs::create_dir_all(&dir).unwrap();
    let mut run = command("bigbrotr", db.name(), &file, args);
    run.current_dir(&dir);
    let out = output(run).await;
    assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    String::from_utf8(out.stdout).unwrap()
}

/// What the process `run` gives at its end; the test goes on meanwhile.
async fn output(mut run: Command) -> Output {
    let out = tokio::task::spawn_blocking(move || run.output().unwrap());
    out.await.unwrap()
}

/// Exports `db` into `out`, with the identity key 3 in the folder of the secrets and a `BIGBROTR_IDENTITY_NPUB` that names
/// the key 1: the manifest names the key of the file, and `MANIFEST.sig` is its signature. Source of truth:
/// docs/spec/data.md#export ("never from `.env`"), the public key of BIP-340 test vector 0, and BIP-340 by its text.
async fn signed_by_its_file(db: &TempDb, home: &Path, out: &str) {
    use std::os::unix::fs::PermissionsExt;
    const KEY_3: &str = "f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";
    const NPUB_1: &str = "npub10xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqpkge6d";
    let key = home.join("identity_key");
    std::fs::write(&key, format!("{}3\n", "0".repeat(63))).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let file = config(db, Some("1GB"));
    let mut run = command("bigbrotr", db.name(), &file, &["export", "--out", out]);
    run.current_dir(home)
        .env("BIGBROTR_SECRETS_DIR", home)
        .env("BIGBROTR_IDENTITY_NPUB", NPUB_1);
    let run = output(run).await;
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    let [at, sig] = ["MANIFEST.json", "MANIFEST.sig"].map(|name| Path::new(out).join(name));
    let manifest: Value = serde_json::from_slice(&std::fs::read(&at).unwrap()).unwrap();
    let npub = manifest["source"]["npub"].as_str().unwrap();
    let Ok(bigbrotr_core::nip19::Input::Author(named)) = bigbrotr_core::nip19::decode(npub) else {
        panic!("{npub} is no npub");
    };
    assert_eq!(hex::encode(named.0), KEY_3);
    let holds = Command::new("python3")
        .args(["-c", include_str!("../../jobs/tests/io/bip340.py"), KEY_3])
        .arg(std::fs::read_to_string(sig).unwrap().trim_end())
        .arg(&at)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&holds.stdout).trim(),
        "true",
        "{holds:?}"
    );
}

/// The relays of the undo test: an import numbers the relays by their URL and the aliases last, so in this order each has
/// the same id in every installation, also where B is an alias.
const URLS: [&str; 3] = ["wss://0.example", A, B];

/// The first event of the undo test, and the end of its walks, in the month of `DECEMBER`. One month: a table is built per
/// month, and how a new map moves several months is proved over drawn events (`moved`, docs/spec/statistics.md#moved).
const FIRST: u64 = DECEMBER - 4 * 86_400;
const LAST: u64 = DECEMBER + 20 * 86_400;

/// A database with collect stopped, the relays of `URLS`, and six signed events of two authors in one month, each on
/// some of them: an import verifies each event. The insert day is closed, so an export takes it; no import reads the
/// statistics of a folder, so none are built here. Returns the ids of the events too, the same each time.
async fn signed() -> (TempDb, Vec<String>) {
    let db = record::database().await;
    let relays = [(1, URLS[0], 3), (2, A, 1), (3, B, 1)]
        .map(|(id, url, host)| record::R::active(id, url, host, "up"));
    // Known before the insert day: a folder has the relays that were known at its cut.
    let known = i64::try_from(INS).unwrap() * record::DAY;
    record::registry(&db, &relays, known).await;
    record::pg(&db, "UPDATE collect_stop SET clean = true").await;
    let mut ids = Vec::new();
    for (n, created_at, on) in [
        (1, FIRST, &[2, 3][..]),
        (2, FIRST + 60, &[2]),
        (3, FIRST + 86_400, &[1]),
        (4, DECEMBER, &[3]),
        (5, DECEMBER + 2 * 86_400, &[1, 2, 3]),
        (6, DECEMBER + 2 * 86_400 + 60, &[1, 3]),
    ] {
        let template = Template {
            created_at,
            kind: Kind(1),
            tags: Vec::new(),
            content: format!("note {n}"),
        };
        let event = Signer::from_secret([1 + n % 2; 32])
            .unwrap()
            .sign(template, [0; 32]);
        let event: Value = serde_json::from_slice(&event.to_json()).unwrap();
        let field = |name: &str| event[name].as_str().unwrap().to_owned();
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex('{}'), {created_at}, unhex('{}'), unhex('{}'), [], 'note {n}', 6, 'full', {INS})",
            field("pubkey"),
            field("id"),
            field("sig")
        );
        record::ch(&db, &sql).await;
        for relay in on {
            let sql = format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 VALUES ({created_at}, unhex('{}'), {relay}, 'live', 0, toDateTime64({INS} * 86400, 3, 'UTC'), {INS}, 1)",
                field("id")
            );
            record::ch(&db, &sql).await;
        }
        ids.push(field("id"));
    }
    let closed = day::tables_of_insert_days()
        .iter()
        .map(|table| format!("('{table}', {INS}, 1, 0, [], 'ok', now64(3))"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) VALUES {closed}"
    );
    record::ch(&db, &sql).await;
    (db, ids)
}

/// The installation `db` imports the folder `dir` of the events `ids`, and gets rows of its own beside it: a walk and an
/// audit of the relays A and B, an event that B gave to it, and one that B has no more. An import enters today, a day that
/// is not closed, so its rows get a closed insert day here.
async fn import(db: &TempDb, dir: &str, ids: &[String], now: i64) {
    record::pg(db, "UPDATE collect_stop SET clean = true").await;
    record::rounds(db, now - record::DAY, now).await;
    exits_0(db, &["import", dir]).await;
    for table in ["events", "sightings"] {
        for sql in [
            format!(
                "CREATE TABLE moved ENGINE = MergeTree ORDER BY tuple() AS \
                 SELECT * REPLACE (toUInt16({INS}) AS ins) FROM {table} FINAL"
            ),
            format!("TRUNCATE TABLE {table}"),
            format!("INSERT INTO {table} SELECT * FROM moved"),
            "DROP TABLE moved".to_owned(),
        ] {
            record::ch(db, &sql).await;
        }
    }
    let at = |day: u64| format!("toDateTime64({day} * 86400, 3, 'UTC')");
    let sessions = [
        (1, 2, "req", (FIRST, DECEMBER), INS),
        (2, 3, "req", (DECEMBER, LAST + 3600), INS),
        (3, 2, "neg", (FIRST, LAST), INS),
        (4, 3, "neg", (FIRST, LAST), INS + 2),
    ]
    .map(|(id, relay, method, (from, to), day)| {
        let asked = format!(r#"{{"since":{from},"until":{}}}"#, to - 1);
        let day = at(day);
        format!(
            "({id}, {relay}, 'anon', '{method}', '{asked}', {from}, {to}, {day}, {day}, 'ok', 4)"
        )
    });
    for sql in [
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, compared) VALUES {}",
            sessions.join(", ")
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             VALUES ({}, unhex('{}'), 3, 'live', 0, {}, {INS}, 1)",
            FIRST + 60,
            ids[1],
            at(INS)
        ),
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) VALUES ({FIRST}, unhex('{}'), 3, {}, 'gone', 4)",
            ids[0],
            at(INS + 2)
        ),
    ] {
        record::ch(db, &sql).await;
    }
}

/// The rebuilds that maintain starts at `now` when a table needs one, until none does. Collect runs beside them, as in an
/// installation: a step then reads one row for its go-ahead, and does not ask the engine for the state of the server.
async fn maintained(db: &TempDb, now: SystemTime) {
    let url = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let jobs = Box::pin(async {
        while let Some(report) = statistics::trigger(job, now, 1_000_000).await.unwrap() {
            assert!(report.failed.is_empty(), "{:?}", report.failed);
        }
        // The months that another relay map moves.
        let session = Session::open(job).await.unwrap();
        for (month, tables) in monthly::waiting(job, &session).await.unwrap() {
            let ran = monthly::run(job, &session, &tables, month, 1_000_000).await;
            let failed = ran.unwrap().failed;
            assert!(failed.is_empty(), "{failed:?}");
        }
    });
    let collect = db.store().collect_lock().await.unwrap();
    beside_collect(db, &collect, jobs).await;
    drop(collect);
    // The engine frees the lock when it sees that its session has ended.
    while db.store().collect_locked().await.unwrap() {}
    record::pg(db, "UPDATE collect_stop SET clean = true").await;
}

/// What the installation answers of its relays: the rows of every statistics table, and of the views of the sightings
/// and of the presence of each event at the end of `INS + 3`.
async fn answers(db: &TempDb, ids: &[String]) -> BTreeMap<String, BTreeSet<String>> {
    let tables = statistics::names().unwrap().into_iter();
    let presence = ids.iter().enumerate().map(|(n, id)| {
        let of = format!(
            "bb_presence_of(id = '{id}', at = toDateTime64({} * 86400, 3, 'UTC'))",
            INS + 4
        );
        (format!("bb_presence_of {n}"), of)
    });
    let names = tables.chain(["bb_sighting"]);
    // Of a table whose rows have the number of their statement, what a reader sees.
    let seen = |name| match name {
        "arrival_spread" => "bb_arrival_spread",
        name => name,
    };
    let reads = names.map(|name| (name.to_owned(), seen(name).to_owned()));
    let answer = |(name, from): (String, String)| async move {
        let sql = format!("SELECT toValidUTF8(toString(tuple(*))) FROM {from} SETTINGS final = 1");
        (name, rows(db, &sql).await)
    };
    stream::iter(reads.chain(presence))
        .map(answer)
        .buffer_unordered(4)
        .collect()
        .await
}

/// The two maps have the same answers, or the first name that differs with both.
fn same(left: &BTreeMap<String, BTreeSet<String>>, right: &BTreeMap<String, BTreeSet<String>>) {
    for (name, rows) in left {
        assert_eq!(rows, &right[name], "{name}");
    }
}

// Property: an installation that imported B as an alias of A, and built every statistics table, answers
// after `relay alias B --none` and `rebuild relay_day` as one whose import had B as a relay of its own; `relay alias B
// --of A` on the second takes it to the first the same way. The tables beside `relay_day` are the ones that maintain
// rebuilds. No row of `sightings` changes, and `relay_canon` keeps the version before. Source of truth:
// docs/spec/data.md#canonical (the undo test), each installation the reference of the other.
#[tokio::test]
async fn relay_map_undo() {
    let now = SystemTime::now();
    let now_ms = record::now_ms();
    let ((source, ids), (decided_there, same_ids), folded, own) =
        tokio::join!(signed(), signed(), record::database(), record::database());
    assert_eq!(ids, same_ids);
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("undo_{}", source.name()));
    std::fs::create_dir_all(&home).unwrap();
    let folder = |name: &str| home.join(name).to_str().unwrap().to_owned();
    let (apart, alias) = (folder("apart"), folder("alias"));
    let confirm = format!("--confirm={B}");
    let registry = "SELECT concat(id, ' ', url, ' ', coalesce(alias_of, 0)) FROM relay ORDER BY id";
    let built = async |db: &TempDb, dir: &str, target: u32| {
        import(db, dir, &ids, now_ms).await;
        let found = db.postgres().query(registry, &[]).await.unwrap();
        let found: Vec<String> = found.iter().map(|row| row.get(0)).collect();
        let [first, a, b] = URLS;
        assert_eq!(
            found,
            [
                format!("1 {first} 0"),
                format!("2 {a} 0"),
                format!("3 {b} {target}")
            ]
        );
        exits_0(db, &["rebuild", "relay_day"]).await;
        maintained(db, now).await;
        answers(db, &ids).await
    };
    let as_a_relay = async {
        let collect = source.store().collect_lock().await.unwrap();
        beside_collect(
            &source,
            &collect,
            signed_by_its_file(&source, &home, &apart),
        )
        .await;
        built(&own, &apart, 0).await
    };
    let as_an_alias = async {
        let db = &decided_there;
        exits_0(db, &["relay", "alias", B, "--of", A, &confirm]).await;
        // The copy that the census writes of the decision, on the insert day of the folder: a folder has the states at its
        // cut.
        let copied = format!(
            "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, alias_of, reason) \
             VALUES (3, toDateTime64({INS} * 86400, 3, 'UTC'), 'active', 'alias', 'unknown', 2, 'operator')"
        );
        record::ch(db, &copied).await;
        // The folder has the map of the decision: an export takes the loaded one.
        let loaded = canon::daily(db.store(), SystemTime::now()).await.unwrap();
        assert!(
            matches!(loaded, canon::Daily::Reloaded { version: 1, .. }),
            "{loaded:?}"
        );
        let collect = db.store().collect_lock().await.unwrap();
        beside_collect(db, &collect, exits_0(db, &["export", "--out", &alias])).await;
        built(&folded, &alias, 2).await
    };
    let (as_alias, as_own) = tokio::join!(as_an_alias, as_a_relay);
    let moved: Vec<&str> = (as_own.iter())
        .filter(|(name, rows)| as_alias[*name] != **rows)
        .map(|(name, _)| name.as_str())
        .collect();
    for name in [
        "bb_presence_of 0",
        "bb_sighting",
        "coverage_span",
        "overlap",
        "relay_day",
        "relay_removal_month",
        "relay_span",
        "replication",
        "seen_only_here",
    ] {
        assert!(
            moved.contains(&name),
            "the map moves nothing of {name}: {moved:?}"
        );
    }

    let sums = "SELECT concat(toString(count()), ' ', toString(sum(cityHash64(*)))) FROM sightings";
    let versions = "SELECT concat(toString(version), ': ', toString(relay), ' is ', toString(canonical)) FROM relay_canon";
    let decided = async |db: &TempDb, args: &[&str], want: &_, map: &[&str]| {
        let before = rows(db, sums).await;
        let decide = [&["relay", "alias", B], args, &[&confirm]].concat();
        let said = exits_0(db, &decide).await;
        let version = format!(
            "\tthe counts say it from the next day pass\trelay map version {}\n",
            map.len()
        );
        assert!(said.contains(&version), "{said}");
        exits_0(db, &["rebuild", "relay_day"]).await;
        maintained(db, now).await;
        same(&answers(db, &ids).await, want);
        assert_eq!(rows(db, sums).await, before);
        let map: BTreeSet<String> = map.iter().map(|&row| row.to_owned()).collect();
        assert_eq!(rows(db, versions).await, map);
    };
    tokio::join!(
        decided(&folded, &["--none"], &as_own, &["1: 3 is 2", "2: 3 is 3"]),
        decided(&own, &["--of", A], &as_alias, &["1: 3 is 2"]),
    );
    std::fs::remove_dir_all(&home).unwrap();
}

// Property (race): while another session holds the job lock `rebuild:relay_day`, `rebuild relay_day` exits 1 and changes
// nothing, also with a confirmed `--drop-removed` and with a change of the relay map that waits. While the daily job
// holds `day_pass`, it says that it waits and ends after it. Source of truth: docs/spec/data.md#postgresql ("Job lock"),
// docs/spec/cli.md#rebuild; the locks taken here with the SQL of the spec.
#[tokio::test]
async fn statistics_second_runner_exits() {
    let (db, collect) = pruned().await;
    record::pg(
        &db,
        "UPDATE relay SET state = 'alias', alias_of = 1 WHERE id = 2; \
         SELECT pg_advisory_lock(hashtext('rebuild:relay_day'))",
    )
    .await;
    let before = (relay_day(&db).await, traces(&db).await);
    for args in [
        &["rebuild", "relay_day", "--json"][..],
        &[
            "rebuild",
            "relay_day",
            "--drop-removed",
            "--confirm=relay_day",
            "--json",
        ],
    ] {
        let out = with_go_ahead(&db, &collect, args).await;
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert_eq!(json(&out)["type"], "/docs/problems#rebuild-running");
        assert_eq!((relay_day(&db).await, traces(&db).await), before);
        assert_eq!(
            rows(&db, "SELECT toString(version) FROM relay_canon").await,
            BTreeSet::new()
        );
    }
    record::pg(
        &db,
        "SELECT pg_advisory_unlock(hashtext('rebuild:relay_day')); SELECT pg_advisory_lock(hashtext('day_pass'))",
    )
    .await;
    count_asks(&db, "now()", "'may_start'").await;
    let mut child = spawned(&db, &["rebuild", "relay_day"]);
    let mut shown = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    shown.read_line(&mut line).unwrap();
    assert_eq!(
        line,
        "waits: the daily job, a removal of months, another rebuild or migrate runs now\n"
    );
    assert_eq!((relay_day(&db).await, traces(&db).await), before);
    record::pg(&db, "SELECT pg_advisory_unlock(hashtext('day_pass'))").await;
    let mut rest = String::new();
    shown.read_to_string(&mut rest).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0), "{rest}");
}

// Property (restricted): as the SQL user `census`, which may not write a statistics table, `rebuild relay_day` exits 2
// with the privilege problem, and the table keeps its rows. Source of truth: the grants of the migrations,
// docs/spec/cli.md#exit-codes.
#[tokio::test]
async fn statistics_restricted_user() {
    let (db, _collect) = pruned().await;
    let before = relay_day(&db).await;
    count_asks(&db, "now()", "'may_start'").await;
    let args = ["rebuild", "relay_day", "--json"];
    let out = command(&db.user("census"), db.name(), &config(&db, None), &args)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert_eq!(json(&out)["type"], "/docs/problems#store-privilege");
    assert_eq!(relay_day(&db).await, before);
}
