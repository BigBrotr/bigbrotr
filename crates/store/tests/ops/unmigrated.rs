//! `scrub` and `reconcile` on a schema that is not this binary's, on an empty record, on a missing table, and the
//! bounds of `--sample` (docs/spec/cli.md#short-commands, docs/spec/cli.md#doctor).

use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::testkit::TempDb;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_store::{Error, Store, StoreCmd};
use clap::Parser;

use super::{record, relays};

/// The last migration of `engine` in migrations/, read from the file names: the version this binary expects.
fn last(engine: &str) -> u32 {
    let dir = format!("{}/../../migrations/{engine}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            name.strip_suffix(".sql")?.split_once('_')?.0.parse().ok()
        })
        .max()
        .unwrap()
}

/// Removes the newest row of the ClickHouse or the PostgreSQL ledger: a schema behind this binary, as the ledger tells
/// it. In ClickHouse the ledger then has the mark of that file, as a `migrate` that stopped before the row leaves it
/// (docs/spec/data.md#migrations, "Run again"): tables with no row and no mark are a database of another build.
/// Returns the version now last in that ledger.
async fn ledger_behind(db: &TempDb, engine: &str) -> u32 {
    let version = last(engine);
    match engine {
        "clickhouse" => {
            db.clickhouse()
                .query("DELETE FROM schema_migrations WHERE version = ?")
                .bind(version)
                .execute()
                .await
                .unwrap();
            let file = bigbrotr_store::migrations::CLICKHOUSE
                .iter()
                .find(|m| m.version == version)
                .unwrap();
            db.clickhouse()
                .query_raw(&format!(
                    "ALTER TABLE schema_migrations MODIFY COMMENT 'applying {} {}'",
                    file.full_name(),
                    file.sha256()
                ))
                .execute()
                .await
                .unwrap();
        }
        _ => {
            db.postgres()
                .execute(
                    "DELETE FROM schema_migrations WHERE version = $1",
                    &[&i32::try_from(version).unwrap()],
                )
                .await
                .unwrap();
        }
    }
    version - 1
}

/// What reconcile would change on this pair: the tables of each engine, the relay copies in ClickHouse, and the
/// cursors and the three sequences in PostgreSQL.
async fn state(db: &TempDb) -> (Vec<String>, u64, Vec<String>) {
    let ch = db.clickhouse();
    let tables: Vec<String> = ch
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    let pg = db.postgres();
    let mut rows: Vec<String> = pg
        .query(
            "SELECT relkind::text || ' ' || relname FROM pg_class \
             WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r', 'S') ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    if tables.is_empty() {
        return (tables, 0, rows);
    }
    let copies = ch
        .query("SELECT count() FROM relays")
        .fetch_one()
        .await
        .unwrap();
    for sql in [
        "SELECT relay || ' ' || coalesce(pos::text, '-') FROM cursor ORDER BY 1",
        "SELECT 'relay_id_seq ' || last_value || ' ' || is_called FROM relay_id_seq \
         UNION ALL SELECT 'host_id_seq ' || last_value || ' ' || is_called FROM host_id_seq \
         UNION ALL SELECT 'session_id ' || last_value || ' ' || is_called FROM session_id",
    ] {
        rows.extend(
            pg.query(sql, &[])
                .await
                .unwrap()
                .iter()
                .map(|r| r.get::<_, String>(0)),
        );
    }
    (tables, copies, rows)
}

/// `doctor` on the same pair: its exit code and the detail and fix of each of its findings.
async fn doctor(store: &Store) -> (u8, Vec<(String, Vec<String>)>) {
    let report = OpsCmd::Doctor {
        full: false,
        strict: false,
        report: false,
        probe: false,
        facts: Default::default(),
    }
    .run(store)
    .await
    .unwrap();
    let OpsReport::Doctor(doc) = &report else {
        panic!("not a doctor document: {report:?}");
    };
    let findings = doc
        .findings
        .iter()
        .map(|f| (f.detail.clone(), f.fix.clone()))
        .collect();
    (report.exit_code(), findings)
}

/// Runs `cmd` as `store` and checks that it ran nothing and fails with the problem that doctor gives: the same exit
/// code, each detail of doctor's findings, whose fix is `bigbrotr migrate`, and `expected` for each engine behind.
async fn refused(
    cmd: OpsCmd,
    store: &Store,
    doctor: &(u8, Vec<(String, Vec<String>)>),
    expected: &[String],
) {
    let what = format!("{cmd:?}");
    let e = match cmd.run(store).await {
        Err(e) => e,
        Ok(report) => panic!("{what} ran on a schema behind: {report:?}"),
    };
    assert_eq!(e.exit_code(), 3, "{what}: {e}");
    assert_eq!(e.exit_code(), doctor.0, "{what}: {e}");
    let Error::Behind { details } = &e else {
        panic!("{what}: not Behind: {e}");
    };
    let doctor_details: Vec<&String> = doctor.1.iter().map(|(d, _)| d).collect();
    assert_eq!(details.iter().collect::<Vec<_>>(), doctor_details, "{what}");
    assert_eq!(details.as_slice(), expected, "{what}");
    for (_, fix) in &doctor.1 {
        assert_eq!(fix, &["bigbrotr migrate"], "{what}");
    }
    assert_eq!(
        e.to_string(),
        format!("{}; nothing was changed", expected.join("; ")),
        "{what}"
    );
}

fn behind(engine: &str, at: u32) -> String {
    format!(
        "the {engine} schema is at {at:04} and this binary expects {:04}: the record is not checked",
        last(engine)
    )
}

// Property: on an empty pair (no table, no ledger), on a pair whose ClickHouse ledger is behind this binary and on one
// whose PostgreSQL ledger is, `scrub`, `scrub --sample` and `reconcile` run nothing: each fails with the problem that
// `doctor` gives on the same pair (its detail, its fix `bigbrotr migrate`, exit 3), and neither engine changes,
// although reconcile would copy a relay and move a sequence. As the admin user, as `collect`, the user of the
// container where `docker compose exec collect` runs them, and as `census`, each with the grants of the migrations. The binary prints the `Err` as a problem:
// crates/bigbrotr/tests/cli.rs. Source of truth: the files of migrations/ for the versions, docs/spec/cli.md#doctor
// for the text, and the tables and sequences read before.
#[tokio::test]
async fn refused_on_a_schema_behind() {
    // `collect` and `census` are users of the engine; the first migrated pair makes them.
    let migrated = TempDb::with_views().await;

    let empty = TempDb::unmigrated().await;
    let before = state(&empty).await;
    let doc = doctor(empty.store()).await;
    let expected = [behind("clickhouse", 0), behind("postgres", 0)];
    for cmd in [
        OpsCmd::Scrub { sample: None },
        OpsCmd::Scrub { sample: Some(1) },
        OpsCmd::Reconcile,
    ] {
        refused(cmd, empty.store(), &doc, &expected).await;
    }
    assert_eq!(state(&empty).await, before);

    for engine in ["clickhouse", "postgres"] {
        let db = TempDb::with_views().await;
        super::record(&db, &synthetic(3)).await;
        relays(&db, 1).await;
        db.postgres()
            .batch_execute("SELECT setval('relay_id_seq', 1, false)")
            .await
            .unwrap();
        let at = ledger_behind(&db, engine).await;
        let before = state(&db).await;
        let doc = doctor(db.store()).await;
        let expected = [behind(engine, at)];
        for user in [None, Some("collect"), Some("census")] {
            // One store at a time: with the store of `db`, the 2 PostgreSQL connections of a test.
            let other = match user {
                Some(user) => Some(db.store_as(user).await),
                None => None,
            };
            for cmd in [
                OpsCmd::Scrub { sample: None },
                OpsCmd::Scrub { sample: Some(1) },
                OpsCmd::Reconcile,
            ] {
                refused(cmd, other.as_ref().unwrap_or(db.store()), &doc, &expected).await;
            }
        }
        assert_eq!(state(&db).await, before, "{engine}");
    }
    drop(migrated);
}

// Property: `scrub` and `reconcile` that run while `migrate` runs on the same pair never run on a part of the schema:
// before the last ledger row of both engines each fails with `Error::Behind` (exit 3); from the first run that passes
// on, each passes, as each passes once migrate returns. Source of truth: the ledger rows, which migrate writes after
// the statements of each file (docs/spec/data.md#migrations), and the result of migrate itself.
#[tokio::test]
async fn refused_while_migrate_runs() {
    let db = TempDb::unmigrated().await;
    let reader = super::another_store(&db).await;
    let done = AtomicBool::new(false);
    let migrate = async {
        let applied = StoreCmd::Migrate(Default::default()).run(db.store()).await;
        done.store(true, Ordering::SeqCst);
        applied
    };
    let reads = async {
        let (mut behind, mut passed) = (0_u32, 0_u32);
        loop {
            let finished = done.load(Ordering::SeqCst);
            for cmd in [
                OpsCmd::Scrub { sample: None },
                OpsCmd::Scrub { sample: Some(1) },
                OpsCmd::Reconcile,
            ] {
                let what = format!("{cmd:?}");
                match cmd.run(&reader).await {
                    Err(Error::Behind { .. }) => {
                        assert!(!finished && passed == 0, "{what}: behind after migrate");
                        behind += 1;
                    }
                    Ok(report) => {
                        assert_eq!(report.exit_code(), 0, "{what}: {report:?}");
                        passed += 1;
                    }
                    Err(e) => panic!("{what}: {e}"),
                }
            }
            if finished {
                return (behind, passed);
            }
        }
    };
    let (applied, (behind, passed)) = tokio::join!(migrate, reads);
    assert!(applied.is_ok(), "{applied:?}");
    assert!(
        behind > 0 && passed >= 3,
        "behind {behind}, passed {passed}"
    );
}

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: OpsCmd,
}

// Property: `--sample 0` is a usage error, exit 2, before any engine is read; `--sample 1` parses. Source of truth:
// docs/spec/cli.md#exit-codes (2: usage) and the `scrub` row of docs/spec/cli.md#short-commands.
#[test]
fn sample_zero_is_usage() {
    let Err(e) = Cli::try_parse_from(["bigbrotr", "scrub", "--sample", "0"]) else {
        panic!("--sample 0 parsed");
    };
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(matches!(
        Cli::try_parse_from(["bigbrotr", "scrub", "--sample", "1"])
            .unwrap()
            .cmd,
        OpsCmd::Scrub { sample: Some(1) }
    ));
}

// Property: on a migrated pair with no row, scrub checks the whole record, which holds nothing: ok, 0 checked, exit 0,
// as doctor exits 0 on it; a sample above the rows checks each row once. Source of truth: the number of events the
// test wrote, and doctor on the same pair.
#[tokio::test]
async fn empty_record_and_large_samples() {
    let db = TempDb::with_views().await;
    assert_eq!(doctor(db.store()).await, (0, Vec::new()));
    for sample in [None, Some(3)] {
        let report = OpsCmd::Scrub { sample }.run(db.store()).await.unwrap();
        let OpsReport::Scrub(doc) = &report else {
            panic!("not a scrub document: {report:?}");
        };
        assert_eq!((doc.ok, doc.checked, report.exit_code()), (true, 0, 0));
    }
    let report = OpsCmd::Reconcile.run(db.store()).await.unwrap();
    assert!(matches!(report, OpsReport::Reconcile(_)), "{report:?}");

    record(&db, &synthetic(5)).await;
    for sample in [None, Some(5), Some(6), Some(u64::MAX)] {
        let report = OpsCmd::Scrub { sample }.run(db.store()).await.unwrap();
        let OpsReport::Scrub(doc) = &report else {
            panic!("not a scrub document: {report:?}");
        };
        assert_eq!(
            (doc.checked, doc.bad, report.exit_code()),
            (5, 0, 0),
            "{sample:?}"
        );
    }
}

// Property: a migrated pair whose `events` table is gone is an engine error that names the table, never a scrub of no
// row, with and without a sample, as the admin user and as `collect`. Source of truth: the table the test dropped.
#[tokio::test]
async fn missing_events_table_is_an_error() {
    let db = TempDb::with_views().await;
    record(&db, &synthetic(5)).await;
    db.clickhouse()
        .query("DROP TABLE events SETTINGS check_table_dependencies = 0")
        .execute()
        .await
        .unwrap();
    let collect = db.store_as("collect").await;
    for store in [db.store(), &collect] {
        for sample in [None, Some(2)] {
            let Err(e) = OpsCmd::Scrub { sample }.run(store).await else {
                panic!("scrub ran with no events table");
            };
            assert_eq!(e.exit_code(), 1, "{e}");
            assert!(e.to_string().contains("UNKNOWN_TABLE"), "{e}");
        }
    }
}
