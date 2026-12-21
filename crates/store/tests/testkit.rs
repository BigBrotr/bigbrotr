//! `TempDb` on the shared engines of compose.yaml (docs/spec/code.md#integration, docs/spec/code.md#isolation).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::panic::AssertUnwindSafe;

use bigbrotr_store::testkit::{self, TempDb};
use futures_util::FutureExt;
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

/// The rows of `sql` with its one `?` bound to `user`, each row as one text: the access state of a user.
async fn access(db: &TempDb, sql: &str, user: &str) -> Vec<String> {
    db.clickhouse()
        .query(sql)
        .bind(user)
        .fetch_all()
        .await
        .unwrap()
}

/// How many users of the server are named `name`.
async fn users_named(db: &TempDb, name: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.users WHERE name = ?")
        .bind(name)
        .fetch_one()
        .await
        .unwrap()
}

// Property: the reader of a test has what `reader` has in the test database and nothing more: the same grants, each on
// this database; the same roles; the same settings profiles, in their order; the same login (storage, the kind of
// password, the hosts, the default roles); and it logs in with the password of the engine URL, as the current user of
// its queries, and reads the record. Two calls at once give the same user. Source of truth: system.grants,
// system.role_grants, system.settings_profile_elements and system.users for `reader`, which migrate made in this
// database (docs/spec/api.md#sql-limits, docs/spec/code.md#isolation).
#[tokio::test]
async fn reader_has_what_reader_has() {
    let db = TempDb::new().await;
    // Race: two calls at once.
    let (user, again) = tokio::join!(db.reader(), db.reader());
    assert_eq!(user, format!("{}_reader", db.name()));
    assert_eq!(again, user);

    let grants = "SELECT toString(tuple(access_type, database, table, column, is_partial_revoke, grant_option)) \
                  FROM system.grants WHERE user_name = ? ORDER BY 1";
    let mine = access(&db, grants, &user).await;
    let of_reader: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT toString(tuple(access_type, database, table, column, is_partial_revoke, grant_option)) \
             FROM system.grants WHERE user_name = 'reader' AND database = ? ORDER BY 1",
        )
        .bind(db.name())
        .fetch_all()
        .await
        .unwrap();
    assert!(!mine.is_empty());
    assert_eq!(mine, of_reader, "grants");
    for (what, sql) in [
        (
            "roles",
            "SELECT toString(tuple(granted_role_name, granted_role_is_default, with_admin_option)) \
             FROM system.role_grants WHERE user_name = ? ORDER BY 1",
        ),
        (
            "profiles",
            "SELECT toString(tuple(index, inherit_profile, setting_name, value, min, max, writability)) \
             FROM system.settings_profile_elements WHERE user_name = ? ORDER BY index",
        ),
        (
            "login",
            "SELECT toString(tuple(storage, auth_type, valid_until, host_ip, host_names, host_names_regexp, \
             host_names_like, default_roles_all, default_roles_list, default_roles_except, grantees_any, \
             grantees_list, grantees_except, default_database)) FROM system.users WHERE name = ?",
        ),
    ] {
        let mine = access(&db, sql, &user).await;
        assert_eq!(mine, access(&db, sql, "reader").await, "{what}");
        assert!(what == "roles" || !mine.is_empty(), "{what}");
    }

    let reader = db.clickhouse_as(&user);
    let me: String = reader
        .query("SELECT currentUser()")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(me, user);
    let events: u64 = reader
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(events, 0);
}

/// A query of `user` in `db` that runs until it is killed, or until its client goes: a test that fails ends it.
fn hold(db: &TempDb, user: &str) -> tokio::task::JoinHandle<Result<(), clickhouse::error::Error>> {
    let ch = db.clickhouse_as(user);
    tokio::spawn(async move {
        ch.query(
            "SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100",
        )
        .with_setting("cancel_http_readonly_queries_on_client_close", "1")
        .execute()
        .await
    })
}

// Property: the reader of a test has query slots of its own. While it holds 16 queries, its 17th fails with code 202
// (TOO_MANY_SIMULTANEOUS_QUERIES): the limit of `reader` is in force for it; and the reader of another test runs a
// query at once. The shared `reader` takes no part. Source of truth: the 16 slots of `max_concurrent_queries_for_user`
// of docs/spec/api.md#sql-limits, the code that ClickHouse answers, and system.processes read as the admin user.
#[tokio::test]
async fn reader_has_query_slots_of_its_own() {
    let (a, b) = tokio::join!(TempDb::new(), TempDb::new());
    let (user, other) = (a.reader().await, b.reader().await);
    let held: Vec<_> = (0..16).map(|_| hold(&a, &user)).collect();
    loop {
        // A hold that ended early never comes back: the test fails here, not at the timeout of the runner.
        assert!(held.iter().all(|h| !h.is_finished()), "a hold ended");
        let running: u64 = a
            .clickhouse()
            .query("SELECT count() FROM system.processes WHERE user = ?")
            .bind(&user)
            .fetch_one()
            .await
            .unwrap();
        assert!(running <= 16, "{running}");
        if running == 16 {
            break;
        }
    }
    let e = a
        .clickhouse_as(&user)
        .query("SELECT 1")
        .fetch_one::<u8>()
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("TOO_MANY_SIMULTANEOUS_QUERIES"), "{e}");
    let one: u8 = b
        .clickhouse_as(&other)
        .query("SELECT 1")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(one, 1);

    a.clickhouse()
        .query("KILL QUERY WHERE user = ? SYNC")
        .bind(&user)
        .execute()
        .await
        .unwrap();
    for h in held {
        assert!(h.await.unwrap().is_err());
    }
}

// Property: no reader of a test outlives the test. Its user goes with the pair at the drop, also when the test panics;
// a reader that a killed test left (a user `t_<unix>_<hex>_reader` whose database is gone) goes when the next reader is
// made, and the reader of a live test and a user of another name stay. Source of truth: system.users, read through a
// pair that lives on.
#[tokio::test]
async fn reader_leaves_no_user() {
    let probe = TempDb::unmigrated().await;
    let db = TempDb::new().await;
    let user = db.reader().await;
    assert_eq!(users_named(&probe, &user).await, 1);
    drop(db);
    assert_eq!(users_named(&probe, &user).await, 0, "after the drop");

    let (made, user) = tokio::sync::oneshot::channel();
    let failed = tokio::spawn(async move {
        let db = TempDb::new().await;
        made.send(db.reader().await).unwrap();
        panic!("a test that fails with its reader made");
    });
    let user = user.await.unwrap();
    assert!(failed.await.unwrap_err().is_panic());
    assert_eq!(users_named(&probe, &user).await, 0, "after the panic");

    let live = TempDb::new().await;
    let live_user = live.reader().await;
    let left = format!("{}_reader", testkit::fresh_name());
    let other = format!("{}_readers", testkit::fresh_name());
    for name in [&left, &other] {
        probe
            .clickhouse()
            .query(&format!("CREATE USER `{name}` HOST NONE"))
            .execute()
            .await
            .unwrap();
    }
    let next = TempDb::new().await;
    next.reader().await;
    assert_eq!(users_named(&probe, &left).await, 0, "left by a killed test");
    assert_eq!(users_named(&probe, &live_user).await, 1, "of a live test");
    assert_eq!(users_named(&probe, &other).await, 1, "of another name");
    probe
        .clickhouse()
        .query(&format!("DROP USER `{other}`"))
        .execute()
        .await
        .unwrap();
}

// Property: a reader is made only of a migrated pair. It takes the settings profiles that migrate makes for the whole
// server, so on an unmigrated pair it would be made only where an earlier test had migrated, and on a fresh engine
// its CREATE USER fails with code 180 (THERE_IS_NO_PROFILE). The call fails on every engine, says what to use, and
// makes no user. Source of truth: system.users, read while the pair lives.
#[tokio::test]
async fn reader_needs_a_migrated_pair() {
    let db = TempDb::unmigrated().await;
    let asked = AssertUnwindSafe(db.reader()).catch_unwind().await;
    let e = asked.unwrap_err();
    let e = e.downcast_ref::<String>().map_or("", String::as_str);
    assert!(e.contains("needs a migrated pair (TempDb::new)"), "{e}");
    assert_eq!(users_named(&db, &format!("{}_reader", db.name())).await, 0);
}
