//! The tests of the migrations themselves (docs/spec/code.md#migrations). Lane store-schema.
#![allow(clippy::unwrap_used, clippy::panic)]

mod access;
mod alert_facts;
mod docs;
mod exact;
mod fixture;
mod job;
mod layout;
mod names;
mod no_trail;
mod overflow;
mod path_pace;
mod pg;
mod postgres_reader;
mod presence;
mod public;
mod question_views;
mod reader;
mod relay_status;
mod role_status;
mod rows;
mod settled;
mod statistics;
mod statistics_file;
mod statistics_views;
mod text_index;
mod users;
mod views;
mod views_file;

use std::path::{Path, PathBuf};

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::Engine;
use bigbrotr_store::migrations::access::ACCESS;
use bigbrotr_store::migrations::{Migration, STATISTICS, Target, VIEWS, list, statements};
use bigbrotr_store::testkit::TempDb;

/// The user `canon_loader` of docs/spec/security.md#secrets, which the dictionary `canon` logs in as: no password,
/// only from inside the ClickHouse container, `SELECT` on the map table only. An installation defines it in the
/// generated `deploy/clickhouse/users.d`; the shared test engine has no such file, so a test makes it by SQL, with the
/// same host limit and the one grant, on the map table of its own database.
async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

fn migrations_dir(engine: Engine) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../migrations")
        .join(engine.name())
}

/// The files beside the migrations of ClickHouse, each with the text that the binary holds.
fn beside() -> [(&'static str, &'static str); 3] {
    [
        ("access.sql", ACCESS),
        ("statistics.sql", STATISTICS.as_str()),
        ("views.sql", VIEWS.as_str()),
    ]
}

/// Every difference between the static list and the numbered `.sql` files of `dir`: a file the list lacks, an entry with no
/// file, other bytes, a list out of order, or a file whose first line does not declare `online` or `heavy`
/// (docs/spec/deploy.md#upgrade).
fn differences(list: &[Migration], dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|f| f.ends_with(".sql") && beside().iter().all(|(beside, _)| f != beside))
        .collect();
    files.sort();
    for f in &files {
        let bytes = std::fs::read_to_string(dir.join(f)).unwrap();
        match list.iter().find(|m| m.file() == *f) {
            None => out.push(format!("{f}: a file that the list lacks")),
            Some(m) if m.sql != bytes => out.push(format!("{f}: the list holds other bytes")),
            Some(_) => {}
        }
        if !matches!(bytes.lines().next(), Some("-- online" | "-- heavy")) {
            out.push(format!("{f}: the first line is not -- online or -- heavy"));
        }
    }
    for m in list {
        if !files.contains(&m.file()) {
            out.push(format!("{}: a list entry with no file", m.file()));
        }
    }
    if list.windows(2).any(|w| w[0].version >= w[1].version) {
        out.push("the list is not in version order".to_owned());
    }
    out
}

// Property: the static list of crates/store/src/migrations/ equals migrations/<engine>/, file by file and byte by
// byte, and each file declares its kind. Source of truth: the folder on disk. A planted extra file, a changed byte and
// a missing declaration in a copy of the folder are each found.
#[test]
fn list_equals_directory() {
    for engine in [Engine::ClickHouse, Engine::Postgres] {
        assert_eq!(
            differences(list(engine), &migrations_dir(engine)),
            Vec::<String>::new(),
            "{engine}"
        );
    }
    for (file, text) in beside() {
        let file = migrations_dir(Engine::ClickHouse).join(file);
        assert!(text.starts_with(&std::fs::read_to_string(file).unwrap()));
    }

    let copy = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("list_equals_directory_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&copy);
    std::fs::create_dir_all(&copy).unwrap();
    let src = migrations_dir(Engine::ClickHouse);
    for e in std::fs::read_dir(&src).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), copy.join(e.file_name())).unwrap();
    }
    let first = list(Engine::ClickHouse)[0].file();
    std::fs::write(copy.join("9999_planted.sql"), "SELECT 1;\n").unwrap();
    let text = std::fs::read_to_string(copy.join(&first)).unwrap();
    std::fs::write(copy.join(&first), format!("{text}\n")).unwrap();
    assert_eq!(
        differences(list(Engine::ClickHouse), &copy),
        [
            format!("{first}: the list holds other bytes"),
            "9999_planted.sql: a file that the list lacks".to_owned(),
            "9999_planted.sql: the first line is not -- online or -- heavy".to_owned(),
        ]
    );
    std::fs::remove_file(copy.join(&first)).unwrap();
    assert!(
        differences(list(Engine::ClickHouse), &copy)
            .contains(&format!("{first}: a list entry with no file"))
    );
    std::fs::remove_dir_all(&copy).unwrap();
}

/// The files of `list` that rewrite data and do not declare `-- heavy` on their first line. The files run in order in
/// the empty database of `db`, statement by statement as `migrate` runs them; a file rewrites data when the engine
/// counts a new mutation for it in `system.mutations`. An `ADD COLUMN` with a default or a new codec writes no
/// mutation; a type change, `UPDATE`, `DELETE`, `DROP COLUMN` or `MATERIALIZE` does, even on an empty table.
async fn undeclared_rewrites(db: &TempDb, list: &[Migration]) -> Vec<String> {
    let ch = db.clickhouse();
    let mutations = || async {
        ch.query("SELECT count() FROM system.mutations WHERE database = currentDatabase()")
            .fetch_one::<u64>()
            .await
            .unwrap()
    };
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let mut out = Vec::new();
    for m in list {
        let before = mutations().await;
        for s in statements(m.sql) {
            ch.query_raw(&target.statement(s))
                .param("password", db.clickhouse_password())
                .execute()
                .await
                .unwrap_or_else(|e| panic!("{}: {e}", m.file()));
        }
        if mutations().await > before && m.sql.lines().next() != Some("-- heavy") {
            out.push(m.file());
        }
    }
    out
}

/// The PostgreSQL files of `list` that rewrite a table and do not declare `-- heavy` on their first line. The files
/// run in order in the empty database of `db`, each in one transaction as `migrate` runs it; a file rewrites a table
/// when the catalog gives a table that existed before it a new data file (`relfilenode`). An `ADD COLUMN` with no
/// default or a constant one keeps the file; a type change, a volatile default or a `TRUNCATE` writes a new one.
async fn undeclared_rewrites_pg(db: &TempDb, list: &[Migration]) -> Vec<String> {
    let pg = db.postgres();
    let files = || async {
        pg.query(
            "SELECT c.oid::bigint, c.relfilenode::bigint FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind = 'r'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get::<_, i64>(0), r.get::<_, i64>(1)))
        .collect::<Vec<_>>()
    };
    let mut out = Vec::new();
    for m in list {
        let before = files().await;
        pg.batch_execute(&format!("BEGIN;\n{}\n;COMMIT", m.sql))
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", m.file()));
        let after = files().await;
        let rewrote = before
            .iter()
            .any(|(oid, file)| after.iter().any(|(o, f)| o == oid && f != file));
        if rewrote && m.sql.lines().next() != Some("-- heavy") {
            out.push(m.file());
        }
    }
    out
}

// Property: every file whose statements rewrite data declares itself heavy (docs/spec/code.md#migrations,
// docs/spec/deploy.md#upgrade). Source of truth: what the engine itself records for each file: the mutations that
// ClickHouse counts, the new data files of PostgreSQL tables. The files of the repository run first and give no
// finding; of three planted files after them, an online ADD COLUMN passes, an online type change is found, and the same
// change declared heavy passes.
#[tokio::test]
async fn rewriting_alter_is_declared_heavy() {
    let db = TempDb::unmigrated().await;
    let mut planted: Vec<Migration> = list(Engine::ClickHouse)
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect();
    planted.extend([
        Migration {
            version: 9997,
            name: "added",
            sql: "-- online\nALTER TABLE sessions ADD COLUMN IF NOT EXISTS later UInt8 DEFAULT 0 CODEC(LZ4);\n",
        },
        Migration {
            version: 9998,
            name: "retyped",
            sql: "-- online\nALTER TABLE sessions MODIFY COLUMN filter LowCardinality(String) CODEC(ZSTD(3));\n",
        },
        Migration {
            version: 9999,
            name: "declared",
            sql: "-- heavy\nALTER TABLE sessions MODIFY COLUMN filter String CODEC(ZSTD(3));\n",
        },
    ]);
    let mut t = Cases::default();
    t.case(Engine::ClickHouse);
    t.eq(
        undeclared_rewrites(&db, &planted).await,
        ["9998_retyped.sql"],
    );

    let mut planted: Vec<Migration> = list(Engine::Postgres)
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect();
    planted.extend([
        Migration {
            version: 9997,
            name: "added",
            sql: "-- online\nALTER TABLE repeats ADD COLUMN later timestamptz;\n",
        },
        Migration {
            version: 9998,
            name: "retyped",
            sql: "-- online\nALTER TABLE repeats ALTER COLUMN rows TYPE numeric;\n",
        },
        Migration {
            version: 9999,
            name: "declared",
            sql: "-- heavy\nALTER TABLE repeats ALTER COLUMN rows TYPE bigint;\n",
        },
    ]);
    t.case(Engine::Postgres);
    t.eq(
        undeclared_rewrites_pg(&db, &planted).await,
        ["9998_retyped.sql"],
    );
}

/// `table.column` of every column of a record table without an explicit codec. A record table is one on the storage
/// policy `record` (docs/spec/data.md#engines); a derived table may leave the default, and an alias is not stored
/// (docs/spec/data.md#codec-rule).
async fn columns_without_codec(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT concat(table, '.', name) FROM system.columns \
             WHERE database = currentDatabase() AND compression_codec = '' AND default_kind != 'ALIAS' AND table IN \
               (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record') \
             ORDER BY table, position",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: every stored column of a record table names its codec, and the check sees every record table.
// Source of truth: the record tables of v0.1, v0.3, v0.4, v0.5 and v0.10 in docs/spec/data.md#tables, and
// system.columns of the migrated database.
// A planted record table with one column without a codec is found by that column.
#[tokio::test]
async fn every_column_names_a_codec() {
    let db = TempDb::new().await;
    let record: Vec<String> = db
        .clickhouse()
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record' ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        record,
        [
            "alias_tests",
            "certs",
            "checks",
            "config_log",
            "deletion_log",
            "docs",
            "events",
            "headline_log",
            "hosts",
            "imports",
            "ip_info",
            "kind_lists",
            "prune_kept",
            "prune_log",
            "prune_stats",
            "rank_runs",
            "relay_canon",
            "relay_state_log",
            "relays",
            "retention",
            "rounds",
            "samples",
            "sessions",
            "sightings",
            "transitions"
        ]
    );
    assert_eq!(columns_without_codec(&db).await, Vec::<String>::new());

    db.clickhouse()
        .query(
            "CREATE TABLE planted (a UInt8 CODEC(LZ4), b UInt8) ENGINE = MergeTree ORDER BY a \
             SETTINGS storage_policy = 'record'",
        )
        .execute()
        .await
        .unwrap();
    assert_eq!(columns_without_codec(&db).await, ["planted.b"]);
}
