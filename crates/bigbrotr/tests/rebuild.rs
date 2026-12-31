//! `bigbrotr rebuild <table>` through the binary on the engines of compose.yaml (docs/spec/cli.md#rebuild):
//! the refusal of a table that no rebuild takes and of a run without a checked file, a locator built again from
//! `events`, the guards of the file with collect stopped, a second runner while the job lock is held. The record is written here with SQL, so the
//! chain wrote no locator row for it.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
#[path = "common/record.rs"]
mod record;

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

use bigbrotr_store::pg::CollectLock;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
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

// Property: `rebuild` of a record table (`events`, `presence_changes`), of a name that is no table, of a name with SQL in
// it or of a locator in upper case exits 2 and names each table that a rebuild takes. The record, `id_index` and the `derived` rows stay as they were. Source of truth:
// docs/spec/cli.md#rebuild ("A record table is refused with exit 2") and #exit-codes; the rows written here.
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
        &["rebuild", "presence_changes"],
        &["rebuild", "nothing"],
        // Hostile: SQL in the name, and a locator in another case, are no table name.
        &["rebuild", "id_index; TRUNCATE TABLE events"],
        &["rebuild", "ID_INDEX"],
    ] {
        let out = bigbrotr(db.name(), &file, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        let said = stderr(&out);
        for table in ["id_index", "by_author"] {
            assert!(said.contains(table), "{args:?}: {said}");
        }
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
