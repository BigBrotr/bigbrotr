//! `role_status` of `store::pg::rows` on the engines of `compose.yaml` (docs/spec/data.md#postgresql): the upsert of a
//! tick of a role, the read of every row in the snapshot of `status`, what a hostile row leaves, two ticks of one role
//! at once, a tick while that snapshot is open, and the migration of the table while a reader runs. The checks read
//! the rows with SQL written here, never with the functions under test.

use std::pin::pin;
use std::time::SystemTime;

use bigbrotr_store::Error;
use bigbrotr_store::migrations::{self, CLICKHOUSE, Files, Mode, Options, POSTGRES};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::pg::rows::role_status::{self, Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};
use tokio_postgres::{Client, IsolationLevel, Transaction};

use crate::pg::{dump, second, sqlstate, until_blocked};
use crate::rows::{DAY_START, gov, t};

/// The row of `role` written at the tick `at`, by the run that started at `since`.
fn row(role: Role, at: u64, state: State, since: u64, fields: Value) -> RoleStatus {
    let Value::Object(fields) = fields else {
        panic!("the fields of a test row are an object")
    };
    RoleStatus {
        role,
        at: t(at),
        state,
        since: t(since),
        fields,
    }
}

/// One row as SQL reads it: role, at, state, since, and fields parsed from their text.
type SqlRow = (String, SystemTime, String, SystemTime, Value);

fn sql_row(role: &str, at: u64, state: &str, since: u64, fields: Value) -> SqlRow {
    (role.to_owned(), t(at), state.to_owned(), t(since), fields)
}

/// Every row, in role order, read with SQL.
async fn sql_rows(pg: &Client) -> Vec<SqlRow> {
    pg.query(
        "SELECT role, at, state, since, fields::text FROM role_status ORDER BY role",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| {
        let fields: &str = r.get(4);
        (
            r.get(0),
            r.get(1),
            r.get(2),
            r.get(3),
            serde_json::from_str(fields).unwrap(),
        )
    })
    .collect()
}

/// The transaction of the status snapshot (`Coordination::snapshot`): REPEATABLE READ READ ONLY.
async fn snapshot(c: &mut Client) -> Transaction<'_> {
    c.build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .unwrap()
}

// Property: each role but collect has one row: the first tick inserts it, each later tick replaces every column (a
// new run, a clean stop), and `list` gives every row in role order with its fields whole. Source of truth: the key
// and the columns of docs/spec/data.md#postgresql, and the values written here, read back with SQL.
#[tokio::test]
async fn role_rows_one_per_role() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    assert_eq!(role_status::list(pg).await.unwrap(), []);

    let next = json!({"next": [{"job": "backup", "at_ms": 1_810_198_260_000_i64}], "text_index": null, "rank": null});
    let counts = json!({"last_check_ms": null, "relays": {"up": 19, "flaky": 0, "down": 1, "addresses_cdn": 2}});
    let listen = json!({"listen": "127.0.0.1:7070", "access": "private", "requests": 0, "note": "a \"b\" \\ é 🦀"});
    let maintain = row(
        Role::Maintain,
        DAY_START + 9,
        State::Idle,
        DAY_START,
        next.clone(),
    );
    let census = row(
        Role::Census,
        DAY_START + 7,
        State::Running,
        DAY_START,
        counts.clone(),
    );
    let serve = row(
        Role::Serve,
        DAY_START + 10,
        State::Running,
        DAY_START + 1,
        listen.clone(),
    );
    for r in [&maintain, &census, &serve] {
        role_status::upsert(pg, r).await.unwrap();
    }
    assert_eq!(
        role_status::list(pg).await.unwrap(),
        [census.clone(), maintain, serve.clone()]
    );
    assert_eq!(
        sql_rows(pg).await,
        [
            sql_row(
                "census",
                DAY_START + 7,
                "running",
                DAY_START,
                counts.clone()
            ),
            sql_row("maintain", DAY_START + 9, "idle", DAY_START, next),
            sql_row(
                "serve",
                DAY_START + 10,
                "running",
                DAY_START + 1,
                listen.clone()
            ),
        ]
    );

    // The next tick of maintain, after a restart: every column of its row is new, the other rows stay.
    let restarted = row(
        Role::Maintain,
        DAY_START + 19,
        State::Running,
        DAY_START + 15,
        json!({"next": []}),
    );
    role_status::upsert(pg, &restarted).await.unwrap();
    assert_eq!(
        role_status::list(pg).await.unwrap(),
        [census.clone(), restarted, serve.clone()]
    );
    let stopped = row(
        Role::Maintain,
        DAY_START + 21,
        State::Stopped,
        DAY_START + 15,
        json!({}),
    );
    role_status::upsert(pg, &stopped).await.unwrap();
    assert_eq!(
        sql_rows(pg).await,
        [
            sql_row("census", DAY_START + 7, "running", DAY_START, counts),
            sql_row(
                "maintain",
                DAY_START + 21,
                "stopped",
                DAY_START + 15,
                json!({})
            ),
            sql_row("serve", DAY_START + 10, "running", DAY_START + 1, listen),
        ]
    );
    assert_eq!(
        role_status::list(pg).await.unwrap(),
        [census, stopped, serve]
    );
}

// Property: the table holds only what a role writes: no row of collect (its row is `governor`), no second row of a
// role, no state `stale` (a reader judges it), fields only a JSON object, every column set. Each refused write is an
// error and leaves every row as it was; so is an upsert whose fields PostgreSQL cannot hold (U+0000 in a string).
// A row that no role can write, planted past the check, fails the read. Source of truth: the checks and keys of
// docs/spec/data.md#postgresql and the SQLSTATE that PostgreSQL gives.
#[tokio::test]
async fn role_rows_refuse_what_no_role_writes() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    role_status::upsert(
        pg,
        &row(
            Role::Census,
            DAY_START,
            State::Running,
            DAY_START,
            json!({"relays": {}}),
        ),
    )
    .await
    .unwrap();
    let before = dump(pg, "role_status").await;
    assert_eq!(before.len(), 1);
    for (sql, code) in [
        (
            "INSERT INTO role_status VALUES ('collect', now(), 'running', now(), '{}')",
            "23514",
        ),
        (
            "INSERT INTO role_status VALUES ('Census', now(), 'running', now(), '{}')",
            "23514",
        ),
        (
            "INSERT INTO role_status VALUES ('census', now(), 'running', now(), '{}')",
            "23505",
        ),
        ("UPDATE role_status SET state = 'stale'", "23514"),
        ("UPDATE role_status SET fields = '[]'", "23514"),
        ("UPDATE role_status SET fields = '\"next\"'", "23514"),
        ("UPDATE role_status SET fields = 'null'", "23514"),
        ("UPDATE role_status SET fields = NULL", "23502"),
        ("UPDATE role_status SET at = NULL", "23502"),
        ("UPDATE role_status SET since = NULL", "23502"),
    ] {
        let error = pg.batch_execute(sql).await.unwrap_err();
        assert_eq!(error.code().map(|c| c.code()), Some(code), "{sql}");
        assert_eq!(dump(pg, "role_status").await, before, "{sql}");
    }

    let nul = row(
        Role::Census,
        DAY_START + 10,
        State::Idle,
        DAY_START,
        json!({"note": "a\u{0}b"}),
    );
    let written = role_status::upsert(pg, &nul).await;
    assert_eq!(sqlstate(&written).as_deref(), Some("22P05"), "{written:?}");
    assert_eq!(dump(pg, "role_status").await, before);

    // fields that are no object, planted past the check: the read fails, it never gives a row without them.
    pg.batch_execute(
        "ALTER TABLE role_status DROP CONSTRAINT role_status_fields_check; \
         UPDATE role_status SET fields = '[1]'",
    )
    .await
    .unwrap();
    let read = role_status::list(pg).await;
    assert!(
        matches!(&read, Err(Error::Postgres { at, .. }) if at == "read the role status rows"),
        "{read:?}"
    );
}

// Property: two ticks of one role at once, the first row of that role included (an old and a new maintain during a
// recreate), leave one row: the whole row of the later commit, never a mix of the two and never a key error. Source
// of truth: the key `role` of docs/spec/data.md#postgresql and the rows read with SQL.
#[tokio::test]
async fn two_ticks_of_one_role_at_once() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let other = second(&db).await;
    let old = row(
        Role::Maintain,
        DAY_START + 30,
        State::Stopped,
        DAY_START,
        json!({"next": [{"job": "scrub"}]}),
    );
    let new = row(
        Role::Maintain,
        DAY_START + 31,
        State::Running,
        DAY_START + 25,
        json!({"next": []}),
    );

    pg.batch_execute("BEGIN").await.unwrap();
    role_status::upsert(pg, &old).await.unwrap();
    let mut call = pin!(role_status::upsert(&other, &new));
    until_blocked(pg, &mut call).await;
    pg.batch_execute("COMMIT").await.unwrap();
    call.await.unwrap();
    assert_eq!(
        sql_rows(pg).await,
        [sql_row(
            "maintain",
            DAY_START + 31,
            "running",
            DAY_START + 25,
            json!({"next": []})
        )]
    );
}

// Property: `list` in the transaction of the status snapshot gives the rows of the committed state whose `governor`
// row that snapshot reads: a tick that commits while the snapshot is open (the governor, the next maintain row and a
// first census row) is in no read of it, and the next snapshot has all of it. Source of truth: the two states written
// here, each in one transaction.
#[tokio::test]
async fn list_reads_the_snapshot_of_status() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let maintain_1 = row(
        Role::Maintain,
        DAY_START + 10,
        State::Idle,
        DAY_START,
        json!({"next": []}),
    );
    governor::upsert(pg, &gov(DAY_START + 10)).await.unwrap();
    role_status::upsert(pg, &maintain_1).await.unwrap();

    let mut reader = second(&db).await;
    let tx = snapshot(&mut reader).await;
    assert_eq!(
        governor::read(&tx).await.unwrap(),
        Some(gov(DAY_START + 10))
    );
    assert_eq!(
        role_status::list(&tx).await.unwrap(),
        std::slice::from_ref(&maintain_1)
    );

    let maintain_2 = row(
        Role::Maintain,
        DAY_START + 20,
        State::Running,
        DAY_START,
        json!({"next": [{"job": "backup"}]}),
    );
    let census = row(
        Role::Census,
        DAY_START + 18,
        State::Running,
        DAY_START + 12,
        json!({"last_check_ms": null}),
    );
    pg.batch_execute("BEGIN").await.unwrap();
    governor::upsert(pg, &gov(DAY_START + 20)).await.unwrap();
    role_status::upsert(pg, &maintain_2).await.unwrap();
    role_status::upsert(pg, &census).await.unwrap();
    pg.batch_execute("COMMIT").await.unwrap();

    assert_eq!(role_status::list(&tx).await.unwrap(), [maintain_1]);
    assert_eq!(
        governor::read(&tx).await.unwrap(),
        Some(gov(DAY_START + 10))
    );
    tx.commit().await.unwrap();

    let tx = snapshot(&mut reader).await;
    assert_eq!(
        governor::read(&tx).await.unwrap(),
        Some(gov(DAY_START + 20))
    );
    assert_eq!(role_status::list(&tx).await.unwrap(), [census, maintain_2]);
    tx.commit().await.unwrap();
}

/// Whether a backend of this database waits on a lock that the backend `pid` holds: `pg_blocking_pids`, read from the
/// lock manager at the time of the query, so each call is a new reading. Only of a backend that waits on a lock: each
/// call of `pg_blocking_pids` takes the lock manager in exclusive mode, and the loop of the test calls it at once again.
async fn waits_on(watch: &Client, pid: i32) -> bool {
    watch
        .query_one(
            "SELECT count(*) > 0 FROM pg_stat_activity WHERE datname = current_database() \
               AND CASE WHEN wait_event_type = 'Lock' THEN $1 = ANY(pg_blocking_pids(pid)) ELSE false END",
            &[&pid],
        )
        .await
        .unwrap()
        .get(0)
}

// Property: a reader that races the migration of the table never gets a wrong row. Before the migration its read is
// an error, the missing table (42P01), not an empty list; a status snapshot opened before the migration does not hold
// the migration back: while the migration runs, no backend of the database waits on the backend of the snapshot
// (`pg_blocking_pids`, read again until the migration ends, so a migration that waited on it fails the test instead of
// hanging it). The snapshot reads no row, also after a role wrote one; a read after both gives that row. No wall-clock
// bound: the setup migration is not the property, and a loaded host makes it slow (#2196). Source of truth: the files
// of the ledger that the test applies, the lock manager of PostgreSQL, and the row written here.
#[tokio::test]
async fn read_across_the_migration() {
    let db = TempDb::unmigrated().await;
    let at = POSTGRES
        .iter()
        .position(|m| m.name == "role_status")
        .unwrap();
    let earlier = Options {
        files: Files {
            clickhouse: CLICKHOUSE,
            postgres: &POSTGRES[..at],
        },
        ..Options::new()
    };
    migrations::run(db.store(), &earlier).await.unwrap();

    let mut reader = second(&db).await;
    let missing = role_status::list(&reader).await;
    assert_eq!(sqlstate(&missing).as_deref(), Some("42P01"), "{missing:?}");
    let pid: i32 = reader
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);

    let tx = snapshot(&mut reader).await;
    assert_eq!(governor::read(&tx).await.unwrap(), None);
    let watch = second(&db).await;
    let applied = {
        let mut migration = pin!(migrations::migrate(db.store(), Mode::Apply));
        loop {
            tokio::select! {
                biased;
                applied = migration.as_mut() => break applied.unwrap(),
                held = waits_on(&watch, pid) => assert!(!held, "the migration waits on the status snapshot"),
            }
        }
    };
    // The files from role_status on: those after it in the ledger come with it.
    assert_eq!(
        applied.iter().map(|s| s.name).collect::<Vec<_>>(),
        POSTGRES[at..].iter().map(|m| m.name).collect::<Vec<_>>()
    );
    let maintain = row(
        Role::Maintain,
        DAY_START + 10,
        State::Idle,
        DAY_START,
        json!({"next": []}),
    );
    role_status::upsert(db.postgres(), &maintain).await.unwrap();
    assert_eq!(role_status::list(&tx).await.unwrap(), []);
    tx.commit().await.unwrap();

    assert_eq!(role_status::list(&reader).await.unwrap(), [maintain]);
}
