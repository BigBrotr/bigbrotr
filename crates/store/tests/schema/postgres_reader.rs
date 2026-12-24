//! The PostgreSQL user of the commands that only read (docs/spec/deploy.md#reader-service). Users are global on the
//! shared engine (docs/spec/code.md#isolation), so this test makes one of its own name.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::reader::set_reader;
use bigbrotr_store::testkit::TempDb;
use tokio_postgres::{Client, NoTls};

fn password_file(db: &TempDb, password: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("reader_{}", db.name()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pg_reader");
    std::fs::write(&file, format!("{password}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    dir
}

fn url(db: &TempDb, role: &str, password: &str) -> String {
    let url = db.postgres_url();
    let (_, place) = url.split_once('@').unwrap();
    format!("postgres://{role}:{password}@{place}")
}

async fn login(db: &TempDb, role: &str, password: &str) -> Result<Client, tokio_postgres::Error> {
    let (client, connection) = tokio_postgres::connect(&url(db, role, password), NoTls).await?;
    tokio::spawn(connection);
    Ok(client)
}

async fn code(client: &Client, sql: &str) -> String {
    match client.batch_execute(sql).await {
        Ok(()) => "done".to_owned(),
        Err(e) => e.code().map_or(e.to_string(), |c| c.code().to_owned()),
    }
}

/// Property: the user of `pg_reader` reads every table and names the session of each role, and PostgreSQL refuses it
/// every write: into each table, a new table, also a temporary one, a large object, a new user, also after it turned its
/// read-only setting off. Each run sets the password of the file, two runs at once end well, and a folder with no file
/// makes no user. Source of truth: the codes of PostgreSQL (42501, insufficient_privilege), its list of the tables, the
/// logins that it takes.
#[tokio::test]
async fn the_postgres_reader_writes_nothing() {
    let db = TempDb::new().await;
    let role = format!("reader_{}", db.name());
    set_reader(db.store(), Path::new("/none"), &role)
        .await
        .unwrap();
    let there = "SELECT count(*) FROM pg_roles WHERE rolname = $1";
    let count: i64 = db
        .postgres()
        .query_one(there, &[&role])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 0);

    let dir = password_file(&db, "first/pass@word");
    let once = || set_reader(db.store(), &dir, &role);
    let (a, b) = tokio::join!(once(), once());
    a.unwrap();
    b.unwrap();
    let pg = login(&db, &role, "first%2Fpass%40word").await.unwrap();

    let tables = "SELECT quote_ident(schemaname) || '.' || quote_ident(tablename) FROM pg_tables \
                  WHERE schemaname NOT IN ('pg_catalog', 'information_schema')";
    let tables = db.postgres().query(tables, &[]).await.unwrap();
    let tables: Vec<String> = tables.iter().map(|row| row.get(0)).collect();
    assert!(tables.len() > 20, "{tables:?}");
    for table in &tables {
        pg.query(&format!("SELECT * FROM {table} LIMIT 1"), &[])
            .await
            .unwrap();
    }
    let named = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND backend_start IS NOT NULL \
                 AND usename <> current_user";
    let named: i64 = pg.query_one(named, &[]).await.unwrap().get(0);
    assert!(named > 0, "the sessions of the roles are hidden");
    Coordination::connect(&url(&db, &role, "first%2Fpass%40word"))
        .await
        .unwrap();

    pg.batch_execute("SET default_transaction_read_only = off")
        .await
        .unwrap();
    for table in &tables {
        for sql in [
            format!("DELETE FROM {table}"),
            format!("TRUNCATE {table}"),
            format!("INSERT INTO {table} DEFAULT VALUES"),
        ] {
            assert_eq!(code(&pg, &sql).await, "42501", "{sql}");
        }
    }
    for sql in [
        "CREATE TABLE public.mine (x int)",
        "CREATE TEMPORARY TABLE mine (x int)",
        "CREATE SCHEMA mine",
        "CREATE ROLE mine",
        "SELECT lo_create(0)",
        "SELECT lo_creat(-1)",
        "SELECT lo_from_bytea(0, 'x')",
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename <> current_user",
    ] {
        assert_eq!(code(&pg, sql).await, "42501", "{sql}");
    }

    password_file(&db, "second");
    once().await.unwrap();
    assert!(login(&db, &role, "first%2Fpass%40word").await.is_err());
    login(&db, &role, "second").await.unwrap();
    let drop = format!("DROP ROLE {role}");
    db.postgres().batch_execute(&drop).await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
