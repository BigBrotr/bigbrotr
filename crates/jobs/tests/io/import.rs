//! `bigbrotr import` on real engines (docs/spec/cli.md#import, docs/spec/data.md#import): what the record and the
//! registry hold after it, read by the SQL of these tests and never from the report alone; and what a source is refused
//! for.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::nip19::Input;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::verify::admit;
use bigbrotr_core::{EventId, Kind, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_jobs::io::export::ExportCmd;
use bigbrotr_jobs::io::folder::Form;
use bigbrotr_jobs::io::import::report::{
    Conflict, Events, ManifestRows, NotRead, Relays, Report, ReportFormat, Sightings,
};
use bigbrotr_jobs::io::import::{ImportCmd, Plan, Run, Said, What, Writing};
use bigbrotr_jobs::io::{Error, Name};
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::interrupt;
use bigbrotr_store::lookup::{self, LookupError};
use bigbrotr_store::ops::stop::Stop;
use bigbrotr_store::ops::{Hooks, LOCATORS, repair};
use bigbrotr_store::pg::rows::governor::Bulk;
use bigbrotr_store::pg::rows::registry::{self as rows, Discovery};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::testkit::{OwnClickHouse, TempDb};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

use crate::fixture::{
    self, CUT, Dir, NOON, NOV, NPUB, OCT, SECRET, Stored, close_day, command, exec, export,
    governor, put_events, put_sightings, stored,
};
use crate::pages;
use crate::rig::ONE;
use crate::section;

/// The limit of an event in these tests, and so of a line: 1 KiB more (docs/spec/config.md#event-size).
const MAX_EVENT: u32 = 2_048;
const MAX_LINE: usize = 3_072;

/// An installation that imports: its database, and its folder with `imports/` and `rejects/`.
pub(crate) struct Here {
    pub(crate) db: TempDb,
    dir: Dir,
    writing: Writing,
}

impl Here {
    pub(crate) async fn new() -> Here {
        Here::of(TempDb::without_fsync().await).await
    }

    /// A new installation: `db` with the one user that loads the relay map.
    pub(crate) async fn of(db: TempDb) -> Here {
        for sql in [
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'"
                .to_owned(),
            format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        ] {
            exec(&db, &sql).await;
        }
        let dir = Dir::new(&db);
        Here {
            db,
            dir,
            writing: Writing::default(),
        }
    }

    pub(crate) fn cmd(&self, path: &Path, source: Option<&str>) -> ImportCmd {
        ImportCmd {
            path: path.to_owned(),
            source: source.map(str::to_owned),
            again: false,
            more: Vec::new(),
        }
    }

    /// Runs `cmd` at `NOON` with the levels of `policy`, and gives the report and the text that it said.
    pub(crate) async fn run_as(
        &self,
        cmd: ImportCmd,
        policy: &KindPolicy,
        said: &mut dyn FnMut(&Said<'_>),
    ) -> Result<(Report, String), Error> {
        let mut text = String::new();
        let run = Run {
            // No disk is that full: with no collect, the go-ahead is there at once.
            job: Job {
                store: self.db.store(),
                postgres_url: &self.db.postgres_url(),
                disk_free_min: DiskFreeMin::Bytes(1),
                turns: None,
            },
            policy,
            max_event_size: MAX_EVENT,
            home: &self.dir.join(""),
            command: "bigbrotr import ./it",
            now_ms: NOON,
            writing: &self.writing,
        };
        let report = cmd
            .run(run, &mut |line| {
                text.push_str(&line.to_string());
                said(&line);
            })
            .await?;
        Ok((report, text))
    }

    /// Runs `cmd` and ends it at its line of progress `nth`, as Ctrl-C does; gives the report of a run that ended before.
    pub(crate) async fn stopped_at(&self, nth: usize, cmd: ImportCmd) -> Option<Report> {
        let policy = KindPolicy::all(Level::Full);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (mut stop, mut left) = (Some(stop), nth);
        let mut said = |line: &Said<'_>| {
            if matches!(line, Said::Progress { .. }) {
                left -= 1;
                if left == 0 {
                    _ = stop.take().unwrap().send(());
                }
            }
        };
        let run = Box::pin(self.run_as(cmd, &policy, &mut said));
        let ctrl_c = async {
            if stopped.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        let done = interrupt::until(ctrl_c, run).await?;
        Some(done.unwrap().0)
    }

    pub(crate) async fn import(
        &self,
        path: &Path,
        source: Option<&str>,
    ) -> Result<(Report, String), Error> {
        let policy = KindPolicy::all(Level::Full);
        self.run_as(self.cmd(path, source), &policy, &mut |_| {})
            .await
    }

    /// The lines of a ClickHouse query of one text column, sorted.
    pub(crate) async fn ch(&self, sql: &str) -> Vec<String> {
        lines(&self.db, sql).await
    }

    /// The lines of a PostgreSQL query of one text column, sorted.
    pub(crate) async fn pg(&self, sql: &str) -> Vec<String> {
        let rows = self.db.postgres().query(sql, &[]).await.unwrap();
        let mut rows: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
        rows.sort();
        rows
    }

    /// The numbers of imports taken so far.
    async fn numbers(&self) -> i64 {
        let sql = "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM import_id";
        let row = self.db.postgres().query_one(sql, &[]).await.unwrap();
        row.get(0)
    }

    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Runs the statistics job until the table `deletion`, from which the marks come, holds the insert day of an import
    /// that ran just now, as maintain does once that day has ended.
    pub(crate) async fn close_today(&self) {
        // as `migrate` leaves a database where collect never ran
        let clean = "UPDATE collect_stop SET clean = true";
        self.db.postgres().execute(clean, &[]).await.unwrap();
        let done = "INSERT INTO derived (tbl, done_ins, epoch, canon, kept_months, state, updated) \
                    VALUES ('deletion', $1, 1, 1, '{}', 'ok', now())";
        self.db
            .postgres()
            .execute(done, &[&i32::from(CUT)])
            .await
            .unwrap();
        let postgres_url = self.db.postgres_url();
        let job = Job {
            store: self.db.store(),
            postgres_url: &postgres_url,
            disk_free_min: DiskFreeMin::Bytes(1),
            turns: None,
        };
        let tomorrow = SystemTime::now() + Duration::from_secs(86_400 + 900);
        loop {
            let report = Box::pin(day::run(job, tomorrow, ONE))
                .await
                .unwrap()
                .unwrap();
            assert!(report.failed.is_empty(), "{:?}", report.failed);
            if !report.waits {
                return;
            }
        }
    }

    /// The rows of `rejects/<N>.jsonl` as `(row, reason, raw)`.
    fn rejects(&self, n: u16) -> Vec<(u64, String, Option<String>)> {
        std::fs::read_to_string(self.file(&format!("rejects/{n}.jsonl")))
            .unwrap()
            .lines()
            .map(|line| {
                let line: Value = serde_json::from_str(line).unwrap();
                (
                    line["row"].as_u64().unwrap(),
                    line["reason"].as_str().unwrap().to_owned(),
                    line.get("raw").map(|raw| raw.as_str().unwrap().to_owned()),
                )
            })
            .collect()
    }
}

async fn lines(db: &TempDb, sql: &str) -> Vec<String> {
    let mut rows: Vec<String> = db
        .clickhouse()
        .query(&sql.replace('?', "??"))
        .fetch_all()
        .await
        .unwrap();
    rows.sort();
    rows
}

/// A refusal before a number is taken: exit 2, and the reason with the way on.
#[track_caller]
pub(crate) fn refused(done: Result<(Report, String), Error>) -> String {
    let e = done.expect_err("a refusal");
    assert_eq!(e.exit_code(), 2, "{e}");
    let problem = serde_json::to_value(e.problem(Name::Import)).unwrap();
    assert_eq!(problem["type"], "/docs/problems#import-refused");
    assert_eq!(problem["status"], 400);
    format!("{e}\n{}", e.fix().unwrap_or_default())
}

/// The record of the fixture under the names that a registry can hold: its placeholder relay is `import:corpus`.
async fn origin() -> (TempDb, Dir) {
    let db = fixture::record().await;
    name_placeholder(&db).await;
    let dir = Dir::new(&db);
    (db, dir)
}

async fn name_placeholder(db: &TempDb) {
    exec(
        db,
        "INSERT INTO relays SELECT id, 'import:corpus', network, host, norm_version, secret_path, \
         discovered_at + 1, discovered_source FROM relays WHERE id = 4",
    )
    .await;
}

/// The export of `db` in `dir`.
async fn exported(db: &TempDb, dir: &Dir) -> PathBuf {
    let out = dir.join("export");
    export(db, command(&out)).await.unwrap();
    out
}

fn n(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

/// Every column of `events` that the source decides, one line a row.
const EVENTS: &str = "SELECT toString((lower(hex(id)), lower(hex(pubkey)), created_at, kind, tags, content, \
     lower(hex(sig)), content_len, level)) FROM events FINAL";
/// The sightings by the URL of their relay.
const SIGHTINGS: &str = "SELECT toString((lower(hex(s.id)), s.created_at, s.kind, r.url, s.method, \
     toUnixTimestamp64Milli(s.first_seen))) FROM sightings AS s FINAL INNER JOIN \
     (SELECT id, argMax(url, discovered_at) AS url FROM relays GROUP BY id) AS r ON r.id = s.relay";

/// The event as the JSON line of a dump.
pub(crate) fn line(e: &Stored) -> String {
    String::from_utf8(e.event.to_json()).unwrap()
}

/// `line` with the value `to` in place of `key`.
fn with(e: &Stored, key: &str, to: Value) -> String {
    let mut event: Value = serde_json::from_str(&line(e)).unwrap();
    event[key] = to;
    event.to_string()
}

pub(crate) fn write_dump(path: &Path, lines: &[String]) {
    let mut text = lines.join("\n");
    if !lines.is_empty() {
        text.push('\n');
    }
    std::fs::write(path, text).unwrap();
}

fn pack(path: &Path) -> PathBuf {
    let packed = path.with_extension("jsonl.zst");
    let text = std::fs::read(path).unwrap();
    let mut out = zstd::Encoder::new(std::fs::File::create(&packed).unwrap(), 3).unwrap();
    out.write_all(&text).unwrap();
    out.finish().unwrap();
    packed
}

// Property: what `export` writes, `import` brings back: the rows of `events` are equal in each column that the source
// decides, at the levels of the folder, and each sighting is there with its relay URL, its method with the access, its
// first time and `src` = N; the insert day is the one here. Each body has its row in each locator. Nothing else is
// written: the other tables of the folder stay in it. Source of truth: the tables of both databases up to the cut, read
// here with one SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn round_trip() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let here = Here::new().await;
    let (report, _) = here.import(&folder, None).await.unwrap();

    let up_to = |sql: &str| format!("{sql} WHERE ins <= {CUT}");
    let events = lines(&there, &up_to(EVENTS)).await;
    let sightings = lines(&there, &up_to(SIGHTINGS)).await;
    assert_eq!(here.ch(EVENTS).await, events);
    assert_eq!(here.ch(SIGHTINGS).await, sightings);
    assert_eq!(
        here.ch("SELECT DISTINCT toString(src) FROM sightings")
            .await,
        ["1"]
    );
    let today = "SELECT DISTINCT toString(ins = toUInt16(toDate(now('UTC')))) FROM";
    for table in ["events", "sightings"] {
        assert_eq!(here.ch(&format!("{today} {table}")).await, ["1"]);
    }
    for table in ["by_arrival", "id_index", "by_time", "by_author"] {
        assert_eq!(
            here.ch(&format!("SELECT toString(uniqExact(id8)) FROM {table}"))
                .await,
            [events.len().to_string()],
            "{table}"
        );
    }
    for table in [
        "sessions",
        "samples",
        "checks",
        "collect_span",
        "session_span",
        "check_day",
        "relay_state_log",
        "config_log",
    ] {
        assert_eq!(
            here.ch(&format!("SELECT toString(count()) FROM {table}"))
                .await,
            ["0"],
            "{table}"
        );
    }
    let stated = fixture::events()
        .iter()
        .filter(|e| e.ins <= CUT && e.level != "full")
        .count();
    assert_eq!(
        (
            report.events.read,
            report.events.new,
            report.events.not_verifiable
        ),
        (n(events.len()), n(events.len()), n(stated))
    );
    assert_eq!(report.sightings.written, n(sightings.len()));
    assert_eq!(
        (report.sightings.left_out, report.sightings.placeholder),
        (0, 0)
    );
    assert_eq!(
        here.ch(
            "SELECT toString((id, source, format, relay, alias_map, events, sightings, not_verifiable, rejected, \
             ended >= started ? 'ended' : '')) FROM imports FINAL"
        )
        .await,
        [format!(
            "(1,'export:observatory','export',0,'export:observatory:canon-1',{},{},{stated},0,'ended')",
            events.len(),
            sightings.len()
        )]
    );
    here.db.known_by_the_rule().await;
}

// Property: with `bulk = pause` and collect running no block starts, and the import says that it waits; with the
// go-ahead, and with collect stopped and no `governor` row, it runs. After it the counts equal the manifest, in the
// report and in the tables; the same command says "nothing to do", with the numbers of the run and no new one, and
// `--again` reads everything and adds no row. Source of truth: the manifest, `batch`, and the rows before and after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_and_syncs() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap();
    let rows = |table: &str| manifest["tables"][table]["rows"].as_u64().unwrap();

    let here = Here::new().await;
    let collect = collect(&here.db).await;
    let policy = KindPolicy::all(Level::Full);
    let ran = Cell::new(false);
    // The lock on the table shows each read of the go-ahead before the first block: the second proves that the first got
    // `pause` and started nothing.
    let hold = async {
        waits_for_go_ahead(&collect, Bulk::Pause, 1).await;
        hold(&collect, "governor").await;
        waiting(&collect, "governor").await;
        collect.batch_execute("COMMIT").await.unwrap();
        hold(&collect, "governor").await;
        waiting(&collect, "governor").await;
        let blocks = "SELECT (SELECT count(*) FROM batch) + (SELECT count(*) FROM open_epoch)";
        let blocks: i64 = collect.query_one(blocks, &[]).await.unwrap().get(0);
        assert_eq!(blocks, 0);
        governor(&collect, Bulk::MayStart).await;
        ran.set(true);
        collect.batch_execute("COMMIT").await.unwrap();
        loop {
            governor(&collect, Bulk::MayStart).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let mut nothing = |_: &Said<'_>| {};
    let work = here.run_as(here.cmd(&folder, None), &policy, &mut nothing);
    let (report, text) = tokio::select! {
        done = work => done.unwrap(),
        () = hold => unreachable!("the renewal has no end"),
    };
    assert!(ran.get(), "a block ran with `pause`");
    assert!(
        text.starts_with("waits     collect needs the machine: import starts when it can\n"),
        "{text}"
    );
    // each phase says that it runs, the two after the rows too
    let last = format!(
        "\nsightings {} rows\nno relay  {} events looked at\ncounts    the sightings of this import\n",
        rows("sightings"),
        rows("events")
    );
    assert!(text.contains(&last), "{last:?} in {text}");
    drop(collect);

    assert_eq!(report.exit_code(), 0);
    let counted = json!({"events": rows("events"), "sightings": rows("sightings")});
    assert_eq!(serde_json::to_value(&report).unwrap()["manifest"], counted);
    assert_eq!(report.events.read, rows("events"));
    assert_eq!(report.sightings.written, rows("sightings"));
    let held = async || {
        [
            here.ch("SELECT toString(uniqExact(id)) FROM events").await,
            here.ch("SELECT toString(count()) FROM sightings FINAL")
                .await,
        ]
    };
    let in_record = held().await;
    assert_eq!(
        in_record,
        [
            [rows("events").to_string()],
            [rows("sightings").to_string()]
        ]
    );
    assert_eq!(
        here.pg("SELECT state FROM job WHERE name = 'import:1'")
            .await,
        ["done"]
    );
    assert_eq!(here.pg("SELECT writer FROM open_epoch").await, [""; 0]);
    let written: Value =
        serde_json::from_slice(&std::fs::read(here.file("imports/1.json")).unwrap()).unwrap();
    assert_eq!(written, serde_json::to_value(&report).unwrap());

    let batches = async || here.pg("SELECT epoch::text FROM batch").await;
    let before = batches().await;
    let (same, text) = here.import(&folder, None).await.unwrap();
    assert_eq!(same, report);
    for says in [
        "✓ nothing to do: this folder (manifest sha256 ",
        ") is import 1,\n",
        &format!("  events {} = manifest ✓\n", rows("events")),
        &format!("  sightings {} = manifest ✓\n", rows("sightings")),
        "  to undo it: bigbrotr prune --import 1\n",
    ] {
        assert!(text.contains(says), "{says:?} in {text}");
    }
    assert_eq!((batches().await, here.numbers().await), (before.clone(), 1));

    let again = ImportCmd {
        again: true,
        ..here.cmd(&folder, None)
    };
    let (again, _) = here.run_as(again, &policy, &mut |_| {}).await.unwrap();
    assert_eq!(
        (again.import_id, again.events.new, again.events.known),
        (1, 0, rows("events"))
    );
    assert_eq!(held().await, in_record);
    assert!(batches().await.len() > before.len());
}

pub(crate) async fn session(db: &TempDb) -> Client {
    let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    pg
}

/// The session of collect: while it holds the collect lock, the go-ahead is the `governor` row.
pub(crate) async fn collect(db: &TempDb) -> Client {
    let pg = session(db).await;
    pg.batch_execute("SELECT pg_advisory_lock(x'6262636f6c6c6563'::bigint)")
        .await
        .unwrap();
    pg
}

/// Holds each statement on `table`.
async fn hold(pg: &Client, table: &str) {
    pg.batch_execute(&format!(
        "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
    ))
    .await
    .unwrap();
}

/// Returns once a session waits for `table`, which `pg` holds.
async fn waiting(pg: &Client, table: &str) {
    let sql = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = $1::text::regclass AND NOT granted \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    while !pg
        .query_one(sql, &[&table])
        .await
        .unwrap()
        .get::<_, bool>(0)
    {}
}

/// Writes the ticks of collect, whose lock `collect` holds, with the go-ahead `bulk`, until the import `run` waits for
/// that go-ahead: each second of its wait reads its job row on the session of the lock, so that is the last statement
/// there.
pub(crate) async fn waits_for_go_ahead(collect: &Client, bulk: Bulk, run: u16) {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM pg_locks JOIN pg_stat_activity USING (pid) \
           WHERE locktype = 'advisory' AND granted AND datname = current_database() \
             AND ((classid::bigint << 32) | objid::bigint) = hashtext('import:{run}')::bigint \
             AND query LIKE '%FROM job WHERE id = $1 AND state = ''running''%')"
    );
    let seen = async {
        loop {
            governor(collect, bulk).await;
            if collect.query_one(&sql, &[]).await.unwrap().get(0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), seen)
        .await
        .expect("the import waits for the go-ahead");
}

/// The two forms of the command, which each refusal of another one names.
const FORMS: &str = "bigbrotr import <folder>: a folder of bigbrotr export, with its MANIFEST.json\n\
     bigbrotr import <file> --source <name>: one NIP-01 event per line, plain or .zst";

// Property: the path says the form: a folder with a manifest is an export folder, a `.jsonl.zst` file with `--source` a
// dump. A path with nothing at it, a folder with no manifest, a folder with `--source`, a file with no `--source`, a
// file whose first line is no JSON object and `import export <dir>` are refused with the text that names both forms, and
// take no number, write no row and make no file. An empty file, packed or not, is a dump of 0 events, exit 0. Source of
// truth: the table of docs/spec/cli.md#import.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn form_from_path() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let here = Here::new().await;
    let bare = here.file("bare");
    std::fs::create_dir(&bare).unwrap();
    let event = stored(1, NOV, 1, &[], "one", CUT);
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &[line(&event)]);
    let other = |name: &str, text: &[u8]| {
        let path = here.file(name);
        std::fs::write(&path, text).unwrap();
        path
    };
    let list = other("list.json", format!("[{}]\n", line(&event)).as_bytes());
    let pretty = other("pretty.json", b"{\n  \"id\": 1\n}\n");
    let blank = other("blank", b"\n");
    let binary = other("binary", &[0, 159, 146, 150]);
    let broken = other("broken.zst", &[0x28, 0xb5, 0x2f, 0xfd, 1, 2, 3, 4, 5, 6]);

    let mut words = here.cmd(Path::new("export"), None);
    words.more = vec![folder.clone()];
    let mut cases = vec![(words, "one path")];
    for (path, source, says) in [
        (&here.file("none"), None, "none: not found"),
        (&bare, None, "bare is a folder with no MANIFEST.json"),
        (
            &folder,
            Some("x"),
            "is a folder: its MANIFEST.json names its source",
        ),
        (&dump, None, "is a file, and has no --source"),
        (&list, Some("x"), "the first line of"),
        (&pretty, Some("x"), "is no JSON object"),
        (&blank, Some("x"), "is no JSON object"),
        (&binary, Some("x"), "is no JSON object"),
        (&broken, Some("x"), "is no JSON object"),
    ] {
        cases.push((here.cmd(path, source), says));
    }
    let policy = KindPolicy::all(Level::Full);
    for (cmd, says) in cases {
        let text = refused(here.run_as(cmd, &policy, &mut |_| {}).await);
        assert!(
            text.contains(says) && text.ends_with(FORMS),
            "{says}: {text}"
        );
    }
    let text = refused(here.import(&dump, Some("a/../b")).await);
    assert!(text.contains("--source \"a/../b\" is no name"), "{text}");
    assert_eq!(here.numbers().await, 0);
    assert_eq!(here.pg("SELECT name FROM job").await, [""; 0]);
    assert_eq!(here.pg("SELECT url FROM relay").await, [""; 0]);
    for name in ["rejects", "imports"] {
        assert!(!here.file(name).exists(), "{name}");
    }

    let empty = other("empty.jsonl", b"");
    for (path, name) in [(empty.clone(), "nothing"), (pack(&empty), "packed")] {
        let (report, _) = here.import(&path, Some(name)).await.unwrap();
        assert_eq!((report.exit_code(), report.events), (0, Events::default()));
    }
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(
        (report.import_id, report.name.as_str()),
        (3, "export:observatory")
    );
    let (report, _) = here.import(&pack(&dump), Some("x")).await.unwrap();
    assert_eq!((report.import_id, report.name.as_str()), (4, "jsonl:x"));
    assert_eq!(report.events.read, 1);
    assert!(!here.file("rejects").exists());
}

/// A policy with a skip kind and a poorer one.
fn levels() -> KindPolicy {
    let kind = |k| Selector::Kind(Kind(k));
    KindPolicy::new(
        &[
            (kind(9), Level::Skip),
            (kind(7), Level::Lean),
            (kind(6), Level::Meta),
        ],
        Level::Full,
    )
    .unwrap()
}

// Property: with `content_max` an import gives each event the level that collect gives it: `full` up to the limit,
// `lean` above it, and `full` at any size for a kind that people read. Source of truth: `verify::admit`, the admission
// of collect, on the same lines, and the lengths written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_content_as_collect_stores_it() {
    let here = Here::new().await;
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    let policy = policy.with_content_max(Some(1_024));
    let of = |at, kind, len: usize| stored(1, NOV + at, kind, &[], &"a".repeat(len), CUT);
    let events = [
        of(0, 1, 1_025),
        of(1, 30_078, 1_023),
        of(2, 30_078, 1_024),
        of(3, 30_078, 1_025),
    ];
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &events.each_ref().map(line));
    here.run_as(here.cmd(&dump, Some("archive")), &policy, &mut |_| {})
        .await
        .unwrap();
    let sql = "SELECT concat(toString(kind), ' ', level, ' ', toString(content_len), ' ', toString(length(content))) \
               FROM events";
    let want = [
        "1 full 1025 1025",
        "30078 full 1023 1023",
        "30078 full 1024 1024",
        "30078 lean 1025 0",
    ];
    assert_eq!(lines(&here.db, sql).await, want);
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    for (e, want) in events.iter().zip(want) {
        let received = Received {
            relay: RelayId(1),
            session: SessionId(1),
            method: Method::Live,
            access: bigbrotr_core::Access::Anon,
            raw: line(e).into_bytes().into(),
            recv_ms: 0,
            permit: pool.try_take(PoolKind::Live, 1).unwrap(),
        };
        let level = admit(&received, &policy, 1 << 19, |_| None)
            .unwrap()
            .level();
        let level = format!(" {level:?} ").to_lowercase();
        assert!(want.contains(&level), "{want}");
    }
}

// Property: an import does not bring back what a prune by author or by id removed (docs/spec/data.md#stays-removed), from
// a dump and from a folder: the event counts as skipped and has no body and no sighting; what the author dated after the
// removal comes in. Source of truth: the lines written here and SQL on the tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_person_removed_stays_away() {
    let here = Here::new().await;
    let of = |key, at, text: &str| stored(key, at, 1, &[], text, CUT);
    let (gone, named, later, other) = (
        of(1, NOV, "of a pruned author"),
        of(2, NOV + 1, "pruned by id"),
        of(1, NOV + 100, "after the prune of its author"),
        of(2, NOV + 2, "of nobody that was pruned"),
    );
    let author = hex::encode(gone.event.pubkey.0);
    for (id, what, arg) in [
        (1, "author", format!("\"{author}\"")),
        (2, "id", format!("[\"{}\"]", hex::encode(named.event.id.0))),
    ] {
        exec(
            &here.db,
            &format!(
                "INSERT INTO prune_log (id, at, what, arg, state, updated) VALUES \
                 ({id}, toDateTime64({NOV} + 50, 3, 'UTC'), '{what}', '{arg}', 'done', now64(3))"
            ),
        )
        .await;
    }
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &[&gone, &named, &later, &other].map(line));
    let (report, _) = here.import(&dump, Some("archive")).await.unwrap();
    assert_eq!((report.events.new, report.events.skipped), (2, 2));
    let mut want = [&later, &other].map(|e| hex::encode(e.event.id.0));
    want.sort();
    for table in ["events", "sightings"] {
        let sql = format!("SELECT lower(hex(id)) FROM {table}");
        assert_eq!(here.ch(&sql).await, want, "{table}");
    }
}

// Property: each line of a dump ends in one counter: new at the level of its kind here, known (in the record before, or
// earlier in the file), of a skip kind, or rejected with its reason; exit 3. The rejected lines are in `rejects/<N>.jsonl`
// with their number and as they were, a line over the limit or that is no UTF-8 without its text; one at the limit is
// read. No message and no report holds a byte of an event. Each new or known event has one sighting, on the placeholder
// relay `import:<name>`, which no host has. The body of a known event stays, but for a poorer one, which becomes the
// full one with its insert day. A dump with invalid lines alone writes no event. Source of truth: the lines written
// here and SQL on the tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jsonl_counters() {
    let here = Here::new().await;
    let of = |at, kind, text: &str| stored(1, NOV + at, kind, &[&["t", "x"]], text, CUT);
    let (known, lean) = (of(0, 1, "held"), of(1, 1, "held without its content"));
    put_events(
        &here.db,
        &[
            known.clone(),
            Stored {
                level: "lean",
                ..lean.clone()
            },
        ],
    )
    .await;
    let (note, reaction, repost, skipped) = (
        of(2, 1, "a new note"),
        of(3, 7, "+"),
        of(4, 6, "{}"),
        of(5, 9, "skip"),
    );
    let secret = "the text of a rejected event";
    let bad = of(6, 1, secret);
    let at_limit = {
        let line = line(&of(7, 1, "padded"));
        format!("{line}{}", " ".repeat(MAX_LINE - line.len()))
    };
    let over = format!("{} ", at_limit.replace("padded", secret));
    // The canonical bytes of an event with no content are 253 of keys and hex, and the id preimage around it.
    let largest = |more: usize| {
        let empty = of(8, 1, "").event.canonical_size();
        of(
            8,
            1,
            &"a".repeat(usize::try_from(MAX_EVENT).unwrap() - empty + more),
        )
    };
    let lines = vec![
        line(&note),
        line(&known),
        line(&reaction),
        with(&bad, "content", json!("another text")),
        line(&lean),
        line(&skipped),
        with(&bad, "sig", json!("00".repeat(64))),
        line(&note),
        String::new(),
        format!("{{\"id\": \"{secret}\"}}"),
        at_limit,
        over,
        line(&largest(0)),
        line(&largest(1)),
        with(&bad, "created_at", json!(-1)),
        line(&repost),
        format!("{{\"id\":\"\",{}", &line(&bad)[1..]),
        "\u{1}no json".to_owned(),
    ];
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &lines);
    let policy = levels();
    let (report, text) = here
        .run_as(here.cmd(&dump, Some("archive-2024")), &policy, &mut |_| {})
        .await
        .unwrap();
    assert_eq!(report.exit_code(), 3);
    let by = |reasons: &[(&str, u64)]| -> BTreeMap<String, u64> {
        reasons.iter().map(|(r, n)| ((*r).to_owned(), *n)).collect()
    };
    let rejected = by(&[
        ("bad_field", 1),
        ("bad_id", 1),
        ("bad_json", 2),
        ("bad_sig", 1),
        ("duplicate_key", 1),
        ("missing_field", 1),
    ]);
    assert_eq!(
        report.events,
        Events {
            read: n(lines.len()),
            new: 5,
            new_lean: 1,
            new_meta: 1,
            known: 3,
            richer: 1,
            skipped: 1,
            too_large: 2,
            rejected: 7,
            rejected_by: rejected,
            not_verifiable: 0,
            // the reaction and the repost
            without_content: 2,
        }
    );
    assert_eq!(report.rejects.as_deref(), Some("rejects/1.jsonl"));
    let raw = |n: usize| Some(lines[n - 1].clone());
    let reject = |n: usize, why: &str, raw| (u64::try_from(n).unwrap(), why.to_owned(), raw);
    assert_eq!(
        here.rejects(1),
        [
            reject(4, "bad_id", raw(4)),
            reject(7, "bad_sig", raw(7)),
            reject(9, "bad_json", raw(9)),
            reject(10, "missing_field", raw(10)),
            reject(12, "too_large", None),
            reject(14, "too_large", raw(14)),
            reject(15, "bad_field", raw(15)),
            reject(17, "duplicate_key", raw(17)),
            reject(18, "bad_json", raw(18)),
        ]
    );
    let document = serde_json::to_string(&report).unwrap();
    for shown in [&text, &document] {
        assert!(
            !shown.contains(secret) && !shown.contains(&bad.id()),
            "{shown}"
        );
    }

    let held = [
        &note,
        &reaction,
        &repost,
        &of(7, 1, "padded"),
        &largest(0),
        &known,
        &lean,
    ];
    let sightings: BTreeSet<String> = held
        .iter()
        .map(|e| format!("('{}',{},'import',1,{NOON})", e.id(), e.event.kind.0))
        .collect();
    let read = here
        .ch(
            "SELECT toString((lower(hex(id)), kind, method, src, toUnixTimestamp64Milli(first_seen))) \
             FROM sightings FINAL",
        )
        .await;
    assert_eq!(read, sightings.into_iter().collect::<Vec<_>>());
    assert_eq!(
        here.pg(
            "SELECT concat_ws('|', url, network, state, host IS NULL, discovered_source) FROM relay"
        )
        .await,
        ["import:archive-2024|import|dormant|t|import:1"]
    );
    assert_eq!(
        here.ch("SELECT DISTINCT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) = relay ? r.url : '' \
                 FROM sightings AS s INNER JOIN relays AS r ON r.id = s.relay")
            .await,
        ["import:archive-2024"]
    );
    let mut bodies: Vec<String> = held
        .iter()
        .map(|e| {
            let (level, content, sig) = match e.event.kind.0 {
                7 => ("lean", "", hex::encode(e.event.sig)),
                6 => ("meta", "", "00".repeat(64)),
                _ => ("full", e.event.content.as_str(), hex::encode(e.event.sig)),
            };
            format!(
                "{}|{level}|{content}|{sig}|{}",
                e.id(),
                e.event.content.len()
            )
        })
        .collect();
    bodies.sort();
    assert_eq!(
        here.ch("SELECT concat_ws('|', lower(hex(id)), toString(level), content, lower(hex(sig)), toString(content_len)) \
                 FROM events FINAL")
            .await,
        bodies
    );
    let day = "SELECT concat_ws('|', lower(hex(id)), toString(ins)) FROM events FINAL WHERE ins = ";
    let mut old: Vec<String> = [&known, &lean]
        .map(|e| format!("{}|{CUT}", e.id()))
        .to_vec();
    old.sort();
    assert_eq!(here.ch(&format!("{day}{CUT}")).await, old);

    let invalid = here.file("invalid.jsonl");
    std::fs::write(&invalid, b"{}\n{\"id\":1}\n{\"id\":\"\xff\"}").unwrap();
    let (report, _) = here.import(&invalid, Some("archive-2024")).await.unwrap();
    assert_eq!(
        (report.import_id, report.exit_code(), report.events),
        (
            2,
            3,
            Events {
                read: 3,
                rejected: 3,
                rejected_by: by(&[("bad_json", 1), ("missing_field", 2)]),
                ..Events::default()
            }
        )
    );
    let missing = |n, raw: &str| (n, "missing_field".to_owned(), Some(raw.to_owned()));
    assert_eq!(
        here.rejects(2),
        [
            missing(1, "{}"),
            missing(2, "{\"id\":1}"),
            (3, "bad_json".to_owned(), None)
        ]
    );
    assert_eq!(here.rejects(1).len(), 9);
}

/// An address that the installation knows before the import, with its state; its registry id.
async fn knows(here: &Here, url: &str, state: RelayState) -> u32 {
    let url = bigbrotr_core::url::canonical(url).unwrap();
    let pg = session(&here.db).await;
    let host = rows::host(&pg, &url).await.unwrap();
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
    let discovery = Discovery {
        at,
        source: "seed".to_owned(),
        from: None,
        last_mentioned_at: None,
    };
    let id = rows::insert_relay(&pg, &url, host, state, at, &discovery)
        .await
        .unwrap()
        .unwrap();
    u32::try_from(id).unwrap()
}

// Property: an import gives no local evidence. The rows of `sightings` that collect wrote keep each value, also when
// the folder saw the event on the same address earlier or later; each row that the import wrote has `src` = N; and the
// statistics of the days up to the one of the import give each relay the local times that it had, and none to a relay
// that only the import saw. Source of truth: the local rows of this test, read by its own SQL before and after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn never_local() {
    const LOCAL: &str = "SELECT toString((lower(hex(id)), created_at, relay, method, src, first_seen, ins)) \
         FROM sightings FINAL WHERE src = 0";
    // The times of a relay by the rows of the record: the first local sighting of each event on it.
    const SPAN: &str = "SELECT toString((relay, min(at), max(at))) FROM (SELECT relay, id, min(first_seen) AS at \
         FROM sightings WHERE src = 0 GROUP BY relay, id) GROUP BY relay";
    const TIMES: &str = "SELECT toString((relay, assumeNotNull(min(first_seen)) AS a, assumeNotNull(max(last_seen)) AS b)) \
         FROM relay_span GROUP BY relay HAVING isNotNull(min(first_seen)) OR isNotNull(max(last_seen))";

    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let here = Here::new().await;
    let a = knows(&here, "wss://a.example", RelayState::Active).await;
    let now = SystemTime::now();
    let today = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400;
    let ins = u16::try_from(today - 1).unwrap();
    let events: Vec<Stored> = fixture::events()
        .into_iter()
        .filter(|e| e.ins <= CUT && e.event.created_at < u64::MAX)
        .collect();
    let mut local = Vec::new();
    for (n, e) in events.iter().take(6).enumerate() {
        let theirs = fixture::sightings(n, e)[0].at;
        let shift = if n % 2 == 0 { -3_600_000 } else { 3_600_000 };
        local.push((
            e,
            fixture::Seen {
                relay: a,
                method: "live",
                src: 0,
                at: theirs + shift,
                ins,
            },
        ));
    }
    let held: Vec<Stored> = local
        .iter()
        .map(|(e, _)| Stored {
            ins,
            ..(*e).clone()
        })
        .collect();
    put_events(&here.db, &held).await;
    put_sightings(&here.db, &local).await;
    here.db
        .postgres()
        .batch_execute(&format!(
            "UPDATE collect_stop SET clean = true; \
             INSERT INTO derived (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             VALUES ('relay_span', {}, 1, 0, '{{}}', 'ok', now())",
            ins - 1
        ))
        .await
        .unwrap();
    let url = here.db.postgres_url();
    let job = Job {
        store: here.db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let closed = async |now: SystemTime| {
        let report = day::run(job, now, 1_000_000).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    };
    closed(now).await;
    let (rows, times) = (here.ch(LOCAL).await, here.ch(SPAN).await);
    assert_eq!((rows.len(), times.len()), (6, 1));
    assert_eq!(here.ch(TIMES).await, times);

    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!((report.events.known, report.relays.known), (6, 1));
    // The folder brought an alias, so the import loaded another relay map, and the table counts by it before its next day.
    let moved = rebuild::run(job, &["relay_span"], Removed::Keep, now, ONE);
    let moved = Box::pin(moved).await.unwrap().unwrap();
    assert!(moved.failed.is_empty(), "{:?}", moved.failed);
    let later = now + Duration::from_secs(2 * 86_400);
    closed(later).await;
    assert_eq!(here.ch(LOCAL).await, rows);
    assert_eq!(
        here.ch("SELECT toString((src, count())) FROM sightings FINAL WHERE src != 0 GROUP BY src")
            .await,
        [format!("(1,{})", report.sightings.written)]
    );
    assert_eq!(here.ch(TIMES).await, times);
    // The import is evidence of what a relay held, so its relays are there with no time.
    let relays = here
        .ch("SELECT toString(relay) FROM relay_span GROUP BY relay")
        .await;
    assert!(relays.len() > times.len(), "{relays:?}");
}

const REGISTRY: &str = "SELECT concat_ws('|', r.url, r.state, c.url, r.alias_method, r.discovered_source, \
     (r.alias_at IS NOT NULL)::text) FROM relay AS r LEFT JOIN relay AS c ON c.id = r.alias_of";

// Property: an address that is new here enters `active` when the folder has a successful `open` of it in its last 30
// days, else `dormant`, or as the alias that the folder says, with `alias_method = import`, and with one row of its
// state; the reads then count an alias as its relay. An address that is known here keeps its whole row, and the report
// lists it when the folder has another state for it. Source of truth: the relays and the checks of the fixture, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn addresses_and_aliases() {
    let (there, dir) = origin().await;
    // The last `open` of relay 6 that worked is 30 days before the end of the cut, that of relay 7 one second older.
    let day = i64::from(CUT) * 86_400_000;
    let old = day - 29 * 86_400_000;
    for sql in [
        format!(
            "INSERT INTO relays VALUES (6, 'wss://edge.example', 'clearnet', 6, 1, 0, fromUnixTimestamp64Milli({old}), 'seed'), \
             (7, 'wss://old.example', 'clearnet', 7, 1, 0, fromUnixTimestamp64Milli({old}), 'seed')"
        ),
        "INSERT INTO hosts VALUES (6, 'edge.example', 'clearnet'), (7, 'old.example', 'clearnet')"
            .to_owned(),
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, ms, family, ip, tcp_v4) VALUES \
             ('open', 6, 6, fromUnixTimestamp64Milli({old}), 1, 1, 1, 'ok', '', 40, 'v4', toIPv6('::ffff:192.0.2.6'), 'ok'), \
             ('open', 7, 7, fromUnixTimestamp64Milli({}), 1, 1, 1, 'ok', '', 40, 'v4', toIPv6('::ffff:192.0.2.7'), 'ok')",
            old - 1000
        ),
    ] {
        exec(&there, &sql).await;
    }
    let folder = exported(&there, &dir).await;

    let here = Here::new().await;
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(
        (
            report.relays.new,
            report.relays.known,
            report.relays.refused
        ),
        (5, 0, 0)
    );
    assert_eq!(report.conflicts, []);
    let secret = format!("{SECRET}|dormant|import:1|false");
    assert_eq!(
        here.pg(REGISTRY).await,
        [
            "import:corpus|dormant|import:1|false",
            "ws://a.example|alias|wss://a.example|import|import:1|true",
            "wss://a.example|active|import:1|false",
            secret.as_str(),
            "wss://edge.example|active|import:1|false",
            "wss://old.example|dormant|import:1|false",
        ]
    );
    assert_eq!(
        here.pg(
            "SELECT concat_ws('|', r.url, l.from_state, l.to_state, l.health, c.url, l.reason) \
             FROM relay_state_log AS l JOIN relay AS r ON r.id = l.relay LEFT JOIN relay AS c ON c.id = l.alias_of"
        )
        .await,
        [
            "ws://a.example|alias|unknown|wss://a.example|import:1".to_owned(),
            "wss://a.example|active|unknown|import:1".to_owned(),
            format!("{SECRET}|dormant|unknown|import:1"),
            "wss://edge.example|active|unknown|import:1".to_owned(),
            "wss://old.example|dormant|unknown|import:1".to_owned(),
        ]
    );
    const CANON: &str = "SELECT concat(r.url, ' = ', c.url) FROM (SELECT id, any(url) AS url FROM relays GROUP BY id) AS r \
         INNER JOIN (SELECT id, any(url) AS url FROM relays GROUP BY id) AS c \
           ON c.id = dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id) WHERE c.id != r.id";
    assert_eq!(here.ch(CANON).await, ["ws://a.example = wss://a.example"]);

    // The relay of the alias is known here, and the alias is known as a relay of its own.
    let here = Here::new().await;
    knows(&here, "wss://a.example", RelayState::Dormant).await;
    knows(&here, "ws://a.example", RelayState::Active).await;
    knows(&here, "wss://edge.example", RelayState::Active).await;
    let known = format!("{REGISTRY} WHERE r.discovered_source = 'seed'");
    let whole = "SELECT to_jsonb(r)::text FROM relay AS r WHERE discovered_source = 'seed'";
    let (before, rows) = (here.pg(&known).await, here.pg(whole).await);
    assert_eq!(before.len(), 3);
    let (report, text) = here.import(&folder, None).await.unwrap();
    assert_eq!(here.pg(whole).await, rows);
    assert_eq!(
        (
            report.relays.new,
            report.relays.known,
            report.relays.refused
        ),
        (2, 3, 0)
    );
    let conflict = |url: &str, here: &str, folder: &str| Conflict {
        url: url.to_owned(),
        state_here: here.to_owned(),
        state_folder: folder.to_owned(),
    };
    assert_eq!(
        report.conflicts,
        [
            conflict("ws://a.example", "active", "alias"),
            conflict("wss://a.example", "dormant", "active"),
        ]
    );
    assert!(
        text.contains(
            "relays    5 URLs through the URL rules:\n          2 new here, 3 known here\n          \
             2 conflicts: the registry here wins, the report lists them\n"
        ),
        "{text}"
    );
    assert_eq!(here.ch(CANON).await, [""; 0]);
    assert_eq!(here.ch("SELECT alias_map FROM imports FINAL").await, [""]);
}

// Property: the rows of a folder pass the admission of collect: a `full` row whose id or signature is wrong is in
// `rejects/`, with its file and its number, and never in the record; a kind at the level `skip` here is counted; a
// `lean` row stays lean and a `meta` row meta, and none becomes richer. A sighting goes with its event, on the
// address of the folder after the URL rules; one of an event that is not stored, or of an address that the rules
// refuse, is left out and counted, and an event that no other sighting names gets one on `import:observatory`. Source of
// truth: the rows written here, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_of_a_folder() {
    let there = fixture::empty().await;
    name_placeholder(&there).await;
    let dir = Dir::new(&there);
    let of = |at, kind, text: &str| stored(1, NOV + at, kind, &[&["t", "x"]], text, CUT);
    let changed = |mut e: Stored, what: fn(&mut Stored)| {
        what(&mut e);
        e
    };
    let good = of(1, 1, "good");
    let bad_id = changed(of(2, 1, "a text"), |e| e.event.content = "another".into());
    let bad_sig = changed(of(3, 1, "signed"), |e| e.event.sig[0] ^= 1);
    let skipped = of(4, 9, "skip");
    let lean = Stored {
        level: "lean",
        ..of(5, 1, "its content is not in the folder")
    };
    let to_lean = of(6, 7, "+");
    let meta = of(7, 1, "nor is this").at_meta(&[]);
    let unseen = of(8, 1, "no sighting there");
    let refused_url = of(9, 1, "seen where no rule goes");
    let other_form = of(10, 1, "seen under another form of the URL");
    let all = [
        &good,
        &bad_id,
        &bad_sig,
        &skipped,
        &lean,
        &to_lean,
        &meta,
        &unseen,
        &refused_url,
        &other_form,
    ];
    exec(
        &there,
        "INSERT INTO relays VALUES (8, 'wss://user@h.example/', 'clearnet', 1, 1, 0, 0, 'seed'), \
         (9, 'WSS://H.example:443/', 'clearnet', 1, 1, 0, 0, 'seed')",
    )
    .await;
    let copies: Vec<Stored> = all.into_iter().cloned().collect();
    put_events(&there, &copies).await;
    let at = i64::from(CUT) * 86_400_000;
    let seen = |relay| fixture::Seen {
        relay,
        method: "req",
        src: 0,
        at,
        ins: CUT,
    };
    let mut seen_there: Vec<(&Stored, fixture::Seen)> = all
        .into_iter()
        .filter(|e| ![unseen.id(), refused_url.id(), other_form.id()].contains(&e.id()))
        .map(|e| (e, seen(1)))
        .collect();
    seen_there.extend([
        (&good, seen(8)),
        (&refused_url, seen(8)),
        (&other_form, seen(9)),
    ]);
    put_sightings(&there, &seen_there).await;
    close_day(&there, CUT).await;
    let folder = exported(&there, &dir).await;

    let here = Here::new().await;
    let policy = levels();
    let (report, _) = here
        .run_as(here.cmd(&folder, None), &policy, &mut |_| {})
        .await
        .unwrap();
    assert_eq!(report.exit_code(), 3);
    assert_eq!(
        report.events,
        Events {
            read: 10,
            new: 7,
            new_lean: 2,
            new_meta: 1,
            known: 0,
            richer: 0,
            skipped: 1,
            too_large: 0,
            rejected: 2,
            rejected_by: BTreeMap::from([("bad_id".to_owned(), 1), ("bad_sig".to_owned(), 1)]),
            not_verifiable: 2,
            // `to_lean`: the folder has no content of the others
            without_content: 1,
        }
    );
    let file = "events/month=2026-11/part-0000.parquet";
    let rejects: Vec<Value> = std::fs::read_to_string(here.file("rejects/1.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let raw_ids: BTreeSet<String> = rejects
        .iter()
        .map(|r| {
            assert_eq!(r["file"], file);
            let raw: Value = serde_json::from_str(r["raw"].as_str().unwrap()).unwrap();
            format!(
                "{} {}",
                r["reason"].as_str().unwrap(),
                raw["id"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        raw_ids,
        BTreeSet::from([
            format!("bad_id {}", bad_id.id()),
            format!("bad_sig {}", bad_sig.id())
        ])
    );

    let level = |e: &Stored, level: &str| format!("{} {level}", e.id());
    let mut levels = vec![
        level(&good, "full"),
        level(&lean, "lean"),
        level(&to_lean, "lean"),
        level(&meta, "meta"),
        level(&unseen, "full"),
        level(&refused_url, "full"),
        level(&other_form, "full"),
    ];
    levels.sort();
    assert_eq!(
        here.ch("SELECT concat(lower(hex(id)), ' ', toString(level)) FROM events FINAL")
            .await,
        levels
    );
    let on =
        |e: &Stored, url: &str, method: &str, at: i64| format!("{} {url} {method} {at}", e.id());
    let mut sightings: Vec<String> = [&good, &lean, &to_lean, &meta]
        .map(|e| on(e, "wss://a.example", "req", at))
        .to_vec();
    sightings.push(on(&other_form, "wss://h.example", "req", at));
    sightings.push(on(&unseen, "import:observatory", "import", NOON));
    sightings.push(on(&refused_url, "import:observatory", "import", NOON));
    sightings.sort();
    assert_eq!(
        here.ch(
            "SELECT concat_ws(' ', lower(hex(s.id)), r.url, toString(s.method), \
             toString(toUnixTimestamp64Milli(s.first_seen))) FROM sightings AS s FINAL \
             INNER JOIN relays AS r ON r.id = s.relay"
        )
        .await,
        sightings
    );
    // left out: the three of rejected and skipped events, and the two on the refused URL
    let reasons = [("no_event", 3), ("refused_url", 2)];
    let reasons = reasons.map(|(reason, n)| (reason.to_owned(), n)).into();
    assert_eq!(report.sightings.left_out_by, reasons);
    assert_eq!(
        (
            report.sightings.written,
            report.sightings.left_out,
            report.sightings.placeholder,
            report.relays.refused
        ),
        (5, 5, 2, 1)
    );

    // `--again` counts the sightings on the placeholder relay as the first run did, in the `imports` row too.
    const ROW: &str = "SELECT toString((relay > 0, sightings, (SELECT count() FROM sightings FINAL WHERE src = 1))) \
         FROM imports FINAL";
    assert_eq!(here.ch(ROW).await, ["(1,7,7)"]);
    let again = ImportCmd {
        again: true,
        ..here.cmd(&folder, None)
    };
    let (again, _) = here.run_as(again, &policy, &mut |_| {}).await.unwrap();
    assert_eq!(again.sightings, report.sightings);
    assert_eq!(here.ch(ROW).await, ["(1,7,7)"]);
}

/// The export of `db` in `dir` as JSON lines.
async fn exported_lines(db: &TempDb, dir: &Dir) -> PathBuf {
    let out = dir.join("lines");
    let cmd = ExportCmd {
        format: Form::Jsonl,
        ..command(&out)
    };
    export(db, cmd).await.unwrap();
    out
}

fn manifest_of(folder: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap()
}

/// The event of each line of `EVENTS` or `SIGHTINGS`.
fn id_of(line: &str) -> &str {
    line.split('\'').nth(1).unwrap()
}

// Property: the import of a folder of JSON lines writes each sighting of its events as the import of the Parquet folder
// of the same cut does: on its URL, an alias among them, with its method, its access, its first time and the second and
// the kind of its event, those at both ends of `created_at` too. The events are the full ones, with no reject. With no
// table of sightings each event gets that of the pseudo relay. A link in the folder is refused. Source of truth: the
// import of the Parquet folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jsonl_folder_keeps_sightings() {
    let (there, dir) = origin().await;
    let by_columns = Here::new().await;
    by_columns
        .import(&exported(&there, &dir).await, None)
        .await
        .unwrap();
    let folder = exported_lines(&there, &dir).await;
    let here = Here::new().await;
    let (report, _) = here.import(&folder, None).await.unwrap();

    let events = here.ch(EVENTS).await;
    let full = by_columns
        .ch(&format!("{EVENTS} WHERE level = 'full'"))
        .await;
    assert_eq!(events, full);
    let ids: BTreeSet<&str> = events.iter().map(|e| id_of(e)).collect();
    let mut sightings = by_columns.ch(SIGHTINGS).await;
    let all = sightings.len();
    sightings.retain(|s| ids.contains(id_of(s)));
    for part in [
        "'ws://a.example'",
        "_auth'",
        ",18446744073709551615,",
        "'import:corpus'",
    ] {
        assert!(
            sightings.iter().any(|s| s.contains(part)),
            "{part}: {sightings:?}"
        );
    }
    assert_eq!(here.ch(SIGHTINGS).await, sightings);
    let manifest = manifest_of(&folder);
    let stated = manifest["tables"]["sightings"]["rows"].as_u64().unwrap();
    assert!(all > sightings.len() && stated >= n(sightings.len()));
    assert_eq!(
        (
            report.exit_code(),
            report.events.read,
            report.events.not_verifiable
        ),
        (0, n(events.len()), 0)
    );
    assert_eq!(
        report.sightings,
        Sightings {
            read: stated,
            written: n(sightings.len()),
            left_out: stated - n(sightings.len()),
            left_out_by: [("no_event".to_owned(), stated - n(sightings.len()))].into(),
            ..Sightings::default()
        }
    );
    assert_eq!(here.pg(REGISTRY).await, by_columns.pg(REGISTRY).await);

    let mut alone = manifest.clone();
    _ = alone["tables"].as_object_mut().unwrap().remove("sightings");
    let is_kept = |f: &Value| !f["path"].as_str().unwrap().starts_with("sightings/");
    alone["files"].as_array_mut().unwrap().retain(is_kept);
    tell(&folder, &alone);
    let here = Here::new().await;
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(
        report.sightings,
        Sightings {
            placeholder: n(events.len()),
            ..Sightings::default()
        }
    );
    assert_eq!(here.ch(EVENTS).await, events);

    tell(&folder, &manifest);
    let files = manifest["files"].as_array().unwrap();
    let file = files.iter().find(|f| !is_kept(f)).unwrap();
    let file = folder.join(file["path"].as_str().unwrap());
    let moved = here.file("moved.jsonl.zst");
    std::fs::rename(&file, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &file).unwrap();
    let message = refused(here.import(&folder, None).await);
    assert!(
        message.contains("is no file of the folder: a link"),
        "{message}"
    );
}

// Property: a small file of a folder of JSON lines that holds far more wrong lines than its manifest names ends the
// import with a message, and writes nothing of them: no reject, no event. Source of truth: the files written here, of
// which the folder says that it has one row, with the right checksum.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn more_lines_than_the_manifest_names() {
    let event = (stored(1, NOV + 1, 1, &[], "text", CUT), 1);
    let (dir, folder) = folder_of(std::slice::from_ref(&event)).await;
    let mut manifest = manifest_of(&folder);
    let files = manifest["files"].as_array().unwrap();
    let path = "events/month=2026-11/part-0000";
    let at = files
        .iter()
        .position(|f| f["path"] == format!("{path}.parquet"))
        .unwrap();
    let packed = {
        write_dump(&dir.join("text"), &vec![String::new(); 3_000_000]);
        std::fs::read(pack(&dir.join("text"))).unwrap()
    };
    assert!(packed.len() < 10_000, "{}", packed.len());
    manifest["files"][at]["path"] = json!(format!("{path}.jsonl.zst"));
    exchange(&folder, &mut manifest, at, &packed);
    // the JSON lines form of the sightings of that month: none
    let at = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .position(|f| f["path"].as_str().unwrap().starts_with("sightings/"))
        .unwrap();
    manifest["files"].as_array_mut().unwrap().remove(at);
    manifest["tables"]
        .as_object_mut()
        .unwrap()
        .remove("sightings");
    tell(&folder, &manifest);

    let here = Here::new().await;
    let e = here.import(&folder, None).await.unwrap_err();
    assert_eq!(e.exit_code(), 1);
    assert!(
        e.to_string().contains(&format!(
            "{path}.jsonl.zst has more rows than the MANIFEST.json names"
        )),
        "{e}"
    );
    assert!(!here.file("rejects").exists());
    assert_eq!(here.ch("SELECT toString(count()) FROM events").await, ["0"]);
}

// Property: a person reads before the start that the sightings of a folder of JSON lines do not come in, when an older
// version wrote them, with no `created_at` of the event; the import then writes none of them. With that column the plan
// does not say it. Source of truth: the lines and the two manifests written here, and the table.
#[tokio::test]
async fn says_that_no_sighting_comes_in() {
    let e = stored(1, NOV + 1, 1, &[], "text", CUT);
    let here = Here::new().await;
    let pack = |line: Value| zstd::encode_all(format!("{line}\n").as_bytes(), 3).unwrap();
    let old = json!({
        "id": e.id(), "url": "wss://a.example", "relay": "wss://a.example", "method": "req", "access": "anon",
        "import_id": null, "first_seen_ms": (NOV + 2) * 1000
    });
    let mut new = old.clone();
    (new["created_at"], new["kind"]) = (json!(NOV + 1), json!(1));
    for (name, sighting, written) in [("old", old, 0), ("new", new, 1)] {
        let columns: Vec<Value> = (sighting.as_object().unwrap().keys())
            .map(|name| json!({ "name": name, "type": "VARCHAR", "meaning": "" }))
            .collect();
        let events = zstd::encode_all(format!("{}\n", line(&e)).as_bytes(), 3).unwrap();
        let folder = own_folder(
            &here,
            name,
            &[
                ("events/part-0000.jsonl.zst", events, 1),
                ("sightings/part-0000.jsonl.zst", pack(sighting), 1),
            ],
        );
        let mut manifest = manifest_of(&folder);
        manifest["tables"] = json!({ "sightings": { "rows": 1, "files": 1, "columns": columns } });
        tell(&folder, &manifest);
        let (report, text) = here.import(&folder, None).await.unwrap();
        let said = "! no sighting comes in: an older version wrote them without\n          the created_at of the event\n";
        assert_eq!(text.contains(said), written == 0, "{text}");
        assert_eq!(report.sightings.written, written);
        assert_eq!(report.exit_code(), if written == 0 { 3 } else { 0 });
    }
}

// Property: a line of a folder of JSON lines that is not as `export` writes it never ends the import and is never a
// false row. A line of a sighting with a time that is no number, below zero or after the cut, of an unknown event, of
// no method, on an address that the URL rules refuse or that is no JSON is left out and counted, and the good line
// beside them is written. A line of an event that is no JSON or has a false signature goes to the rejects with its file
// and its number, and so does one of a sighting that is wrong in itself. Source of truth: the lines written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_lines_of_a_folder() {
    let of = |at: u64, relay| (stored(1, NOV + at, 1, &[], "text", CUT), relay);
    let events = [of(1, 1), of(2, 1)];
    let (dir, whole) = folder_of(&events).await;
    let [one, two] = [&events[0].0, &events[1].0];
    let folder = dir.join("lines");
    let mut manifest = manifest_of(&whole);
    for file in manifest["files"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap();
        std::fs::create_dir_all(folder.join(path).parent().unwrap()).unwrap();
        std::fs::copy(whole.join(path), folder.join(path)).unwrap();
    }
    let cut_end = (i64::from(CUT) + 1) * 86_400_000;
    let good = json!({
        "id": one.id(), "created_at": NOV + 1, "kind": 1, "url": "wss://a.example", "relay": "wss://a.example",
        "method": "req", "access": "auth", "import_id": null, "first_seen_ms": cut_end - 1
    });
    let but = |key: &str, to: Value| {
        let mut line = good.clone();
        line[key] = to;
        line.to_string()
    };
    let wrong = [
        but("first_seen_ms", json!("noon")),
        but("first_seen_ms", json!(-1)),
        but("first_seen_ms", json!(cut_end)),
        but("first_seen_ms", Value::Null),
        but("id", json!("ab".repeat(32))),
        but("id", json!("no id")),
        but("created_at", json!("noon")),
        but("created_at", json!(NOV + 9)),
        but("kind", Value::Null),
        but("method", json!("guess")),
        but("access", json!("root")),
        but("url", json!("wss://user@h.example/")),
        but("url", json!("wss://unknown.example")),
        "{\"id\":".to_owned(),
    ];
    let mut sightings = wrong.to_vec();
    sightings.insert(3, good.to_string());
    let events = [
        line(one),
        "no event".to_owned(),
        with(two, "sig", json!("00".repeat(64))),
        line(two),
    ];
    for (table, lines) in [("events", &events[..]), ("sightings", &sightings[..])] {
        let path = format!("{table}/month=2026-11/part-0000");
        let packed = {
            write_dump(&dir.join("text"), lines);
            std::fs::read(pack(&dir.join("text"))).unwrap()
        };
        let files = manifest["files"].as_array().unwrap();
        let at = files
            .iter()
            .position(|f| f["path"] == format!("{path}.parquet"));
        let at = at.unwrap();
        manifest["files"][at]["path"] = json!(format!("{path}.jsonl.zst"));
        manifest["files"][at]["rows"] = json!(lines.len());
        manifest["tables"][table]["rows"] = json!(lines.len());
        exchange(&folder, &mut manifest, at, &packed);
    }
    tell(&folder, &manifest);

    let here = Here::new().await;
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(report.exit_code(), 3);
    assert_eq!((report.events.new, report.events.rejected), (2, 2));
    assert_eq!(
        report.sightings,
        Sightings {
            read: n(sightings.len()),
            written: 1,
            left_out: n(wrong.len()),
            left_out_by: [
                ("bad_time", 4),
                ("bad_field", 4),
                ("no_event", 2),
                ("refused_url", 1),
                ("unknown_access", 1),
                ("unknown_method", 1),
                ("unlisted_url", 1),
            ]
            .map(|(why, n)| (why.to_owned(), n))
            .into(),
            placeholder: 1,
            ..Sightings::default()
        }
    );
    let row = |e: &Stored, url: &str, method: &str, at: i64| {
        format!(
            "('{}',{},1,'{url}','{method}',{at})",
            e.id(),
            e.event.created_at
        )
    };
    let mut rows = vec![
        row(one, "wss://a.example", "req_auth", cut_end - 1),
        row(two, "import:observatory", "import", NOON),
    ];
    rows.sort();
    assert_eq!(here.ch(SIGHTINGS).await, rows);
    let rejects = here.rejects(1);
    assert_eq!(
        rejects
            .iter()
            .map(|(n, why, _)| (*n, why.as_str()))
            .collect::<Vec<_>>(),
        [
            // of the events, then of the sightings
            (2, "bad_json"),
            (3, "bad_sig"),
            (1, "bad_time"),
            (2, "bad_time"),
            (3, "bad_time"),
            (5, "bad_time"),
            (7, "bad_field"),
            (8, "bad_field"),
            (10, "bad_field"),
            (11, "unknown_method"),
            (12, "unknown_access"),
            (15, "bad_field"),
        ]
    );
}

/// The complete and the public folder of one cut of a record with two secret paths of `b.example` and one of
/// `a.example`, and an event that only the first two have.
async fn whole_and_public() -> (Dir, PathBuf, PathBuf, Stored) {
    let there = crate::export::with_secret_paths().await;
    name_placeholder(&there).await;
    let only = stored(1, NOV + 90, 1, &[], "on a secret path alone", CUT);
    put_events(&there, std::slice::from_ref(&only)).await;
    put_sightings(
        &there,
        &[(&only, seen_on(3, "live")), (&only, seen_on(6, "req"))],
    )
    .await;
    let dir = Dir::new(&there);
    let whole = exported(&there, &dir).await;
    let public = dir.join("public");
    let cmd = ExportCmd {
        public: true,
        ..command(&public)
    };
    export(&there, cmd).await.unwrap();
    (dir, whole, public, only)
}

// Property: a public folder is imported as the complete one of the same cut: with exit 0, no reject and the same events,
// the marked ones with their content and the poorer ones at their level; every sighting on a URL with no secret path is
// the same. Source of truth: the import of the complete folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_folder() {
    let (_dir, whole, public, _) = Box::pin(whole_and_public()).await;
    let (complete, here) = (Here::new().await, Here::new().await);
    complete.import(&whole, None).await.unwrap();
    let (report, _) = here.import(&public, None).await.unwrap();
    assert_eq!((report.exit_code(), report.rejects), (0, None));
    let events = here.ch(EVENTS).await;
    assert_eq!(events, complete.ch(EVENTS).await);
    let marked: Vec<Stored> = fixture::events()
        .into_iter()
        .filter(|e| e.deletion_requested && e.ins <= CUT)
        .collect();
    assert!(!marked.is_empty());
    for e in marked {
        let row = events.iter().find(|row| id_of(row) == e.id()).unwrap();
        assert!(row.contains("'full'") && !e.event.content.is_empty());
    }
    let shown = |rows: Vec<String>| -> Vec<String> {
        rows.into_iter()
            .filter(|row| !row.contains("example/") && !row.contains("'import:observatory'"))
            .collect()
    };
    let there = complete.ch(SIGHTINGS).await;
    let got = here.ch(SIGHTINGS).await;
    assert!(there.iter().any(|row| row.contains(SECRET)));
    assert_eq!(shown(got), shown(there));
}

// Property: a URL whose secret path a public folder replaced is no relay: `relays` and the registry have no row that
// ends in `/…` or on its host, the report counts the URLs and their sightings, and an event that had no other sighting
// has that of the pseudo relay. In a folder of JSON lines too, whose plan says it. Source of truth: the rows written in
// the other installation, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaced_url_enters_no_registry() {
    let (dir, _, public, only) = Box::pin(whole_and_public()).await;
    let here = Here::new().await;
    let (report, text) = here.import(&public, None).await.unwrap();
    // two of `b.example` and one of `a.example`
    assert_eq!(report.relays.replaced, 3);
    assert!(
        text.contains("3 URLs with a hidden path (/…): no relay"),
        "{text}"
    );
    assert!(report.sightings.replaced >= 4, "{:?}", report.sightings);
    if fixture::has_duckdb() {
        let count =
            "SELECT count(*) FROM read_parquet('sightings/*/*.parquet') WHERE url LIKE '%/…'";
        let replaced: u64 = fixture::rows(&public, count)[0].parse().unwrap();
        assert_eq!(report.sightings.replaced, replaced);
    }
    assert!(report.sightings.placeholder >= 1);
    let of_only = |rows: Vec<String>| -> Vec<String> {
        rows.into_iter()
            .filter(|row| id_of(row) == only.id())
            .collect()
    };
    let pseudo = format!(
        "('{}',{},1,'import:observatory','import',{NOON})",
        only.id(),
        only.event.created_at
    );
    assert_eq!(of_only(here.ch(SIGHTINGS).await), [pseudo]);
    for urls in [
        here.ch("SELECT DISTINCT url FROM relays").await,
        here.pg("SELECT url FROM relay").await,
    ] {
        let is_hidden = |url: &String| url.contains("b.example") || url.contains("example/");
        assert!(!urls.iter().any(is_hidden) && urls.len() > 1, "{urls:?}");
    }
    drop(dir);
}

/// Writes `manifest` into `folder`, with no signature: nobody signed this one.
fn tell(folder: &Path, manifest: &Value) {
    let text = serde_json::to_vec_pretty(manifest).unwrap();
    std::fs::write(folder.join("MANIFEST.json"), text).unwrap();
    _ = std::fs::remove_file(folder.join("MANIFEST.sig"));
}

// Property: an import says whose evidence it holds. Its `imports` row and its report name the folder by the name of the
// installation that made it, with no name by its npub, with neither as `unnamed`; the report has the `source` of the
// manifest, and `signed` when the folder has a signature that verifies: the same folder without `MANIFEST.sig` is
// imported with `signed` false. An event with no sighting gets one on the placeholder relay of that name, or of the npub
// when a URL cannot hold the name. Source of truth: docs/spec/data.md#import ("The source"), and what each export got.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keeps_source() {
    let (there, dir) = origin().await;
    let unseen = fixture::events()[0].id();
    let sql = format!("DELETE FROM sightings WHERE id = unhex('{unseen}')");
    exec(&there, &sql).await;
    let folder = exported(&there, &dir).await;
    let [at, sig] = ["MANIFEST.json", "MANIFEST.sig"].map(|name| folder.join(name));
    let whole = manifest_of(&folder);
    let here = Here::new().await;
    let (key, npub) = (fixture::key(), Some(NPUB));
    for (n, (name, npub, signed, export_name, placeholder)) in (1..).zip([
        (
            Some("observatory"),
            npub,
            true,
            "observatory",
            "observatory",
        ),
        (
            Some("observatory"),
            npub,
            false,
            "observatory",
            "observatory",
        ),
        (Some("My Lab, Rome"), npub, true, "My Lab, Rome", NPUB),
        (Some("My Lab"), None, false, "My Lab", "unnamed"),
        (None, npub, true, NPUB, NPUB),
        (None, None, false, "unnamed", "unnamed"),
    ]) {
        if n > 1 {
            let mut manifest = whole.clone();
            manifest["source"]["name"] = json!(name);
            manifest["source"]["npub"] = json!(npub);
            // another manifest is another source
            manifest["created_ms"] = json!(NOON + n);
            tell(&folder, &manifest);
            if signed {
                let bytes = std::fs::read(&at).unwrap();
                std::fs::write(&sig, hex::encode(key.sign_manifest(&bytes).unwrap())).unwrap();
            }
        }
        let (report, said) = here.import(&folder, None).await.unwrap();
        let export_name = format!("export:{export_name}");
        assert_eq!((&report.name, report.signed), (&export_name, signed));
        assert!(
            said.contains(&format!("✓ {export_name} is import {n}")),
            "{said}"
        );
        let of_plan = match signed {
            true => format!("signed ✓ by the key\n          {NPUB}\n"),
            false => "not signed: nothing proves who made it\n".to_owned(),
        };
        assert!(said.contains(&of_plan), "{said}");
        let source = report.source.unwrap();
        assert_eq!(source.named.name.as_deref(), name);
        assert_eq!(source.named.npub.as_deref(), npub);
        assert_eq!(source.networks, ["clearnet"]);
        let row = format!(
            "SELECT concat(source, '|', toString(relay)) FROM imports FINAL WHERE id = {n}"
        );
        let relay = format!("SELECT id::text FROM relay WHERE url = 'import:{placeholder}'");
        let relay = &here.pg(&relay).await[0];
        assert_eq!(here.ch(&row).await, [format!("{export_name}|{relay}")]);
    }
}

// Property: a folder with a `MANIFEST.sig` that does not hold is refused before a number is taken, so there is no
// `imports` row: one other byte in the manifest or in the signature, a signature by another key than the one of
// `source.npub`, an `npub` that is no key or not there, a file that is no signature, a link. No message holds a text of
// the two files but an npub that is one. Source of truth: one change each to a signed folder that is imported when it is
// whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_signature_refused() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let here = Here::new().await;
    let [at, sig] = ["MANIFEST.json", "MANIFEST.sig"].map(|name| folder.join(name));
    let (whole, signature) = (
        std::fs::read_to_string(&at).unwrap(),
        std::fs::read_to_string(&sig).unwrap(),
    );
    let other = bigbrotr_core::sign::Signer::from_secret([7; 32]).unwrap();
    let other = hex::encode(other.sign_manifest(whole.as_bytes()).unwrap());
    let not_by = format!("is not the signature of its MANIFEST.json by {NPUB}");
    let no_signature = "its MANIFEST.sig is no signature";
    let changed = signature.replace(
        &signature[..1],
        if signature.starts_with('0') { "1" } else { "0" },
    );
    let half_npub = format!("\"npub\": \"{}\"", &NPUB[..40]);
    let npub = format!("\"npub\": \"{NPUB}\"");
    let cases = [
        (
            whole.replacen("0.4.0", "0.4.1", 1),
            signature.clone(),
            not_by.as_str(),
        ),
        (whole.clone(), changed, &not_by),
        (whole.clone(), other, &not_by),
        (
            whole.replace(&npub, &half_npub),
            signature.clone(),
            "has a source that no export writes",
        ),
        (
            whole.replace(&npub, "\"npub\": null"),
            signature.clone(),
            "names no npub to check it with",
        ),
        (whole.clone(), String::new(), no_signature),
        (whole.clone(), "\u{1b}[31m".repeat(40), no_signature),
        (
            whole.clone(),
            signature.trim_end().to_owned() + "00\n",
            no_signature,
        ),
    ];
    for (manifest, signature, says) in cases {
        std::fs::write(&at, manifest).unwrap();
        std::fs::write(&sig, signature).unwrap();
        let message = refused(here.import(&folder, None).await);
        assert!(message.contains(says), "{says}: {message}");
        assert!(!message.contains('\u{1b}'), "{message:?}");
    }
    std::fs::write(&at, &whole).unwrap();
    std::fs::remove_file(&sig).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", &sig).unwrap();
    let message = refused(here.import(&folder, None).await);
    assert!(message.contains(no_signature), "{message}");
    assert_eq!(here.numbers().await, 0);
    assert_eq!(here.ch("SELECT source FROM imports FINAL").await, [""; 0]);

    std::fs::remove_file(&sig).unwrap();
    std::fs::write(&sig, signature).unwrap();
    assert!(here.import(&folder, None).await.unwrap().0.signed);
}

/// Puts `bytes` in the place of the file `n` of the manifest, which then names them.
fn exchange(folder: &Path, manifest: &mut Value, n: usize, bytes: &[u8]) {
    let entry = &mut manifest["files"][n];
    std::fs::write(folder.join(entry["path"].as_str().unwrap()), bytes).unwrap();
    entry["bytes"] = json!(bytes.len());
    entry["sha256"] = json!(hex::encode(Sha256::digest(bytes)));
}

// Property: a folder from a stranger that is not as its manifest says is refused before a number is taken: a path that
// leaves the folder, a file named twice, a link in it, a file whose bytes or SHA-256 differ or that is not there, row
// counts that do not add up, another format, a mode of access that is no word of a manifest, a table in two forms or in
// one that it does not have, a manifest that is no JSON. No message holds a text of the manifest that is no path of an
// export. A file that is no Parquet is refused too when its SHA-256 is right. A state that is no word of the registry is
// none. Source of truth: one change each to a folder that `export` wrote, and that is imported when it is whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_from_a_stranger() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let whole: Value =
        serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap();
    let paths: Vec<String> = whole["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_owned())
        .collect();
    let nth = |start: &str| paths.iter().position(|p| p.starts_with(start)).unwrap();
    let (events, sightings) = (nth("events/"), nth("sightings/"));
    let relays = nth("relays/");
    let here = Here::new().await;
    let text = "\u{1b}[31mread me";

    type Change<'a> = Box<dyn Fn(&mut Value) + 'a>;
    let set = |at: &'static str, to: Value| -> Change<'_> {
        Box::new(move |m: &mut Value| *m.pointer_mut(at).unwrap() = to.clone())
    };
    let path = |to: &str| -> Change<'_> {
        let to = to.to_owned();
        Box::new(move |m: &mut Value| m["files"][events]["path"] = json!(to))
    };
    let outside = "events/../../../outside.parquet";
    std::fs::write(here.file("outside.parquet"), b"x").unwrap();
    let cases: Vec<(Change<'_>, &str)> = vec![
        (path(outside), "is none that export writes"),
        (path("/etc/hostname"), "is none that export writes"),
        (path(text), "is none that export writes"),
        (path(&paths[sightings]), "twice"),
        (
            path("events/none.parquet"),
            "events/none.parquet cannot be read",
        ),
        (
            Box::new(|m| m["files"][events]["sha256"] = json!("0".repeat(64))),
            "its bytes or its SHA-256 differ",
        ),
        (
            Box::new(|m| m["files"][events]["bytes"] = json!(1)),
            "its bytes or its SHA-256 differ",
        ),
        (
            Box::new(|m| m["files"][events]["rows"] = json!(999_999)),
            "the files of events do not add up",
        ),
        (
            Box::new(|m| m["files"][events]["rows"] = json!(u64::MAX / 2)),
            "more than 1000000 rows",
        ),
        (
            Box::new(|m| m["files"][events]["rows"] = json!(u64::MAX)),
            "names more bytes and rows than any folder has",
        ),
        (
            set("/format", json!("bigbrotr.export/2")),
            "is no bigbrotr.export/1 manifest",
        ),
        (
            set("/access_mode", json!("open")),
            "an access_mode that is neither private nor public",
        ),
        (
            path("events/part-0000.jsonl.zst"),
            "a file of its events has another form",
        ),
        (
            Box::new(|m| m["files"][relays]["path"] = json!("relays/part-0000.jsonl.zst")),
            "a file of its relays has another form",
        ),
        (set("/cut/as_of", json!(text)), "has a cut that is no day"),
    ];
    for (change, says) in cases {
        let mut manifest = whole.clone();
        change(&mut manifest);
        tell(&folder, &manifest);
        let message = refused(here.import(&folder, None).await);
        assert!(message.contains(says), "{says}: {message}");
        assert!(!message.contains(text), "{message:?}");
    }

    std::fs::write(folder.join("MANIFEST.json"), "{\"format\": \"").unwrap();
    let message = refused(here.import(&folder, None).await);
    assert!(message.contains("(line 1, column 12)"), "{message}");
    tell(&folder, &whole);

    // a link to the file itself, elsewhere, and a link as a folder on the way
    let file = folder.join(&paths[events]);
    let moved = here.file("moved.parquet");
    std::fs::rename(&file, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &file).unwrap();
    let message = refused(here.import(&folder, None).await);
    assert!(
        message.contains("is no file of the folder: a link"),
        "{message}"
    );
    std::fs::remove_file(&file).unwrap();
    std::fs::rename(&moved, &file).unwrap();
    let (month, other) = (file.parent().unwrap(), folder.join("events/other"));
    std::fs::rename(month, &other).unwrap();
    std::os::unix::fs::symlink(&other, month).unwrap();
    let message = refused(here.import(&folder, None).await);
    assert!(
        message.contains("is no file of the folder: a link"),
        "{message}"
    );
    std::fs::remove_file(month).unwrap();
    std::fs::rename(&other, month).unwrap();

    assert_eq!(here.numbers().await, 0);
    assert_eq!(here.pg("SELECT url FROM relay").await, [""; 0]);

    let mut manifest = whole.clone();
    let good = std::fs::read(&file).unwrap();
    exchange(&folder, &mut manifest, events, text.as_bytes());
    tell(&folder, &manifest);
    let message = refused(here.import(&folder, None).await);
    assert!(
        message.contains(&format!("{}: it is no Parquet file", paths[events])),
        "{message}"
    );
    assert!(!message.contains(text));
    assert_eq!(here.numbers().await, 0);

    exchange(&folder, &mut manifest, events, &good);
    tell(&folder, &whole);
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!((report.import_id, report.exit_code()), (1, 0));

    let row = "SELECT 'wss://known.example' AS url, 'clearnet' AS network, 'act\\0ive' AS state, \
               CAST(NULL, 'Nullable(String)') AS alias_of";
    let row = here.db.store().job_query(row, "test").unwrap();
    let row = row
        .fetch_bytes("Parquet")
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    exchange(&folder, &mut manifest, relays, &row);
    manifest["files"][relays]["rows"] = json!(1);
    manifest["tables"]["relays"]["rows"] = json!(1);
    tell(&folder, &manifest);
    knows(&here, "wss://known.example", RelayState::Active).await;
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!((report.relays.known, report.conflicts), (1, vec![]));
}

// Property: what a folder states and cannot prove marks no event here and moves no limit. A request to delete or to
// vanish with no content that has the id and the signature of its author marks; one whose id is not its own is rejected;
// one that had a content comes in at `meta`, with no tag, and marks nothing. A cut in the future lets no later time in,
// and rows beyond the number of the manifest do not fill `rejects/`. Source of truth: the requests written here, one of
// them signed by the author, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_proves_what_it_marks() {
    let here = Here::new().await;
    let notes = [0, 1, 2].map(|n| stored(1, NOV + n, 1, &[], "it stays", CUT));
    put_events(&here.db, &notes).await;
    let ask = |n: usize, at| stored(1, at, 5, &[&["e", &notes[n].id()]], "", CUT);
    let (signed, forged) = (ask(0, NOV + 10), ask(1, NOV + 11));
    let vanish = stored(1, NOV + 12, 62, &[&["relay", "ALL_RELAYS"]], "", CUT);
    let row = |e: &Stored, id: &str, bytes: u32| {
        format!(
            "SELECT id, pubkey, kind, created_at, tags, CAST(NULL, 'Nullable(String)') AS content, sig, 'lean' AS level, \
                    {bytes} AS received_bytes FROM ({})",
            rows_of_events(&[with(e, "id", json!(id))])
        )
    };
    let rows = [
        row(&signed, &signed.id(), 0),
        row(&forged, &"ab".repeat(32), 0),
        row(&vanish, &"cd".repeat(32), 7),
    ];
    let requests = parquet(&here, &rows.join(" UNION ALL ")).await;
    let late = [
        (notes[2].id(), "2026-12-24 12:00:00.000"),
        (notes[2].id(), "2026-11-20 08:00:00.250"),
    ];
    let late: Vec<Row<'_>> = late
        .iter()
        .map(|(id, time)| (&**id, NOV + 2, 1, "wss://one.example", "req", "anon", *time))
        .collect();
    let late = parquet(&here, &rows_of_sightings(&late)).await;
    let folder = own_folder(
        &here,
        "stranger",
        &[
            ("events/part-0000.parquet", requests, 3),
            ("sightings/part-0000.parquet", late, 2),
        ],
    );
    let mut manifest = manifest_of(&folder);
    manifest["cut"] = json!({ "as_of": "2099-01-01", "canon": 1 });
    tell(&folder, &manifest);
    let (report, _) = here.import(&folder, None).await.unwrap();
    let e = &report.events;
    assert_eq!((e.read, e.new, e.new_lean, e.new_meta), (3, 2, 1, 1));
    assert_eq!(e.rejected_by, BTreeMap::from([("bad_id".to_owned(), 1)]));
    let of_time = BTreeMap::from([("bad_time".to_owned(), 1)]);
    assert_eq!(report.sightings.left_out_by, of_time);

    here.close_today().await;
    let marks = "SELECT concat(toString(created_at), ' ', ifNull(toString(deletion_requested), '-'), ' ', \
                 ifNull(toString(vanish_requested), '-')) FROM bb_event WHERE kind = 1";
    let of = |n: u64, marks: &str| format!("{} {marks}", NOV + n);
    let expected = [
        of(0, "true false"),
        of(1, "false false"),
        of(2, "false false"),
    ];
    assert_eq!(here.ch(marks).await, expected);

    let pack = |text: &str| zstd::encode_all(text.as_bytes(), 3).unwrap();
    let wrong =
        "{\"id\":\"zz\",\"url\":\"\",\"method\":\"\",\"access\":\"\",\"first_seen_ms\":1}\n";
    let folder = own_folder(
        &here,
        "lines",
        &[
            (
                "events/part-0000.jsonl.zst",
                pack(&format!("{}\n", line(&notes[0]))),
                1,
            ),
            (
                "sightings/month=2026-11/part-0000.jsonl.zst",
                pack(&wrong.repeat(9)),
                2,
            ),
        ],
    );
    let stopped = here.import(&folder, None).await.unwrap_err().to_string();
    assert!(
        stopped.contains("has more rows than the MANIFEST.json names"),
        "{stopped}"
    );
    assert_eq!(here.rejects(2).len(), 2);
}

// Property: the size of a content that a folder does not hold is stated or the row stays out: with no `received_bytes`,
// and with none in the row, a `lean` and a `meta` row are `missing_field`, never stored with the size 0, and a `full` row
// has the size of its content. A size that is no size is a `bad_field`. Source of truth: the lengths written here, and
// SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_size_that_no_row_states_is_not_zero() {
    let here = Here::new().await;
    let [full, lean, meta] =
        ["whole", "dropped", "gone"].map(|text| stored(1, NOV, 1, &[], text, CUT));
    let row = |e: &Stored, level: &str, more: &str| {
        let content = match level {
            "full" => "content",
            _ => "CAST(NULL, 'Nullable(String)') AS content",
        };
        format!(
            "SELECT id, pubkey, kind, created_at, tags, {content}, sig, '{level}' AS level{more} FROM ({})",
            rows_of_events(&[line(e)])
        )
    };
    let by = |reasons: &[(&str, u64)]| -> BTreeMap<String, u64> {
        reasons
            .iter()
            .map(|(why, n)| ((*why).to_owned(), *n))
            .collect()
    };
    let sizes = "SELECT concat(lower(hex(id)), ' ', toString(level), ' ', toString(content_len)) FROM events FINAL";
    let import = async |name: &str, rows: [String; 3]| {
        let events = parquet(&here, &rows.join(" UNION ALL ")).await;
        let folder = own_folder(&here, name, &[("events/part-0000.parquet", events, 3)]);
        here.import(&folder, None).await.unwrap().0
    };

    let none =
        [(&full, "full"), (&lean, "lean"), (&meta, "meta")].map(|(e, level)| row(e, level, ""));
    let report = import("no-column", none).await;
    assert_eq!(report.events.rejected_by, by(&[("missing_field", 2)]));
    assert_eq!(here.ch(sizes).await, [format!("{} full 5", full.id())]);

    let said = |value: &str| format!(", CAST({value}, 'Nullable(Int64)') AS received_bytes");
    let some = [
        row(&full, "full", &said("NULL")),
        row(&lean, "lean", &said("NULL")),
        row(&meta, "meta", &said("-1")),
    ];
    let report = import("no-value", some).await;
    let wrong = by(&[("bad_field", 1), ("missing_field", 1)]);
    assert_eq!((report.events.known, report.events.rejected_by), (1, wrong));

    let all = [
        (&full, "full", "5"),
        (&lean, "lean", "7"),
        (&meta, "meta", "4"),
    ]
    .map(|(e, level, bytes)| row(e, level, &said(bytes)));
    let report = import("stated", all).await;
    assert_eq!((report.events.known, report.events.new), (1, 2));
    let mut stored = [
        format!("{} full 5", full.id()),
        format!("{} lean 7", lean.id()),
        format!("{} meta 4", meta.id()),
    ];
    stored.sort();
    assert_eq!(here.ch(sizes).await, stored);
}

/// The rows of `lines`, events as JSON, with the columns of docs/spec/data.md#own-folder.
fn rows_of_events(lines: &[String]) -> String {
    let lines: Vec<String> = lines.iter().map(|line| quoted(line)).collect();
    format!(
        "SELECT JSONExtractString(l, 'id') AS id, JSONExtractString(l, 'pubkey') AS pubkey, \
                JSONExtractInt(l, 'kind') AS kind, JSONExtractInt(l, 'created_at') AS created_at, \
                JSONExtract(l, 'tags', 'Array(Array(String))') AS tags, JSONExtractString(l, 'content') AS content, \
                JSONExtractString(l, 'sig') AS sig FROM (SELECT arrayJoin([{}]) AS l)",
        lines.join(", ")
    )
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// A sighting as a person writes it: id, created_at, kind, url, method, access, first_seen.
type Row<'a> = (&'a str, u64, u32, &'a str, &'a str, &'a str, &'a str);

fn rows_of_sightings(rows: &[Row<'_>]) -> String {
    let rows: Vec<String> = rows
        .iter()
        .map(|(id, created_at, kind, url, method, access, first_seen)| {
            format!(
                "('{id}', {created_at}, {kind}, {}, '{method}', '{access}', '{first_seen}')",
                quoted(url)
            )
        })
        .collect();
    format!(
        "SELECT * FROM values('id String, created_at UInt64, kind UInt32, url String, method String, access String, \
           first_seen DateTime64(3, \\'UTC\\')', {})",
        rows.join(", ")
    )
}

/// The rows of `sql` as a Parquet file, written by ClickHouse.
async fn parquet(here: &Here, sql: &str) -> Vec<u8> {
    let rows = here.db.store().job_query(sql, "test").unwrap();
    let rows = rows.fetch_bytes("Parquet").await.unwrap();
    rows.collect().await.unwrap()
}

/// A folder that a person made: `files`, each with its rows and how many its manifest states, and a manifest with the
/// two keys that an import needs and a name.
fn own_folder(here: &Here, name: &str, files: &[(&str, Vec<u8>, u64)]) -> PathBuf {
    let folder = here.file(name);
    let mut entries = Vec::new();
    for (path, bytes, rows) in files {
        let at = folder.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, bytes).unwrap();
        entries.push(json!({
            "path": path, "bytes": bytes.len(), "rows": rows, "sha256": hex::encode(Sha256::digest(bytes)),
        }));
    }
    let manifest =
        json!({ "format": "bigbrotr.export/1", "source": { "name": name }, "files": entries });
    tell(&folder, &manifest);
    folder
}

// Property: the server gets the bytes that were proven: a file of a folder that is another one when its turn comes stops
// the import with its name, and no row of it is there. Source of truth: a whole file with another event, which this test
// puts in place of the first one once the plan is there, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_changes_under_the_import() {
    let here = Here::new().await;
    let [proven, other] = ["proven", "other"].map(|text| stored(1, NOV, 1, &[], text, CUT));
    let proven = parquet(&here, &rows_of_events(&[line(&proven)])).await;
    let other = parquet(&here, &rows_of_events(&[line(&other)])).await;
    let folder = own_folder(&here, "changes", &[("events/part-0000.parquet", proven, 1)]);
    let policy = KindPolicy::all(Level::Full);
    let mut said = |said: &Said<'_>| {
        if matches!(said, Said::Plan(_)) {
            std::fs::write(folder.join("events/part-0000.parquet"), &other).unwrap();
        }
    };
    let done = here
        .run_as(here.cmd(&folder, None), &policy, &mut said)
        .await;
    let stopped = done.unwrap_err().to_string();
    assert!(
        stopped.contains("events/part-0000.parquet changed while the import ran"),
        "{stopped}"
    );
    assert_eq!(here.ch("SELECT toString(count()) FROM events").await, ["0"]);
}

// Property: no file of a stranger holds a core of a running server. A file of each codec whose first page names a byte
// more than it has is refused in words, a second import of each too, and then the server has no query and no thread in its
// reader of Parquet; the whole files come in on the same server. One of zstd and one of brotli are refused before the
// server gets them, for these two never end there. The first page is one of data (no dictionary), whose sizes the server
// compares also where nothing is packed. The server is one of the test's own, so a walk that lets such a file
// through takes the core of no other test. Source of truth: the page header that this test changes by the format, and
// `system.processes` and `system.stack_trace` of the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_file_holds_a_core() {
    let server = OwnClickHouse::start(Path::new(env!("CARGO_TARGET_TMPDIR")));
    let here = Here::of(TempDb::on_clickhouse(&server.url()).await).await;
    let ch = here.db.clickhouse();
    let busy = async || {
        let sql = "SELECT concat(thread_name, ' ', query_id) FROM system.stack_trace \
                   WHERE thread_name = 'ParquetDecoder' \
                      OR arrayExists(at -> demangle(addressToSymbol(at)) LIKE '%DB::Parquet::%', trace) \
                   UNION ALL SELECT query FROM system.processes WHERE query_id != queryID()";
        let sql = ch
            .query(sql)
            .with_setting("allow_introspection_functions", "1");
        sql.fetch_all::<String>().await.unwrap()
    };
    let codecs = ["none", "snappy", "lz4", "gzip", "zstd", "brotli"];
    for (n, codec) in (0..).zip(codecs) {
        let event = stored(1, NOV + n, 1, &[&["t", "x"]], &"mine ".repeat(40), CUT);
        let sql = format!(
            "{} SETTINGS output_format_parquet_compression_method = '{codec}', output_format_parquet_max_dictionary_size = 0",
            rows_of_events(&[line(&event)])
        );
        let whole = parquet(&here, &sql).await;
        let (damaged, size) = pages::first_page_names(&whole, 1);
        let before = match codec {
            "zstd" => format!("does not unpack to the {size} bytes that its header names"),
            "brotli" => "its pages are packed with brotli".to_owned(),
            _ => "ClickHouse did not read events/part-0000.parquet (code ".to_owned(),
        };
        for again in ["one", "two"] {
            let name = format!("{codec}-{again}");
            let file = ("events/part-0000.parquet", damaged.clone(), 1);
            let refused = here.import(&own_folder(&here, &name, &[file]), None).await;
            let said = refused.unwrap_err().to_string();
            assert!(said.contains(&before), "{codec}: {said}");
            assert_eq!(busy().await, Vec::<String>::new(), "{codec}");
        }
        let folder = own_folder(&here, codec, &[("events/part-0000.parquet", whole, 1)]);
        let done = here.import(&folder, None).await;
        if codec == "brotli" {
            assert!(done.unwrap_err().to_string().contains(&before));
        } else {
            assert_eq!(done.unwrap().0.events.new, 1, "{codec}");
        }
    }
}

// Property: a row of a folder of another person that is left out is counted under its own reason, in the report and on
// the screen; one that is wrong in itself is in `rejects/` too, with its number in the file, and makes the end `!` with
// exit 3; the rows beside it come in. A folder with no `relays` and no `checks` is whole. Source of truth: one row for
// each reason of docs/spec/data.md#own-folder, written here, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn left_out_rows_say_why() {
    let here = Here::new().await;
    let good: Vec<Stored> = (0..3)
        .map(|n| stored(1, NOV + n, 1, &[&["t", "x"]], "it's \\ mine", CUT))
        .collect();
    let [forged, moved] = [3, 4].map(|n| stored(1, NOV + n, 1, &[], "x", CUT));
    let lines: Vec<String> = good
        .iter()
        .map(line)
        .chain([
            with(&forged, "sig", json!("0".repeat(128))),
            with(&moved, "content", json!("y")),
            with(&stored(1, NOV + 5, 1, &[], "x", CUT), "kind", json!(70_000)),
            with(
                &stored(1, NOV + 6, 1, &[], "x", CUT),
                "created_at",
                json!(-1),
            ),
        ])
        .collect();
    let events = parquet(&here, &rows_of_events(&lines)).await;

    let (id, at) = (good[0].id(), NOV);
    let (id, one) = (id.as_str(), "wss://one.example");
    let (other, not_in) = (good[1].id(), "f".repeat(64));
    let forged = forged.id();
    let time = "2026-11-20 08:00:00.250";
    let sightings: Vec<Row<'_>> = vec![
        (id, at, 1, one, "req", "anon", time),
        (id, at, 1, "WSS://Two.Example:443/", "live", "auth", time),
        (&other, at + 1, 1, one, "import", "anon", time),
        ("zz", at, 1, one, "req", "anon", time),
        (id, at, 70_000, one, "req", "anon", time),
        (id, at, 1, one, "push", "anon", time),
        (id, at, 1, one, "req", "open", time),
        (id, at, 1, one, "req", "anon", "1969-12-31 23:59:59.999"),
        (id, at, 1, one, "req", "anon", "2026-12-24 12:00:00.000"),
        (id, at, 1, "ws://10.0.0.7", "req", "anon", time),
        (&not_in, at, 1, one, "req", "anon", time),
        (&forged, at + 3, 1, one, "req", "anon", time),
    ];
    let rows = parquet(&here, &rows_of_sightings(&sightings)).await;
    let folder = own_folder(
        &here,
        "mine",
        &[
            ("events/part-0000.parquet", events.clone(), 7),
            ("sightings/part-0000.parquet", rows, 12),
        ],
    );
    let (report, text) = here.import(&folder, None).await.unwrap();
    assert_eq!((report.ok, report.exit_code()), (false, 3));
    let by = |of: &[(&str, u64)]| -> BTreeMap<String, u64> {
        of.iter().map(|(why, n)| ((*why).to_owned(), *n)).collect()
    };
    let e = &report.events;
    assert_eq!((e.read, e.new, e.rejected), (7, 3, 4));
    assert_eq!(
        e.rejected_by,
        by(&[("bad_field", 2), ("bad_id", 1), ("bad_sig", 1)])
    );
    let s = &report.sightings;
    assert_eq!((s.read, s.left_out), (12, 9));
    let why = [
        ("bad_field", 2),
        ("bad_time", 2),
        ("no_event", 2),
        ("refused_url", 1),
        ("unknown_access", 1),
        ("unknown_method", 1),
    ];
    assert_eq!(s.left_out_by, by(&why));
    // the two relays of the first event and the one of the second; the third gets the placeholder relay
    assert_eq!((s.written, s.placeholder), (3, 1));
    let of_first = format!(
        "SELECT r.url || ' ' || s.method FROM sightings AS s FINAL \
         INNER JOIN (SELECT id, any(url) AS url FROM relays GROUP BY id) AS r ON r.id = s.relay WHERE s.id = unhex('{id}')"
    );
    assert_eq!(
        here.ch(&of_first).await,
        ["wss://one.example req", "wss://two.example live_auth"]
    );
    for line in [
        "! export:mine is import 1 · ",
        "\n  not ok    wrong rows were left out\n",
        "\n            9 left out:\n",
        "\n            2 of a time before 1970 or after the cut\n",
        "\n            1 of a URL that the URL rules refuse\n",
        "\n            2 of an event that is not stored\n",
        "\n            1 with an access that is none of anon, auth\n",
    ] {
        assert!(text.contains(line), "{line:?}: {text}");
    }
    let rejects = here.rejects(1);
    let of_events: Vec<(u64, &str)> = rejects[..4].iter().map(|r| (r.0, r.1.as_str())).collect();
    assert_eq!(
        of_events,
        [
            (4, "bad_sig"),
            (5, "bad_id"),
            (6, "bad_field"),
            (7, "bad_field")
        ]
    );
    // The numbers as the file has them, never cut to the size of a field.
    for (n, says) in [(2, "\"kind\":70000"), (3, "\"created_at\":-1")] {
        let raw = rejects[n].2.as_deref().unwrap();
        assert!(raw.contains(says), "{raw}");
    }
    let of_sightings: Vec<(u64, &str)> = rejects[4..].iter().map(|r| (r.0, r.1.as_str())).collect();
    assert_eq!(
        of_sightings,
        [
            (4, "bad_field"),
            (5, "bad_field"),
            (6, "unknown_method"),
            (7, "unknown_access"),
            (8, "bad_time"),
            (9, "bad_time"),
        ]
    );

    // With a table of relays, a URL that it does not have is a mistake of the folder that has a reason of its own; and a
    // table of which no row comes in never ends with `✓`, also when no row of it is wrong in itself.
    let relays = parquet(&here, "SELECT 'wss://three.example' AS url").await;
    for (name, url, why) in [
        ("listed", "wss://one.example", "unlisted_url"),
        ("local", "wss://127.0.0.1", "refused_url"),
    ] {
        let rows = rows_of_sightings(&[(id, at, 1, url, "req", "anon", time)]);
        let rows = parquet(&here, &rows).await;
        let events = parquet(&here, &rows_of_events(&lines[..1])).await;
        let mut files = vec![
            ("events/part-0000.parquet", events, 1),
            ("sightings/part-0000.parquet", rows, 1),
        ];
        if name == "listed" {
            files.push(("relays/part-0000.parquet", relays.clone(), 1));
        }
        let folder = own_folder(&here, name, &files);
        let (report, text) = here.import(&folder, None).await.unwrap();
        assert_eq!(report.sightings.left_out_by, by(&[(why, 1)]), "{text}");
        assert_eq!((report.events.rejected, report.exit_code()), (0, 3));
        let head = format!("! export:{name} is import ");
        assert!(text.contains(&head), "{text}");
        assert!(
            text.contains("\n  not ok    no sighting of it came in\n"),
            "{text}"
        );
        assert!(!text.contains("✓ export:"), "{text}");
    }
}

// Property: a Parquet file of a stranger that cannot be what its manifest says is refused before a number is taken, and
// the reason names the file and what is wrong with it: a column that is not there, one that holds other values, tags that
// are no lists of lists, a number of rows that lies, bytes that are no Parquet, rows that need more memory than an import
// gives a file. Source of truth: one change each to a file that is imported when it is whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parquet_file_from_a_stranger() {
    let here = Here::new().await;
    let whole = rows_of_events(&[line(&stored(1, NOV, 1, &[&["t", "x"]], "mine", CUT))]);
    let of = |select: &str| format!("SELECT {select} FROM ({whole})");
    let large = format!(
        "SELECT * REPLACE (repeat(toString(number), 200000) AS content) \
         FROM ({whole}) AS e CROSS JOIN numbers(100000, 850) AS n \
         SETTINGS max_block_size = 16, output_format_parquet_row_group_size = 128"
    );
    for (sql, rows, says) in [
        (of("* EXCEPT sig"), 1, "it has no column sig"),
        (
            of("* REPLACE (toString(kind) AS kind)"),
            1,
            "its column kind does not hold whole numbers",
        ),
        (
            of("* REPLACE (toFloat64(created_at) AS created_at)"),
            1,
            "its column created_at does not hold whole numbers",
        ),
        (
            of("* REPLACE (1 AS content)"),
            1,
            "its column content does not hold text",
        ),
        (
            of("* REPLACE (tags[1] AS tags)"),
            1,
            "its column tags does not hold lists of lists of text",
        ),
        (
            whole.clone(),
            2,
            "it has 1 rows, and the MANIFEST.json names 2",
        ),
        (
            large,
            850,
            "before compression, and an import reads files of at most",
        ),
    ] {
        let bytes = parquet(&here, &sql).await;
        let folder = own_folder(&here, "a", &[("events/part-0000.parquet", bytes, rows)]);
        let message = refused(here.import(&folder, None).await);
        assert!(
            message.contains(&format!("events/part-0000.parquet: {says}"))
                || rows == 850 && message.contains(says),
            "{says}: {message}"
        );
    }
    let mut cut = parquet(&here, &whole).await;
    cut.truncate(cut.len() - 9);
    for bytes in [cut, b"PAR1 no table PAR1".to_vec(), Vec::new()] {
        let folder = own_folder(&here, "a", &[("events/part-0000.parquet", bytes, 1)]);
        let message = refused(here.import(&folder, None).await);
        assert!(message.contains("it is no Parquet file"), "{message}");
    }
    assert_eq!(here.numbers().await, 0);
    let bytes = parquet(&here, &whole).await;
    let folder = own_folder(&here, "a", &[("events/part-0000.parquet", bytes, 1)]);
    assert!(here.import(&folder, None).await.unwrap().0.ok);
}

// Property: the relays that a folder brings enter in whole groups: a run that ends in the middle leaves each relay with
// its host and its first state, or no row of it; the same command goes on, and then each relay is there once. Another
// writer of one URL holds that group alone. Source of truth: 1,200 URLs made here, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_relays_enter_in_groups() {
    const N: u64 = 1_200;
    let here = Here::new().await;
    let e = stored(1, NOV, 1, &[], "on many relays", CUT);
    let events = parquet(&here, &rows_of_events(&[line(&e)])).await;
    let rows = format!(
        "SELECT '{}' AS id, {NOV} AS created_at, 1 AS kind, \
                concat('wss://r', leftPad(toString(number), 5, '0'), '.example') AS url, 'req' AS method, \
                'anon' AS access, toDateTime64('2026-11-20 08:00:00', 3, 'UTC') AS first_seen FROM numbers({N})",
        e.id()
    );
    let rows = parquet(&here, &rows).await;
    let folder = own_folder(
        &here,
        "many",
        &[
            ("events/part-0000.parquet", events, 1),
            ("sightings/part-0000.parquet", rows, N),
        ],
    );
    // A writer of the last URL, which is in the third group of 500.
    let mut writer = session(&here.db).await;
    let held = writer.transaction().await.unwrap();
    let last = bigbrotr_core::url::canonical(&format!("wss://r{:05}.example", N - 1)).unwrap();
    rows::lock(&held, &last).await.unwrap();
    let watcher = session(&here.db).await;
    let waits = async {
        let sql = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        while !watcher.query_one(sql, &[]).await.unwrap().get::<_, bool>(0) {}
    };
    let done = interrupt::until(waits, Box::pin(here.import(&folder, None))).await;
    assert!(done.is_none(), "the run ended with the URL held");
    // `whole`: with a host of its name and one row of its state.
    let count = "SELECT concat_ws('|', count(*), count(*) FILTER (WHERE h.name || '' = substr(r.url, 7) \
           AND (SELECT count(*) FROM relay_state_log AS l WHERE l.relay = r.id AND l.to_state = 'dormant') = 1)) \
         FROM relay AS r LEFT JOIN host AS h ON h.id = r.host WHERE r.network = 'clearnet'";
    assert_eq!(here.pg(count).await, ["1000|1000"]);

    held.rollback().await.unwrap();
    let (report, text) = here.import(&folder, None).await.unwrap();
    assert_eq!(here.pg(count).await, [format!("{N}|{N}")]);
    assert_eq!((report.import_id, report.relays.new), (1, N));
    assert_eq!((report.sightings.written, report.ok), (N, true));
    assert!(text.contains("\nrelays    1,200 rows\n"), "{text}");
}

// Property: a person who follows the guide page gets a folder that an import takes whole: the lines of DuckDB as they are
// printed, twice, over copies of the form that the page shows, keep each relay of each event with its first time, and the
// folder has nothing but `events`, `sightings` and the manifest. Source of truth: docs/guide/bring-your-own-data.md, and
// the copies written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smallest_foreign_folder() {
    if !fixture::has_duckdb() {
        return;
    }
    let page = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/guide/bring-your-own-data.md"
    );
    let page = std::fs::read_to_string(page).unwrap();
    let block = |of: &str| -> String {
        let start = format!("```{of}\n");
        let blocks: Vec<&str> = page.split(&start).skip(1).collect();
        assert_eq!(blocks.len(), 1, "one block of {of}");
        blocks[0].split("```").next().unwrap().to_owned()
    };
    let shown: Value = serde_json::from_str(block("json").lines().next().unwrap()).unwrap();

    let here = Here::new().await;
    let folder = here.file("mine");
    std::fs::create_dir(&folder).unwrap();
    let events: Vec<Stored> = [
        "plain",
        "quotes \" ' \\ and\nlines, é ✓",
        "",
        "a NUL \0 in the text",
    ]
    .into_iter()
    .zip(0..)
    .map(|(text, n)| stored(1, NOV + n, 1, &[&["t", "x", ""], &["e"]], text, CUT))
    .collect();
    let (one, two) = ("wss://one.example.com", "wss://two.example.com");
    let mut copies = Vec::new();
    let mut want = Vec::new();
    for (e, relays) in events
        .iter()
        .zip([vec![one, two], vec![one], vec![two], vec![two, one]])
    {
        for url in relays {
            // The second copy of the same relay is later: the first time counts.
            for seen in [json!(1_795_161_600.25), json!(1_795_161_700)] {
                let mut copy: Value = serde_json::from_str(&line(e)).unwrap();
                copy["relay"] = json!(url);
                copy["seen"] = seen;
                let keys = |v: &Value| -> BTreeSet<String> {
                    v.as_object().unwrap().keys().cloned().collect()
                };
                assert_eq!(keys(&copy), keys(&shown), "the line of the page");
                copies.push(copy.to_string());
            }
            want.push(format!("{} {url} req 1795161600250", e.id()));
        }
    }
    write_dump(&folder.join("copies.jsonl"), &copies);
    let make = here.file("make.sql");
    std::fs::write(&make, block("sql")).unwrap();
    for _ in 0..2 {
        let out = std::process::Command::new("duckdb")
            .arg("-no-agent")
            .current_dir(&folder)
            .stdin(std::fs::File::open(&make).unwrap())
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }
    let mut made: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    made.sort();
    assert_eq!(
        made,
        ["MANIFEST.json", "copies.jsonl", "events", "sightings"]
    );

    let (report, text) = here.import(&folder, None).await.unwrap();
    assert!(
        report.ok && text.contains("✓ export:My archive is import 1 · "),
        "{text}"
    );
    assert_eq!((report.events.new, report.relays.new), (4, 2));
    let sql = "SELECT concat(lower(hex(s.id)), ' ', r.url, ' ', s.method, ' ', \
                 toString(toUnixTimestamp64Milli(s.first_seen))) FROM sightings AS s FINAL \
               INNER JOIN (SELECT id, any(url) AS url FROM relays GROUP BY id) AS r ON r.id = s.relay";
    want.sort();
    assert_eq!(here.ch(sql).await, want);
    let contents = here.ch("SELECT content FROM events FINAL").await;
    let mut texts: Vec<&str> = events.iter().map(|e| e.event.content.as_str()).collect();
    texts.sort_unstable();
    assert_eq!(contents, texts);
}

fn events_of(n: u64) -> String {
    format!("{n} event{}", if n == 1 { "" } else { "s" })
}

// Property: the plan, the result and the report name the same rows that stay in the folder. The plan says what
// [collect.kinds] here does not keep, before anything is written, and the result how many events lost their content by it.
// Source of truth: the rows of each file of the folder, counted by ClickHouse, the rules of the test, and the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn says_what_stays() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let whole = manifest_of(&folder);
    let mut rows = BTreeMap::new();
    let mut statistics = false;
    for file in whole["files"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap();
        let Some(table) = path
            .split('/')
            .next()
            .filter(|_| path.ends_with(".parquet"))
        else {
            continue;
        };
        let bytes = std::fs::read(folder.join(path)).unwrap();
        let count = format!(
            "SELECT toString(count()) FROM format(Parquet, unhex('{}'))",
            hex::encode(bytes)
        );
        let count: u64 = lines(&there, &count).await[0].parse().unwrap();
        match table {
            "stats" => statistics |= count > 0,
            "events" | "requests" | "sightings" | "relays" => {}
            _ if count == 0 => {}
            table => *rows.entry(table.to_owned()).or_default() += count,
        }
    }
    assert!(
        rows.contains_key("sessions") && rows.contains_key("checks"),
        "{rows:?}"
    );

    let here = Here::new().await;
    let kind = |k| Selector::Kind(Kind(k));
    let policy = KindPolicy::new(
        &[(kind(1), Level::Lean), (kind(30_023), Level::Skip)],
        Level::Full,
    )
    .unwrap();
    let (report, text) = here
        .run_as(here.cmd(&folder, None), &policy, &mut |_| {})
        .await
        .unwrap();
    let views = true;
    assert_eq!(
        report.not_read,
        Some(NotRead {
            rows: rows.clone(),
            statistics,
            views
        })
    );
    // Each count of a `labelled` text, whose lines end between two words.
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let of = |table: &str, one: &str| match rows[table] {
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    };
    let stays = format!("stays in the folder: {}, ", of("sessions", "session"));
    let command = "to read them there: duckdb -init views.sql";
    for says in [
        stays.as_str(),
        &of("checks", "check"),
        "the statistics",
        command,
    ] {
        assert_eq!(flat.matches(says).count(), 2, "{says}: {text}");
    }

    // The events that came with a content, and stand here without it.
    let had = lines(
        &there,
        "SELECT lower(hex(id)) FROM events FINAL WHERE level = 'full' AND content_len > 0",
    )
    .await;
    let lost = here
        .ch("SELECT lower(hex(id)) FROM events FINAL WHERE level != 'full'")
        .await;
    let lost = n(lost.iter().filter(|id| had.contains(id)).count());
    let done = &report.events;
    assert!(lost > 0 && done.skipped > 0, "{done:?}");
    assert_eq!(done.without_content, lost);
    let rule = "levels [collect.kinds] here keeps no content of kinds 1; no event of kinds 30023";
    let did = format!(
        "levels {} came with a content that [collect.kinds] here does not keep",
        events_of(lost)
    );
    for says in [rule, &did] {
        assert_eq!(flat.matches(says).count(), 1, "{says}: {text}");
    }
}

// Property: `--again` after the end of a run keeps its report and its file of rejects, and writes its own beside them;
// one event over `max_event_size` alone leaves the end `✓` and exit 0, and is counted. Source of truth:
// docs/spec/cli.md#import, "The report", and the bytes of the first two files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn again_keeps_the_first_report() {
    let here = Here::new().await;
    let large = "x".repeat(usize::try_from(MAX_EVENT).unwrap());
    let mut lines: Vec<String> = ["a", large.as_str()]
        .map(|text| line(&stored(1, NOV, 1, &[], text, CUT)))
        .to_vec();
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &lines);
    let (report, text) = here.import(&dump, Some("large")).await.unwrap();
    let e = &report.events;
    assert_eq!((e.read, e.new, e.too_large, e.rejected), (2, 1, 1, 0));
    assert_eq!((report.ok, report.exit_code()), (true, 0));
    assert!(
        text.contains("\nevents    2 lines\ncounts    the sightings of this import\n✓ jsonl:large is import 1 · "),
        "{text}"
    );
    assert!(
        text.contains("\n  too large 1 over max_event_size here: not stored\n"),
        "{text}"
    );

    lines.push("no event".to_owned());
    write_dump(&dump, &lines);
    let first = here.import(&dump, Some("wrong")).await.unwrap().0;
    assert_eq!(
        (first.import_id, first.report.as_str()),
        (2, "imports/2.json")
    );
    let read = |name: &str| std::fs::read(here.file(name)).unwrap();
    let before = [read("imports/2.json"), read("rejects/2.jsonl")];
    let again = ImportCmd {
        again: true,
        ..here.cmd(&dump, Some("wrong"))
    };
    let policy = KindPolicy::all(Level::Full);
    let (second, _) = here.run_as(again, &policy, &mut |_| {}).await.unwrap();
    assert_eq!(
        (
            second.import_id,
            second.report.as_str(),
            second.rejects.as_deref()
        ),
        (2, "imports/2.2.json", Some("rejects/2.2.jsonl"))
    );
    assert_eq!([read("imports/2.json"), read("rejects/2.jsonl")], before);
    let written: Report = serde_json::from_slice(&read("imports/2.2.json")).unwrap();
    assert_eq!(written, second);
    assert_eq!(read("rejects/2.2.jsonl"), before[1]);
}

// Property: Ctrl-C between two blocks or within one leaves whole blocks; the same command goes on with the same number
// after the last whole block, and then the record, the counts and the file of rejects are those of a run with no stop. A source that changed is another import. Source of truth: a second installation that read the same dump
// at once, and the folder likewise.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goes_on_after_a_stop() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let policy = KindPolicy::all(Level::Full);
    let at_once = Here::new().await;
    let (whole, _) = at_once.import(&folder, None).await.unwrap();
    let here = Here::new().await;
    let sql = [EVENTS, SIGHTINGS, REGISTRY];
    let state = async |h: &Here| [h.ch(sql[0]).await, h.ch(sql[1]).await, h.pg(sql[2]).await];

    // Each run ends at one more line of progress, until one comes to its end.
    let mut stops = 0;
    let report = loop {
        match here.stopped_at(stops + 1, here.cmd(&folder, None)).await {
            Some(report) => break report,
            None => stops += 1,
        }
    };
    assert!(stops >= 3, "{stops}");
    assert_eq!(state(&here).await, state(&at_once).await);
    let same = Report {
        started_ms: whole.started_ms,
        ended_ms: whole.ended_ms,
        ..report.clone()
    };
    assert_eq!(same, whole);
    assert_eq!(here.pg("SELECT writer FROM open_epoch").await, [""; 0]);
    assert_eq!(here.numbers().await, 1);

    // Ctrl-C while the block of a dump waits for its `batch` row, with its bodies stored: the block ends first.
    let here = Here::new().await;
    let events: Vec<String> = (100..103)
        .map(|at| line(&stored(1, NOV + at, 1, &[], "a line", CUT)))
        .collect();
    let dump = here.file("stopped.jsonl");
    write_dump(&dump, &events);
    let holder = session(&here.db).await;
    hold(&holder, "batch").await;
    let (block, ended) = tokio::sync::oneshot::channel::<()>();
    let free = async {
        ended.await.unwrap();
        holder.batch_execute("COMMIT").await.unwrap();
        std::future::pending::<()>().await;
    };
    let watcher = session(&here.db).await;
    let stop = here
        .writing
        .stop(waiting(&watcher, "batch"), || block.send(()).unwrap(), free);
    let mut said = |_: &Said<'_>| {};
    let run = Box::pin(here.run_as(here.cmd(&dump, Some("x")), &policy, &mut said));
    assert!(interrupt::until(stop, run).await.is_none());
    let job = "SELECT concat_ws('|', state, checkpoint->'events'->>'read') FROM job WHERE name = 'import:1'";
    assert_eq!(here.pg(job).await, ["running|3"]);
    let (report, _) = here.import(&dump, Some("x")).await.unwrap();
    assert_eq!(
        (report.import_id, report.events),
        (
            1,
            Events {
                read: 3,
                new: 3,
                ..Events::default()
            }
        )
    );
    assert_eq!(
        here.ch("SELECT toString(count()) FROM events FINAL").await,
        ["3"]
    );

    // A file that grew, and the same file under another name, are other sources.
    let e = |at| line(&stored(1, NOV + at, 1, &[], "a line", CUT));
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &[e(1), "{}".to_owned()]);
    let (first, _) = here.import(&dump, Some("x")).await.unwrap();
    write_dump(&dump, &[e(1), "{}".to_owned(), e(2)]);
    let (second, _) = here.import(&dump, Some("x")).await.unwrap();
    let (named, _) = here.import(&dump, Some("y")).await.unwrap();
    assert_eq!(
        [&first, &second, &named].map(|r| (r.import_id, r.events.new, r.events.known)),
        [(2, 1, 0), (3, 1, 1), (4, 0, 2)]
    );
    // The repeat of a run with a rejected line says it again, and exits as the run did.
    let (repeat, text) = here.import(&dump, Some("y")).await.unwrap();
    assert_eq!((repeat.exit_code(), &repeat), (3, &named));
    assert!(
        text.starts_with("! nothing to do: this file (sha256 "),
        "{text}"
    );

    // `--again` with a level that reads no signature rejects nothing; the rejects of the run before stay.
    let mut forged = stored(1, NOV + 9, 1, &[], "forged", CUT);
    forged.event.sig[0] ^= 1;
    write_dump(&dump, &[line(&forged)]);
    let (first, _) = here.import(&dump, Some("x")).await.unwrap();
    assert_eq!((first.exit_code(), here.rejects(5).len()), (3, 1));
    let again = ImportCmd {
        again: true,
        ..here.cmd(&dump, Some("x"))
    };
    let skips = KindPolicy::all(Level::Skip);
    let (again, _) = here.run_as(again, &skips, &mut |_| {}).await.unwrap();
    assert_eq!(
        (again.import_id, again.events.skipped, again.rejects),
        (5, 1, None)
    );
    assert_eq!(here.rejects(5).len(), 1);
    assert!(!here.file("rejects/5.2.jsonl").exists());
    here.db.known_by_the_rule().await;
}

// Property: the `imports` row of a run names each kind of which the run stores an event at `meta`, before the first
// such event is in the record. A stop between two blocks leaves the name there, and the run that goes on keeps it to
// its end. A run with no row at `meta` names none, also when its source has one that the record holds in full.
// `--again` adds the kinds that it stores at `meta` then, and what is not known of a run from before this list stays
// unknown. Source of truth: docs/spec/data.md#import-meta-kinds, the levels of the rows written here, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn meta_kinds_before_rows() {
    let of = |at, kind| stored(1, at, kind, &[], "text", CUT);
    let here = Here::new().await;
    let at_meta =
        "SELECT toString(arraySort(groupUniqArray(kind))) FROM events FINAL WHERE level = 'meta'";
    let named = async |n: u16| {
        let row = "SELECT concat(toString(arraySort(meta_kinds)), if(toUnixTimestamp64Milli(ended) = 0, '', ' ended'))";
        here.ch(&format!("{row} FROM imports FINAL WHERE id = {n}"))
            .await
    };

    // The first block, a file of October, waits for its number, which it takes before its first row: its kind is there,
    // and no event. The kind of the next block comes with that block.
    let (_first, first) = folder_of(&[
        (of(OCT, 7).at_meta(&[]), 1),
        (of(NOV, 6), 1),
        (of(NOV + 1, 1).at_meta(&[]), 1),
    ])
    .await;
    let (holder, watcher) = tokio::join!(session(&here.db), session(&here.db));
    let mut is_held = false;
    let mut said = |line: &Said<'_>| {
        if matches!(line, Said::Progress { .. }) && !is_held {
            is_held = true;
            let held = hold(&holder, "open_epoch");
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(held));
        }
    };
    let policy = KindPolicy::all(Level::Full);
    let import = Box::pin(here.run_as(here.cmd(&first, None), &policy, &mut said));
    let looked = async {
        waiting(&watcher, "open_epoch").await;
        let events = here.ch("SELECT toString(count()) FROM events").await;
        let seen = (named(1).await, events);
        holder.batch_execute("COMMIT").await.unwrap();
        seen
    };
    let (report, seen) = tokio::join!(import, looked);
    assert_eq!(seen, (vec!["[7]".to_owned()], vec!["0".to_owned()]));
    assert_eq!(report.unwrap().0.import_id, 1);
    assert_eq!(named(1).await, ["[1,7] ended"]);
    assert_eq!(here.ch(at_meta).await, ["[1,7]"]);

    let (_second, second) =
        folder_of(&[(of(NOV + 2, 5).at_meta(&[]), 1), (of(NOV + 3, 6), 1)]).await;
    assert!(here.stopped_at(2, here.cmd(&second, None)).await.is_none());
    assert_eq!(here.ch(at_meta).await, ["[1,5,7]"]);
    assert_eq!(named(2).await, ["[5]"]);
    let (report, _) = here.import(&second, None).await.unwrap();
    assert_eq!((report.import_id, report.events.new), (2, 2));
    assert_eq!(named(2).await, ["[5] ended"]);

    // the event of the folder at `meta` is in the record in full
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &[line(&of(NOV + 4, 6)), line(&of(NOV + 5, 7))]);
    here.import(&dump, Some("dump")).await.unwrap();
    let (_third, third) = folder_of(&[(of(NOV + 4, 6).at_meta(&[]), 1)]).await;
    let (report, _) = here.import(&third, None).await.unwrap();
    assert_eq!((report.events.known, report.import_id), (1, 4));
    for n in [3, 4] {
        assert_eq!(named(n).await, ["[] ended"], "import {n}");
    }

    let again = async || {
        exec(&here.db, "TRUNCATE TABLE events").await;
        let again = ImportCmd {
            again: true,
            ..here.cmd(&dump, Some("dump"))
        };
        let kinds = [(Selector::Kind(Kind(7)), Level::Meta)];
        let policy = KindPolicy::new(&kinds, Level::Full).unwrap();
        here.run_as(again, &policy, &mut |_| {}).await.unwrap();
        named(3).await
    };
    assert_eq!(again().await, ["[7] ended"]);
    let columns = "id, job, source, format, relay, alias_map, started, ended, events, sightings, \
                   not_verifiable, rejected";
    exec(
        &here.db,
        &format!(
            "INSERT INTO imports ({columns}) SELECT {columns} FROM imports FINAL WHERE id = 3"
        ),
    )
    .await;
    assert_eq!(named(3).await, ["[NULL] ended"]);
    assert_eq!(again().await, ["[7,NULL] ended"]);
}

// Property (#2774): PostgreSQL ends every session of an import in the middle, as it does when the kernel kills one of its
// processes. The command ends with an error that says how to go on, and the same command, a new process with new
// sessions, goes on after the last whole block, at whichever line of progress the sessions went. The record and the
// registry are then those of a run that lost none, no epoch number stays open, and it is one import. Source of truth: a
// second installation that read the same folder at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goes_on_after_postgres_ends_its_sessions() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let policy = KindPolicy::all(Level::Full);
    let at_once = Here::new().await;
    at_once.import(&folder, None).await.unwrap();
    let here = Here::new().await;
    let pg = session(&here.db).await;
    let ends = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                WHERE datname = current_database() AND pid <> pg_backend_pid()";

    let mut lost = 0;
    loop {
        let (reached, at) = tokio::sync::oneshot::channel();
        let (mut reached, mut left) = (Some(reached), lost + 1);
        let mut said = |line: Said<'_>| {
            if matches!(line, Said::Progress { .. }) && left > 0 {
                left -= 1;
                if left == 0 {
                    _ = reached.take().unwrap().send(());
                }
            }
        };
        let store = here.db.store_as("bigbrotr").await;
        let url = here.db.postgres_url();
        let run = Run {
            job: Job {
                store: &store,
                postgres_url: &url,
                disk_free_min: DiskFreeMin::Bytes(1),
                turns: None,
            },
            policy: &policy,
            max_event_size: MAX_EVENT,
            home: &here.dir.join(""),
            command: "bigbrotr import ./it",
            now_ms: NOON,
            writing: &here.writing,
        };
        let import = Box::pin(here.cmd(&folder, None).run(run, &mut said));
        let killer = async {
            if at.await.is_ok() {
                pg.batch_execute(ends).await.unwrap();
            }
            std::future::pending::<()>().await;
        };
        let done = tokio::select! {
            done = import => done,
            () = killer => unreachable!(),
        };
        let Err(e) = done else { break };
        let said = e.to_string();
        assert!(said.contains("import 1 stopped: "), "{lost}: {said}");
        lost += 1;
    }
    assert!(lost >= 2, "{lost}");

    for sql in [EVENTS, SIGHTINGS] {
        assert_eq!(here.ch(sql).await, at_once.ch(sql).await);
    }
    let read = async |sql: &str| -> Vec<String> {
        let rows = pg.query(sql, &[]).await.unwrap();
        let mut rows: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
        rows.sort();
        rows
    };
    assert_eq!(read(REGISTRY).await, at_once.pg(REGISTRY).await);
    assert_eq!(read("SELECT writer FROM open_epoch").await, [""; 0]);
    assert_eq!(read("SELECT last_value::text FROM import_id").await, ["1"]);
}

// Property: a run of `--again` that was stopped goes on as any other: the same command reads the rows after the last
// whole block alone, and its counts are those of a run with no stop. After its end, `--again` starts at the first row
// again. The number of stored events (`seen::stored`) is that of the record after each reading. Source of truth:
// docs/spec/cli.md#import, "A stop and a repeat", the counts of a run with no stop, and the ids in `events`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn again_goes_on_after_a_stop() {
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let here = Here::new().await;
    let again = || ImportCmd {
        again: true,
        ..here.cmd(&folder, None)
    };
    let policy = KindPolicy::all(Level::Full);
    // The report, and the rows that an earlier process read.
    let run = async || {
        let mut read = None;
        let mut said = |line: &Said<'_>| {
            if let Said::Plan(plan) = line {
                read = Some(plan.read);
            }
        };
        let (report, _) = here.run_as(again(), &policy, &mut said).await.unwrap();
        (report, read.unwrap())
    };
    let (first, _) = here.import(&folder, None).await.unwrap();
    let (whole, read) = run().await;
    assert_eq!((whole.events.known, read), (first.events.read, 0));
    let ids: u64 = here.ch("SELECT toString(uniqExact(id)) FROM events").await[0]
        .parse()
        .unwrap();
    let is_the_record = async || {
        let stored = seen::stored(here.db.postgres()).await.unwrap();
        assert_eq!(stored, Some(ids));
    };
    is_the_record().await;

    // The lines of progress of a small folder: the relays, the events, the sightings.
    for nth in [2, 3] {
        assert_eq!(here.stopped_at(nth, again()).await, None);
        // The rows of the runs before it are `done`.
        let job = "SELECT concat_ws('|', state, checkpoint->'events'->>'read') FROM job WHERE state <> 'done'";
        let all = whole.events.read;
        assert_eq!(here.pg(job).await, [format!("running|{all}")]);
        let (report, read) = run().await;
        assert_eq!(
            (report.import_id, read, &report.events, &report.sightings),
            (1, all, &whole.events, &whole.sightings)
        );
        is_the_record().await;
    }
    assert_eq!(run().await.1, 0);
    is_the_record().await;
    here.db.known_by_the_rule().await;
}

// Property: a stop at the start of a run, before its first block, keeps the number of its source, for a new source and
// for `--again`: the next command goes on under it, and the record has each sighting once. Source of truth:
// docs/spec/cli.md#import, "A stop and a repeat", and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_at_the_start() {
    let here = Here::new().await;
    let policy = KindPolicy::all(Level::Full);
    let events: Vec<String> = (1..=3)
        .map(|at| line(&stored(1, NOV + at, 1, &[], "a line", CUT)))
        .collect();
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &events);
    let (holder, watcher) = (session(&here.db).await, session(&here.db).await);
    for again in [false, true] {
        // A run frees the open numbers of its earlier process before it reads a row.
        hold(&holder, "open_epoch").await;
        let cmd = ImportCmd {
            again,
            ..here.cmd(&dump, Some("x"))
        };
        let mut said = |_: &Said<'_>| {};
        let run = Box::pin(here.run_as(cmd, &policy, &mut said));
        let stopped = interrupt::until(waiting(&watcher, "open_epoch"), run).await;
        assert!(stopped.is_none());
        holder.batch_execute("COMMIT").await.unwrap();

        let (report, _) = here.import(&dump, Some("x")).await.unwrap();
        assert_eq!(
            (
                report.import_id,
                report.events.read,
                report.sightings.written
            ),
            (1, 3, 3),
            "{again}"
        );
        assert_eq!(here.numbers().await, 1, "{again}");
        assert_eq!(
            here.ch("SELECT toString((src, count())) FROM sightings FINAL GROUP BY src")
                .await,
            ["(1,3)"],
            "{again}"
        );
    }
}

/// The rows of each locator but their insert day, in the order of `LOCATORS`.
async fn locators(here: &Here) -> [Vec<String>; 4] {
    let mut rows = LOCATORS.map(|_| Vec::new());
    for (rows, locator) in rows.iter_mut().zip(LOCATORS) {
        let table = locator.as_str();
        let sql = format!("SELECT hex(toString(tuple(* EXCEPT (ins)))) FROM {table} FINAL");
        *rows = here.ch(&sql).await;
    }
    rows
}

// Property (fault injection, #2604): a second Ctrl-C while ClickHouse writes the bodies of a block leaves them with no
// locator row, and the same command finds them known. The number of that block is released by that command, or by a tick
// of maintain before it: from then on a lookup by id says that the index is incomplete, not that the event is not there,
// and once maintain has rebuilt the marked days each locator has the rows of a run with no stop. Source of truth:
// docs/spec/data.md#import, a second installation that read the same file at once, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_ctrl_c_keeps_the_locators() {
    let root = stored(1, NOV + 1, 1, &[], "root", CUT);
    let cites: &[&[&str]] = &[&["e", &root.id()]];
    let events = [
        line(&root),
        line(&stored(2, NOV + 2, 1, cites, "a reply", CUT)),
        line(&stored(3, NOV + 3, 7, cites, "+", CUT)),
    ];
    let dump_in = |here: &Here| {
        let dump = here.file("x.jsonl");
        write_dump(&dump, &events);
        dump
    };
    let at_once = Here::new().await;
    at_once.import(&dump_in(&at_once), Some("x")).await.unwrap();
    let whole = locators(&at_once).await;
    assert!(whole.iter().all(|rows| !rows.is_empty()));

    let policy = KindPolicy::all(Level::Full);
    let id = Input::Hex(EventId(root.event.id.0));
    for tick_before in [false, true] {
        let here = Here::new().await;
        let dump = dump_in(&here);
        // The insert of the bodies waits on a lock of this test: a view of `events` writes into the locked table.
        let (holder, watcher) = (session(&here.db).await, session(&here.db).await);
        let make = "CREATE TABLE hold (n integer)";
        holder.batch_execute(make).await.unwrap();
        hold(&holder, "hold").await;
        let pg: tokio_postgres::Config = here.db.postgres_url().parse().unwrap();
        let password = String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap();
        let (name, user) = (here.db.name(), pg.get_user().unwrap());
        for sql in [
            format!(
                "CREATE TABLE hold (n Int32) \
                 ENGINE = PostgreSQL('postgres:5432', '{name}', 'hold', '{user}', '{password}')"
            ),
            "CREATE MATERIALIZED VIEW held TO hold AS SELECT 1 AS n FROM events".to_owned(),
        ] {
            exec(&here.db, &sql).await;
        }
        let mut waits = false;
        let held = waiting(&watcher, "hold");
        let twice = here.writing.stop(held, || waits = true, async {});
        let mut said = |_: &Said<'_>| {};
        let run = Box::pin(here.run_as(here.cmd(&dump, Some("x")), &policy, &mut said));
        assert!(interrupt::until(twice, run).await.is_none());
        assert!(waits);
        holder.batch_execute("COMMIT").await.unwrap();
        let store = here.db.store();
        while !store.import_stopped(NonZeroU16::MIN).await.unwrap() {}
        exec(&here.db, "DROP VIEW held").await;
        assert_eq!(locators(&here).await.concat(), [""; 0]);

        if tick_before {
            let freed = store.free_stopped_writers(SystemTime::now()).await.unwrap();
            assert!(matches!(freed[..], [(_, Ok(1))]), "{freed:?}");
        }
        let (report, _) = here.import(&dump, Some("x")).await.unwrap();
        assert_eq!((report.events.new, report.events.known), (0, 3));
        let missed = lookup::event(store, &id, None, NOON).await;
        assert!(
            matches!(missed, Err(LookupError::IndexIncomplete(_))),
            "{missed:?}"
        );

        let rebuilt = repair::rebuild_marked_with(store, None, Hooks::default()).await;
        assert_eq!(rebuilt.unwrap().len(), LOCATORS.len());
        assert_eq!(locators(&here).await, whole);
        assert!(lookup::event(store, &id, None, NOON).await.is_ok());
        here.db.known_by_the_rule().await;
    }
}

/// The export of `events`, each with its relay of `RELAYS`, 8, the relay `import:observatory`, or 9, an address that the URL
/// rules refuse; 0: it has no sighting.
pub(crate) async fn folder_of(events: &[(Stored, u32)]) -> (Dir, PathBuf) {
    let there = fixture::empty().await;
    name_placeholder(&there).await;
    exec(
        &there,
        "INSERT INTO relays VALUES (8, 'import:observatory', 'import', 0, 1, 0, 0, 'import:1'), \
         (9, 'wss://user@h.example/', 'clearnet', 1, 1, 0, 0, 'seed')",
    )
    .await;
    let dir = Dir::new(&there);
    let copies: Vec<Stored> = events.iter().map(|(e, _)| e.clone()).collect();
    put_events(&there, &copies).await;
    let seen: Vec<(&Stored, fixture::Seen)> = events
        .iter()
        .filter(|(_, relay)| *relay > 0)
        .map(|(e, relay)| {
            (
                e,
                seen_on(*relay, if *relay == 8 { "import" } else { "req" }),
            )
        })
        .collect();
    put_sightings(&there, &seen).await;
    close_day(&there, CUT).await;
    let folder = exported(&there, &dir).await;
    (dir, folder)
}

fn seen_on(relay: u32, method: &'static str) -> fixture::Seen {
    fixture::Seen {
        relay,
        method,
        src: 0,
        at: i64::from(CUT) * 86_400_000,
        ins: CUT,
    }
}

// Property: `written` and `placeholder` of a folder are the sightings that the record holds with `src` = N, those of the
// folder and those that the import gave to an event with none of its own or of collect; so also when two files of the
// folder hold the same rows, and after `--again`, when the folder has sightings on `import:observatory` itself and an event
// got a live sighting between the two runs. The `imports` row has their sum. Source of truth: the rows written here, and
// SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sightings_of_a_folder() {
    let here = Here::new().await;
    let of = |at: u64, relay| (stored(1, NOV + at, 1, &[], "text", CUT), relay);
    let counts = |read, written, placeholder| Sightings {
        read,
        written,
        placeholder,
        ..Sightings::default()
    };
    let row = async |n: u16| {
        let sql = format!(
            "SELECT toString((relay > 0, sightings, (SELECT count() FROM sightings FINAL WHERE src = {n}))) \
             FROM imports FINAL WHERE id = {n}"
        );
        here.ch(&sql).await
    };

    // Each file of events and of sightings twice, as no export writes them.
    let (_dir, folder) = folder_of(&[of(1, 1), of(2, 0), of(3, 0), of(4, 0), of(5, 0)]).await;
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap();
    let mut twice = Vec::new();
    for file in manifest["files"].as_array().unwrap() {
        let path = file["path"].as_str().unwrap();
        twice.push(file.clone());
        if path.starts_with("events/") || path.starts_with("sightings/") {
            let second = path.replace("part-0000", "part-0001");
            assert_ne!(second, path);
            std::fs::copy(folder.join(path), folder.join(&second)).unwrap();
            let mut file = file.clone();
            file["path"] = json!(second);
            twice.push(file);
        }
    }
    manifest["files"] = Value::Array(twice);
    for table in ["events", "sightings"] {
        let rows = &mut manifest["tables"][table]["rows"];
        *rows = json!(rows.as_u64().unwrap() * 2);
    }
    tell(&folder, &manifest);
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!((report.events.new, report.events.known), (5, 5));
    assert_eq!(report.sightings, counts(2, 1, 4));
    assert_eq!(row(1).await, ["(1,5,5)"]);

    let events = [
        of(11, 1),
        of(12, 8),
        of(13, 8),
        of(14, 0),
        of(15, 0),
        of(16, 0),
    ];
    let (_dir, folder) = folder_of(&events).await;
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(report.sightings, counts(3, 3, 3));
    let live: Vec<(&Stored, fixture::Seen)> = events[3..]
        .iter()
        .map(|(e, _)| (e, seen_on(1, "live")))
        .collect();
    put_sightings(&here.db, &live).await;
    let again = ImportCmd {
        again: true,
        ..here.cmd(&folder, None)
    };
    let policy = KindPolicy::all(Level::Full);
    let (again, _) = here.run_as(again, &policy, &mut |_| {}).await.unwrap();
    assert_eq!((again.import_id, &again.sightings), (2, &report.sightings));
    assert_eq!(row(2).await, ["(1,6,6)"]);
}

// Property: a folder of three files of sightings, each with a relay that the record does not know, writes `hosts` and
// `relays` in one insert each, before its first sighting. Source of truth: the numbers of the blocks in the parts of
// ClickHouse, one for each insert, which a merge keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relays_of_a_folder_are_copied_once() {
    let here = Here::new().await;
    let inserts = async || {
        let sql = "SELECT toString((name, ifNull((SELECT max(max_block_number) FROM system.parts \
                   WHERE database = currentDatabase() AND table = t.name), 0))) FROM system.tables AS t \
                   WHERE database = currentDatabase() AND name IN ('hosts', 'relays') ORDER BY name";
        here.ch(sql).await
    };
    let before = inserts().await;
    let of = |at: u64, relay| (stored(1, at, 1, &[], "text", CUT), relay);
    let (_dir, folder) = folder_of(&[of(NOV, 1), of(OCT, 2), of(OCT - 40 * 86_400, 3)]).await;
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap();
    let files = manifest["files"].as_array().unwrap().iter();
    let sightings = files.filter(|f| f["path"].as_str().unwrap().starts_with("sightings/"));
    assert_eq!(sightings.count(), 3);
    let (report, _) = here.import(&folder, None).await.unwrap();
    assert_eq!(report.sightings.written, 3);
    assert_eq!(before, ["('hosts',0)", "('relays',0)"]);
    assert_eq!(inserts().await, ["('hosts',1)", "('relays',1)"]);
}

// Property: `row` of a rejected row of a folder is its number in the file, from 1, also in a file of several blocks of
// the engine, in one row group as `export` writes it and in many. Source of truth: each false row holds its own number
// in the place of its id, and the order that the file was written in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_number_of_a_rejected_row() {
    const ROWS: u64 = 300_000;
    let (there, dir) = origin().await;
    let folder = exported(&there, &dir).await;
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(folder.join("MANIFEST.json")).unwrap()).unwrap();
    let here = Here::new().await;
    let files: Vec<(usize, u64)> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, f)| f["path"].as_str().unwrap().starts_with("events/"))
        .map(|(n, f)| (n, f["rows"].as_u64().unwrap()))
        .take(2)
        .collect();
    let mut expected = Vec::new();
    for ((n, before), group) in files.into_iter().zip([ROWS, 20_000]) {
        // Each other row is of a skip kind, so the import stores none.
        let sql = format!(
            "SELECT if(number % 1000 = 999, concat('row ', toString(number + 1)), leftPad(lower(hex(number)), 64, '0')) AS id, \
               repeat('00', 32) AS pubkey, 9::UInt16 AS kind, {NOV}::UInt64 AS created_at, \
               []::Array(Array(String)) AS tags, NULL::Nullable(String) AS content, repeat('00', 64)::Nullable(String) AS sig, \
               'meta' AS level, 0::UInt32 AS received_bytes FROM numbers({ROWS}) ORDER BY number \
             SETTINGS output_format_parquet_row_group_size = {group}, output_format_parquet_parallel_encoding = 0"
        );
        let query = here.db.store().job_query(&sql, "test").unwrap();
        let bytes = query
            .fetch_bytes("Parquet")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        exchange(&folder, &mut manifest, n, &bytes);
        manifest["files"][n]["rows"] = json!(ROWS);
        let rows = &mut manifest["tables"]["events"]["rows"];
        *rows = json!(rows.as_u64().unwrap() - before + ROWS);
        let path = manifest["files"][n]["path"].as_str().unwrap().to_owned();
        expected.extend(
            (1..=ROWS / 1000).map(|k| (path.clone(), k * 1000, format!("row {}", k * 1000))),
        );
    }
    assert_eq!(expected.len(), 600);
    tell(&folder, &manifest);
    let (report, _) = here
        .run_as(here.cmd(&folder, None), &levels(), &mut |_| {})
        .await
        .unwrap();
    assert_eq!(report.events.rejected, 600);
    let rejects: Vec<(String, u64, String)> = std::fs::read_to_string(here.file("rejects/1.jsonl"))
        .unwrap()
        .lines()
        .map(|l| {
            let line: Value = serde_json::from_str(l).unwrap();
            let raw: Value = serde_json::from_str(line["raw"].as_str().unwrap()).unwrap();
            (
                line["file"].as_str().unwrap().to_owned(),
                line["row"].as_u64().unwrap(),
                raw["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let wrong: Vec<_> = rejects
        .iter()
        .zip(&expected)
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(
        (rejects.len(), wrong.first()),
        (600, None),
        "{} wrong",
        wrong.len()
    );
}

// Property: an event that comes again in a later block of a dump has one sighting in the record and in the count of the
// report and of the `imports` row; each copy after the first is known. Source of truth: the lines written here, more
// than a block holds, and SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_in_two_blocks() {
    let here = Here::new().await;
    let e = |at| line(&stored(1, NOV + at, 1, &[], "a line", CUT));
    let mut lines = vec![e(1), e(1), e(2)];
    lines.resize(250_000, "{}".to_owned());
    lines.extend([e(1), e(3), e(3)]);
    let dump = here.file("dump.jsonl");
    write_dump(&dump, &lines);
    let (report, _) = here.import(&dump, Some("x")).await.unwrap();
    let blocks = "SELECT count(*)::text FROM batch WHERE writer = 'import:1'";
    assert_eq!(here.pg(blocks).await, ["2"]);
    assert_eq!((report.events.new, report.events.known), (3, 3));
    assert_eq!(report.sightings.written, 3);
    for sql in [
        "SELECT toString(count()) FROM sightings FINAL WHERE src = 1",
        "SELECT toString(sightings) FROM imports FINAL",
    ] {
        assert_eq!(here.ch(sql).await, ["3"], "{sql}");
    }
    here.db.known_by_the_rule().await;
}

// Property: the plan, the progress and the result of an import are the lines of the examples of docs/spec/cli.md#import,
// each at most 80 columns, also with ten digits for the rows and six for the relays. Source of truth: that page, for
// the numbers written here.
#[test]
fn prints_the_examples() {
    let millis = |h: i64, min: i64, s: i64| ((h * 60 + min) * 60 + s) * 1000;
    // 2027-05-13T00:00:00Z
    let started_ms = 1_810_166_400_000;
    let stop = Stop::safe("the same command goes on and writes only missing rows");
    let relays = Relays {
        new: 2_071,
        known: 239,
        ..Relays::default()
    };
    let not_read = NotRead {
        rows: [
            ("sessions", 5_120_004),
            ("transitions", 1_204_331),
            ("retention", 41_876),
            ("samples", 903_220),
            ("checks", 10_442_871),
        ]
        .map(|(name, rows)| (name.to_owned(), rows))
        .into(),
        statistics: true,
        views: true,
    };
    let folder = Plan {
        import_id: 1,
        what: What::Folder {
            bytes: 27_000_000_000,
            made_by: "observatory".to_owned(),
            written_by: Some("0.4.0 (3f9c2ab)".to_owned()),
            signed_by: Some(NPUB.to_owned()),
            events: 41_220_318,
            sightings: 402_881_940,
            undated: false,
            relays: relays.clone(),
            conflicts: 2,
            not_read: not_read.clone(),
        },
        record: 25_700_000_000,
        beside: 4_822_777_206,
        free: 2_310_000_000_000,
        read: 0,
        lowered: None,
        stop: stop.clone(),
    };
    let of_folder = Report {
        format: ReportFormat::V1,
        ok: true,
        import_id: 1,
        name: "export:observatory".to_owned(),
        sha256: format!("7d1e{}09c2", "0".repeat(56)),
        source: None,
        signed: true,
        report: "imports/1.json".to_owned(),
        started_ms,
        ended_ms: started_ms + millis(2, 51, 0),
        stop: stop.clone(),
        events: Events {
            read: 41_220_318,
            new: 41_220_318,
            not_verifiable: 1_904_227,
            ..Events::default()
        },
        sightings: Sightings {
            written: 402_881_940,
            ..Sightings::default()
        },
        relays,
        conflicts: Vec::new(),
        manifest: Some(ManifestRows {
            events: 41_220_318,
            sightings: 402_881_940,
        }),
        rejects: None,
        rejects_full: false,
        not_read: Some(not_read),
    };
    let lowered =
        "[collect.kinds] here keeps no content of kinds 4, 13, 1059; no event of kinds 30078";
    let file = Plan {
        import_id: 2,
        what: What::File {
            name: "archive-2024.jsonl.zst".to_owned(),
            bytes: 2_100_000_000,
            packed: true,
            source: "archive-2024".to_owned(),
        },
        record: 2_100_000_000,
        beside: 674_999_910,
        lowered: Some(lowered.to_owned()),
        ..folder.clone()
    };
    let of_file = Report {
        ok: false,
        import_id: 2,
        name: "jsonl:archive-2024".to_owned(),
        signed: false,
        report: "imports/2.json".to_owned(),
        ended_ms: started_ms + millis(0, 14, 2),
        events: Events {
            read: 9_882_410,
            new: 3_103_208,
            new_lean: 640_118,
            new_meta: 252_000,
            known: 6_776_751,
            skipped: 1_018,
            without_content: 1_931_204,
            rejected: 1_433,
            rejected_by: BTreeMap::from([
                ("bad_id".to_owned(), 1_201),
                ("bad_sig".to_owned(), 232),
            ]),
            ..Events::default()
        },
        sightings: Sightings {
            written: 9_879_959,
            ..Sightings::default()
        },
        manifest: None,
        rejects: Some("rejects/2.jsonl".to_owned()),
        not_read: None,
        ..of_folder.clone()
    };
    let progress = |phase, done, of| Said::Progress { phase, done, of };
    let text = section("import");
    for lines in [
        vec![
            Said::Plan(&folder),
            progress("relays", 2_310, Some(2_310)),
            progress("events", 17_312_534, Some(41_220_318)),
            progress("events", 41_220_318, Some(41_220_318)),
            progress("sightings", 402_881_940, Some(402_881_940)),
            progress("no relay", 20_108_441, Some(41_220_318)),
            progress("no relay", 41_220_318, Some(41_220_318)),
            Said::Counts,
        ],
        vec![Said::NothingToDo(&of_folder)],
        vec![
            Said::Plan(&file),
            progress("events", 9_882_410, None),
            Said::Counts,
            Said::Done(&of_file),
        ],
    ] {
        let printed: String = lines.iter().map(ToString::to_string).collect();
        assert!(text.contains(&format!("\n{printed}")), "{printed}");
    }

    let large = 9_999_999_999;
    let most = NotRead {
        rows: [
            "sessions",
            "retention",
            "follow_span",
            "rank_runs",
            "a-table-of-another-version",
        ]
        .map(|name| (name.to_owned(), large))
        .into(),
        statistics: true,
        views: true,
    };
    let folder = Plan {
        import_id: u16::MAX,
        what: What::Folder {
            bytes: large * 1000,
            made_by: "x".repeat(64),
            signed_by: Some(NPUB.to_owned()),
            written_by: Some("0".repeat(46)),
            events: large,
            sightings: large,
            undated: true,
            relays: Relays {
                new: 999_999,
                known: 999_999,
                refused: 999_999,
                replaced: 999_999,
            },
            conflicts: 999_999,
            not_read: most.clone(),
        },
        record: large * 1000,
        beside: large * 1000,
        free: large * 1000,
        read: large,
        lowered: Some(lowered.repeat(9)),
        stop: stop.clone(),
    };
    let file = Plan {
        what: What::File {
            name: "n".repeat(255),
            bytes: large * 1000,
            packed: true,
            source: "s".repeat(26),
        },
        ..folder.clone()
    };
    let report = Report {
        import_id: u16::MAX,
        events: Events {
            read: 3 * large,
            new: 3 * large,
            new_lean: large,
            new_meta: large,
            known: large,
            richer: large,
            skipped: large,
            rejected: large,
            not_verifiable: large,
            without_content: large,
            ..of_file.events.clone()
        },
        sightings: Sightings {
            read: 7 * large,
            written: large,
            left_out: 7 * large,
            left_out_by: [
                "bad_field",
                "unknown_method",
                "unknown_access",
                "bad_time",
                "refused_url",
                "unlisted_url",
                "no_event",
            ]
            .map(|reason| (reason.to_owned(), large))
            .into(),
            replaced: large,
            placeholder: large,
        },
        not_read: Some(most.clone()),
        manifest: of_folder.manifest,
        ..of_file.clone()
    };
    for said in [
        Said::Waits,
        Said::Plan(&folder),
        Said::Plan(&file),
        progress("sightings", large - 1, Some(large)),
        Said::WaitsForDisk(std::time::SystemTime::UNIX_EPOCH),
        Said::NothingToDo(&report),
        Said::Done(&report),
    ] {
        for line in said.to_string().lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
    }
}

// Property (docs/spec/data.md#graph-files): a folder with a filter has no graph, and its import writes the same events and
// sightings as the one of the folder that `--graph` made. Source of truth: the rows of the two installations.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_graph_changes_no_import() {
    let (there, dir) = origin().await;
    fixture::put_graph(&there, &fixture::SPANS, CUT).await;
    fixture::ranking(41, CUT).write(&there).await;
    let mut held = Vec::new();
    for graph in [false, true] {
        let out = dir.join(if graph { "with" } else { "without" });
        let cmd = ExportCmd {
            kinds: vec![1, 3],
            graph,
            ..command(&out)
        };
        export(&there, cmd).await.unwrap();
        assert_eq!(manifest_of(&out)["tables"]["follows"].is_object(), graph);
        let here = Here::new().await;
        let (report, _) = here.import(&out, None).await.unwrap();
        assert!(report.events.new > 0);
        let [mut events, mut sightings] = [here.ch(EVENTS).await, here.ch(SIGHTINGS).await];
        events.sort();
        sightings.sort();
        held.push((events, sightings));
    }
    assert_eq!(held[0], held[1]);
}

// Property (`import::skips_derived_graph_files`): an import of a folder with the graph writes no row of its tables, says
// so with the other tables that it does not read, and a file has none. Source of truth: the tables here, and the four
// tables that an import reads (docs/spec/data.md#export).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skips_derived_graph_files() {
    let (there, dir) = origin().await;
    fixture::put_graph(&there, &fixture::SPANS, CUT).await;
    fixture::ranking(41, CUT).write(&there).await;
    let folder = exported(&there, &dir).await;
    let here = Here::new().await;
    let (report, said) = here.import(&folder, None).await.unwrap();
    // Each file of a table is there, so its rows are those of the manifest: here of the four graph tables.
    let manifest = std::fs::read(folder.join("MANIFEST.json")).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    let not_read = report.not_read.unwrap();
    let mut graph = Vec::new();
    for table in ["follows", "follow_span", "rank", "rank_runs"] {
        let rows = manifest["tables"][table]["rows"].as_u64().unwrap();
        assert!(rows > 0, "{table}");
        assert_eq!(not_read.rows.get(table), Some(&rows), "{table}");
        let unit = if rows == 1 { "row" } else { "rows" };
        graph.push(format!("{rows} {unit} of {table}"));
    }
    let flat = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let graph = format!("computed here again: {}", graph.join(", "));
    assert_eq!(flat.matches(&graph).count(), 2, "{said}");
    assert!(report.events.new > 0);
    for table in ["list_span", "rank", "rank_edges", "rank_runs"] {
        let rows = here
            .ch(&format!("SELECT toString(count()) FROM {table}"))
            .await;
        assert_eq!(rows, ["0"], "{table}");
    }
}
