//! The tests of the migrations themselves (docs/spec/code.md#migrations). Lane store-schema.
#![allow(clippy::unwrap_used, clippy::panic)]

mod rows;
mod settled;

use std::path::{Path, PathBuf};

use bigbrotr_store::Engine;
use bigbrotr_store::migrations::{Migration, list};
use bigbrotr_store::testkit::TempDb;

fn migrations_dir(engine: Engine) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../migrations")
        .join(engine.name())
}

/// Every difference between the static list and the `.sql` files of `dir`: a file the list lacks, an entry with no
/// file, other bytes, a list out of order, or a file whose first line does not declare `online` or `heavy`
/// (docs/spec/deploy.md#upgrade).
fn differences(list: &[Migration], dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|f| f.ends_with(".sql"))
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

/// `table.column` of every column of a record table without an explicit codec. A record table is one on the storage
/// policy `record` (docs/spec/data.md#engines); a derived table may leave the default (docs/spec/data.md#codec-rule).
async fn columns_without_codec(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT concat(table, '.', name) FROM system.columns \
             WHERE database = currentDatabase() AND compression_codec = '' AND table IN \
               (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record') \
             ORDER BY table, position",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: every column of a record table names its codec, and the check sees every record table.
// Source of truth: the record tables of v0.1 in docs/spec/data.md#tables, and system.columns of the migrated database.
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
        ["config_log", "events", "relays", "sessions", "sightings"]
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
