//! `migrate` on the engines of compose.yaml (docs/spec/data.md#migrations, docs/spec/cli.md#migrate).
//! Each test finds a migration by its name part, never by its number (docs/spec/cli.md#migrate).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use bigbrotr_store::migrations::{CLICKHOUSE, Mode, POSTGRES, Target, migrate, statements};
use bigbrotr_store::testkit::TempDb;
use sha2::{Digest, Sha256};
use tokio::task::{JoinError, JoinSet};

/// One file of `migrations/<engine>/` as the ledger must record it: (version, name, SHA-256 of the bytes).
/// Read from the folder here, not from the static list of the crate.
fn files(engine: &str) -> Vec<(u32, String, String)> {
    let dir = format!("{}/../../migrations/{engine}", env!("CARGO_MANIFEST_DIR"));
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .map(|p| {
            let stem = p.file_stem().unwrap().to_str().unwrap().to_owned();
            let (n, name) = stem.split_once('_').unwrap();
            (
                n.parse().unwrap(),
                name.to_owned(),
                hex::encode(Sha256::digest(std::fs::read(&p).unwrap())),
            )
        })
        .collect();
    out.sort();
    out
}

/// (version, name, sha256, applied as text) of the ClickHouse ledger.
async fn ch_ledger(db: &TempDb) -> Vec<(u32, String, String, String)> {
    db.clickhouse()
        .query("SELECT version, name, CAST(sha256 AS String), toString(applied) FROM schema_migrations ORDER BY version")
        .fetch_all()
        .await
        .unwrap()
}

async fn pg_ledger(db: &TempDb) -> Vec<(u32, String, String, String)> {
    let rows = db
        .postgres()
        .query(
            "SELECT version, name, sha256, applied::text FROM schema_migrations ORDER BY version",
            &[],
        )
        .await
        .unwrap();
    rows.iter()
        .map(|r| {
            (
                u32::try_from(r.get::<_, i32>(0)).unwrap(),
                r.get(1),
                r.get(2),
                r.get(3),
            )
        })
        .collect()
}

fn without_time(ledger: &[(u32, String, String, String)]) -> Vec<(u32, String, String)> {
    ledger
        .iter()
        .map(|(v, n, s, _)| (*v, n.clone(), s.clone()))
        .collect()
}

/// The tables of both engines, to see that a refused migrate built nothing.
async fn tables(db: &TempDb) -> (Vec<String>, Vec<String>) {
    let ch = db
        .clickhouse()
        .query("SELECT name FROM system.tables WHERE database = currentDatabase() ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    let pg = db
        .postgres()
        .query(
            "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                WHERE n.nspname = 'public' ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    (ch, pg)
}

// Property: a second migrate applies nothing and writes nothing; the ledger of each engine has one row per file,
// with the SHA-256 of its bytes. Source of truth: the files of migrations/, hashed here.
#[tokio::test]
async fn twice_is_noop() {
    let db = TempDb::new().await;
    let (ch, pg) = (ch_ledger(&db).await, pg_ledger(&db).await);
    assert_eq!(without_time(&ch), files("clickhouse"));
    assert_eq!(without_time(&pg), files("postgres"));
    let before = tables(&db).await;
    assert!(before.0.contains(&"events".to_owned()) && before.1.contains(&"relay".to_owned()));

    assert_eq!(migrate(db.store(), Mode::Apply).await.unwrap(), []);
    assert_eq!(migrate(db.store(), Mode::Check).await.unwrap(), []);
    assert_eq!(
        ch_ledger(&db).await,
        ch,
        "the ClickHouse ledger, applied times included"
    );
    assert_eq!(
        pg_ledger(&db).await,
        pg,
        "the PostgreSQL ledger, applied times included"
    );
    assert_eq!(tables(&db).await, before);
}

// Property: a ledger whose SHA-256 differs from the file is refused with exit 2 and a message that names the file,
// in each engine, by Apply and by Check. Source of truth: the file names of migrations/.
#[tokio::test]
async fn changed_file_refused() {
    let db = TempDb::new().await;
    let record = files("postgres")
        .into_iter()
        .find(|(_, n, _)| n == "record")
        .unwrap();

    db.postgres()
        .execute(
            "UPDATE schema_migrations SET sha256 = repeat('0', 64) WHERE name = 'record'",
            &[],
        )
        .await
        .unwrap();
    for mode in [Mode::Apply, Mode::Check] {
        let e = migrate(db.store(), mode).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let want = format!("migrations/postgres/{:04}_record.sql", record.0);
        assert!(e.to_string().contains(&want), "{mode:?}: {e}");
    }
    db.postgres()
        .execute(
            "UPDATE schema_migrations SET sha256 = $1 WHERE name = 'record'",
            &[&record.2],
        )
        .await
        .unwrap();
    assert_eq!(migrate(db.store(), Mode::Check).await.unwrap(), []);

    let record = files("clickhouse")
        .into_iter()
        .find(|(_, n, _)| n == "record")
        .unwrap();
    db.clickhouse()
        .query("ALTER TABLE schema_migrations UPDATE sha256 = repeat('0', 64) WHERE name = 'record' SETTINGS mutations_sync = 2")
        .execute()
        .await
        .unwrap();
    for mode in [Mode::Apply, Mode::Check] {
        let e = migrate(db.store(), mode).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let want = format!("migrations/clickhouse/{:04}_record.sql", record.0);
        assert!(e.to_string().contains(&want), "{mode:?}: {e}");
    }
}

// Property: a ledger version above the last file of this binary, in either engine, gives exit 2, a message with both
// versions, and no change in either engine: nothing of the other engine is applied either.
// Source of truth: the last file number of migrations/ and the ledger DDL of docs/spec/data.md#migrations.
#[tokio::test]
async fn newer_schema_refused() {
    let db = TempDb::unmigrated().await;
    let last = files("clickhouse").last().unwrap().0;
    db.clickhouse()
        .query(
            "CREATE TABLE schema_migrations (version UInt32 CODEC(LZ4), name String CODEC(LZ4), \
             sha256 FixedString(64) CODEC(LZ4), applied DateTime64(3) CODEC(LZ4)) ENGINE = MergeTree ORDER BY version",
        )
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query("INSERT INTO schema_migrations VALUES (?, 'future', repeat('0', 64), now64(3))")
        .bind(last + 1)
        .execute()
        .await
        .unwrap();
    let ledger = ch_ledger(&db).await;
    let before = tables(&db).await;
    assert_eq!(before, (vec!["schema_migrations".to_owned()], vec![]));

    for mode in [Mode::Apply, Mode::Check] {
        let e = migrate(db.store(), mode).await.unwrap_err();
        assert_eq!(e.exit_code(), 2);
        let msg = e.to_string();
        assert!(
            msg.contains(&format!("clickhouse {:04}", last + 1))
                && msg.contains(&format!("{last:04}")),
            "{msg}"
        );
    }
    assert_eq!(ch_ledger(&db).await, ledger);
    assert_eq!(tables(&db).await, before);

    // The same in PostgreSQL, on a pair of its own.
    let db = TempDb::unmigrated().await;
    let last = files("postgres").last().unwrap().0;
    db.postgres()
        .batch_execute(
            "CREATE TABLE schema_migrations (version integer PRIMARY KEY, name text NOT NULL, \
             sha256 char(64) NOT NULL, applied timestamptz NOT NULL)",
        )
        .await
        .unwrap();
    let newer = i32::try_from(last + 1).unwrap();
    db.postgres()
        .execute(
            "INSERT INTO schema_migrations VALUES ($1, 'future', repeat('0', 64), now())",
            &[&newer],
        )
        .await
        .unwrap();
    let before = tables(&db).await;
    let e = migrate(db.store(), Mode::Apply).await.unwrap_err();
    assert_eq!(e.exit_code(), 2);
    let msg = e.to_string();
    assert!(
        msg.contains(&format!("postgres {:04}", last + 1)) && msg.contains(&format!("{last:04}")),
        "{msg}"
    );
    assert_eq!(tables(&db).await, before);
    assert_eq!(
        before.0,
        Vec::<String>::new(),
        "no ClickHouse table, not even the ledger"
    );
}

/// The ClickHouse schema of a pair: each table with its `CREATE` text, the database name taken out, and each grant
/// on the database, sorted here: an `ORDER BY` after a `UNION ALL` sorts only its last `SELECT`, and the server
/// returns the two parts in either order.
async fn ch_schema(db: &TempDb) -> Vec<(String, String)> {
    let rows: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, create_table_query FROM system.tables WHERE database = currentDatabase() \
             UNION ALL SELECT concat('grant to ', assumeNotNull(user_name)), toString(access_type) \
             FROM system.grants WHERE database = currentDatabase() AND user_name IS NOT NULL",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|(n, q)| (n, q.replace(&format!("{}.", db.name()), "")))
        .collect();
    rows.sort();
    rows
}

/// The cases of `stopped_file_finishes` that run at once, each on a pair of its own. A case applies every statement
/// before its cut, so the work grows as the square of the statements of `migrations/clickhouse`; one case at a time
/// made this the slowest test of the gate. 4: the cores of a hosted runner; 4 pairs hold 8 connections per engine,
/// the budget of a worktree (docs/spec/code.md#isolation).
const CASES_AT_ONCE: usize = 4;

// Property: a ClickHouse file that stopped after any of its statements, before its ledger row, is finished by the
// next migrate: it succeeds, the ledger has one row per file, and the schema equals that of a migrate that never
// stopped. The files before the stopped one are applied with their ledger rows, as a real run leaves them.
// Source of truth: the files of migrations/, hashed here, the ledger DDL of docs/spec/data.md#migrations, and a
// pair migrated in one run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)] // a worker per case: Drop of a TempDb blocks its thread
async fn stopped_file_finishes() {
    let whole = Arc::new(ch_schema(&TempDb::new().await).await);
    assert!(
        whole
            .iter()
            .any(|(n, g)| n == "grant to collect" && g == "INSERT")
    );
    let ledger = Arc::new(files("clickhouse"));
    let cases = CLICKHOUSE
        .iter()
        .enumerate()
        .flat_map(|(j, m)| (1..=statements(m.sql).len()).map(move |cut| (j, cut)));
    let mut running = JoinSet::new();
    for (j, cut) in cases {
        if running.len() == CASES_AT_ONCE {
            ended(running.join_next().await);
        }
        running.spawn(stopped_at(j, cut, Arc::clone(&whole), Arc::clone(&ledger)));
    }
    while let Some(case) = running.join_next().await {
        ended(Some(case));
    }
}

/// A case that panicked fails the test with its own message.
fn ended(case: Option<Result<(), JoinError>>) {
    if let Some(Err(e)) = case {
        std::panic::resume_unwind(e.into_panic());
    }
}

/// File `j` of `CLICKHOUSE` stopped after its statement `cut`, then migrate.
async fn stopped_at(
    j: usize,
    cut: usize,
    whole: Arc<Vec<(String, String)>>,
    ledger: Arc<Vec<(u32, String, String)>>,
) {
    let m = &CLICKHOUSE[j];
    let db = TempDb::unmigrated().await;
    // As migrate runs a statement: a name inside a string, such as the source query of a dictionary, names
    // the database of the test, and the views go where the test database keeps them.
    let target = Target::of(db.clickhouse()).await.unwrap();
    let run = |sql: &str| {
        db.clickhouse()
            .query_raw(&target.statement(sql))
            .param("password", db.clickhouse_password())
            .execute()
    };
    run("CREATE TABLE schema_migrations (version UInt32 CODEC(LZ4), name String CODEC(LZ4), \
         sha256 FixedString(64) CODEC(LZ4), applied DateTime64(3) CODEC(LZ4)) ENGINE = MergeTree ORDER BY version \
         SETTINGS fsync_after_insert = 1, fsync_part_directory = 1")
        .await
        .unwrap();
    for (before, row) in CLICKHOUSE[..j].iter().zip(ledger.iter()) {
        for s in statements(before.sql) {
            run(s).await.unwrap();
        }
        db.clickhouse()
            .query("INSERT INTO schema_migrations VALUES (?, ?, ?, now64(3))")
            .bind(row.0)
            .bind(&row.1)
            .bind(&row.2)
            .execute()
            .await
            .unwrap();
    }
    for s in &statements(m.sql)[..cut] {
        run(s).await.unwrap();
    }

    let at = format!("{} stopped after statement {cut}", m.file());
    migrate(db.store(), Mode::Apply)
        .await
        .unwrap_or_else(|e| panic!("{at}: {e}"));
    assert_eq!(without_time(&ch_ledger(&db).await), *ledger, "{at}");
    assert_eq!(ch_schema(&db).await, *whole, "{at}");
}

// Property: migrate writes one `collect_fence` row, and neither a second migrate nor the insert of its file run again
// changes the token. Source of truth: docs/spec/data.md#postgresql (`collect_fence`), the rows read by SQL.
#[tokio::test]
async fn collect_fence_once() {
    let db = TempDb::new().await;
    let tokens = async || -> Vec<String> {
        db.postgres()
            .query("SELECT token::text FROM collect_fence", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };
    let first = tokens().await;
    assert_eq!(first.len(), 1);
    assert!(migrate(db.store(), Mode::Apply).await.unwrap().is_empty());
    let file = POSTGRES.iter().find(|m| m.name == "collect_fence").unwrap();
    let insert = statements(file.sql)
        .into_iter()
        .filter(|s| s.starts_with("INSERT"))
        .collect::<Vec<_>>();
    assert_eq!(insert.len(), 1);
    db.postgres().batch_execute(insert[0]).await.unwrap();
    assert_eq!(tokens().await, first);
}

// Property: migrate writes one `collect_stop` row with the mark false, and neither a second migrate nor the insert of
// its file run again changes a mark that a writer set. Source of truth: docs/spec/data.md#postgresql (`collect_stop`),
// the rows read by SQL.
#[tokio::test]
async fn collect_stop_once() {
    let db = TempDb::new().await;
    let marks = async || -> Vec<bool> {
        db.postgres()
            .query("SELECT clean FROM collect_stop", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };
    assert_eq!(marks().await, [false]);
    db.postgres()
        .execute("UPDATE collect_stop SET clean = true", &[])
        .await
        .unwrap();
    assert!(migrate(db.store(), Mode::Apply).await.unwrap().is_empty());
    let file = POSTGRES.iter().find(|m| m.name == "collect_stop").unwrap();
    let insert = statements(file.sql)
        .into_iter()
        .filter(|s| s.starts_with("INSERT"))
        .collect::<Vec<_>>();
    assert_eq!(insert.len(), 1);
    db.postgres().batch_execute(insert[0]).await.unwrap();
    assert_eq!(marks().await, [true]);
}

// Property: migrate writes one `chain_token` row, and neither a second migrate nor the insert of its file run again
// changes the token. `collect` reads the column `query_id` of `system.processes` and nothing else of it (its `user`
// and `KILL QUERY` are ACCESS_DENIED); `census` cannot read it, so its `chain_inserts_running` is the engine's
// ACCESS_DENIED, never a count. Source of truth: docs/spec/data.md#writer-stopped and #postgresql, the rows read by
// SQL, and the answers of the engine to each user.
#[tokio::test]
async fn chain_token_once_and_query_id_only() {
    let db = TempDb::new().await;
    let tokens = async || -> Vec<String> {
        db.postgres()
            .query("SELECT token::text FROM chain_token", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    };
    let first = tokens().await;
    assert_eq!(first.len(), 1);
    assert!(migrate(db.store(), Mode::Apply).await.unwrap().is_empty());
    let file = POSTGRES.iter().find(|m| m.name == "chain_token").unwrap();
    let insert = statements(file.sql)
        .into_iter()
        .filter(|s| s.starts_with("INSERT"))
        .collect::<Vec<_>>();
    assert_eq!(insert.len(), 1);
    db.postgres().batch_execute(insert[0]).await.unwrap();
    assert_eq!(tokens().await, first);

    let collect = db.clickhouse_as("collect");
    collect
        .query("SELECT query_id FROM system.processes")
        .fetch_all::<String>()
        .await
        .unwrap();
    for sql in [
        "SELECT user FROM system.processes",
        "KILL QUERY WHERE query_id = 'none' SYNC",
    ] {
        let e = collect.query(sql).execute().await.unwrap_err().to_string();
        assert!(e.contains("(ACCESS_DENIED)"), "{sql}: {e}");
    }
    assert_eq!(
        db.store_as("collect")
            .await
            .chain_inserts_running()
            .await
            .unwrap(),
        0
    );
    let e = db
        .store_as("census")
        .await
        .chain_inserts_running()
        .await
        .unwrap_err();
    assert!(
        matches!(&e, bigbrotr_store::Error::ClickHouse { source, .. } if source.to_string().contains("(ACCESS_DENIED)")),
        "{e}"
    );
}
