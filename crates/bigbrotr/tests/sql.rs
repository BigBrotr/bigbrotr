//! `bigbrotr sql --dry-run` as a process on the engines of compose.yaml (docs/spec/cli.md#sql,
//! docs/spec/api.md#sql-limits): the document, its text and its refusals. What the engine reads for it is in
//! `crates/store/tests/sql.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use common::role::{clickhouse_admin_url, postgres_url};

/// The content of each event: it must never come out of a dry run.
const CONTENT: &str = "a text of the record";

/// A test database with 1,000 events of kind 1, and the folder of its secret file `ch_reader`, new and its own.
struct World {
    db: TempDb,
    dir: PathBuf,
}

impl World {
    async fn new() -> World {
        let db = TempDb::new().await;
        db.real_user("reader").await;
        db.clickhouse()
            .query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT 1, unhex(repeat('0a', 32)), 1797000000 + number, SHA256(toString(number)), \
                        unhex(repeat('ab', 64)), [], ?, 20, 'full', 20000 FROM numbers(1000)",
            )
            .bind(CONTENT)
            .execute()
            .await
            .unwrap();
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(db.name());
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ch_reader");
        std::fs::write(&file, format!("{}\n", db.clickhouse_password())).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        World { db, dir }
    }

    /// `bigbrotr sql <args>` in the folder of the test.
    fn sql(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .arg("sql")
            .args(args)
            .env_remove("BIGBROTR_CONFIG")
            .env("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&self.db))
            .env("BIGBROTR_POSTGRES_URL", postgres_url(&self.db))
            .env("BIGBROTR_SECRETS_DIR", &self.dir)
            .current_dir(&self.dir)
            .output()
            .unwrap()
    }

    /// The document of `sql --json <args>`, with the exit code.
    fn document(&self, args: &[&str]) -> (Option<i32>, Value) {
        let out = self.sql(&[&["--json"], args].concat());
        let doc = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
        (out.status.code(), doc)
    }
}

// Property: `--dry-run --json` prints one `bigbrotr.sql/1` with the estimate and no item, valid under the schema that
// `schema json sql` prints; the text has the same numbers and the three limits of `bb_reader`; neither holds a value of
// the record. Source of truth: docs/spec/cli.md#sql and #json-contract, the 1,000 events written here, the profile of
// docs/spec/api.md#sql-limits (600 s, 4 GB) and the bytes of a result in the profile of the engine.
#[tokio::test]
async fn dry_run_document() {
    let w = World::new().await;
    // The profile is of the whole server: its `max_result_bytes` is of the machine for which the first test made it.
    let result_bytes: u64 =
        w.db.clickhouse()
            .query(
                "SELECT toUInt64(assumeNotNull(value)) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_reader' AND setting_name = 'max_result_bytes'",
            )
            .fetch_one()
            .await
            .unwrap();
    let statement = "SELECT id, content FROM bb_events";
    let (code, doc) = w.document(&["--dry-run", statement]);
    assert_eq!(code, Some(0), "{doc}");
    let e = &doc["estimate"];
    let table = format!("{}.events", w.db.name());
    assert_eq!(
        doc,
        json!({
            "format": "bigbrotr.sql/1", "ok": true, "items": [], "next": null,
            "estimate": {
                "tables": [{ "table": table, "parts": 1, "rows": 1_000, "marks": e["marks"] }],
                "parts": 1, "rows": 1_000, "marks": e["marks"], "subquery_rows": 0, "slow": true,
                "limits": {
                    "max_time_ms": 600_000, "max_memory_bytes": 4_000_000_000_u64,
                    "max_result_bytes": result_bytes,
                },
            },
        })
    );
    let printed = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "json", "sql"])
        .output()
        .unwrap();
    let root: Value = serde_json::from_slice(&printed.stdout).unwrap();
    let mut errors = Vec::new();
    common::schema::validate(&root, &root, &doc, "$", &mut errors);
    assert_eq!(errors, Vec::<String>::new());

    let out = w.sql(&["--dry-run", statement]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    for line in [
        format!("{table}\t1000\t1\t{}", e["marks"]),
        format!(
            "would read 1000 rows (parts: 1, marks: {}) · the statement did not run",
            e["marks"]
        ),
        format!(
            "limits of bb_reader: max_execution_time 600 s · max_memory_usage 4 GB · max_result_bytes {} GB",
            result_bytes / 1_000_000_000
        ),
        "slow: add a kind and a created_at range".to_owned(),
    ] {
        assert!(text.lines().any(|l| l == line), "{line}: {text}");
    }
    assert!(!text.contains(CONTENT), "{text}");
}

// Property: a statement that the engine does not estimate exits 1 with `sql-failed`: a syntax error at its place in the
// statement and with no query of `sql` in the text, two statements, an empty one, a write, a statement that is no
// query, a table that `reader` may not read, a limit that it may not raise, a read over a limit that the statement
// sets. A `FORMAT` clause exits 2 with `sql-refused`. `--dry-run` with `--out`, or with no statement, exits 2 and
// writes no file. Nothing of it changes the record. Source of truth: docs/spec/cli.md#sql and #exit-codes, the error
// names of ClickHouse, and the grants and the profile of docs/spec/api.md#sql-limits.
#[tokio::test]
async fn dry_run_refusals() {
    let w = World::new().await;
    for (statement, texts) in [
        (
            "SELECT 1 FRM x",
            &["failed at position 14 (x)", "(SYNTAX_ERROR)"][..],
        ),
        (
            "SELECT 1; SELECT 2",
            &["Multi-statements are not allowed", "(SYNTAX_ERROR)"],
        ),
        ("", &["Empty query", "(SYNTAX_ERROR)"]),
        (
            "INSERT INTO relay_urls (id) VALUES (1)",
            &["Only SELECT is supported", "(INCORRECT_QUERY)"],
        ),
        ("DROP TABLE events", &["ClickHouse estimates only a SELECT"]),
        (
            "SET max_execution_time = 5",
            &["ClickHouse estimates only a SELECT"],
        ),
        ("SHOW TABLES", &["ClickHouse estimates only a SELECT"]),
        ("SELECT name FROM system.users", &["(ACCESS_DENIED)"]),
        (
            "SELECT 1 SETTINGS max_memory_usage = 8000000000",
            &["(SETTING_CONSTRAINT_VIOLATION)"],
        ),
        (
            "SELECT id FROM bb_events SETTINGS max_rows_to_read = 10",
            &["(TOO_MANY_ROWS)"],
        ),
    ] {
        let (code, doc) = w.document(&["--dry-run", statement]);
        assert_eq!(code, Some(1), "{statement}: {doc}");
        assert_eq!(doc["type"], "/docs/problems#sql-failed", "{statement}");
        let detail = doc["detail"].as_str().unwrap();
        for text in texts {
            assert!(detail.contains(text), "{statement}: {detail}");
        }
        for own in ["formatQuery", "EXPLAIN", CONTENT] {
            let engine = statement.starts_with("INSERT") && own == "EXPLAIN";
            assert!(engine || !detail.contains(own), "{statement}: {detail}");
        }
    }
    let (code, doc) = w.document(&["--dry-run", "SELECT 1 AS x FORMAT CSV"]);
    assert_eq!(code, Some(2), "{doc}");
    assert_eq!(doc["type"], "/docs/problems#sql-refused");

    for args in [
        &["--dry-run", "SELECT id FROM bb_events", "--out", "x.csv"][..],
        &["--dry-run"],
    ] {
        let out = w.sql(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
    }
    let files: Vec<_> = std::fs::read_dir(&w.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(files, ["ch_reader"]);
    let rows: u64 =
        w.db.clickhouse()
            .query("SELECT count() FROM events FINAL")
            .fetch_one()
            .await
            .unwrap();
    assert_eq!(rows, 1_000);
}
