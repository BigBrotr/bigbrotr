#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_store::pg::rows::alert_state;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::role_status::{Role, State};
use bigbrotr_store::testkit::{self, TempDb};

use super::*;
use crate::alerts::notify::Targets;
use crate::status::tests::{NOW, at, derived, governor, part};

/// The `governor` row at `row_ms` with the part of a collect that ticked at `part_ms` and runs since before `NOW`.
fn collect(row_ms: i64, part_ms: i64) -> row::Governor {
    let mut p = part(part_ms);
    p["since_ms"] = (NOW - 3_600_000).into();
    governor(row_ms, Some(p))
}

/// A maintain of `db` that started a minute before `NOW`, with no target and no boot id.
async fn maintain(db: &TempDb) -> Maintain<'_> {
    Maintain {
        store: db.store(),
        coordination: Coordination::connect(&db.postgres_url()).await.unwrap(),
        derived: derived(),
        listed: None,
        target: false,
        disk_free_min: DiskFreeMin::Auto,
        boot_id: None,
        since: at(NOW - 60_000),
        previous: Previous::default(),
        courier: Courier::new(
            Targets::default(),
            "attic".into(),
            Duration::from_secs(86_400),
        )
        .unwrap(),
        lock: None,
        // The test waits for the lock, never for a time (docs/spec/code.md#flaky).
        lock_wait: Duration::from_secs(86_400),
    }
}

// maintain::tick_writes_its_row (part of #625). Property: on the engines of compose.yaml, each tick of injected time
// takes the shared schema lock, writes the status row of maintain (`running`, its heartbeat at the tick, its start
// `since`), and evaluates the rules on the rows: a collect whose part is 31 s old fires `RoleDown`, and a fresh part
// resolves it. A clean stop writes `stopped`. A tick never writes `alert_state`: the rows wait for #2042.
// Source of truth: docs/spec/code.md#roles (the 10 s tick), docs/spec/data.md#postgresql (`role_status`, `stopped` at
// a clean stop), docs/spec/flow.md#alerts, the rows read back here.
#[tokio::test]
async fn tick_writes_its_row() {
    let db = TempDb::new().await;
    let mut m = maintain(&db).await;
    let firing = |m: &Maintain<'_>| -> Vec<String> {
        m.previous
            .rows()
            .into_iter()
            .filter(|r| r.state == alert_state::State::Firing)
            .map(|r| r.alert.clone())
            .collect()
    };
    let mut reader = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (now, part_ms, down) in [
        (NOW, NOW - 1_000, false),
        (NOW + 40_000, NOW + 9_000, true),
        (NOW + 50_000, NOW + 49_000, false),
    ] {
        row::upsert(db.postgres(), &collect(now, part_ms))
            .await
            .unwrap();
        m.tick(at(now)).await;
        assert!(m.lock.is_some(), "no schema lock at {now}");
        let roles = reader.snapshot(0).await.unwrap().roles;
        assert_eq!(roles.len(), 1);
        assert_eq!(
            (roles[0].role, roles[0].state, roles[0].at, roles[0].since),
            (Role::Maintain, State::Running, at(now), at(NOW - 60_000))
        );
        assert_eq!(
            firing(&m),
            if down {
                vec!["RoleDown".to_owned()]
            } else {
                Vec::new()
            },
            "at {now}"
        );
    }
    let written: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM alert_state", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(written, 0);

    m.status(at(NOW + 60_000), State::Stopped).await;
    let roles = reader.snapshot(0).await.unwrap().roles;
    assert_eq!(roles[0].state, State::Stopped);
    if let Some(lock) = m.lock.take() {
        lock.release().await.unwrap();
    }
}

/// The lines of the log that this thread wrote since the last call, at `info` and above; the first call sets the
/// subscriber of the process. A test here runs on one thread, so they are the lines of its ticks.
fn log_lines() -> Vec<String> {
    use std::cell::RefCell;
    use std::io::Write;
    use std::sync::Once;

    thread_local!(static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
    struct ThreadLog;
    impl Write for ThreadLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            LOG.with_borrow_mut(|log| log.write(bytes))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    static SET: Once = Once::new();
    SET.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(|| ThreadLog);
        tracing::subscriber::set_global_default(subscriber.finish()).unwrap();
    });
    let log = String::from_utf8(LOG.take()).unwrap();
    log.lines().map(str::to_owned).collect()
}

/// The `open_epoch` rows by number, and the token of the collect fence.
async fn open_and_token(db: &TempDb) -> (Vec<(i64, String)>, String) {
    let pg = db.postgres();
    let open = pg
        .query("SELECT epoch, writer FROM open_epoch ORDER BY epoch", &[])
        .await
        .unwrap();
    let token = pg
        .query_one("SELECT token::text FROM collect_fence", &[])
        .await
        .unwrap();
    let open = open.iter().map(|r| (r.get(0), r.get(1))).collect();
    (open, token.get(0))
}

// maintain::tick_frees_stopped_imports. Property: with open rows of two stopped imports (one twice, one whose job is
// done) and of one that runs, one tick deletes the rows of the stopped ones, logs one line for each of them, and leaves
// the row of the running one; the next tick logs none. Source of truth: the rows planted here, `open_epoch` by SQL, the
// lines of the log.
#[tokio::test]
async fn tick_frees_stopped_imports() {
    let db = TempDb::new().await;
    let running = db.store().import(3.try_into().unwrap()).await.unwrap();
    db.postgres()
        .batch_execute(
            "INSERT INTO open_epoch VALUES (11, 'import:1'), (12, 'import:3'), (13, 'import:2'), (14, 'import:1'); \
             INSERT INTO job (name, state) VALUES ('import:1', 'running'), ('import:2', 'done')",
        )
        .await
        .unwrap();
    let mut m = maintain(&db).await;
    let released = || -> Vec<String> {
        let mut lines = log_lines();
        lines.retain(|l| l.contains("released"));
        lines
    };
    released();
    m.tick(at(NOW)).await;
    let (open, _) = open_and_token(&db).await;
    assert_eq!(open, [(12, "import:3".to_owned())]);
    let lines = released();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].ends_with("writer=import:1 numbers=2"), "{lines:?}");
    assert!(lines[1].ends_with("writer=import:2 numbers=1"), "{lines:?}");
    m.tick(at(NOW + 10_000)).await;
    assert_eq!(released(), Vec::<String>::new());
    assert_eq!(open_and_token(&db).await.0, open);
    running.finish().await.unwrap();
    if let Some(lock) = m.lock.take() {
        lock.release().await.unwrap();
    }
}

/// The key of the collect lock, "bbcollec" (docs/spec/data.md#postgresql).
const COLLECT: &str = "x'6262636f6c6c6563'::bigint";

/// Whether another session can take the collect lock now.
async fn collect_is_free(db: &TempDb) -> bool {
    db.postgres().query_one(
        &format!(
            "SELECT CASE WHEN pg_try_advisory_lock({COLLECT}) THEN pg_advisory_unlock({COLLECT}) ELSE false END"
        ),
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

// maintain::tick_frees_a_dead_collect. Property: an open row of `collect` stays, and the fence token with it, while a
// session holds the collect lock, or while the heartbeat of collect is at most 10 min old. With the lock free and a
// heartbeat 11 min old, in a `governor` row that is new, one tick deletes the row and replaces the token, and the writer
// that had lost its session ends with `collect-fenced` at its next take of the lock. A database with no `governor` row
// has no heartbeat, so its row goes too. Source of truth: the heartbeats and the row written here, `open_epoch` and
// `collect_fence` by SQL, docs/spec/flow.md#epoch-number, rule 3.
#[tokio::test]
async fn tick_frees_a_dead_collect() {
    const MINUTE: i64 = 60_000;
    let db = TempDb::new().await;
    let lock = db.store().collect_lock().await.unwrap();
    let mut writer = db.store().collect_writer(lock).await.unwrap();
    let open = "INSERT INTO open_epoch VALUES (21, 'collect')";
    db.postgres().batch_execute(open).await.unwrap();
    let held = open_and_token(&db).await;
    assert_eq!(held.0, [(21, "collect".to_owned())]);
    let mut m = maintain(&db).await;
    let mut now = NOW;
    let mut tick = async |heartbeat_age: i64| {
        now += 10_000;
        row::upsert(db.postgres(), &collect(now, now - heartbeat_age))
            .await
            .unwrap();
        m.tick(at(now)).await;
        open_and_token(&db).await
    };
    assert_eq!(tick(11 * MINUTE).await, held);

    db.postgres()
        .batch_execute(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND ((classid::bigint << 32) | objid::bigint) = {COLLECT}"
        ))
        .await
        .unwrap();
    while !collect_is_free(&db).await {}
    assert_eq!(tick(MINUTE).await, held);
    assert_eq!(tick(10 * MINUTE).await, held);
    let (none, token) = tick(11 * MINUTE).await;
    assert_eq!(none, []);
    assert_ne!(token, held.1);

    let mut epoch = testkit::epoch(21);
    testkit::seal(&mut epoch, NOW, NOW);
    // The first request can still go to the connection that ended.
    let ended = match writer.commit(&epoch).await {
        Err(bigbrotr_store::Error::Postgres { .. }) => writer.commit(&epoch).await,
        answer => answer,
    };
    let ended = ended.unwrap_err();
    assert_eq!(
        crate::store_problem(&ended).kind,
        "/docs/problems#collect-fenced"
    );

    db.postgres()
        .batch_execute(&format!("DELETE FROM governor; {open}"))
        .await
        .unwrap();
    m.tick(at(now + 10_000)).await;
    let (none, last) = open_and_token(&db).await;
    assert_eq!(none, []);
    assert_ne!(last, token);
    if let Some(lock) = m.lock.take() {
        lock.release().await.unwrap();
    }
}
