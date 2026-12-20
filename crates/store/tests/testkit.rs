//! `TempDb` on the shared engines of compose.yaml (docs/spec/code.md#integration, docs/spec/code.md#isolation).
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_store::testkit::TempDb;
use tokio::task::JoinSet;

// Property: the user collect that the migration creates can insert into events and cannot drop it.
// Source of truth: the grants of docs/spec/code.md#isolation (SELECT and INSERT, no DROP) and the ClickHouse access
// error code 497, ACCESS_DENIED.
#[tokio::test]
async fn collect_user_cannot_drop() {
    let db = TempDb::new().await;
    let collect = db.clickhouse_as("collect");

    let e = collect
        .query("DROP TABLE events")
        .execute()
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("ACCESS_DENIED") && e.contains("497"), "{e}");

    collect
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (1, unhex(repeat('aa', 32)), 1700000000, unhex(repeat('bb', 32)), unhex(repeat('cc', 64)), \
             [['p', 'x']], 'hello', 5, 'full', 20000)",
        )
        .execute()
        .await
        .unwrap();
    let rows: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

// Property: 16 pairs made at once all migrate; their removal leaves the shared users and every other database alone,
// and leaves none of the 16. Source of truth: system.users, system.databases, pg_roles and pg_database, read
// through a 17th pair that lives on.
#[tokio::test]
async fn parallel_databases() {
    let probe = TempDb::new().await;
    let mut set = JoinSet::new();
    for _ in 0..16 {
        set.spawn(TempDb::new());
    }
    let dbs = set.join_all().await;
    let mut names: Vec<String> = dbs.iter().map(|d| d.name().to_owned()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 16);
    for db in &dbs {
        let ledger: u64 = db
            .clickhouse()
            .query("SELECT count() FROM schema_migrations")
            .fetch_one()
            .await
            .unwrap();
        assert!(ledger > 0, "{} is not migrated", db.name());
    }
    drop(dbs);

    let users: u64 = probe
        .clickhouse()
        .query("SELECT count() FROM system.users WHERE name = 'collect'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(users, 1, "the ClickHouse user collect");
    let roles: i64 = probe
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_roles WHERE rolname = 'bigbrotr'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(roles, 1, "the PostgreSQL role bigbrotr");

    let left: u64 = probe
        .clickhouse()
        .query("SELECT count() FROM system.databases WHERE has(?, name)")
        .bind(&names)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(left, 0, "ClickHouse databases left");
    let grants: u64 = probe
        .clickhouse()
        .query("SELECT count() FROM system.grants WHERE has(?, database)")
        .bind(&names)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(grants, 0, "grants on removed databases");
    let left: i64 = probe
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_database WHERE datname = ANY($1)",
            &[&names],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0, "PostgreSQL databases left");
    // The pair that lived on is still whole.
    let ledger: u64 = probe
        .clickhouse()
        .query("SELECT count() FROM schema_migrations")
        .fetch_one()
        .await
        .unwrap();
    assert!(ledger > 0);
}

// Property: a pair of `TempDb::without_fsync` has no table that fsyncs a part, and an insert of the user `collect` into
// `events` there runs with no fsync; a pair of `TempDb::new` made at the same time keeps the fsync of the migrations,
// so the change stays in its own database. Source of truth: the DDL of each table in `system.tables`, and the count
// of fsync calls that the server gives each insert (`ProfileEvents['FileSync']` of `system.query_log`).
#[tokio::test]
async fn without_fsync_writes_parts_with_no_fsync() {
    let (synced, unsynced) = tokio::join!(TempDb::new(), TempDb::without_fsync());
    let fsync_tables = "SELECT count() FROM system.tables WHERE database = currentDatabase() \
                        AND match(create_table_query, 'fsync_(after_insert|part_directory) = 1')";
    let insert = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                  VALUES (1, unhex(repeat('aa', 32)), 1700000000, unhex(repeat('bb', 32)), unhex(repeat('cc', 64)), \
                  [], '', 0, 'full', 20000)";
    let fsyncs = "SELECT ProfileEvents['FileSync'] FROM system.query_log WHERE current_database = ? \
                  AND type = 'QueryFinish' AND query_kind = 'Insert' AND user = 'collect'";
    let mut seen = Vec::new();
    for db in [&synced, &unsynced] {
        let tables: u64 = db
            .clickhouse()
            .query(fsync_tables)
            .fetch_one()
            .await
            .unwrap();
        // As the writer inserts: the part is on disk when the insert ends.
        db.clickhouse_as("collect")
            .query(insert)
            .with_setting("async_insert", "0")
            .execute()
            .await
            .unwrap();
        let calls: Vec<u64> = db.query_log(fsyncs, 1).await;
        seen.push((tables, calls));
    }
    assert!(
        seen[0].0 > 0 && seen[0].1.len() == 1 && seen[0].1[0] > 0,
        "new: {seen:?}"
    );
    assert_eq!(seen[1], (0, vec![0]), "without_fsync");
}
