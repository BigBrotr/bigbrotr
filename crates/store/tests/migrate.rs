//! `migrate` on the engines of compose.yaml (docs/spec/data.md#migrations, docs/spec/cli.md#migrate).
//! Each test finds a migration by its name part, never by its number (docs/spec/cli.md#migrate).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::Kind as EventKind;
use bigbrotr_core::kinds::{Family, LINES, Line};
use bigbrotr_store::migrations::rewrite::PARTITION;
use bigbrotr_store::migrations::{
    self, BackupResult, CLICKHOUSE, Files, Kind, MigrateCmd, MigrateDoc, Migration, Mode, Options,
    POSTGRES, SCHEMA_WAIT, STATISTICS, SchemaLock, Target, TargetOf, VIEWS, migrate, statements,
};
use bigbrotr_store::ops::backup::manifest::{
    Cut, Manifest, ManifestFormat, SchemaFiles, SchemaVersions,
};
use bigbrotr_store::ops::backup::target::Target as BackupTarget;
use bigbrotr_store::pg::rows::migration_announce::{self, Announce};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::{Error, Store};
use regex::bytes::Regex;
use sha2::{Digest, Sha256};
use tokio::task::{JoinError, JoinSet};
use tokio::time::timeout;

/// The fingerprint of a file of tables, by one regular expression, as the text of docs/spec/data.md#fingerprint says it.
fn fingerprint(sql: &str) -> String {
    let token = Regex::new(
        r#"(?s-u)--[^\n]*|/\*.*?\*/|COMMENT\s+'(?:\\.|''|[^'\\])*'|('(?:\\.|''|[^'\\])*'|"(?:\\.|""|[^"\\])*"|`(?:\\.|``|[^`\\])*`|\w+|\S)"#,
    );
    let token = token.unwrap();
    let kept: Vec<&[u8]> = token
        .captures_iter(sql.as_bytes())
        .filter_map(|c| Some(c.get(1)?.as_bytes()))
        .collect();
    hex::encode(Sha256::digest(kept.join(&b' ')))
}

/// The restricted kinds of docs/spec/collect.md#restricted, as the engine gets them.
const HIDDEN: &str = "4, 78, 1059, 30078";

/// One numbered file of `migrations/<engine>/` as the ledger must record it: (version, name, fingerprint).
/// Read from the folder here, not from the static list of the crate.
fn files_in(engine: &str) -> Vec<(u32, String, String)> {
    let dir = format!("{}/../../migrations/{engine}", env!("CARGO_MANIFEST_DIR"));
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "sql")
                && !p.ends_with("statistics.sql")
                && !p.ends_with("views.sql")
        })
        .map(|p| {
            let stem = p.file_stem().unwrap().to_str().unwrap().to_owned();
            let (n, name) = stem.split_once('_').unwrap();
            (
                n.parse().unwrap(),
                name.to_owned(),
                fingerprint(
                    &(std::fs::read_to_string(&p).unwrap()).replace("{restricted_kinds}", HIDDEN),
                ),
            )
        })
        .collect();
    out.sort();
    out
}

/// (version, name, sha256, applied as text) of the ClickHouse ledger.
async fn ch_ledger(db: &TempDb) -> Vec<(u32, String, String, String)> {
    db.clickhouse()
        .query("SELECT version, name, CAST(sha256 AS String), toString(applied) FROM schema_migrations ORDER BY version")
        .fetch_all()
        .await
        .unwrap()
}

async fn pg_ledger(db: &TempDb) -> Vec<(u32, String, String, String)> {
    let rows = db
        .postgres()
        .query(
            "SELECT version, name, sha256, applied::text FROM schema_migrations ORDER BY version",
            &[],
        )
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            (
                u32::try_from(r.get::<_, i32>(0)).unwrap(),
                r.get(1),
                r.get(2),
                r.get(3),
            )
        })
        .collect()
}

fn without_time(ledger: &[(u32, String, String, String)]) -> Vec<(u32, String, String)> {
    ledger
        .iter()
        .map(|(v, n, s, _)| (*v, n.clone(), s.clone()))
        .collect()
}

/// The tables of both engines, to see that a refused migrate built nothing.
async fn tables(db: &TempDb) -> (Vec<String>, Vec<String>) {
    let ch = db
        .clickhouse()
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    let pg = db
        .postgres()
        .query(
            "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                WHERE n.nspname = 'public' ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    (ch, pg)
}

// Property: a second migrate applies nothing and writes nothing; the ledger of each engine has one row per file,
// with its fingerprint. Source of truth: the files of migrations/, read here.
#[tokio::test]
async fn twice_is_noop() {
    let db = TempDb::with_views().await;
    let (ch, pg) = (ch_ledger(&db).await, pg_ledger(&db).await);
    assert_eq!(without_time(&ch), files_in("clickhouse"));
    assert_eq!(without_time(&pg), files_in("postgres"));
    let before = tables(&db).await;
    assert!(before.0.contains(&"events".to_owned()) && before.1.contains(&"relay".to_owned()));

    assert_eq!(migrate(db.store(), Mode::Apply).await.unwrap(), []);
    assert_eq!(migrate(db.store(), Mode::Check).await.unwrap(), []);
    assert_eq!(
        ch_ledger(&db).await,
        ch,
        "the ClickHouse ledger, applied times included"
    );
    assert_eq!(
        pg_ledger(&db).await,
        pg,
        "the PostgreSQL ledger, applied times included"
    );
    assert_eq!(tables(&db).await, before);
}

/// Name, NIP, family and marks of a kind, as the file writes them.
type Named = (String, String, String, String);

/// The rows of `kinds`, and the identity of the table, which only a swap changes.
async fn kinds(db: &TempDb) -> (BTreeMap<u16, Named>, String) {
    let ch = db.clickhouse();
    let rows: Vec<(u16, String, String, String, String)> = ch
        .query("SELECT kind, name, nip, family, arrayStringConcat(marks, ' ') FROM kinds")
        .fetch_all()
        .await
        .unwrap();
    let uuid = ch
        .query("SELECT toString(uuid) FROM system.tables WHERE database = currentDatabase() AND name = 'kinds'")
        .fetch_one()
        .await
        .unwrap();
    let n = rows.len();
    let rows: BTreeMap<_, _> = rows
        .into_iter()
        .map(|(kind, name, nip, family, marks)| (kind, (name, nip, family, marks)))
        .collect();
    assert_eq!(rows.len(), n, "a kind with two rows");
    (rows, uuid)
}

// Property: after migrate the table kinds holds one row per kind of config/kinds.tsv, ranges written out, a line of one
// kind over the range that holds it; a run with the same file writes nothing, nor does --dry-run with another; and a run
// of a build whose file lost kind 1 and moved kind 7 to another family leaves exactly the kinds of that file, and nothing
// of a run that stopped before its swap or after it. Source of truth: the file, read here line by line
// (docs/spec/data.md#kind-registry), and the identity of the table in system.tables.
#[tokio::test]
async fn kinds_rows_equal_file() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/kinds.tsv");
    let text = std::fs::read_to_string(path).unwrap();
    let mut want: BTreeMap<u16, Named> = BTreeMap::new();
    let (ranges, single): (Vec<&str>, Vec<&str>) = text
        .lines()
        .partition(|l| l.split('\t').next().unwrap().contains('-'));
    for line in ranges.into_iter().chain(single) {
        let f: Vec<String> = line.split('\t').map(str::to_owned).collect();
        let (first, last) = f[0].split_once('-').unwrap_or((&f[0], &f[0]));
        for kind in first.parse().unwrap()..=last.parse().unwrap() {
            want.insert(
                kind,
                (f[1].clone(), f[2].clone(), f[3].clone(), f[4].clone()),
            );
        }
    }
    let db = TempDb::with_views().await;
    let (rows, table) = kinds(&db).await;
    assert_eq!(rows, want);

    migrate(db.store(), Mode::Apply).await.unwrap();
    assert_eq!(kinds(&db).await, (rows.clone(), table.clone()));

    let lines: Vec<Line> = LINES
        .iter()
        .filter(|l| l.first != EventKind(1))
        .map(|l| match l.first {
            EventKind(7) => Line {
                family: Family::Other,
                ..*l
            },
            _ => *l,
        })
        .collect();
    assert_eq!(lines.len(), LINES.len() - 1);
    let plan = Options {
        kinds: &lines,
        dry_run: true,
        ..Options::new()
    };
    migrations::run(db.store(), &plan).await.unwrap();
    assert_eq!(kinds(&db).await, (rows, table));

    assert!(want.remove(&1).is_some());
    want.get_mut(&7).unwrap().2 = "other".to_owned();
    let other = Options {
        kinds: &lines,
        ..Options::new()
    };
    // The first run writes the kinds, the second finds them there.
    for _ in 0..2 {
        for sql in [
            "CREATE TABLE kinds_next AS kinds",
            "INSERT INTO kinds_next (kind, name) VALUES (1, 'of a run that stopped')",
        ] {
            db.clickhouse().query(sql).execute().await.unwrap();
        }
        let doc = migrations::run(db.store(), &other).await.unwrap();
        assert!(doc.applied.is_empty());
        assert_eq!(kinds(&db).await.0, want);
        assert!(!has_table(&db, "kinds_next").await);
    }
}

// Property: `migrate` in `Mode::Check` after the PostgreSQL connection of the store ended (its backend terminated, the
// engine up) reads the ledgers on a new connection and finds nothing pending, as before the end. Source of truth:
// `pg_terminate_backend` of the backend of the store, whose answer ends the session (SQLSTATE 57P01); the ledgers
// that `twice_is_noop` proves equal to the files.
#[tokio::test]
async fn check_after_the_connection_ended() {
    let db = TempDb::with_views().await;
    assert_eq!(migrate(db.store(), Mode::Check).await.unwrap(), []);
    let ended = db
        .postgres()
        .batch_execute("SELECT pg_terminate_backend(pg_backend_pid())")
        .await
        .unwrap_err();
    assert_eq!(
        ended.code(),
        Some(&tokio_postgres::error::SqlState::ADMIN_SHUTDOWN),
        "{ended}"
    );
    assert_eq!(migrate(db.store(), Mode::Check).await.unwrap(), []);
}

// Property: a ledger whose SHA-256 differs from the file is refused with exit 2 and a message that names the file,
// in each engine, by Apply and by Check. Source of truth: the file names of migrations/.
#[tokio::test]
async fn changed_file_refused() {
    let db = TempDb::with_views().await;
    let record = files_in("postgres")
        .into_iter()
        .find(|(_, n, _)| n == "record")
        .unwrap();

    db.postgres()
        .execute(
            "UPDATE schema_migrations SET sha256 = repeat('0', 64) WHERE name = 'record'",
            &[],
        )
        .await
        .unwrap();
    for mode in [Mode::Apply, Mode::Check] {
        let e = migrate(db.store(), mode).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let want = format!("migrations/postgres/{:04}_record.sql", record.0);
        assert!(e.to_string().contains(&want), "{mode:?}: {e}");
    }
    db.postgres()
        .execute(
            "UPDATE schema_migrations SET sha256 = $1 WHERE name = 'record'",
            &[&record.2],
        )
        .await
        .unwrap();
    assert_eq!(migrate(db.store(), Mode::Check).await.unwrap(), []);

    let record = files_in("clickhouse")
        .into_iter()
        .find(|(_, n, _)| n == "record")
        .unwrap();
    db.clickhouse()
        .query("ALTER TABLE schema_migrations UPDATE sha256 = repeat('0', 64) WHERE name = 'record' SETTINGS mutations_sync = 2")
        .execute()
        .await
        .unwrap();
    for mode in [Mode::Apply, Mode::Check] {
        let e = migrate(db.store(), mode).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let want = format!("migrations/clickhouse/{:04}_record.sql", record.0);
        assert!(e.to_string().contains(&want), "{mode:?}: {e}");
    }
}

// Property: a ledger version above the last file of this binary, in either engine, gives exit 2, a message with both
// versions, and no change in either engine: nothing of the other engine is applied either.
// Source of truth: the last file number of migrations/ and the ledger DDL of docs/spec/data.md#migrations.
#[tokio::test]
async fn newer_schema_refused() {
    let db = TempDb::unmigrated().await;
    let last = files_in("clickhouse").last().unwrap().0;
    db.clickhouse()
        .query(
            "CREATE TABLE schema_migrations (version UInt32 CODEC(LZ4), name String CODEC(LZ4), \
             sha256 FixedString(64) CODEC(LZ4), applied DateTime64(3) CODEC(LZ4)) ENGINE = MergeTree ORDER BY version",
        )
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query("INSERT INTO schema_migrations VALUES (?, 'future', repeat('0', 64), now64(3))")
        .bind(last + 1)
        .execute()
        .await
        .unwrap();
    let ledger = ch_ledger(&db).await;
    let before = tables(&db).await;
    assert_eq!(before, (vec!["schema_migrations".to_owned()], vec![]));

    for mode in [Mode::Apply, Mode::Check] {
        let e = migrate(db.store(), mode).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let msg = e.to_string();
        assert!(
            msg.contains(&format!("clickhouse {:04}", last + 1))
                && msg.contains(&format!("{last:04}")),
            "{msg}"
        );
    }
    assert_eq!(ch_ledger(&db).await, ledger);
    assert_eq!(tables(&db).await, before);

    // The same in PostgreSQL, on a pair of its own.
    let db = TempDb::unmigrated().await;
    let last = files_in("postgres").last().unwrap().0;
    db.postgres()
        .batch_execute(
            "CREATE TABLE schema_migrations (version integer PRIMARY KEY, name text NOT NULL, \
             sha256 char(64) NOT NULL, applied timestamptz NOT NULL)",
        )
        .await
        .unwrap();
    let newer = i32::try_from(last + 1).unwrap();
    db.postgres()
        .execute(
            "INSERT INTO schema_migrations VALUES ($1, 'future', repeat('0', 64), now())",
            &[&newer],
        )
        .await
        .unwrap();
    let before = tables(&db).await;
    let e = migrate(db.store(), Mode::Apply).await.unwrap_err();
    assert_eq!(e.exit_code(), 2);
    let msg = e.to_string();
    assert!(
        msg.contains(&format!("postgres {:04}", last + 1)) && msg.contains(&format!("{last:04}")),
        "{msg}"
    );
    assert_eq!(tables(&db).await, before);
    assert_eq!(
        before.0,
        Vec::<String>::new(),
        "no ClickHouse table, not even the ledger"
    );
}

/// The ClickHouse schema of a pair: each table with its `CREATE` text without the mark of a table of the statistics, the
/// database name taken out, also where a view has it as the argument of `merge`, and each grant on the database, sorted here: an `ORDER BY` after a `UNION ALL`
/// sorts only its last `SELECT`, and the server returns the two parts in either order.
async fn ch_schema(db: &TempDb) -> Vec<(String, String)> {
    let rows: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, replaceRegexpOne(create_table_query, ' COMMENT \\'statistics.sql \\\\w+ \\\\w+\\'$', '') \
             FROM system.tables WHERE database = currentDatabase() \
             UNION ALL SELECT concat('grant to ', assumeNotNull(user_name)), toString(access_type) \
             FROM system.grants WHERE database = currentDatabase() AND user_name IS NOT NULL",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|(n, q)| {
            let q = q.replace(&format!("{}.", db.name()), "");
            (n, q.replace(&format!("'{}'", db.name()), "''"))
        })
        .collect();
    rows.sort();
    rows
}

/// The cases of `stopped_file_finishes` that run at once, each on a pair of its own. 4: the cores of a hosted runner;
/// 4 pairs hold 8 connections per engine, the budget of a worktree (docs/spec/code.md#isolation).
const CASES_AT_ONCE: usize = 4;

// Property: a ClickHouse file that stopped after any of its statements, before its ledger row, is finished by the
// next migrate: it succeeds, the ledger has one row per file, and the schema equals that of a migrate that never
// stopped, and the mark of the file is gone. `migrate` runs a file from its first statement, wherever it stopped. So
// after each statement the ones that ran are run again and must leave the schema as the stop left it: what follows is
// then the run that never stopped (`run_again`). A database per stop would make the work grow as the square of the
// tables. `migrate` itself, with the mark of a real run, finishes a stop after the first, the middle and the last
// statement (`stopped_at`).
// Source of truth: the files of migrations/, hashed here, the ledger DDL of docs/spec/data.md#migrations, and a
// pair that the test migrated in one run, whose grants are of the same users.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)] // a worker per case: Drop of a TempDb blocks its thread
async fn stopped_file_finishes() {
    let once = TempDb::unmigrated().await;
    migrate(once.store(), Mode::Apply).await.unwrap();
    let whole = Arc::new(ch_schema(&once).await);
    drop(once);
    assert!(
        whole
            .iter()
            .any(|(n, g)| n == "grant to collect" && g == "INSERT")
    );
    let ledger = Arc::new(files_in("clickhouse"));
    let mut running = JoinSet::new();
    for share in 0..CASES_AT_ONCE {
        running.spawn(run_again(share, Arc::clone(&whole)));
    }
    for (j, (_, sql)) in ch_files().iter().enumerate() {
        let n = statements(sql).len();
        for cut in [1, n / 2, n] {
            if running.len() == CASES_AT_ONCE {
                ended(running.join_next().await);
            }
            running.spawn(stopped_at(j, cut, Arc::clone(&whole), Arc::clone(&ledger)));
        }
    }
    while let Some(case) = running.join_next().await {
        ended(Some(case));
    }
}

/// The files of ClickHouse that run whole, in the order of `migrate`, each with its name: the numbered ones, then the
/// views. The tables of `STATISTICS`, which come before the views, have tests of their own (`schema::statistics_file`).
fn ch_files() -> Vec<(String, &'static str)> {
    let numbered = CLICKHOUSE.iter().map(|m| (m.file(), m.sql));
    numbered.chain([("views.sql".to_owned(), VIEWS)]).collect()
}

/// A case that panicked fails the test with its own message.
fn ended(case: Option<Result<(), JoinError>>) {
    if let Some(Err(e)) = case {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// Every statement of the files in order on one pair. After each stop of this `share`, one stop in `CASES_AT_ONCE`,
/// the statements of the file up to it run again and change nothing.
async fn run_again(share: usize, whole: Arc<Vec<(String, String)>>) {
    let db = TempDb::unmigrated().await;
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let run = |sql: &str| {
        db.clickhouse()
            .query_raw(&target.statement(sql))
            .param("password", db.clickhouse_password())
            .execute()
    };
    run(LEDGER).await.unwrap();
    run(VIEWS_LEDGER).await.unwrap();
    for (file, sql) in ch_files() {
        if sql == VIEWS {
            for s in statements(STATISTICS) {
                run(s).await.unwrap();
            }
        }
        let all = statements(sql);
        for cut in 1..=all.len() {
            run(all[cut - 1]).await.unwrap();
            if cut % CASES_AT_ONCE != share {
                continue;
            }
            let stopped = ch_schema(&db).await;
            for (i, s) in all[..cut].iter().enumerate() {
                run(s).await.unwrap_or_else(|e| {
                    panic!("{file} stopped after statement {cut}, {}: {e}", i + 1)
                });
            }
            let at = format!("{file} stopped after statement {cut}");
            assert_eq!(ch_schema(&db).await, stopped, "{at}");
        }
    }
    assert_eq!(ch_schema(&db).await, *whole);
}

/// The file `j` stopped after its statement `cut`, then migrate.
async fn stopped_at(
    j: usize,
    cut: usize,
    whole: Arc<Vec<(String, String)>>,
    ledger: Arc<Vec<(u32, String, String)>>,
) {
    let (file, sql) = &ch_files()[j];
    let db = TempDb::unmigrated().await;
    // As migrate runs a statement: a name inside a string, such as the source query of a dictionary, names
    // the database of the test, and the views go where the test database keeps them.
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let run = |sql: &str| {
        db.clickhouse()
            .query_raw(&target.statement(sql))
            .param("password", db.clickhouse_password())
            .execute()
    };
    run(LEDGER).await.unwrap();
    let before = Options {
        files: Files {
            clickhouse: &CLICKHOUSE[..j],
            postgres: POSTGRES,
            statistics: (j == CLICKHOUSE.len()).then_some(STATISTICS),
            views: None,
        },
        ..Options::new()
    };
    if j > 0 {
        migrations::run(db.store(), &before).await.unwrap();
    }
    // The mark that migrate writes before the first statement of a numbered file: its name and its fingerprint.
    if let Some((version, name, sha256)) = ledger.get(j) {
        mark(&db, &format!("applying {version:04}_{name} {sha256}")).await;
    }
    for s in &statements(sql)[..cut] {
        run(s).await.unwrap();
    }

    let at = format!("{file} stopped after statement {cut}");
    migrate(db.store(), Mode::Apply)
        .await
        .unwrap_or_else(|e| panic!("{at}: {e}"));
    assert_eq!(without_time(&ch_ledger(&db).await), *ledger, "{at}");
    assert_eq!(ch_schema(&db).await, *whole, "{at}");
    assert_eq!(marked(&db).await, "", "{at}: the mark is gone");
}

/// The ClickHouse ledger table, as docs/spec/data.md#migrations writes it.
const LEDGER: &str = "CREATE TABLE schema_migrations (version UInt32 CODEC(LZ4), name String CODEC(LZ4), \
     sha256 FixedString(64) CODEC(LZ4), applied DateTime64(3) CODEC(LZ4)) ENGINE = MergeTree ORDER BY version \
     SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1";

/// The ledger of the views, as docs/spec/data.md#views-file writes it.
const VIEWS_LEDGER: &str = "CREATE TABLE schema_views (applied DateTime64(6) CODEC(LZ4), sha256 String CODEC(LZ4), \
     names Array(String) CODEC(LZ4)) ENGINE = MergeTree ORDER BY applied \
     SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1";

/// Writes the mark of a ClickHouse file that is being applied: the comment of the ledger table.
async fn mark(db: &TempDb, text: &str) {
    db.clickhouse()
        .query_raw(&format!(
            "ALTER TABLE schema_migrations MODIFY COMMENT '{text}'"
        ))
        .execute()
        .await
        .unwrap();
}

/// The mark of the ClickHouse ledger, empty with none.
async fn marked(db: &TempDb) -> String {
    db.clickhouse()
        .query(
            "SELECT comment FROM system.tables WHERE database = currentDatabase() AND name = 'schema_migrations'",
        )
        .fetch_one()
        .await
        .unwrap()
}

// Property: `migrate` goes on only with a ClickHouse database that its own file left half built. A database with a
// table and neither a ledger row nor a mark, and a database with the mark of another fingerprint, are refused with
// exit 2 and the message that names the file and the data folder, by Apply and by Check, and nothing is written: no
// table and no ledger row in either engine. Hostile: the table is `sessions` with one column, as another content of
// the file could have made it and as `CREATE TABLE IF NOT EXISTS` would keep it (the failing input of the review of
// #2272); the mark has the fingerprint of no file. Source of truth: the tables of both engines before and after,
// and docs/spec/data.md#migrations ("Run again").
#[tokio::test]
async fn half_built_by_another_file_is_refused() {
    for with_mark in [false, true] {
        let db = TempDb::unmigrated().await;
        db.clickhouse()
            .query("CREATE TABLE sessions (id UInt64) ENGINE = MergeTree ORDER BY id")
            .execute()
            .await
            .unwrap();
        if with_mark {
            db.clickhouse().query_raw(LEDGER).execute().await.unwrap();
            mark(&db, &format!("applying 0001_record {}", "0".repeat(64))).await;
        }
        let before = tables(&db).await;
        for mode in [Mode::Apply, Mode::Check] {
            let e = migrate(db.store(), mode).await.unwrap_err();
            let msg = e.to_string();
            assert!(
                e.exit_code() == 2
                    && msg.contains("migrations/clickhouse/0001_record.sql")
                    && msg.contains("BIGBROTR_DATA"),
                "mark {with_mark}, {mode:?}: {msg}"
            );
        }
        assert_eq!(tables(&db).await, before, "mark {with_mark}");
        if with_mark {
            assert!(ch_ledger(&db).await.is_empty());
        }
    }
}

// Property: migrate writes one row into each table that holds one, the mark of `collect_stop` true on a new database,
// and neither a second migrate nor the insert of its file run again changes a row: a token stays, and so does the mark
// that a writer with a `batch` row cleared. Source of truth: docs/spec/data.md#postgresql (`collect_fence`,
// `collect_stop`, `chain_token`), the rows read by SQL.
#[tokio::test]
async fn one_row_tables_once() {
    const TABLES: [(&str, &str); 3] = [
        ("collect_fence", "token"),
        ("collect_stop", "clean"),
        ("chain_token", "token"),
    ];
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    let rows = async || {
        let mut all: Vec<(&str, Vec<String>)> = Vec::new();
        for (table, column) in TABLES {
            let sql = format!("SELECT {column}::text FROM {table}");
            let rows = pg.query(&sql, &[]).await.unwrap();
            all.push((table, rows.iter().map(|r| r.get(0)).collect()));
        }
        all
    };
    let made = rows().await;
    assert!(made.iter().all(|(_, rows)| rows.len() == 1), "{made:?}");
    assert!(made.contains(&("collect_stop", vec!["true".to_owned()])));
    assert!(migrate(db.store(), Mode::Apply).await.unwrap().is_empty());
    assert_eq!(rows().await, made, "a second migrate of a new database");
    pg.batch_execute(COLLECT_RAN).await.unwrap();
    let set = rows().await;
    assert!(migrate(db.store(), Mode::Apply).await.unwrap().is_empty());
    assert_eq!(rows().await, set, "a second migrate");
    for (table, _) in TABLES {
        let into = format!("INSERT INTO {table} ");
        let insert: Vec<&str> = statements(POSTGRES[0].sql)
            .into_iter()
            .filter(|s| s.starts_with(&into))
            .collect();
        assert_eq!(insert.len(), 1, "{table}");
        pg.batch_execute(insert[0]).await.unwrap();
    }
    assert_eq!(rows().await, set, "the inserts again");
}

/// What a writer of collect leaves after a first epoch and no clean end: its `batch` row and the mark cleared.
const COLLECT_RAN: &str = "UPDATE collect_stop SET clean = false; \
    INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (1, 'live', now(), 20796, 1, 1)";

/// The clean-stop mark and the token of the collect fence, by SQL.
async fn mark_and_token(db: &TempDb) -> (bool, String) {
    let r = db
        .postgres()
        .query_one(
            "SELECT (SELECT clean FROM collect_stop), (SELECT token::text FROM collect_fence)",
            &[],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

async fn migrate_again(db: &TempDb) {
    assert!(migrate(db.store(), Mode::Apply).await.unwrap().is_empty());
}

// Property: every run of migrate that applies, also with nothing pending, sets the clean-stop mark and writes a new
// fence token where nothing of collect is in the database: on a new one, on one with only the rows of a census and of
// an import, and where the first collect ended with nothing written. It keeps the mark false and the token where
// collect ran: with its `batch` row, with a journal row of a cut first epoch, and while a session holds its lock,
// before it wrote a row. A run that finds the mark set writes no token; `--dry-run` and `Check` write nothing. Source of
// truth: docs/spec/data.md#postgresql ("Clean stop"), the rows written here and the two rows read by SQL.
#[tokio::test]
async fn collect_never_ran_sets_the_mark() {
    let db = TempDb::with_views().await;
    let pg = db.postgres();
    let new = mark_and_token(&db).await;
    assert!(new.0, "a new database");
    migrate_again(&db).await;
    assert_eq!(mark_and_token(&db).await, new, "a second migrate");

    // A census and an import, and no collect: an installation of an earlier build has the mark false.
    pg.batch_execute(
        "INSERT INTO role_status (role, at, state, since, fields) VALUES ('census', now(), 'running', now(), '{}'); \
         INSERT INTO job (name, state) VALUES ('import:1', 'done'); \
         INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (1, 'import:1', now(), 20796, 1, 1); \
         UPDATE collect_stop SET clean = false",
    )
    .await
    .unwrap();
    assert!(migrate(db.store(), Mode::Check).await.unwrap().is_empty());
    let dry = Options {
        dry_run: true,
        ..Options::new()
    };
    migrations::run(db.store(), &dry).await.unwrap();
    assert_eq!(
        mark_and_token(&db).await,
        (false, new.1.clone()),
        "a run that only reads"
    );
    migrate_again(&db).await;
    let other = mark_and_token(&db).await;
    assert!(other.0, "a census and an import");
    assert_ne!(other.1, new.1, "a new token with the mark");

    // The first start of collect: its take clears the mark and writes a token, and while it holds the lock it stays so.
    let lock = db.store().collect_lock().await.unwrap();
    let taken = mark_and_token(&db).await;
    assert!(!taken.0 && taken.1 != other.1);
    migrate_again(&db).await;
    assert_eq!(
        mark_and_token(&db).await,
        taken,
        "a session on the collect lock"
    );
    drop(lock);
    collect_lock_free(&db).await;

    // A crash inside its first epoch, after the journal row; then after the `batch` row of that epoch.
    pg.batch_execute("INSERT INTO epoch_journal (epoch, ins, n, rows) VALUES (2, 20796, 0, '')")
        .await
        .unwrap();
    migrate_again(&db).await;
    assert_eq!(mark_and_token(&db).await, taken, "a journal row");
    pg.batch_execute(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES (2, 'live', now(), 20796, 1, 1); \
         DELETE FROM epoch_journal",
    )
    .await
    .unwrap();
    migrate_again(&db).await;
    assert_eq!(mark_and_token(&db).await, taken, "a batch row of collect");

    // With neither row, nothing of collect is there: the first start ended before it wrote one.
    pg.execute("DELETE FROM batch WHERE writer = 'live'", &[])
        .await
        .unwrap();
    migrate_again(&db).await;
    let empty = mark_and_token(&db).await;
    assert!(
        empty.0 && empty.1 != taken.1,
        "a first start that wrote nothing"
    );
}

/// Waits for the end of the session that held the collect lock, in PostgreSQL.
async fn collect_lock_free(db: &TempDb) {
    db.postgres()
        .batch_execute(
            "SELECT pg_advisory_lock(x'6262636f6c6c6563'::bigint); \
             SELECT pg_advisory_unlock(x'6262636f6c6c6563'::bigint)",
        )
        .await
        .unwrap();
}

// Property (race): a collect loses its two lock sessions, one for each lane, before its first epoch, and a migrate runs
// in that gap: it sets the mark, and each lane finds another token at its next take, so its commit is `CollectFenced`,
// it writes no `batch` row, and the mark stays true for the day closure. Source of truth: docs/spec/data.md#postgresql
// ("Clean stop"), docs/spec/collect.md#role (the sessions of a collect), `pg_terminate_backend`, the rows read by SQL.
#[tokio::test]
async fn mark_fences_a_writer_with_no_session() {
    let db = TempDb::with_views().await;
    let lock = db.store().collect_lock().await.unwrap();
    let writers = db.store().collect_writers(lock).await.unwrap();
    let ended: i64 = db
        .postgres()
        .query_one(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_locks WHERE locktype = 'advisory' AND granted \
               AND objsubid = 1 AND classid = x'6262636f'::bigint::oid AND objid = x'6c6c6563'::bigint::oid \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(ended, 2);
    collect_lock_free(&db).await;
    migrate_again(&db).await;
    let set = mark_and_token(&db).await;
    assert!(set.0);
    for (n, mut writer) in [(1, writers.live), (2, writers.bulk)] {
        // The first commit can still find the ended session; the take of the next one reads the token.
        let mut epoch = bigbrotr_store::testkit::epoch(n);
        bigbrotr_store::testkit::seal(&mut epoch, 1_796_774_401_000, 1_796_774_400_000);
        let e = loop {
            match writer.commit(&epoch).await.unwrap_err() {
                Error::Postgres { .. } => {}
                e => break e,
            }
        };
        assert!(matches!(e, Error::CollectFenced), "{e}");
        assert_eq!(mark_and_token(&db).await, set);
    }
    let batches: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(batches, 0);
}

// Property: a file takes no advisory lock, so step 3 of `backup verify` holds none on the live database: every
// PostgreSQL file runs in a scratch schema inside one open transaction, as that step runs them, and before the rollback
// its session holds no advisory lock, collect takes its lock, and the live mark and token are as they were. Source of
// truth: docs/spec/data.md#migrations ("Search path only"), `pg_locks` read on the session of the transaction.
#[tokio::test]
async fn replay_takes_no_lock() {
    let db = TempDb::new().await;
    let live = mark_and_token(&db).await;
    let replay = new_session(&db).await;
    replay
        .batch_execute("BEGIN; CREATE SCHEMA scratch; SET LOCAL search_path TO scratch")
        .await
        .unwrap();
    for m in POSTGRES {
        replay.batch_execute(m.parts().0).await.unwrap();
    }
    let r = replay
        .query_one(
            "SELECT to_regclass('scratch.collect_stop') IS NOT NULL, \
               (SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid())",
            &[],
        )
        .await
        .unwrap();
    assert_eq!((r.get::<_, bool>(0), r.get::<_, i64>(1)), (true, 0));
    assert_eq!(mark_and_token(&db).await, live);
    let lock = db.store().collect_lock().await.unwrap();
    replay.batch_execute("ROLLBACK").await.unwrap();
    drop(lock);
}

// Property: `collect` reads the column `query_id` of `system.processes` and nothing else of it (its `user` and
// `KILL QUERY` are ACCESS_DENIED); `census` cannot read it, so its `chain_inserts_running` is the engine's
// ACCESS_DENIED, never a count. Source of truth: docs/spec/data.md#writer-stopped, and the answers of the engine to
// each user.
#[tokio::test]
async fn chain_query_id_only() {
    let db = TempDb::new().await;
    let collect = db.clickhouse_as("collect");
    collect
        .query("SELECT query_id FROM system.processes")
        .fetch_all::<String>()
        .await
        .unwrap();
    for sql in [
        "SELECT user FROM system.processes",
        "KILL QUERY WHERE query_id = 'none' SYNC",
    ] {
        let e = collect.query(sql).execute().await.unwrap_err().to_string();
        assert!(e.contains("(ACCESS_DENIED)"), "{sql}: {e}");
    }
    assert_eq!(
        db.store_as("collect")
            .await
            .chain_inserts_running()
            .await
            .unwrap(),
        0
    );
    let e = db
        .store_as("census")
        .await
        .chain_inserts_running()
        .await
        .unwrap_err();
    assert!(
        matches!(&e, bigbrotr_store::Error::ClickHouse { source, .. } if source.to_string().contains("(ACCESS_DENIED)")),
        "{e}"
    );
}

/// A guard against a hang only: every wait of these tests ends on a fact long before it.
const HANG: Duration = Duration::from_secs(120);

/// A ClickHouse file of a test after the files of this binary: `n` after the last one.
fn after(n: u32, name: &'static str, sql: &'static str) -> Migration {
    Migration {
        version: CLICKHOUSE.last().unwrap().version + n,
        name,
        sql,
    }
}

/// The ClickHouse files of this binary, then `extra`.
fn with(extra: &[Migration]) -> Vec<Migration> {
    CLICKHOUSE.iter().chain(extra).copied().collect()
}

fn files(clickhouse: &[Migration]) -> Files<'_> {
    Files {
        clickhouse,
        ..Files::BINARY
    }
}

/// An online file of a test: one new table, named by the file.
const PROBE: &str = "-- online\nCREATE TABLE IF NOT EXISTS probe (x UInt64 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x";
const PROBE_TWO: &str = "-- online\nCREATE TABLE IF NOT EXISTS probe_two (x UInt64 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x";
const PROBE_THREE: &str = "-- online\nCREATE TABLE IF NOT EXISTS probe_three (x UInt64 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x";

/// The versions in the ClickHouse ledger.
async fn ch_versions(db: &TempDb) -> Vec<u32> {
    without_time(&ch_ledger(db).await)
        .into_iter()
        .map(|(v, _, _)| v)
        .collect()
}

async fn has_table(db: &TempDb, name: &str) -> bool {
    tables(db).await.0.iter().any(|t| t == name)
}

/// The announcement as SQL reads it, whoever holds a lock.
async fn announcement(db: &TempDb) -> Option<Announce> {
    migration_announce::read(db.postgres()).await.unwrap()
}

/// The pid of the session that `pg_stat_activity` names `bigbrotr <role>` in this database.
async fn pid_of(db: &TempDb, role: &str) -> i32 {
    db.postgres()
        .query_one(
            "SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1",
            &[&format!("bigbrotr {role}")],
        )
        .await
        .unwrap()
        .get(0)
}

// Property: a role that holds the schema lock in shared mode and releases it after the announcement lets migrate
// apply, and migrate then deletes the row; a role that never releases makes migrate exit 1 when 300 s of its clock have
// passed, naming the holder, with no row left and no file applied. A role that starts while the row is there takes no
// lock. Sources of truth: pg_locks and pg_stat_activity of PostgreSQL, the ledger and the tables read by SQL, and the
// 300 s of DECISIONS.md.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waits_for_shared_holders() {
    let db = TempDb::with_views().await;
    assert_eq!(SCHEMA_WAIT, Duration::from_secs(300));
    let extra = [after(1, "probe", PROBE), after(2, "probe_two", PROBE_TWO)];
    let chain = with(&extra);
    let before = ch_versions(&db).await;

    // a. The holder releases once it sees the announcement.
    let holder = SchemaLock::shared(db.store(), "collect")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(holder.announced().await.unwrap(), None);
    let clock = Manual::new(0);
    let o = Options {
        files: files(&chain[..chain.len() - 1]),
        clock: &clock,
        ..Options::new()
    };
    let mut run = pin!(migrations::run(db.store(), &o));
    let mut asked = clock.deadline();
    tokio::select! {
        r = &mut run => panic!("migrate ended with the holder still there: {r:?}"),
        // The fact: migrate asks its clock for the deadline once it has written the announcement.
        _ = asked.wait_for(|d| *d == Some(300_000)) => {}
    }
    let seen = holder.announced().await.unwrap().unwrap();
    assert_eq!(seen.version, extra[0].full_name());
    assert!(!has_table(&db, "probe").await);
    // A reader sees both processes alive: the role that holds the lock, and the `migrate` that waits for it.
    let alive = async || -> Vec<String> {
        let (_, sessions) = db.store().roles_alive().await.unwrap();
        sessions.live.into_keys().collect()
    };
    assert_eq!(alive().await, ["collect", "migrate"]);
    // A role that starts now takes no lock and waits for migrate.
    assert!(
        SchemaLock::shared(db.store(), "census")
            .await
            .unwrap()
            .is_none()
    );
    holder.release().await.unwrap();
    let doc = timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(alive().await, [""; 0]);
    assert_eq!(doc.applied.len(), 1);
    assert_eq!(doc.applied[0].name, "probe");
    assert!(has_table(&db, "probe").await);
    assert_eq!(announcement(&db).await, None);
    assert_eq!(clock.now(), 0, "no time passed on the clock of migrate");

    // b. The holder never releases.
    let holder = SchemaLock::shared(db.store(), "collect")
        .await
        .unwrap()
        .unwrap();
    let pid = pid_of(&db, "collect").await;
    let ledger = ch_versions(&db).await;
    assert_eq!(ledger.len(), before.len() + 1);
    let clock = Manual::new(1_000);
    let o = Options {
        files: files(&chain),
        clock: &clock,
        ..Options::new()
    };
    let mut run = pin!(migrations::run(db.store(), &o));
    let mut asked = clock.deadline();
    tokio::select! {
        r = &mut run => panic!("migrate ended with the holder still there: {r:?}"),
        _ = asked.wait_for(|d| *d == Some(301_000)) => {}
    }
    assert_eq!(
        announcement(&db).await.unwrap().version,
        extra[1].full_name()
    );
    clock.set(301_000);
    let e = timeout(HANG, run).await.unwrap().unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let msg = e.to_string();
    assert!(
        msg.contains("bigbrotr collect")
            && msg.contains(&format!("pid {pid},"))
            && msg.contains("300 s"),
        "{msg}"
    );
    assert_eq!(announcement(&db).await, None);
    assert_eq!(ch_versions(&db).await, ledger);
    assert!(!has_table(&db, "probe_two").await);
    // The old role goes on: its lock and its connection are whole.
    assert_eq!(holder.announced().await.unwrap(), None);
}

// Property: with nothing pending, migrate returns at once, also while a role holds the schema lock, reads no backup
// target, and writes no announcement: PostgreSQL refuses every insert into migration_announce, and the run passes.
// `--dry-run` writes nothing either. Source of truth: a trigger of PostgreSQL that refuses the insert, and the ledgers
// read by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_pending_writes_nothing() {
    let db = TempDb::with_views().await;
    let holder = SchemaLock::shared(db.store(), "collect")
        .await
        .unwrap()
        .unwrap();
    db.refuse_insert_postgres("migration_announce").await;
    let (ch, pg) = (ch_ledger(&db).await, pg_ledger(&db).await);
    // A clock that never moves: a run that waited for the lock would never end.
    let clock = Manual::new(0);
    // A target that cannot be read: nothing pending needs none.
    let unreadable =
        || -> Result<BackupTarget, Error> { panic!("the target is read with nothing pending") };
    let o = Options {
        clock: &clock,
        backup: Some(&unreadable),
        ..Options::new()
    };
    let doc = timeout(HANG, migrations::run(db.store(), &o))
        .await
        .unwrap()
        .unwrap();
    assert!(doc.applied.is_empty() && doc.pending.is_empty());
    assert_eq!(doc.backup.result, BackupResult::NotNeeded);
    assert_eq!(
        (doc.schema.clickhouse, doc.schema.postgres),
        (
            CLICKHOUSE.last().unwrap().version,
            POSTGRES.last().unwrap().version
        )
    );
    assert_eq!(*clock.deadline().borrow(), None, "no wait for the lock");

    // --dry-run with a file pending: it lists the file, takes no lock and writes nothing.
    let chain = with(&[after(1, "probe", PROBE)]);
    let o = Options {
        files: files(&chain),
        dry_run: true,
        clock: &clock,
        ..Options::new()
    };
    let doc = timeout(HANG, migrations::run(db.store(), &o))
        .await
        .unwrap()
        .unwrap();
    assert!(doc.applied.is_empty());
    assert_eq!(doc.pending.len(), 1);
    let p = &doc.pending[0];
    assert_eq!(
        (p.engine.as_str(), p.name.as_str(), p.kind),
        (
            "clickhouse",
            chain.last().unwrap().full_name().as_str(),
            Kind::Online
        )
    );
    assert_eq!((p.partitions, p.bytes, p.estimate_s), (0, 0, 0));
    assert_eq!(doc.schema.clickhouse, CLICKHOUSE.last().unwrap().version);
    assert_eq!(*clock.deadline().borrow(), None, "no wait for the lock");

    // The command of the binary, with nothing pending and no target.
    let doc = timeout(HANG, MigrateCmd::default().run(db.store()))
        .await
        .unwrap()
        .unwrap();
    assert!(doc.applied.is_empty());

    assert_eq!(ch_ledger(&db).await, ch);
    assert_eq!(pg_ledger(&db).await, pg);
    assert!(!has_table(&db, "probe").await);
    assert_eq!(announcement(&db).await, None);
    assert_eq!(holder.announced().await.unwrap(), None);
}

// Property (race): two migrate at once on one database: exactly one applies the pending file, the other applies
// nothing and leaves no announcement. Source of truth: the ledger, read by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_at_once_apply_once() {
    let db = TempDb::with_views().await;
    let ch_url = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let other = Store::connect(&format!("{ch_url}/{}", db.name()), &db.postgres_url())
        .await
        .unwrap();
    let chain = with(&[after(1, "probe", PROBE)]);
    let o = Options {
        files: files(&chain),
        ..Options::new()
    };
    let (one, two) = timeout(HANG, async {
        tokio::join!(migrations::run(db.store(), &o), migrations::run(&other, &o))
    })
    .await
    .unwrap();
    let mut applied = [one.unwrap().applied.len(), two.unwrap().applied.len()];
    applied.sort_unstable();
    assert_eq!(applied, [0, 1]);
    assert_eq!(
        ch_versions(&db).await.last(),
        Some(&chain.last().unwrap().version)
    );
    assert_eq!(announcement(&db).await, None);
}

// Property (hostile): an announcement that a killed migrate left behind pauses no role: a role reads a row only while a
// migrate holds its lock on a session that began before the row was written, so also not while a later migrate holds
// its lock; and that later migrate deletes the row, also with nothing pending. Source of truth: the row and the locks,
// written here by SQL, and pg_stat_activity.backend_start.
#[tokio::test]
async fn stale_announcement_pauses_no_role() {
    let db = TempDb::with_views().await;
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_micros();
    let row = Announce {
        version: "9999_gone".to_owned(),
        at: std::time::SystemTime::UNIX_EPOCH
            + Duration::from_micros(u64::try_from(micros).unwrap()),
    };
    migration_announce::write(db.postgres(), &row)
        .await
        .unwrap();
    let lock = SchemaLock::shared(db.store(), "collect")
        .await
        .unwrap()
        .expect("a stale row pauses no role");
    assert_eq!(lock.announced().await.unwrap(), None);

    // The lock of migrate, "bbmigrat", held on the session that wrote the row, as the migrate that writes it holds it:
    // the row is live.
    let bbmigrat = 0x6262_6d69_6772_6174_i64;
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&bbmigrat])
        .await
        .unwrap();
    assert_eq!(lock.announced().await.unwrap(), Some(row.clone()));
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&bbmigrat])
        .await
        .unwrap();

    // A later migrate, on a session that began after the row: while it holds the lock, before it deletes the row, the
    // row pauses no role.
    let later = own_store(&db).await;
    let holder = new_session(&db).await;
    holder
        .execute("SELECT pg_advisory_lock($1)", &[&bbmigrat])
        .await
        .unwrap();
    assert_eq!(lock.announced().await.unwrap(), None);
    drop(holder);

    // That migrate, with nothing pending, deletes the row.
    let doc = timeout(HANG, migrations::run(&later, &Options::new()))
        .await
        .unwrap()
        .unwrap();
    assert!(doc.applied.is_empty());
    assert_eq!(announcement(&db).await, None);
}

/// The advisory locks in shared mode of this database, granted or asked for: only the schema lock is taken in that
/// mode (docs/spec/deploy.md#upgrade).
async fn shared_locks(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND mode = 'ShareLock' \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// A read of `migrations::announcement` by `reader` that a hold of the table `migration_announce` stops in its middle.
/// While it waits for the table, pg_locks lists each lock of its session: it has no advisory lock, held or asked for.
/// Returns what it read once the hold ends.
async fn stopped_read(db: &TempDb, reader: &Arc<Store>) -> Option<Announce> {
    let table = new_session(db).await;
    table
        .batch_execute("BEGIN; LOCK TABLE migration_announce IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let read = tokio::spawn({
        let reader = Arc::clone(reader);
        async move { migrations::announcement(&reader).await }
    });
    let waiting = async {
        loop {
            let row = db
                .postgres()
                .query_opt(
                    "SELECT pid FROM pg_locks WHERE locktype = 'relation' AND NOT granted \
                     AND relation = 'migration_announce'::regclass \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                    &[],
                )
                .await
                .unwrap();
            if let Some(r) = row {
                return r.get::<_, i32>(0);
            }
        }
    };
    let pid = timeout(HANG, waiting)
        .await
        .unwrap_or_else(|_| panic!("no read waits for the table"));
    let advisory: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
            &[&pid],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(advisory, 0, "advisory locks of the reading session");
    table.batch_execute("COMMIT").await.unwrap();
    timeout(HANG, read).await.unwrap().unwrap().unwrap()
}

// Property: `migrations::announcement`, the read of a role that paused for a migration, takes no schema lock, held or
// asked for, so `migrate` never waits for it nor names it (docs/spec/collect.md#start-stop-crash, "An upgrade": the
// paused role "releases the schema lock, and waits"; docs/spec/deploy.md#upgrade, step 4: `migrate` "names the roles
// that still hold the lock").
// a. Hostile: while a session holds the schema lock in exclusive mode, as `migrate` does while it applies, a row that
//    a killed `migrate` left (written by SQL, no `migrate` holds its lock) reads `None`, and the row of a `migrate`
//    that waits reads at once: a read that took or asked for the lock would wait behind the exclusive hold until HANG.
//    A read that a hold of the table `migration_announce` stops in its middle has no advisory lock, held or asked for.
// b. Race: reads in a loop from before a `migrate` writes its row until after it gives up, while a role that never
//    lets go holds the lock: they see no row, then that row, then no row; the give-up names that role alone.
// c. Race: a `migrate` killed while it waits for that role: beside the shared hold, where a take in shared mode is
//    granted at once, a stopped read has no advisory lock; once the session of the killed `migrate` has ended, its row
//    stays and the read gives `None`.
// Restricted: the stores of the ClickHouse users `collect` and `census`; PostgreSQL has its one role
// (docs/spec/code.md#isolation). Sources of truth: pg_locks and pg_stat_activity; the `migrate` of the store, which
// writes the row and gives up after 300 s of its clock; the key of the schema lock as #624 names it,
// 0x6262736368656d61 ("bbschema").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcement_read_takes_no_lock() {
    let db = TempDb::with_views().await;
    let collect = Arc::new(db.store_as("collect").await);
    let census = db.store_as("census").await;
    let bbschema = 0x6262_7363_6865_6d61_i64;

    // a. The exclusive hold, and a row that a kill left.
    let blocker = new_session(&db).await;
    blocker
        .execute("SELECT pg_advisory_lock($1)", &[&bbschema])
        .await
        .unwrap();
    db.postgres()
        .execute(
            "INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_left_by_a_kill', now())",
            &[],
        )
        .await
        .unwrap();
    for reader in [&*collect, &census] {
        let read = timeout(HANG, migrations::announcement(reader))
            .await
            .expect("the read waits behind the exclusive hold");
        assert_eq!(read.unwrap(), None, "a row left by a killed migrate");
    }

    let extra = [after(1, "probe", PROBE), after(2, "probe_two", PROBE_TWO)];
    let chain = with(&extra);
    let clock = Manual::new(0);
    let o = Options {
        files: files(&chain[..chain.len() - 1]),
        clock: &clock,
        ..Options::new()
    };
    let mut run = pin!(migrations::run(db.store(), &o));
    let mut asked = clock.deadline();
    tokio::select! {
        r = &mut run => panic!("migrate ended with the lock held in exclusive mode: {r:?}"),
        // The fact: migrate asks its clock for the deadline once it has written the announcement.
        _ = asked.wait_for(|d| *d == Some(300_000)) => {}
    }
    for reader in [&*collect, &census] {
        let read = timeout(HANG, migrations::announcement(reader))
            .await
            .expect("the read waits behind the exclusive hold");
        assert_eq!(read.unwrap().unwrap().version, extra[0].full_name());
    }
    let read = stopped_read(&db, &collect).await;
    assert_eq!(read.unwrap().version, extra[0].full_name());
    assert_eq!(shared_locks(&db).await, 0);
    blocker
        .execute("SELECT pg_advisory_unlock($1)", &[&bbschema])
        .await
        .unwrap();
    let doc = timeout(HANG, run).await.unwrap().unwrap();
    assert_eq!(doc.applied.len(), 1);
    assert_eq!(doc.applied[0].name, "probe");
    assert_eq!(migrations::announcement(&collect).await.unwrap(), None);

    // b. A role that never lets go, and reads in a loop from before the row of a `migrate` until after its give-up.
    let holder = SchemaLock::shared(db.store(), "census")
        .await
        .unwrap()
        .unwrap();
    let pid = pid_of(&db, "census").await;
    // The reads before the row and those that saw it; the loop ends at the first read with no row after the row.
    let (seen, mut reads) = tokio::sync::watch::channel((0_u32, 0_u32));
    let reading = tokio::spawn({
        let collect = Arc::clone(&collect);
        let version = extra[1].full_name();
        async move {
            let (mut before, mut with) = (0, 0);
            loop {
                match (migrations::announcement(&collect).await.unwrap(), with) {
                    (Some(a), _) => {
                        assert_eq!(a.version, version);
                        with += 1;
                    }
                    (None, 0) => before += 1,
                    (None, _) => return,
                }
                seen.send_replace((before, with));
            }
        }
    });
    timeout(HANG, reads.wait_for(|(before, _)| *before >= 1))
        .await
        .unwrap()
        .unwrap();
    let clock = Manual::new(1_000);
    let o = Options {
        files: files(&chain),
        clock: &clock,
        ..Options::new()
    };
    let mut run = pin!(migrations::run(db.store(), &o));
    let mut asked = clock.deadline();
    tokio::select! {
        r = &mut run => panic!("migrate ended with the holder still there: {r:?}"),
        _ = asked.wait_for(|d| *d == Some(301_000)) => {}
    }
    timeout(HANG, reads.wait_for(|(_, with)| *with >= 3))
        .await
        .unwrap()
        .unwrap();
    clock.set(301_000);
    let e = timeout(HANG, run).await.unwrap().unwrap_err();
    timeout(HANG, reading).await.unwrap().unwrap();
    assert_eq!(e.exit_code(), 1, "{e}");
    let msg = e.to_string();
    assert_eq!(msg.matches("(pid ").count(), 1, "{msg}");
    assert!(
        msg.contains("bigbrotr census") && msg.contains(&format!("pid {pid},")),
        "{msg}"
    );
    assert_eq!(announcement(&db).await, None);

    // c. A `migrate` killed while it waits for that role: its session ends with its process, and its row stays.
    let killed = own_store(&db).await;
    let clock = Manual::new(2_000);
    let o = Options {
        files: files(&chain),
        clock: &clock,
        ..Options::new()
    };
    {
        let mut run = pin!(migrations::run(&killed, &o));
        let mut asked = clock.deadline();
        tokio::select! {
            r = &mut run => panic!("migrate ended with the holder still there: {r:?}"),
            _ = asked.wait_for(|d| *d == Some(302_000)) => {}
        }
        let read = stopped_read(&db, &collect).await;
        assert_eq!(read.unwrap().version, extra[1].full_name());
    }
    // The session of that `migrate`: the one holder of its lock, "bbmigrat".
    let session: i32 = db
        .postgres()
        .query_one(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = $1",
            &[&0x6262_6d69_6772_6174_i64],
        )
        .await
        .unwrap()
        .get(0);
    drop(killed);
    // The fact: the session of the killed `migrate` has ended, and its locks with it.
    let ended = async {
        loop {
            let left: i64 = db
                .postgres()
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                    &[&session],
                )
                .await
                .unwrap()
                .get(0);
            if left == 0 {
                return;
            }
        }
    };
    timeout(HANG, ended)
        .await
        .expect("the session of the killed migrate ends");
    assert_eq!(
        announcement(&db).await.unwrap().version,
        extra[1].full_name(),
        "the row of the killed migrate stays"
    );
    for reader in [&*collect, &census] {
        assert_eq!(migrations::announcement(reader).await.unwrap(), None);
    }
    assert_eq!(shared_locks(&db).await, 1, "the hold of census alone");
    holder.release().await.unwrap();
}

/// A store of its own as the admin user, as `migrate` opens it: its PostgreSQL connection is the session of that
/// `migrate` alone.
async fn own_store(db: &TempDb) -> Store {
    let ch_url = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    Store::connect(&format!("{ch_url}/{}", db.name()), &db.postgres_url())
        .await
        .unwrap()
}

/// A PostgreSQL session of its own in the database of a pair, begun now.
async fn new_session(db: &TempDb) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// A folder of the test machine as a `file://` target, removed when the test ends.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new(db: &TempDb) -> Folder {
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("bb-migrate-{}", db.name()));
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn target(&self) -> BackupTarget {
        BackupTarget::File {
            root: self.0.clone(),
            url: "file:///mnt/usb/backups".to_owned(),
        }
    }

    /// A complete backup as `backup run` leaves it: `backups/<id>/BACKUP.json`, here with the manifest `m`.
    fn manifest(&self, folder: &str, m: &Manifest) {
        let dir = self.0.join("backups").join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("BACKUP.json"), serde_json::to_vec(m).unwrap()).unwrap();
    }

    fn mode(&self, sub: &str, mode: u32) {
        let path = self.0.join(sub);
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, mode);
        std::fs::set_permissions(&path, perms).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn manifest(id: &str, tag: Option<&str>) -> Manifest {
    Manifest {
        format: ManifestFormat::V1,
        id: id.to_owned(),
        number: 1,
        tag: tag.map(str::to_owned),
        installation: "5e4fb6bc-0b2f-4f0e-a8b9-3c0f4f0f9a11".to_owned(),
        bigbrotr: env!("CARGO_PKG_VERSION").to_owned(),
        database: "bigbrotr".to_owned(),
        bytes_written: 0,
        rebuilt_bytes: 0,
        schema: SchemaVersions {
            clickhouse: 1,
            postgres: 1,
        },
        schema_files: SchemaFiles::default(),
        epoch: Cut {
            last_acked: None,
            insert_day: None,
        },
        tables: Vec::new(),
        files: std::collections::BTreeMap::new(),
        postgres: Vec::new(),
        config: Vec::new(),
    }
}

// Property: with a backup target and record rows, a pending migration needs a complete backup tagged
// `pre-<version of this binary>`: without one migrate exits 2, names `backup run --tag pre-<version>`, and writes
// nothing; with it, with `--no-backup`, or with an empty record it applies. A manifest of another tag, of another
// folder, a folder with no manifest, a file that is no manifest, or a manifest that only another build reads is no such
// backup (hostile), and the message says "that this build reads"; a target that cannot be read is exit 1 with nothing
// written (restricted). Sources of truth: the layout of docs/spec/deploy.md#backup
// (`backups/<id>/BACKUP.json`, the manifest bigbrotr.backup/1) written here, and the rows of system.tables.
#[tokio::test]
async fn pre_backup_required() {
    let db = TempDb::with_views().await;
    let folder = Folder::new(&db);
    let target = || -> Result<BackupTarget, Error> { Ok(folder.target()) };
    let tag = format!("pre-{}", env!("CARGO_PKG_VERSION"));
    let extra = [
        after(1, "probe", PROBE),
        after(2, "probe_two", PROBE_TWO),
        after(3, "probe_three", PROBE_THREE),
    ];
    let chain = with(&extra);
    let run = async |n: usize, no_backup: bool, dry_run: bool| -> Result<MigrateDoc, Error> {
        let o = Options {
            files: files(&chain[..CLICKHOUSE.len() + n]),
            backup: Some(&target),
            no_backup,
            dry_run,
            ..Options::new()
        };
        migrations::run(db.store(), &o).await
    };

    // a. An empty record needs no backup.
    let doc = run(1, false, false).await.unwrap();
    assert_eq!(doc.backup.result, BackupResult::NoRecordRows);
    assert_eq!(doc.applied.len(), 1);

    // b. Record rows and no backup with the tag: refused, also with the hostile neighbours of one.
    db.clickhouse()
        .query("INSERT INTO config_log VALUES (now64(3), repeat('0', 32), 'all', '{}', 0, [])")
        .execute()
        .await
        .unwrap();
    folder.manifest(
        "2026-12-18T0900Z",
        &manifest("2026-12-18T0900Z", Some("pre-0.0.1")),
    );
    folder.manifest(
        "2026-12-18T0901Z",
        &manifest("2026-12-18T0800Z", Some(&tag)),
    );
    folder.manifest("2026-12-18T0902Z", &manifest("2026-12-18T0902Z", None));
    std::fs::create_dir_all(folder.0.join("backups/2026-12-18T0903Z")).unwrap();
    std::fs::create_dir_all(folder.0.join("backups/2026-12-18T0904Z")).unwrap();
    std::fs::write(
        folder.0.join("backups/2026-12-18T0904Z/BACKUP.json"),
        format!("{{\"tag\":\"{tag}\"}}"),
    )
    .unwrap();
    // The backup of a build with another form of the manifest: it has the tag, and this build cannot restore it.
    let mut other = serde_json::to_value(manifest("2026-12-18T0905Z", Some(&tag))).unwrap();
    other.as_object_mut().unwrap().remove("number").unwrap();
    std::fs::create_dir_all(folder.0.join("backups/2026-12-18T0905Z")).unwrap();
    std::fs::write(
        folder.0.join("backups/2026-12-18T0905Z/BACKUP.json"),
        other.to_string(),
    )
    .unwrap();
    let ledger = ch_versions(&db).await;
    let e = run(2, false, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(
        e.to_string().contains(&format!(
            "no complete backup tagged {tag} that this build reads: run bigbrotr backup run --tag {tag} first"
        )),
        "{e}"
    );
    assert!(
        matches!(&e, Error::MigrateRefused { fix, .. } if fix.contains("--no-backup")),
        "{e}"
    );
    let doc = run(2, false, true).await.unwrap();
    assert_eq!(
        doc.backup.result,
        BackupResult::Missing,
        "--dry-run says it and goes on"
    );
    assert_eq!(ch_versions(&db).await, ledger);
    assert!(!has_table(&db, "probe_two").await);
    assert_eq!(announcement(&db).await, None);

    // c. A target that this process cannot read: exit 1, nothing written.
    folder.mode("backups", 0o000);
    let e = run(2, false, false).await.unwrap_err();
    folder.mode("backups", 0o700);
    assert_eq!(e.exit_code(), 1, "{e}");
    assert_eq!(ch_versions(&db).await, ledger);

    // d. The backup with the tag: applied.
    folder.manifest(
        "2026-12-18T1000Z",
        &manifest("2026-12-18T1000Z", Some(&tag)),
    );
    let doc = run(2, false, false).await.unwrap();
    assert_eq!(doc.backup.result, BackupResult::Found);
    assert_eq!(doc.backup.id.as_deref(), Some("2026-12-18T1000Z"));
    assert_eq!(doc.applied[0].name, "probe_two");

    // e. --no-backup, with no backup at all: applied.
    std::fs::remove_dir_all(folder.0.join("backups")).unwrap();
    let doc = run(3, true, false).await.unwrap();
    assert_eq!(doc.backup.result, BackupResult::Skipped);
    assert_eq!(doc.applied[0].name, "probe_three");
}

// Property: an installation that `restore` made needs no backup `pre-<version>` before the first migration after it:
// the mark of the restore is newer than both ledgers and every epoch, and the document names that backup. After that
// migration, or once collect has written an epoch, the exception is over. Hostile: a mark older than the ledgers (a
// restore before the last migration), a mark with no id, and a `restore` row that is not done are no such mark. The
// target is not read for an installation with the mark (its closure fails here). Source of truth:
// docs/spec/deploy.md#upgrade, the job and batch rows planted here, and the ledgers.
#[tokio::test]
async fn restored_installation_needs_no_pre_backup() {
    let db = TempDb::with_views().await;
    let folder = Folder::new(&db);
    let here = || -> Result<BackupTarget, Error> { Ok(folder.target()) };
    let gone = || -> Result<BackupTarget, Error> {
        Err(Error::BackupFailed {
            detail: "the test gives no target".to_owned(),
            fix: String::new(),
        })
    };
    db.clickhouse()
        .query("INSERT INTO config_log VALUES (now64(3), repeat('0', 32), 'all', '{}', 0, [])")
        .execute()
        .await
        .unwrap();
    let chain = with(&[after(1, "probe", PROBE), after(2, "probe_two", PROBE_TWO)]);
    let run = async |n: usize, target: &TargetOf<'_>, dry_run: bool| {
        let o = Options {
            files: files(&chain[..CLICKHOUSE.len() + n]),
            backup: Some(target),
            dry_run,
            ..Options::new()
        };
        migrations::run(db.store(), &o).await
    };
    let mark = async |values: &str| {
        db.postgres()
            .batch_execute(&format!(
                "INSERT INTO job (name, args, state, started, ended) VALUES ('restore', {values})"
            ))
            .await
            .unwrap();
    };

    mark("'{\"id\": \"old\"}', 'done', to_timestamp(1796774400), to_timestamp(1796774400)").await;
    mark("'{}', 'done', now(), now()").await;
    mark("'{\"id\": \"cut\"}', 'failed', now(), now() + interval '1 day'").await;
    mark("'{\"id\": \"now\"}', 'running', now(), NULL").await;
    let e = run(1, &here, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert_eq!(ch_versions(&db).await.len(), CLICKHOUSE.len());

    mark("'{\"id\": \"2026-12-18T1000Z\"}', 'done', now(), now()").await;
    let epoch = async |n: i64, w: &str| {
        db.postgres()
            .batch_execute(&format!(
                "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ({n}, 'live', {w}, 20796, 1, 1)"
            ))
            .await
            .unwrap();
    };
    epoch(1, "to_timestamp(1796774400)").await;
    let doc = run(1, &gone, true).await.unwrap();
    assert_eq!(doc.backup.result, BackupResult::Restored);
    epoch(2, "now()").await;
    let e = run(1, &here, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "collect wrote since the restore: {e}");
    assert_eq!(ch_versions(&db).await.len(), CLICKHOUSE.len());
    db.postgres()
        .batch_execute("DELETE FROM batch WHERE epoch = 2")
        .await
        .unwrap();
    for plan in [true, false] {
        let doc = run(1, &gone, plan).await.unwrap();
        assert_eq!(doc.backup.result, BackupResult::Restored);
        assert_eq!(doc.backup.id.as_deref(), Some("2026-12-18T1000Z"));
    }
    assert!(has_table(&db, "probe").await);

    let e = run(2, &here, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "a migration ran since the restore: {e}");
    assert!(!has_table(&db, "probe_two").await);
}

/// The rows of `migration_announce` as text, read with SQL of this test.
async fn announce_rows(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query("SELECT t::text FROM migration_announce t ORDER BY 1", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

// Property: a build whose version has a suffix asks for the backup of its version without the suffix, the tag that
// `upgrade` takes: `0.2.0-next` needs `pre-0.2.0`, and so does `0.2.0-rc-1` (the part before the first `-`). Hostile:
// a complete backup tagged with the suffix, `pre-0.2.0-next`, is not that backup: the pending migration exits 2, names
// `bigbrotr backup run --tag pre-0.2.0`, and leaves the ledgers, the tables and the announcement as they were. With a
// backup tagged `pre-0.2.0`, `--dry-run` finds it and the migration applies; a newer backup tagged `pre-0.2.0-rc` is
// not the one of `0.2.0-rc-1`. Sources of truth: docs/spec/deploy.md#upgrade and docs/spec/cli.md#upgrade (the tag
// without the suffix), the manifests written here, and the ledgers, tables and announcement read with SQL of this test.
#[tokio::test]
async fn pre_backup_suffix() {
    let db = TempDb::with_views().await;
    let folder = Folder::new(&db);
    let target = || -> Result<BackupTarget, Error> { Ok(folder.target()) };
    let extra = [after(1, "probe", PROBE), after(2, "probe_two", PROBE_TWO)];
    let chain = with(&extra);
    let run = async |release: &'static str, n: usize, dry_run: bool| -> Result<MigrateDoc, Error> {
        let o = Options {
            files: files(&chain[..CLICKHOUSE.len() + n]),
            backup: Some(&target),
            release,
            dry_run,
            ..Options::new()
        };
        migrations::run(db.store(), &o).await
    };
    let state = async || {
        (
            ch_ledger(&db).await,
            pg_ledger(&db).await,
            tables(&db).await,
            announce_rows(&db).await,
        )
    };
    db.clickhouse()
        .query("INSERT INTO config_log VALUES (now64(3), repeat('0', 32), 'all', '{}', 0, [])")
        .execute()
        .await
        .unwrap();

    // a. Only the tag with the suffix: refused, nothing written.
    folder.manifest(
        "2026-12-18T0900Z",
        &manifest("2026-12-18T0900Z", Some("pre-0.2.0-next")),
    );
    let before = state().await;
    let e = run("0.2.0-next", 1, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(
        e.to_string()
            .contains("run bigbrotr backup run --tag pre-0.2.0 first"),
        "{e}"
    );
    assert!(
        matches!(&e, Error::MigrateRefused { fix, .. } if fix.starts_with("bigbrotr backup run --tag pre-0.2.0;")),
        "{e}"
    );
    assert_eq!(state().await, before);
    let plan = run("0.2.0-next", 1, true).await.unwrap();
    assert_eq!(
        (plan.backup.result, plan.backup.tag.as_str()),
        (BackupResult::Missing, "pre-0.2.0")
    );

    // b. The tag without the suffix: found, and the migration applies.
    folder.manifest(
        "2026-12-18T1000Z",
        &manifest("2026-12-18T1000Z", Some("pre-0.2.0")),
    );
    let plan = run("0.2.0-next", 1, true).await.unwrap();
    assert_eq!(
        (
            plan.backup.result,
            plan.backup.tag.as_str(),
            plan.backup.id.as_deref()
        ),
        (BackupResult::Found, "pre-0.2.0", Some("2026-12-18T1000Z"))
    );
    assert_eq!(state().await, before, "--dry-run writes nothing");
    let doc = run("0.2.0-next", 1, false).await.unwrap();
    assert_eq!(doc.backup.result, BackupResult::Found);
    assert_eq!(
        doc.applied
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["probe"]
    );
    assert!(has_table(&db, "probe").await);

    // c. A version with two dashes: the part before the first one.
    folder.manifest(
        "2026-12-18T1100Z",
        &manifest("2026-12-18T1100Z", Some("pre-0.2.0-rc")),
    );
    let plan = run("0.2.0-rc-1", 2, true).await.unwrap();
    assert_eq!(
        (
            plan.backup.result,
            plan.backup.tag.as_str(),
            plan.backup.id.as_deref()
        ),
        (BackupResult::Found, "pre-0.2.0", Some("2026-12-18T1000Z"))
    );
    let doc = run("0.2.0-rc-1", 2, false).await.unwrap();
    assert_eq!(
        doc.applied
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["probe_two"]
    );
}

// Property: a ledger row whose SHA-256 differs from the file makes migrate exit 2 with a message that names the
// migration and the data folder BIGBROTR_DATA, before it writes anything, also with a file pending. Source of truth:
// the file names of migrations/ and docs/spec/deploy.md#upgrade.
#[tokio::test]
async fn fingerprint_names_data_folder() {
    let db = TempDb::with_views().await;
    let record = files_of("postgres", "record");
    db.postgres()
        .execute(
            "UPDATE schema_migrations SET sha256 = repeat('0', 64) WHERE name = 'record'",
            &[],
        )
        .await
        .unwrap();
    let chain = with(&[after(1, "probe", PROBE)]);
    let o = Options {
        files: files(&chain),
        ..Options::new()
    };
    let ledger = ch_versions(&db).await;
    let e = migrations::run(db.store(), &o).await.unwrap_err();
    assert_eq!(e.exit_code(), 2);
    let msg = e.to_string();
    assert!(
        msg.contains(&format!("migrations/postgres/{:04}_record.sql", record.0))
            && msg.contains("BIGBROTR_DATA"),
        "{msg}"
    );
    assert_eq!(ch_versions(&db).await, ledger);
    assert_eq!(announcement(&db).await, None);
}

/// The ledger row of the file `name` of `engine`, read from the folder.
fn files_of(engine: &str, name: &str) -> (u32, String, String) {
    files_in(engine)
        .into_iter()
        .find(|(_, n, _)| n == name)
        .unwrap()
}

// Property: every file declares `-- online` or `-- heavy` in its first line; a PostgreSQL file is online; a heavy file
// has its line `-- rewrite`, an online one none; and the applied part of every file rewrites nothing: after the whole
// chain the database has no mutation, so every rewriting ALTER is in the rewrite of a heavy file. Source of truth:
// system.mutations of ClickHouse, where every statement that rewrites parts leaves a row, also on an empty table
// (measured on 26.8.59.11: MODIFY COLUMN of a type, UPDATE, MATERIALIZE COLUMN; a codec change leaves none).
#[tokio::test]
async fn rewriting_alter_is_declared_heavy() {
    for (engine, list) in [("clickhouse", CLICKHOUSE), ("postgres", POSTGRES)] {
        for m in list {
            let first = m.sql.lines().next().unwrap_or_default().trim_end();
            assert!(
                first == "-- online" || first == "-- heavy",
                "{engine}/{}: first line {first:?}",
                m.file()
            );
            let marks = m
                .sql
                .lines()
                .filter(|l| l.trim_end() == "-- rewrite")
                .count();
            match m.kind() {
                Kind::Online => assert_eq!(marks, 0, "{engine}/{}", m.file()),
                Kind::Heavy => {
                    assert_eq!(
                        engine,
                        "clickhouse",
                        "{}: a PostgreSQL file is online",
                        m.file()
                    );
                    assert_eq!(marks, 1, "{engine}/{}", m.file());
                    for s in statements(m.parts().1.unwrap()) {
                        assert!(s.contains(PARTITION), "{}: {s}", m.file());
                    }
                }
            }
        }
    }
    let db = TempDb::new().await;
    let mutations: Vec<(String, String)> = db
        .clickhouse()
        .query("SELECT table, command FROM system.mutations WHERE database = currentDatabase()")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        mutations,
        [],
        "a statement that rewrites parts in the applied part of a file"
    );
}

/// A heavy file of a test: the schema part adds a column, which rewrites nothing; the rewrite writes it into every
/// part, a mutation.
const HEAVY: &str = "-- heavy\n-- A test file.\n\
    ALTER TABLE config_log ADD COLUMN IF NOT EXISTS heavy_probe UInt8 DEFAULT 1 CODEC(LZ4);\n\
    -- rewrite\n\
    ALTER TABLE config_log MATERIALIZE COLUMN heavy_probe IN PARTITION ID {partition:String};\n";
const HEAVY_TWO: &str = "-- heavy\n\
    ALTER TABLE config_log ADD COLUMN IF NOT EXISTS heavy_two UInt8 DEFAULT 1 CODEC(LZ4);\n\
    -- rewrite\n\
    ALTER TABLE config_log MATERIALIZE COLUMN heavy_two IN PARTITION ID {partition:String};\n";

async fn jobs(db: &TempDb) -> Vec<(String, String, String)> {
    db.postgres()
        .query("SELECT name, args::text, state FROM job ORDER BY id", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

async fn mutations(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.mutations WHERE database = currentDatabase()")
        .fetch_one()
        .await
        .unwrap()
}

// Property: `--dry-run` prints a heavy file with its tables and the size of its rewrite, and the free space that the
// rewrite of its largest partition starts with: the history guard, 5/3 of `disk_free_min_bytes` of the `governor` row,
// and 1.4 × the partition; with no row the guard of `"auto"`, whose floor is 10 GB; migrate applies the schema
// part of a heavy file and runs no rewrite; the rewrite waits until `--confirm=<full name>` queues one job row for
// maintain, and a second confirm adds none; a rewrite that failed is queued again by the next confirm, one that runs or
// is done is not, and the document says the state of the newest row; a confirm of an unknown or online name is exit 2
// and writes nothing; a confirm of a heavy file still pending applies it and queues it in one run. Sources of truth:
// system.parts and system.mutations of ClickHouse, the job table read by SQL, and the rewrite run here by hand.
#[tokio::test]
async fn heavy_waits_for_confirm() {
    let db = TempDb::with_views().await;
    for i in 0..3 {
        db.clickhouse()
            .query(
                "INSERT INTO config_log VALUES (now64(3), repeat(toString(?), 32), 'all', '{}', 0, [])",
            )
            .bind(i)
            .execute()
            .await
            .unwrap();
    }
    let heavy = after(1, "heavy_probe", HEAVY);
    let two = after(2, "heavy_two", HEAVY_TWO);
    let chain = with(&[heavy, two]);
    let one = &chain[..chain.len() - 1];
    let name = heavy.full_name();

    // --dry-run: the size of the rewrite.
    let (partitions, rows, bytes, largest): (u64, u64, u64, u64) = db
        .clickhouse()
        .query(
            "SELECT count(), sum(r), sum(b), max(b) FROM (SELECT sum(rows) AS r, sum(bytes_on_disk) AS b \
             FROM system.parts WHERE database = currentDatabase() AND active AND table = 'config_log' \
             GROUP BY partition_id)",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 3);
    let o = Options {
        files: files(one),
        dry_run: true,
        ..Options::new()
    };
    let doc = migrations::run(db.store(), &o).await.unwrap();
    let p = &doc.pending[0];
    assert_eq!((p.name.as_str(), p.kind), (name.as_str(), Kind::Heavy));
    assert_eq!(p.tables, ["config_log"]);
    assert_eq!((p.partitions, p.rows, p.bytes), (partitions, rows, bytes));
    let needs = |min: u64| min * 5 / 3 + largest * 7 / 5;
    assert_eq!(p.needs_free_bytes, needs(10_000_000_000));
    db.postgres()
        .batch_execute(
            "INSERT INTO governor VALUES (1, now(), 0, 0, 'reading', 'may_start', 'none', 0, 0, 0, 0, 0, 0, 0, \
             '', '{\"store\": {\"disk_free_min_bytes\": 30000000000}}')",
        )
        .await
        .unwrap();
    let governed = migrations::run(db.store(), &o).await.unwrap();
    assert_eq!(governed.pending[0].needs_free_bytes, needs(30_000_000_000));
    assert!(
        p.free_bytes.is_some_and(|f| f > 0) && p.estimate_s >= 1,
        "{p:?}"
    );

    // Applied without consent: the column is there, no rewrite ran, none is queued.
    let o = Options {
        files: files(one),
        ..Options::new()
    };
    let doc = migrations::run(db.store(), &o).await.unwrap();
    assert_eq!(doc.applied[0].name, "heavy_probe");
    assert_eq!(doc.rewrites.len(), 1);
    assert_eq!(
        (
            doc.rewrites[0].name.as_str(),
            doc.rewrites[0].state.as_str()
        ),
        (name.as_str(), "waiting")
    );
    assert_eq!(mutations(&db).await, 0);
    assert_eq!(jobs(&db).await, []);

    // A confirm of no heavy file.
    for wrong in ["9999_nothing", "0001_record", "heavy_probe"] {
        let o = Options {
            files: files(one),
            confirm: Some(wrong),
            ..Options::new()
        };
        let e = migrations::run(db.store(), &o).await.unwrap_err();
        assert_eq!(e.exit_code(), 2, "{wrong}: {e}");
        assert!(e.to_string().contains(wrong), "{e}");
    }
    assert_eq!(jobs(&db).await, []);

    // The consent: one job row, twice.
    for _ in 0..2 {
        let o = Options {
            files: files(one),
            confirm: Some(&name),
            ..Options::new()
        };
        let doc = migrations::run(db.store(), &o).await.unwrap();
        assert!(doc.applied.is_empty());
        assert_eq!(doc.rewrites[0].state, "queued");
    }
    let want = format!("migrate:clickhouse/{name}");
    let queued = jobs(&db).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(
        (queued[0].0.as_str(), queued[0].2.as_str()),
        (want.as_str(), "queued")
    );
    let args: serde_json::Value = serde_json::from_str(&queued[0].1).unwrap();
    assert_eq!(
        args,
        serde_json::json!({"engine": "clickhouse", "version": heavy.version, "name": "heavy_probe"})
    );
    assert_eq!(mutations(&db).await, 0, "migrate never runs a rewrite");
    let confirm = async || {
        let o = Options {
            files: files(one),
            confirm: Some(&name),
            ..Options::new()
        };
        let doc = migrations::run(db.store(), &o).await.unwrap();
        (doc.rewrites[0].state.clone(), jobs(&db).await.len())
    };
    let end = async |state: &str| {
        db.postgres()
            .execute(
                "UPDATE job SET state = $1 WHERE id = (SELECT max(id) FROM job)",
                &[&state],
            )
            .await
            .unwrap();
    };
    end("running").await;
    assert_eq!(confirm().await, ("running".to_owned(), 1));
    end("failed").await;
    assert_eq!(confirm().await, ("queued".to_owned(), 2), "again");
    assert_eq!(confirm().await, ("queued".to_owned(), 2), "once");
    end("done").await;
    assert_eq!(confirm().await, ("done".to_owned(), 2));

    // A heavy file still pending, confirmed in the same run.
    let two_name = two.full_name();
    let o = Options {
        files: files(&chain),
        confirm: Some(&two_name),
        ..Options::new()
    };
    let doc = migrations::run(db.store(), &o).await.unwrap();
    assert_eq!(doc.applied[0].name, "heavy_two");
    let states: Vec<(&str, &str)> = doc
        .rewrites
        .iter()
        .map(|r| (r.name.as_str(), r.state.as_str()))
        .collect();
    assert_eq!(
        states,
        [(name.as_str(), "done"), (two_name.as_str(), "queued")]
    );
    assert_eq!(mutations(&db).await, 0);

    // The source of truth of rewriting_alter_is_declared_heavy: the rewrite, run by hand, is a mutation.
    for s in statements(heavy.parts().1.unwrap()) {
        let s = s.replace(PARTITION, "'all'");
        db.clickhouse().query_raw(&s).execute().await.unwrap();
    }
    assert_eq!(mutations(&db).await, 1);
}

// migrate::heavy_on_new_installation. Property: from an empty database the run writes the row of a heavy file `done`,
// since its table holds no part, also when it stopped before that step and the next run has nothing pending; a second
// run adds no row, and `--confirm` queues nothing. With parts in the table and no row the file reads `waiting`, and no
// later run writes it `done`. `--dry-run` on engines with no table at all needs no space. Source of truth:
// docs/spec/cli.md#migrate ("A new installation has nothing to rewrite"), the `job` rows read by SQL.
#[tokio::test]
async fn heavy_on_new_installation() {
    let heavy = after(1, "heavy_probe", HEAVY);
    let chain = with(&[heavy]);
    let name = heavy.full_name();
    let run = async |db: &TempDb, confirm: Option<&str>, dry_run: bool| {
        let o = Options {
            files: files(&chain),
            confirm,
            dry_run,
            ..Options::new()
        };
        migrations::run(db.store(), &o).await.unwrap()
    };
    let state = |doc: &MigrateDoc| -> Vec<(String, String)> {
        let rows = doc.rewrites.iter();
        rows.map(|r| (r.name.clone(), r.state.clone())).collect()
    };
    let only = |state: &str| [(name.clone(), state.to_owned())];

    let db = TempDb::unmigrated().await;
    let plan = run(&db, None, true).await;
    let planned = plan.pending.iter().find(|p| p.name == name).unwrap();
    assert_eq!((planned.partitions, planned.needs_free_bytes), (0, 0));
    assert_eq!(state(&run(&db, None, false).await), only("done"));
    let row = jobs(&db).await;
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].0, format!("migrate:clickhouse/{name}"));
    assert_eq!(row[0].2, "done");
    assert_eq!(state(&run(&db, Some(&name), false).await), only("done"));
    assert_eq!(jobs(&db).await, row);
    db.postgres().execute("DELETE FROM job", &[]).await.unwrap();
    let again = run(&db, None, false).await;
    assert!(again.applied.is_empty());
    assert_eq!(state(&again), only("done"));

    let filled = TempDb::with_views().await;
    let row = "INSERT INTO config_log VALUES (now64(3), repeat('0', 32), 'all', '{}', 0, [])";
    filled.clickhouse().query(row).execute().await.unwrap();
    for _ in 0..2 {
        assert_eq!(state(&run(&filled, None, false).await), only("waiting"));
    }
    assert_eq!(jobs(&filled).await, []);
}

/// The key of the schema lock as #624 names it, 0x6262736368656d61 ("bbschema").
const BBSCHEMA: i64 = 0x6262_7363_6865_6d61;

// Property: `SchemaLock::lost` settles when the connection of the lock has ended, and only then (#1898). Hostile: the
// backend of one of two holders ended by `pg_terminate_backend`: its `lost` settles, the other stays pending, and a
// second call on the ended one settles at once. Race: the end comes while a role waits on `lost`. Restricted: the
// stores of the ClickHouse users `collect` and `census`; PostgreSQL has its one role. Sources of truth:
// pg_stat_activity, which names each holder `bigbrotr <role>`; pg_locks, where the ended holder's lock is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schema_lock_lost_with_its_connection() {
    let db = TempDb::new().await;
    let collect = SchemaLock::shared(&db.store_as("collect").await, "collect")
        .await
        .unwrap()
        .unwrap();
    let census = SchemaLock::shared(&db.store_as("census").await, "census")
        .await
        .unwrap()
        .unwrap();
    assert!(
        timeout(Duration::ZERO, collect.lost()).await.is_err(),
        "a live connection"
    );
    assert_eq!(shared_locks(&db).await, 2);
    let pid = pid_of(&db, "collect").await;
    let mut waits = pin!(collect.lost());
    tokio::select! {
        biased;
        () = &mut waits => panic!("lost before the end"),
        () = std::future::ready(()) => {}
    }
    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();
    timeout(HANG, waits)
        .await
        .expect("lost settles at the end of the connection");
    timeout(HANG, collect.lost())
        .await
        .expect("an ended connection settles at once");
    assert!(
        timeout(Duration::ZERO, census.lost()).await.is_err(),
        "the other holder"
    );
    assert!(census.announced().await.unwrap().is_none());
    let left: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
            &[&pid],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
    census.release().await.unwrap();
}

/// A `batch` row of `writer` with this epoch, written by `c`; the error text and SQLSTATE of a refusal.
async fn batch_row(
    c: &impl tokio_postgres::GenericClient,
    epoch: i64,
    writer: &str,
) -> Result<(), (String, Option<String>)> {
    c.execute(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES ($1, $2, now(), 0, 0, 0)",
        &[&epoch, &writer],
    )
    .await
    .map(drop)
    .map_err(|e| {
        let code = e.code().map(|c| c.code().to_owned());
        let text = e
            .as_db_error()
            .map_or_else(|| e.to_string(), |d| d.message().to_owned());
        (text, code)
    })
}

async fn batch_epochs(db: &TempDb) -> Vec<i64> {
    db.postgres()
        .query("SELECT epoch FROM batch ORDER BY epoch", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

// Property: a `batch` row is written only while no session holds the schema lock in exclusive mode
// (trigger batch_fence, docs/spec/deploy.md#upgrade, #1898): beside a role's shared hold it is written; beside an
// exclusive hold, as a `migrate` that applies, it is refused with SQLSTATE 55P03 and nothing of its statement stays,
// for collect and for an import; a transaction that wrote one holds off an exclusive take until it ends. Hostile: one
// statement of two rows, the first of them before any refusal, refused whole. Race: the exclusive take while the
// transaction of a row is open, and after its COMMIT. Restricted: no shared mode can be had while the exclusive hold
// lasts. Sources of truth: pg_try_advisory_lock of PostgreSQL on another session; the rows read by SQL; the key as #624
// names it.
#[tokio::test]
async fn batch_row_fenced_by_the_schema_lock() {
    let db = TempDb::new().await;
    let role = SchemaLock::shared(db.store(), "collect")
        .await
        .unwrap()
        .unwrap();
    batch_row(db.postgres(), 1, "collect").await.unwrap();
    role.release().await.unwrap();

    let migrate = new_session(&db).await;
    migrate
        .execute("SELECT pg_advisory_lock($1)", &[&BBSCHEMA])
        .await
        .unwrap();
    let refused = (
        "batch row refused: another session holds the schema lock in exclusive mode (a migrate applies)".to_owned(),
        Some("55P03".to_owned()),
    );
    for writer in ["collect", "import:7"] {
        assert_eq!(
            batch_row(db.postgres(), 2, writer).await,
            Err(refused.clone())
        );
    }
    let two = db
        .postgres()
        .execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (3, 'live', now(), 0, 0, 0), (4, 'live', now(), 0, 0, 0)",
            &[],
        )
        .await;
    assert!(two.is_err(), "{two:?}");
    migrate
        .execute("SELECT pg_advisory_unlock($1)", &[&BBSCHEMA])
        .await
        .unwrap();
    assert_eq!(batch_epochs(&db).await, [1]);
    batch_row(db.postgres(), 5, "collect").await.unwrap();

    // The transaction of a row holds the shared mode to its end.
    let writer = new_session(&db).await;
    writer.batch_execute("BEGIN").await.unwrap();
    batch_row(&writer, 6, "collect").await.unwrap();
    let take = "SELECT pg_try_advisory_lock($1)";
    let got: bool = migrate.query_one(take, &[&BBSCHEMA]).await.unwrap().get(0);
    assert!(
        !got,
        "migrate took the lock beside an open epoch transaction"
    );
    writer.batch_execute("COMMIT").await.unwrap();
    let got: bool = migrate.query_one(take, &[&BBSCHEMA]).await.unwrap().get(0);
    assert!(got, "the lock after the COMMIT");
    assert_eq!(batch_epochs(&db).await, [1, 5, 6]);
}
