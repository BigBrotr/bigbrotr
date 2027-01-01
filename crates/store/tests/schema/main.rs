//! The tests of the migrations themselves (docs/spec/code.md#migrations). Lane store-schema.
#![allow(clippy::unwrap_used, clippy::panic)]

mod access;
mod alert_facts;
mod docs;
mod exact;
mod fixture;
mod job;
mod layout;
mod lists;
mod names;
mod no_trail;
mod overflow;
mod path_pace;
mod pg;
mod postgres_reader;
mod presence;
mod public;
mod reader;
mod relay_status;
mod role_status;
mod rows;
mod statistics;
mod statistics_file;
mod statistics_views;
mod text_index;
mod users;
mod views;
mod views_file;

use std::path::{Path, PathBuf};

use bigbrotr_store::Engine;
use bigbrotr_store::migrations::access::ACCESS;
use bigbrotr_store::migrations::{Migration, STATISTICS, VIEWS, list};
use bigbrotr_store::testkit::TempDb;

/// The user `canon_loader` of docs/spec/security.md#secrets, which the dictionary `relay_of_url_now` logs in as: no password,
/// only from inside the ClickHouse container, `SELECT` on the map table only. An installation defines it in the
/// generated `deploy/clickhouse/users.d`; the shared test engine has no such file, so a test makes it by SQL, with the
/// same host limit and the one grant, on the map table of its own database.
async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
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
const BESIDE: [(&str, &str); 3] = [
    ("access.sql", ACCESS),
    ("statistics.sql", STATISTICS),
    ("views.sql", VIEWS),
];

/// Every difference between the static list and the numbered `.sql` files of `dir`: a file the list lacks, an entry with no
/// file, other bytes, or a list out of order.
fn differences(list: &[Migration], dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|f| f.ends_with(".sql") && BESIDE.iter().all(|(beside, _)| f != beside))
        .collect();
    files.sort();
    for f in &files {
        let bytes = std::fs::read_to_string(dir.join(f)).unwrap();
        match list.iter().find(|m| m.file() == *f) {
            None => out.push(format!("{f}: a file that the list lacks")),
            Some(m) if m.sql != bytes => out.push(format!("{f}: the list holds other bytes")),
            Some(_) => {}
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
// byte. Source of truth: the folder on disk. A planted extra file and a changed byte in a copy of the folder are each found.
#[test]
fn list_equals_directory() {
    for engine in [Engine::ClickHouse, Engine::Postgres] {
        assert_eq!(
            differences(list(engine), &migrations_dir(engine)),
            Vec::<String>::new(),
            "{engine}"
        );
    }
    for (file, text) in BESIDE {
        let file = migrations_dir(Engine::ClickHouse).join(file);
        assert_eq!(std::fs::read_to_string(file).unwrap(), text);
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
        ]
    );
    std::fs::remove_file(copy.join(&first)).unwrap();
    assert!(
        differences(list(Engine::ClickHouse), &copy)
            .contains(&format!("{first}: a list entry with no file"))
    );
    std::fs::remove_dir_all(&copy).unwrap();
}

/// `table.column` of every column of a record table without an explicit codec. A record table is one on the storage
/// policy `record` (docs/spec/data.md#engines); a derived table may leave the default, and an alias is not stored
/// itself.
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

// Property: every stored column of a record table names its codec. Source of truth: the columns that the engine lists; of
// two tables planted here, the one of the record is found by its column with no codec, and the derived one is not.
#[tokio::test]
async fn every_column_names_a_codec() {
    let db = TempDb::new().await;
    assert_eq!(columns_without_codec(&db).await, Vec::<String>::new());

    for (table, policy) in [("planted", "record"), ("planted_too", "derived")] {
        let sql = format!(
            "CREATE TABLE {table} (a UInt8 CODEC(LZ4), b UInt8) ENGINE = MergeTree ORDER BY a SETTINGS storage_policy = '{policy}'"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    assert_eq!(columns_without_codec(&db).await, ["planted.b"]);
}
