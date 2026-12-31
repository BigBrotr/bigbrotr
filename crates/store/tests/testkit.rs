//! `TempDb` on the shared engines of compose.yaml (docs/spec/code.md#integration, docs/spec/code.md#isolation).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::panic::AssertUnwindSafe;

use bigbrotr_core::url::canonical;
use bigbrotr_store::migrations::{Mode, Step, migrate};
use bigbrotr_store::testkit::TempDb;
use futures_util::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Builder;
use tokio::task::{JoinError, JoinSet};
use tokio_postgres::config::Host;

/// Runs `test` to its end on a runtime of its own from `runtime`, as `#[tokio::test]` runs a test. When this returns,
/// that runtime has ended, so the pairs made in it are gone (`TempDb`).
async fn ended<T: Send + 'static>(
    mut runtime: Builder,
    test: impl Future<Output = T> + Send + 'static,
) -> Result<T, JoinError> {
    tokio::task::spawn_blocking(move || runtime.enable_all().build().unwrap().block_on(test)).await
}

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
    let names = ended(Builder::new_current_thread(), async {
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
        names
    })
    .await
    .unwrap();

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

    assert_eq!(left(&probe, &names).await, (0, 0), "databases left");
    let grants: u64 = probe
        .clickhouse()
        .query("SELECT count() FROM system.grants WHERE has(?, database)")
        .bind(&names)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(grants, 0, "grants on removed databases");
    // The pair that lived on is still whole.
    let ledger: u64 = probe
        .clickhouse()
        .query("SELECT count() FROM schema_migrations")
        .fetch_one()
        .await
        .unwrap();
    assert!(ledger > 0);
}

/// How many databases of `names` the ClickHouse server has, and the PostgreSQL server.
async fn left(db: &TempDb, names: &[String]) -> (u64, i64) {
    let clickhouse = db
        .clickhouse()
        .query("SELECT count() FROM system.databases WHERE has(?, name)")
        .bind(names)
        .fetch_one()
        .await
        .unwrap();
    let postgres = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_database WHERE datname = ANY($1)",
            &[&names],
        )
        .await
        .unwrap()
        .get(0);
    (clickhouse, postgres)
}

// Property: the pairs of a test are gone when its runtime has ended: the pair that the test drops as its last step,
// also when the runtime has an idle blocking thread at that moment (tokio then drops the blocking task of the drop
// before it starts), and the pair of a task that still runs, which the end of the runtime drops; on a runtime of one
// thread and of several. With no runtime around it, the drop returns after the removal. Source of truth:
// system.databases and pg_database, read once, through a pair that lives on.
#[tokio::test]
async fn pairs_are_gone_when_their_runtime_ends() {
    let probe = TempDb::unmigrated().await;
    let runtimes: [fn() -> Builder; 2] = [Builder::new_current_thread, Builder::new_multi_thread];
    for (threads, runtime) in ["one", "several"].into_iter().zip(runtimes) {
        for idle in [false, true] {
            let names = ended(runtime(), async move {
                let (last, held) = tokio::join!(TempDb::unmigrated(), TempDb::unmigrated());
                let names = [last.name().to_owned(), held.name().to_owned()];
                tokio::spawn(async move {
                    let _held = held;
                    std::future::pending::<()>().await;
                });
                if idle {
                    tokio::task::spawn_blocking(|| ()).await.unwrap();
                }
                names
            })
            .await
            .unwrap();
            assert_eq!(
                left(&probe, &names).await,
                (0, 0),
                "threads: {threads}, idle blocking thread: {idle}"
            );
        }
    }

    let outside = TempDb::unmigrated().await;
    let names = [outside.name().to_owned()];
    std::thread::spawn(move || drop(outside)).join().unwrap();
    assert_eq!(left(&probe, &names).await, (0, 0), "no runtime");
}

// Property: the drop of a pair does not stop a login of another task of its thread. The login is held where the server
// asks for the SCRAM answer: its backend takes no barrier there, and DROP DATABASE of PostgreSQL waits for the barrier
// of every backend. A drop that waits for the removal ends at `authentication_timeout` (60 s), and the login fails with
// "connection closed". Source of truth: the request for SCRAM of the PostgreSQL protocol (`R`, code 10), and the answer
// of the server to the login.
#[tokio::test]
async fn drop_does_not_stop_a_login() {
    let (db, other) = tokio::join!(TempDb::unmigrated(), TempDb::unmigrated());
    let config: tokio_postgres::Config = other.postgres_url().parse().unwrap();
    let Host::Tcp(host) = &config.get_hosts()[0] else {
        panic!("PostgreSQL of BB_TEST_POSTGRES by TCP");
    };
    let mut server = TcpStream::connect((host.as_str(), config.get_ports()[0]))
        .await
        .unwrap();
    let (client, mut wire) = tokio::io::duplex(8192);
    let login =
        tokio::spawn(async move { config.connect_raw(client, tokio_postgres::NoTls).await });
    let mut message = [0; 1024];
    let n = wire.read(&mut message).await.unwrap();
    server.write_all(&message[..n]).await.unwrap();
    let n = server.read(&mut message).await.unwrap();
    assert_eq!((message[0], &message[5..9]), (b'R', &[0, 0, 0, 10][..]));

    drop(db);

    wire.write_all(&message[..n]).await.unwrap();
    tokio::spawn(async move { tokio::io::copy_bidirectional(&mut wire, &mut server).await });
    let done = login.await.unwrap();
    assert!(done.is_ok(), "the login: {:?}", done.err());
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
                  AND type = 'QueryFinish' AND query_kind = 'Insert' AND endsWith(user, '_collect')";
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

// Property: a pair of `TempDb::new` has all that `migrate` makes but the views of `bb`, and none is green on nothing: the
// engine refuses a read of one, and a role and a command find the views pending. `TempDb::reading` has besides the views
// that its text names, with those that they read, and `TempDb::with_views` has all. Source of truth: `system.tables` of a
// pair on which this test runs `migrate`, and the code 60 of the engine (UNKNOWN_TABLE).
#[tokio::test]
async fn a_pair_has_the_views_that_its_test_asks_for() {
    let summary = "SELECT count() FROM bb.replication_summary";
    let (none, one, all, migrated) = tokio::join!(
        TempDb::new(),
        TempDb::reading(summary),
        TempDb::with_views(),
        TempDb::unmigrated()
    );
    migrate(migrated.store(), Mode::Apply).await.unwrap();
    let objects = async |db: &TempDb| -> Vec<String> {
        let sql = "SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name";
        let names = db.clickhouse().query(sql).fetch_all().await;
        names.unwrap()
    };
    let whole = objects(&migrated).await;
    assert_eq!(objects(&all).await, whole);
    let pending = migrate(all.store(), Mode::Check).await.unwrap();
    assert_eq!(pending, []);

    let others = |but: &[&str]| -> Vec<String> {
        let is_left = |name: &&String| !name.starts_with("bb_") || but.contains(&name.as_str());
        whole.iter().filter(is_left).cloned().collect()
    };
    assert_eq!(objects(&none).await, others(&[]));
    let pending = migrate(none.store(), Mode::Check).await.unwrap();
    assert_eq!(pending, [Step::Views]);
    let read = none.clickhouse().query("SELECT count() FROM bb_event");
    let refused = read.fetch_one::<u64>().await.unwrap_err().to_string();
    assert!(refused.contains("Code: 60"), "{refused}");

    let two = ["bb_replication", "bb_replication_summary"];
    assert_eq!(objects(&one).await, others(&two));
    assert!(others(&two).len() < whole.len() - 50, "{whole:?}");
}

/// What the PostgreSQL database of `db` holds, as its catalog shows it: each relation with its columns, each
/// constraint, index and function, the files in the ledger, and the number of rows of each table.
async fn postgres_state(db: &TempDb) -> Vec<String> {
    let rows = db
        .postgres()
        .query(
            "SELECT format('%s %s: %s', c.relkind, c.relname, string_agg(format('%s %s %s %s', a.attname, \
                 format_type(a.atttypid, a.atttypmod), a.attnotnull, pg_get_expr(d.adbin, d.adrelid)), ', ' \
                 ORDER BY a.attnum)) \
             FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
             LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum \
             WHERE c.relnamespace = 'public'::regnamespace GROUP BY c.oid \
             UNION ALL SELECT format('%s on %s: %s', conname, conrelid::regclass, pg_get_constraintdef(oid)) \
             FROM pg_constraint WHERE connamespace = 'public'::regnamespace \
             UNION ALL SELECT indexdef FROM pg_indexes WHERE schemaname = 'public' \
             UNION ALL SELECT pg_get_functiondef(oid) FROM pg_proc WHERE pronamespace = 'public'::regnamespace \
             UNION ALL SELECT format('file %s %s %s', version, name, sha256) FROM schema_migrations \
             UNION ALL SELECT format('rows of %s: %s', tablename, \
                 (xpath('/row/n/text()', query_to_xml(format('SELECT count(*) AS n FROM %I', tablename), false, true, \
                 '')))[1]) FROM pg_tables WHERE schemaname = 'public' \
             ORDER BY 1",
            &[],
        )
        .await
        .unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// Property: `TempDb::postgres_only` has the PostgreSQL database that `TempDb::new` has, no ClickHouse database and no
// name for a user, and it is gone when the runtime of its test has ended; a store of it, as a role or by a URL of the
// test, writes and reads PostgreSQL. Hostile: a test that uses ClickHouse after all, by the client, as a role, by a
// store or by a writer, gets the refusal of the server at once, with a database name that says why. Source of truth:
// the PostgreSQL catalog of a pair that `TempDb::new` made, system.databases, and the engine's code 81
// (UNKNOWN_DATABASE).
#[tokio::test]
async fn postgres_only_has_the_postgres_half() {
    let (whole, db) = tokio::join!(TempDb::new(), TempDb::postgres_only());
    let state = postgres_state(&db).await;
    assert!(state.iter().any(|l| l.starts_with("r relay: ")));
    assert_eq!(state, postgres_state(&whole).await);
    let made: Vec<String> = whole
        .clickhouse()
        .query("SELECT name FROM system.databases WHERE startsWith(name, ?)")
        .bind(db.name())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(made, [""; 0]);
    let own = std::panic::catch_unwind(AssertUnwindSafe(|| db.own("collect")));
    assert!(own.is_err(), "{own:?}");

    let url = canonical("wss://relay.example/").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap();
    let as_role = db.store_as("collect").await;
    let by_url = db.store_on("collect", &db.postgres_url()).await;
    for store in [&as_role, &by_url] {
        assert_eq!(store.relay_id(&url, "operator").await.unwrap(), id);
    }

    let why = format!("Database {}_is_postgres_only does not exist", db.name());
    let writer = AssertUnwindSafe(db.writer()).catch_unwind().await;
    let writer = *writer.err().unwrap().downcast::<String>().unwrap();
    let store = migrate(&as_role, Mode::Check).await.unwrap_err();
    for (what, error) in [
        ("client", select_one(db.clickhouse()).await),
        ("role", select_one(&db.clickhouse_as("census")).await),
        ("store", store.to_string()),
        ("writer", writer),
    ] {
        assert!(
            error.contains(&why) && error.contains("Code: 81"),
            "{what}: {error}"
        );
    }

    let ending = async { TempDb::postgres_only().await.name().to_owned() };
    let gone = ended(Builder::new_current_thread(), ending).await.unwrap();
    assert_eq!(left(&whole, &[gone]).await, (0, 0));
}

/// The error of `SELECT 1`.
async fn select_one(ch: &clickhouse::Client) -> String {
    ch.query("SELECT 1")
        .execute()
        .await
        .unwrap_err()
        .to_string()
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

/// The ids of the users of the server whose name starts with `name`: the next test makes others of the same name.
async fn users(db: &TempDb, name: &str) -> Vec<String> {
    access(
        db,
        "SELECT toString(id) FROM system.users WHERE startsWith(name, ?) ORDER BY name",
        name,
    )
    .await
}

// Property: the two readers of a test have what `reader` and `reader_public` have in the test database and nothing
// more: the same grants, each on this database; the same roles; the same settings profiles, in their order; the same
// login (storage, the kind of password, the hosts, the default roles). Each logs in with the password of the engine
// URL, as the current user of its queries, and reads the record. Two calls at once give the same user. Source of truth:
// system.grants, system.role_grants, system.settings_profile_elements and system.users for the shared users, which
// migrate made in this database (docs/spec/api.md#sql-limits, docs/spec/code.md#isolation).
#[tokio::test]
async fn reader_has_what_reader_has() {
    let db = TempDb::new().await;
    // Race: two calls at once.
    let (user, again) = tokio::join!(db.reader(), db.reader());
    assert_eq!(again, user);
    has_what(&db, &user, "reader").await;
    let (user, again) = tokio::join!(db.reader_public(), db.reader_public());
    assert_eq!(again, user);
    has_what(&db, &user, "reader_public").await;
}

/// Asserts that `user` has in the database of `db`, and only there, what the shared user `role` has in it, and reads
/// the record with the password of the engine URL.
async fn has_what(db: &TempDb, user: &str, role: &str) {
    assert_eq!(user, db.own(role));

    let grants = "SELECT toString(tuple(access_type, database, table, column, is_partial_revoke, grant_option)) \
                  FROM system.grants WHERE user_name = ? ORDER BY 1";
    let mine = access(db, grants, user).await;
    let of_role: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT toString(tuple(access_type, database, table, column, is_partial_revoke, grant_option)) \
             FROM system.grants WHERE user_name = ? AND database = ? ORDER BY 1",
        )
        .bind(role)
        .bind(db.name())
        .fetch_all()
        .await
        .unwrap();
    assert!(!mine.is_empty());
    assert_eq!(mine, of_role, "grants");
    same_but_grants(db, user, role).await;

    let reader = db.clickhouse_as(user);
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

/// Asserts that `user` has the roles, the settings profiles and the login of `shared`.
async fn same_but_grants(db: &TempDb, user: &str, shared: &str) {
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
        let mine = access(db, sql, user).await;
        assert_eq!(mine, access(db, sql, shared).await, "{user}: {what}");
        assert_eq!(mine.is_empty(), what == "roles", "{user}: {what}");
    }
}

// Property: the `collect` and the `census` of a migrated pair have on its database what `migrate` gives the shared user
// of that name on a database, no grant on another one, and no system table that the shared user has not; the same
// roles, profiles and login; and the shared users have no grant on that database, so no user holds more grants when
// more tests run. A pair that the test migrates itself has the shared users, as an installation. Source of
// truth: system.grants of the shared users on a pair that `migrate` alone made, and the system tables of `access`.
#[tokio::test]
async fn users_of_a_pair_have_what_the_roles_have() {
    /// The database and the text of each grant of `user`.
    async fn grants(db: &TempDb, user: &str) -> Vec<(String, String)> {
        db.clickhouse()
            .query(
                "SELECT ifNull(database, ''), \
                 toString(tuple(access_type, table, column, is_partial_revoke, grant_option)) AS grant \
                 FROM system.grants WHERE user_name = ? ORDER BY grant",
            )
            .bind(user)
            .fetch_all()
            .await
            .unwrap()
    }
    fn on<'a>(grants: &'a [(String, String)], database: &str) -> Vec<&'a str> {
        let of = grants.iter().filter(|(d, _)| d == database);
        of.map(|(_, grant)| grant.as_str()).collect()
    }
    let (db, alone) = tokio::join!(TempDb::new(), TempDb::unmigrated());
    migrate(alone.store(), Mode::Apply).await.unwrap();
    for role in ["collect", "census"] {
        let user = db.user(role);
        assert_eq!(user, db.own(role));
        assert_eq!(alone.user(role), role);
        let mine = grants(&db, &user).await;
        let shared = grants(&db, role).await;
        let (record, system) = (on(&mine, db.name()), on(&mine, "system"));
        assert!(!record.is_empty(), "{role}");
        assert_eq!(record, on(&shared, alone.name()), "{role}");
        assert_eq!(on(&shared, db.name()), [""; 0], "{role}");
        assert_eq!(mine.len(), record.len() + system.len(), "{user}: {mine:?}");
        // The shared server can keep a grant on a system table that the file had before.
        let of_role = on(&shared, "system");
        assert!(system.iter().all(|g| of_role.contains(g)), "{system:?}");
        // The census reads only what the proof of the disk reads (docs/spec/flow.md#one-sync).
        let proof = ["asynchronous_metrics", "disks", "storage_policies"];
        let of_proof = |g: &&str| proof.iter().any(|t| g.contains(&format!("'{t}'")));
        let read = system.iter().filter(|g| of_proof(g)).count();
        assert_eq!(read, proof.len(), "{role}: {system:?}");
        assert_eq!(read == system.len(), role == "census", "{system:?}");
        same_but_grants(&db, &user, role).await;
        let me: String = db
            .clickhouse_as(role)
            .query("SELECT currentUser()")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(me, user);
    }
}

// Property: the drop of a pair leaves no database whose name starts with its name, in either engine, no user of the pair,
// also none that the test made by hand, and no grant on one of them, also of a shared user; and the pair beside it stays
// whole. The companions are those that `backup verify` leaves and that a killed `backup run` leaves. Source of truth:
// the system tables of both engines, read through the pair beside it.
#[tokio::test]
async fn drop_leaves_nothing_of_its_name() {
    /// The databases of both engines whose name starts with `name`, and the user of each grant on them.
    async fn named(db: &TempDb, name: &str) -> Vec<String> {
        let mut names: Vec<String> = db
            .clickhouse()
            .query(
                "SELECT concat('clickhouse ', name) FROM system.databases WHERE startsWith(name, ?) \
                 UNION ALL SELECT DISTINCT concat('grant on ', assumeNotNull(database), ' to ', \
                 assumeNotNull(user_name)) FROM system.grants WHERE startsWith(database, ?)",
            )
            .bind(name)
            .bind(name)
            .fetch_all()
            .await
            .unwrap();
        let sql = "SELECT 'postgres ' || datname FROM pg_database WHERE starts_with(datname, $1)";
        let rows = db.postgres().query(sql, &[&name]).await.unwrap();
        names.extend(rows.iter().map(|r| r.get::<_, String>(0)));
        names.sort();
        names
    }
    let (beside, db) = tokio::join!(TempDb::new(), TempDb::new());
    let name = db.name().to_owned();
    db.reader().await;
    db.reader_public().await;
    let companion = format!("{name}_verify");
    for sql in [
        format!("CREATE DATABASE {companion}"),
        format!("CREATE TABLE {companion}.x (a UInt8) ENGINE = MergeTree ORDER BY a"),
        format!("GRANT SELECT ON {companion}.* TO census"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let sql = format!("CREATE DATABASE {companion}");
    beside.postgres().batch_execute(&sql).await.unwrap();
    let by_hand = format!("CREATE USER {} HOST NONE", db.own("by_hand"));
    db.clickhouse().query(&by_hand).execute().await.unwrap();
    let (own, own_beside) = (users(&db, &db.own("")).await, beside.own(""));
    assert_eq!(own.len(), 5);
    let before = (
        named(&beside, beside.name()).await,
        users(&beside, &own_beside).await,
    );
    let roles = ["collect", "census", "reader", "reader_public"];
    let mut made: Vec<String> = ["", "_verify"]
        .iter()
        .flat_map(|s| {
            [
                format!("clickhouse {name}{s}"),
                format!("postgres {name}{s}"),
            ]
        })
        .chain(roles.map(|r| format!("grant on {name} to {}", db.own(r))))
        .chain([
            format!("grant on {name} to canon_loader"),
            format!("grant on {name} to reader"),
            format!("grant on {name} to reader_public"),
            format!("grant on {name}_verify to census"),
        ])
        .collect();
    made.sort();
    assert_eq!(named(&beside, &name).await, made);

    // With no runtime around it the drop waits for the removal.
    std::thread::spawn(move || drop(db)).join().unwrap();
    assert_eq!(named(&beside, &name).await, [""; 0]);
    let all = users(&beside, "").await;
    assert!(own.iter().all(|id| !all.contains(id)), "a user is left");
    let after = (
        named(&beside, beside.name()).await,
        users(&beside, &own_beside).await,
    );
    assert_eq!(after, before);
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

// Property: no reader of a test outlives the test. Its user goes with the pair of a test that ends, also by a panic.
// What a killed test leaves: `testkit::tests::left_users_go` of the crate. Source of truth: system.users, read through
// a pair that lives on.
#[tokio::test]
async fn reader_leaves_no_user() {
    let probe = TempDb::unmigrated().await;
    let user = ended(Builder::new_current_thread(), async {
        let db = TempDb::new().await;
        let made = users(&db, &db.reader().await).await;
        assert_eq!(made.len(), 1);
        made
    })
    .await
    .unwrap();
    assert!(
        !users(&probe, "").await.contains(&user[0]),
        "after the drop"
    );

    let (made, user) = tokio::sync::oneshot::channel();
    let failed = ended::<()>(Builder::new_current_thread(), async {
        let db = TempDb::new().await;
        made.send(users(&db, &db.reader().await).await).unwrap();
        panic!("a test that fails with its reader made");
    })
    .await;
    assert!(failed.unwrap_err().is_panic());
    let user = user.await.unwrap();
    assert!(
        !users(&probe, "").await.contains(&user[0]),
        "after the panic"
    );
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
    assert_eq!(users(&db, &db.own("")).await, [""; 0]);
}
