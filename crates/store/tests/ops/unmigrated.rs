//! `scrub` and `reconcile` on a schema that is not this binary's, on an empty record, on a missing table, and the
//! bounds of `--sample` (docs/spec/cli.md#short-commands, docs/spec/cli.md#doctor).

use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::testkit::TempDb;
use clap::Parser;
use serde_json::Value;

use super::{json, record, relays};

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

/// Removes the newest row of the ClickHouse or the PostgreSQL ledger: the schema of an older binary, as the ledger
/// tells it. Returns the version now last in that ledger.
async fn ledger_behind(db: &TempDb, engine: &str) -> u32 {
    let version = last(engine);
    match engine {
        "clickhouse" => db
            .clickhouse()
            .query("DELETE FROM schema_migrations WHERE version = ?")
            .bind(version)
            .execute()
            .await
            .unwrap(),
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
        "SELECT relay || ' ' || stream || ' ' || coalesce(pos::text, '-') FROM cursor ORDER BY 1",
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
    let report = OpsCmd::Doctor.run(store).await.unwrap();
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

/// Runs `cmd` as `store` and checks that it ran nothing and gives the problem that doctor gives: the same exit code,
/// each detail and fix of doctor's findings, and `expected` for each engine behind.
async fn refused(
    cmd: OpsCmd,
    store: &Store,
    doctor: &(u8, Vec<(String, Vec<String>)>),
    expected: &[String],
) {
    let what = format!("{cmd:?}");
    let report = cmd.run(store).await.unwrap();
    assert_eq!(report.exit_code(), 3, "{what}");
    assert_eq!(report.exit_code(), doctor.0, "{what}");
    let text = json(&report);
    assert!(
        text.starts_with("{\"format\":\"bigbrotr.problem/1\","),
        "{what}: {text}"
    );
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert!(doc.get("ok").is_none(), "{what}: {text}");
    let detail = doc["detail"].as_str().unwrap();
    assert_eq!(doctor.1.len(), expected.len(), "{what}");
    for ((d, fix), want) in doctor.1.iter().zip(expected) {
        assert_eq!(d, want, "{what}");
        assert!(detail.contains(d.as_str()), "{what}: {detail}");
        assert_eq!(doc["fix"], serde_json::json!(fix), "{what}");
    }
    let lines = report.text();
    assert!(
        lines.starts_with("error: the schema is older than this binary\n"),
        "{what}: {lines}"
    );
    assert!(lines.ends_with("\n  bigbrotr migrate\n"), "{what}: {lines}");
}

fn behind(engine: &str, at: u32) -> String {
    format!(
        "the {engine} schema is at {at:04} and this binary expects {:04}: the record is not checked",
        last(engine)
    )
}

// Property: on an empty pair (no table, no ledger), on a pair whose ClickHouse ledger is behind this binary and on one
// whose PostgreSQL ledger is, `scrub`, `scrub --sample` and `reconcile` run nothing: each gives the problem that
// `doctor` gives on the same pair (its detail, its fix `bigbrotr migrate`, exit 3), `--json` prints it as a
// `bigbrotr.problem/1`, and neither engine changes, although reconcile would copy a relay and move a sequence. As
// the admin user and as `collect`, the user of the container where `docker compose exec collect` runs them. Source
// of truth: the files of migrations/ for the versions, docs/spec/cli.md#doctor for the text, and the tables and
// sequences read before.
#[tokio::test]
async fn refused_on_a_schema_behind() {
    // `collect` is a user of the engine; the first migrated pair makes it.
    let migrated = TempDb::new().await;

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
        let db = TempDb::new().await;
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
        let collect = db.store_as("collect").await;
        for store in [db.store(), &collect] {
            for cmd in [
                OpsCmd::Scrub { sample: None },
                OpsCmd::Scrub { sample: Some(1) },
                OpsCmd::Reconcile,
            ] {
                refused(cmd, store, &doc, &expected).await;
            }
        }
        assert_eq!(state(&db).await, before, "{engine}");
    }
    drop(migrated);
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
    let db = TempDb::new().await;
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
    let db = TempDb::new().await;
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
