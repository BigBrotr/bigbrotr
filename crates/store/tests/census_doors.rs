//! The doors of the census role on the engines of compose.yaml: its lock, its last round number and the rows of
//! `status census` (docs/spec/data.md#postgresql, docs/spec/census.md#check-result, docs/spec/census.md#reading). The
//! census reads ClickHouse as its own user `census`. The lock is read in `pg_locks` with the SQL of this file, written
//! from the PostgreSQL manual ("Advisory locks": a bigint key is `classid`, the high half, and `objid`, the low half,
//! with `objsubid` 1); the rows are seeded and counted with SQL written here, never read from the store.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::time::Duration;

use bigbrotr_core::url::canonical;

use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};
use tokio_postgres::{Client, NoTls};

/// "bbcensus", as docs/spec/data.md#postgresql writes it.
const KEY: i64 = 0x626263656e737573;
/// 2026-12-09 22:13:20 UTC: the time of the seeded rows.
const T0: i64 = 1_796_854_400_000;
/// The length of a census round (docs/spec/census.md#cadence).
const ROUND_MS: i64 = 300_000;

/// The output of `wait`, or a panic that says `what` did not happen: a hang guard only, never a measure.
async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(600), wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in 600 s"))
}

/// A PostgreSQL session of its own on the database of `db`: another process.
async fn session(db: &TempDb) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// The pid and the mode of each session of the database of `pg` that holds the census key, by pid.
async fn holders(pg: &Client) -> Vec<(i32, String)> {
    pg.query(
        "SELECT pid, mode FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
         AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid ORDER BY pid",
        &[&KEY],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

/// Returns once no session of the database of `pg` holds the census key: PostgreSQL frees it when it sees the end of
/// the session, after the client is gone.
async fn key_free(pg: &Client) {
    within("the census key leaves pg_locks", async {
        while !holders(pg).await.is_empty() {}
    })
    .await;
}

/// Whether `r` is the refusal of a second census, with its exit code and text.
fn locked<T>(r: Result<T, Error>) -> bool {
    match r {
        Err(e @ Error::CensusLocked) => {
            assert_eq!(
                (e.exit_code(), e.to_string().as_str()),
                (1, "another census holds this database")
            );
            true
        }
        Err(e) => panic!("{e}"),
        Ok(_) => false,
    }
}

// Property: one census per database (docs/spec/data.md#postgresql, "One census per database"): of two takes at once
// one holds the key exclusively and the other is CensusLocked, exit 1; a session that holds the key shared keeps a
// census out as well; the same key held in another database of the server is another lock. Source of truth: pg_locks,
// and the locks that the test's own sessions take with pg_advisory_lock and pg_advisory_lock_shared.
#[tokio::test]
async fn one_lock() {
    let db = TempDb::new().await;
    let pg = session(&db).await;

    let (a, b) = tokio::join!(db.store().census_lock(), db.store().census_lock());
    let (held, other) = match (a, b) {
        (Ok(l), e) | (e, Ok(l)) => (l, e),
        (Err(a), Err(b)) => panic!("neither take holds the lock: {a}; {b}"),
    };
    assert!(locked(other));
    let own: i32 = pg
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let by = holders(&pg).await;
    assert!(
        matches!(by.as_slice(), [(pid, mode)] if *pid != own && mode == "ExclusiveLock"),
        "{by:?}"
    );
    drop(held);
    key_free(&pg).await;

    pg.execute("SELECT pg_advisory_lock_shared($1)", &[&KEY])
        .await
        .unwrap();
    assert_eq!(holders(&pg).await, [(own, "ShareLock".to_owned())]);
    assert!(locked(db.store().census_lock().await));
    let unlocked: bool = pg
        .query_one("SELECT pg_advisory_unlock_shared($1)", &[&KEY])
        .await
        .unwrap()
        .get(0);
    assert!(unlocked);
    drop(db.store().census_lock().await.unwrap());
    key_free(&pg).await;

    let elsewhere = TempDb::new().await;
    let pg2 = session(&elsewhere).await;
    pg2.execute("SELECT pg_advisory_lock($1)", &[&KEY])
        .await
        .unwrap();
    assert!(locked(elsewhere.store().census_lock().await));
    let here = db.store().census_lock().await.unwrap();
    assert_eq!(holders(&pg).await.len(), 1);
    assert_eq!(holders(&pg2).await.len(), 1);
    drop(here);
    key_free(&pg).await;

    // A PostgreSQL that takes no new session is an engine fault, exit 1, never a second census.
    db.allow_connections(false).await;
    let refused = db.store().census_lock().await;
    db.allow_connections(true).await;
    match refused {
        Err(e @ Error::Postgres { .. }) => assert_eq!(e.exit_code(), 1),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a take with no session"),
    }
    assert!(holders(&pg).await.is_empty());
}

/// A `checks` row of `round` with `method` (census from 1, collect from 128) at `at_ms`.
async fn check(db: &TempDb, round: u32, method: u8, at_ms: i64) {
    db.clickhouse()
        .query(
            "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status) \
             SELECT 'open', 1, 1, fromUnixTimestamp64Milli(?), ?, 1, ?, 'ok'",
        )
        .bind(at_ms)
        .bind(round)
        .bind(method)
        .execute()
        .await
        .unwrap();
}

/// The `rounds` row of `round`, started at `T0` plus `round - 1` rounds; with no `families`, no vantage AS number.
async fn round_row(db: &TempDb, round: u32, canary: &str, status: &str, families: &str) {
    let started = T0 + (i64::from(round) - 1) * ROUND_MS;
    db.clickhouse()
        .query(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, \
               vantage_asn) \
             SELECT ?, 1, fromUnixTimestamp64Milli(?), fromUnixTimestamp64Milli(?), ?, ?, ?, ?, 'u0', \
               if(? = '', NULL, 64496)",
        )
        .bind(round)
        .bind(started)
        .bind(started + ROUND_MS)
        .bind(canary)
        .bind(status)
        .bind(round * 10)
        .bind(families)
        .bind(families)
        .execute()
        .await
        .unwrap();
}

/// The highest round of each table as the test reads it: `rounds`, the census rows of `checks`, the PostgreSQL
/// `relay_state_log` and its ClickHouse copy.
async fn maxes(db: &TempDb) -> [u32; 4] {
    let ch = |sql: &'static str| async move {
        db.clickhouse().query(sql).fetch_one::<u32>().await.unwrap()
    };
    let log: i32 = db
        .postgres()
        .query_one(
            "SELECT greatest(coalesce(max(round), 0), 0) FROM relay_state_log",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    [
        ch("SELECT max(round) FROM rounds").await,
        ch("SELECT max(round) FROM checks WHERE written_by BETWEEN 1 AND 127").await,
        u32::try_from(log).unwrap(),
        ch("SELECT max(round) FROM relay_state_log").await,
    ]
}

/// `last_round` as the census reads it, with the ClickHouse user `census`, and the highest of `maxes`.
async fn last(db: &TempDb, census: &Store) -> (u32, u32, [u32; 4]) {
    let m = maxes(db).await;
    let got = census.last_round().await.unwrap();
    (got, m.into_iter().max().unwrap(), m)
}

// Property: a round number is never used twice (docs/spec/census.md#check-result: counted from 1, never reset). The
// last round is the highest of every table that a round writes before its `rounds` row: 0 with none; 1 from the
// census checks of round 1 with no `rounds` row; 12 from the `rounds` rows 1 to 12 alone; 13 from census checks of
// round 13 after the start of round 12, the newest `rounds` row; 14 from a PostgreSQL relay_state_log row of round 14
// with no copy; 15 from a copy of round 15 (a PostgreSQL that reconcile rebuilt); a collect row, also one with a
// round, and a log row with a negative round change nothing. Each of the four tables decides one assertion. Source
// of truth: the max of each table, read with the SQL of this file.
#[tokio::test]
async fn last_round_never_reused() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    assert_eq!(last(&db, &census).await, (0, 0, [0; 4]));

    check(&db, 1, 1, T0 + 1_000).await;
    assert_eq!(last(&db, &census).await, (1, 1, [0, 1, 0, 0]));

    // A log row with a negative round, written by hand: no round of the census, so no number.
    let url = canonical("wss://relay.example.com").unwrap();
    let relay = db.store().relay_id(&url, "seed").await.unwrap();
    let relay_key = i32::try_from(relay.0).unwrap();
    db.postgres()
        .execute(
            "INSERT INTO relay_state_log (relay_url_id, at, to_state, reason, round) \
             VALUES ($1, now() - interval '1 day', 'active', 'operator', -3)",
            &[&relay_key],
        )
        .await
        .unwrap();
    assert_eq!(last(&db, &census).await, (1, 1, [0, 1, 0, 0]));

    for round in 1..=12 {
        round_row(&db, round, "ok", "ok", "v4v6").await;
    }
    assert_eq!(last(&db, &census).await, (12, 12, [12, 1, 0, 0]));
    check(&db, 13, 1, T0 + 12 * ROUND_MS + 1_000).await;
    assert_eq!(last(&db, &census).await, (13, 13, [12, 13, 0, 0]));
    db.postgres()
        .execute(
            "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason, round) \
             VALUES ($1, now(), 'active', 'active', 'down', 'failed', 'round', 14)",
            &[&relay_key],
        )
        .await
        .unwrap();
    assert_eq!(last(&db, &census).await, (14, 14, [12, 13, 14, 0]));

    db.clickhouse()
        .query(
            "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason, round) \
             SELECT ?, fromUnixTimestamp64Milli(?), 'active', 'active', 'down', 'failed', 'round', 15",
        )
        .bind(relay.0)
        .bind(T0 + 14 * ROUND_MS)
        .execute()
        .await
        .unwrap();
    assert_eq!(last(&db, &census).await, (15, 15, [12, 13, 14, 15]));

    let newest = T0 + 20 * ROUND_MS;
    check(&db, 0, 128, newest).await;
    check(&db, 99, 128, newest).await;
    check(&db, 99, 200, newest).await;
    assert_eq!(last(&db, &census).await, (15, 15, [12, 13, 14, 15]));
}
