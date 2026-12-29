//! The doors of the census role on the engines of compose.yaml: its lock, its last round number and the rows of
//! `status census` (docs/spec/data.md#postgresql, docs/spec/census.md#check-result, docs/spec/census.md#reading). The
//! census reads ClickHouse as its own user `census`. The lock is read in `pg_locks` with the SQL of this file, written
//! from the PostgreSQL manual ("Advisory locks": a bigint key is `classid`, the high half, and `objid`, the low half,
//! with `objsubid` 1); the rows are seeded and counted with SQL written here, never read from the store.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::time::{Duration, SystemTime};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, Network, RelayState};
use bigbrotr_core::url::canonical;
use bigbrotr_store::census::{CensusStatus, Holder, RelayCount, StoredRound};
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{
    CensusEpoch, CheckKind, CheckRow, Families, HostCopy, RelayCopy, Round, RoundRow,
};
use bigbrotr_store::{Error, Store};
use futures_util::FutureExt;
use tokio_postgres::{Client, NoTls};

/// "bbcensus", as docs/spec/data.md#postgresql writes it.
const KEY: i64 = 0x626263656e737573;
/// 2026-12-09 22:13:20 UTC: the time of the seeded rows.
const T0: i64 = 1_796_854_400_000;
/// The length of a census round (docs/spec/census.md#cadence).
const ROUND_MS: i64 = 300_000;

/// 2026-12-09 00:00:00 UTC, from which the runs of refusals of `status_equals_sql` count.
const READ_S: u64 = 1_796_774_400;

/// The rows of `status census` at `READ_S`.
async fn census_status(census: &Store) -> Result<CensusStatus, Error> {
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(READ_S);
    census
        .census_status(
            &Relays::Discovered,
            &bigbrotr_core::url::Network::ALL,
            at,
            false,
        )
        .await
}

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

// Property: the lock ends with its session, and the census sees it (docs/spec/census.md#registry-writes: a census that
// lost its lock commits nothing): lost() is pending while the session lives, settles when PostgreSQL terminates the
// backend that holds the key, and the key is free for a new take once it has left pg_locks. Source of truth: the pid in
// pg_locks, pg_terminate_backend of that pid, and pg_locks again.
#[tokio::test]
async fn lost_on_end() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let lock = db.store().census_lock().await.unwrap();
    let [(pid, _)] = holders(&pg).await[..] else {
        panic!("no single holder");
    };
    assert!(lock.lost().now_or_never().is_none());
    assert!(locked(db.store().census_lock().await));
    assert!(lock.lost().now_or_never().is_none());

    let ended: bool = pg
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap()
        .get(0);
    assert!(ended);
    within("lost() after the end of the session", lock.lost()).await;
    key_free(&pg).await;
    let again = db.store().census_lock().await.unwrap();
    assert_eq!(holders(&pg).await.len(), 1);
    drop(again);
}

/// A `checks` row of `round` with `method` (census from 1, collect from 128) at `at_ms`.
async fn check(db: &TempDb, round: u32, method: u8, at_ms: i64) {
    db.clickhouse()
        .query(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) \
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
        ch("SELECT max(round) FROM checks WHERE method BETWEEN 1 AND 127").await,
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
            "INSERT INTO relay_state_log (relay, at, to_state, reason, round) \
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
            "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason, round) \
             VALUES ($1, now(), 'active', 'active', 'down', 'failed', 'round', 14)",
            &[&relay_key],
        )
        .await
        .unwrap();
    assert_eq!(last(&db, &census).await, (14, 14, [12, 13, 14, 0]));

    db.clickhouse()
        .query(
            "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason, round) \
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

/// The token of `chain_token`, read by SQL.
async fn token(db: &TempDb) -> String {
    db.postgres()
        .query_one("SELECT token::text FROM chain_token", &[])
        .await
        .unwrap()
        .get(0)
}

/// The census id of `table` with `token`, in the form of docs/spec/data.md#writer-stopped, built here.
fn census_id(db: &TempDb, table: &str, token: &str) -> String {
    format!("census:{}:{table}:{token}", db.name())
}

/// The queries with the id `id` that run the text `sleepEachRow` of this test, as the admin user reads
/// `system.processes`. The text keeps out the `SELECT 1` of a take, which the server lists with the same id until a
/// moment after its answer (#1518).
async fn listed(db: &TempDb, id: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE query_id = ? AND position(query, 'sleepEachRow') > 0")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

/// Waits until the server lists the query `id` that `task` sends. A task that ends first fails the test: the wait is
/// for a fact on either side.
async fn until_listed<T>(db: &TempDb, id: &str, task: &tokio::task::JoinHandle<T>) {
    within("the query is listed", async {
        while listed(db, id).await != 1 {
            assert!(!task.is_finished(), "the query ended before it ran");
        }
    })
    .await;
}

/// A query of `ch` with the id `id` that runs until it is stopped: 10,000 blocks of 100 rows, one each 0.1 s, so the
/// engine checks a cancel between blocks. Its client is held by the task.
fn hold(
    ch: clickhouse::Client,
    id: &str,
) -> tokio::task::JoinHandle<Result<(), clickhouse::error::Error>> {
    let id = id.to_owned();
    tokio::spawn(async move {
        ch.query(
            "SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100",
        )
        .with_setting("query_id", id)
        .execute()
        .await
    })
}

/// Stops the query `id` of this test as the admin user and waits until it ended.
async fn kill(db: &TempDb, id: &str) {
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id)
        .execute()
        .await
        .unwrap();
    assert_eq!(listed(db, id).await, 0);
}

// Property: a census start waits until the inserts of the earlier census have ended, so a round number is never used
// twice (docs/spec/data.md#writer-stopped, "The census ids"; docs/spec/census.md#check-result). Rounds 1 to 4 are
// stored; a `rounds` insert of round 5 as the user `census`, with the census id of `rounds`, runs on the server for up
// to 180 s (one block of one row each 0.1 s) after its client is cut, as after a kill or a lost lock. Two takes at once
// (the race of two starts): one is CensusLocked, and when the other gives the lock, the server lists the insert no
// more; the query log holds its end, the `rounds` count after that end is the count read when the lock was given,
// and `last_round` is the highest stored round, so the next round is in no row. Hostile: queries of the reader with
// the census id of `rounds` with no token or a wrong one hold nothing, and the take stops neither. Restricted: when a
// query of another user holds the true id (code 216, as an insert that the engine cannot stop in its 60 s), the take
// is the error `ChainHeld` of the census id of `rounds`, exit 1, with no token in its text, and the lock is not
// kept; once that query ended, a take holds it. Source of truth: the id built here from the token read by SQL,
// `system.processes` and `system.query_log` as the admin user, `pg_locks`, and the rounds counted with the SQL of this
// file.
#[tokio::test]
async fn lock_waits_for_the_earlier_insert() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    for round in 1..=4 {
        round_row(&db, round, "ok", "ok", "v4v6").await;
    }
    let token = token(&db).await;
    let id = census_id(&db, "rounds", &token);
    let started = T0 + 4 * ROUND_MS;
    let insert = tokio::spawn({
        let (ch, id) = (db.clickhouse_as("census"), id.clone());
        async move {
            ch.query(
                "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, \
                   vantage_asn) \
                 SELECT 5, 1, fromUnixTimestamp64Milli(?), fromUnixTimestamp64Milli(?), 'ok', 'ok', 50, 'v4v6', 'u0', \
                   64496 FROM (SELECT count() FROM numbers(1800) WHERE sleepEachRow(0.1) = 0) \
                 SETTINGS max_block_size = 1",
            )
            .bind(started)
            .bind(started + ROUND_MS)
            .with_setting("query_id", id)
            .execute()
            .await
        }
    });
    until_listed(&db, &id, &insert).await;
    // The client is cut: its connection closes, and the server goes on with the insert.
    insert.abort();
    assert!(insert.await.unwrap_err().is_cancelled());
    assert_eq!(listed(&db, &id).await, 1);

    let (a, b) = (db.store_as("census").await, db.store_as("census").await);
    let (a, b) = within("two takes", async {
        tokio::join!(a.census_lock(), b.census_lock())
    })
    .await;
    let lock = match (a, b) {
        (Ok(l), e) | (e, Ok(l)) => {
            assert!(locked(e));
            l
        }
        (Err(a), Err(b)) => panic!("neither take holds the lock: {a}; {b}"),
    };
    assert_eq!(
        listed(&db, &id).await,
        0,
        "the lock was given beside the insert"
    );
    let rounds = "SELECT count() FROM rounds";
    let at_lock: u64 = db.clickhouse().query(rounds).fetch_one().await.unwrap();
    // The end of the insert, as the server logged it: after the flush of the logs, a wait on the server.
    let ended: Vec<u64> = db
        .query_log(
            &format!(
                "SELECT written_rows FROM system.query_log WHERE current_database = ? AND query_id = '{id}' \
                 AND type != 'QueryStart' AND position(query, 'sleepEachRow') > 0"
            ),
            1,
        )
        .await;
    let [written] = ended[..] else {
        panic!("{} end rows of the insert", ended.len());
    };
    let after: u64 = db.clickhouse().query(rounds).fetch_one().await.unwrap();
    assert_eq!((at_lock, after), (4 + written, 4 + written));
    let census = db.store_as("census").await;
    let (got, max, _) = last(&db, &census).await;
    assert_eq!(got, max);
    let next: u64 = db
        .clickhouse()
        .query("SELECT count() FROM rounds WHERE round = ?")
        .bind(got + 1)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(next, 0, "round {} is used", got + 1);
    drop(lock);
    key_free(&pg).await;

    // Hostile: the id with no token and with a wrong one, held by the reader, hold nothing and stay.
    let wrong: String = db
        .postgres()
        .query_one("SELECT gen_random_uuid()::text", &[])
        .await
        .unwrap()
        .get(0);
    let foreign = [
        format!("census:{}:rounds", db.name()),
        census_id(&db, "rounds", &wrong),
    ];
    let reader = db.reader().await;
    let held: Vec<_> = foreign
        .iter()
        .map(|f| hold(db.clickhouse_as(&reader), f))
        .collect();
    for (f, h) in foreign.iter().zip(&held) {
        until_listed(&db, f, h).await;
    }
    drop(census.census_lock().await.unwrap());
    key_free(&pg).await;
    for (f, h) in foreign.iter().zip(held) {
        assert_eq!(listed(&db, f).await, 1, "a foreign query was stopped");
        kill(&db, f).await;
        assert!(h.await.unwrap().is_err());
    }

    // Restricted: the true id held by another user. The take fails and keeps no lock.
    let held = hold(db.clickhouse_as(&reader), &id);
    until_listed(&db, &id, &held).await;
    let e = census
        .census_lock()
        .await
        .err()
        .expect("a lock beside a held id");
    assert!(
        matches!(
            e,
            Error::ChainHeld {
                table: "rounds",
                form: "census"
            }
        ),
        "{e}"
    );
    assert!(e.to_string().contains("census id of rounds"), "{e}");
    assert_eq!(e.exit_code(), 1);
    assert!(
        !e.to_string().contains(&token) && !format!("{e:?}").contains(&token),
        "the error holds the token"
    );
    key_free(&pg).await;
    kill(&db, &id).await;
    assert!(held.await.unwrap().is_err());
    drop(census.census_lock().await.unwrap());
}

fn health(word: &str) -> Health {
    match word {
        "up" => Health::Up,
        "down" => Health::Down,
        "unknown" => Health::Unknown,
        _ => panic!("{word}"),
    }
}

/// A network of this file's rows.
fn network(word: &str) -> Network {
    match word {
        "clearnet" => Network::Clearnet,
        "tor" => Network::Tor,
        _ => panic!("{word}"),
    }
}

/// The rows of `status census` that the test counts with its own SQL: relays by state, health and network in the order
/// of the stored words, candidates waiting and expired, rounds `unknown`, `checks` rows.
async fn counted(db: &TempDb) -> (Vec<RelayCount>, u64, u64, u64, u64) {
    let state = |w: &str| match w {
        "active" => RelayState::Active,
        "dormant" => RelayState::Dormant,
        "alias" => RelayState::Alias,
        "blocked" => RelayState::Blocked,
        _ => panic!("{w}"),
    };
    let pg = db.postgres();
    let relays = pg
        .query(
            "WITH w AS (SELECT r.state, r.network, \
                 r.state = 'active' AND s.refused_since <= to_timestamp(1796774400) - interval '7 days' AS refusing, \
                 r.state = 'active' AND s.refused_since > to_timestamp(1796774400) - interval '7 days' AS paused, r.health \
               FROM relay r LEFT JOIN relay_status s ON s.relay = r.id WHERE r.network <> 'import') \
             SELECT state, CASE WHEN refusing THEN 'unknown' ELSE health END, network, count(*), \
               count(*) FILTER (WHERE refusing), count(*) FILTER (WHERE paused) \
             FROM w GROUP BY 1, 2, 3 ORDER BY 1, 2, 3",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| RelayCount {
            state: state(r.get(0)),
            health: Some(health(r.get(1))),
            network: network(r.get(2)),
            relays: u64::try_from(r.get::<_, i64>(3)).unwrap(),
            refusing: u64::try_from(r.get::<_, i64>(4)).unwrap(),
            paused: u64::try_from(r.get::<_, i64>(5)).unwrap(),
        })
        .collect();
    let candidates = |status: &'static str| async move {
        let n: i64 = pg
            .query_one(
                "SELECT count(*) FROM candidate WHERE status = $1",
                &[&status],
            )
            .await
            .unwrap()
            .get(0);
        u64::try_from(n).unwrap()
    };
    let ch = |sql: &'static str| async move {
        db.clickhouse().query(sql).fetch_one::<u64>().await.unwrap()
    };
    (
        relays,
        candidates("waiting").await,
        candidates("expired").await,
        ch("SELECT count() FROM rounds WHERE status = 'unknown'").await,
        ch("SELECT count() FROM checks").await,
    )
}

/// A `rounds` row with the words of its enums.
#[derive(clickhouse::Row, serde::Deserialize)]
struct RoundWords {
    round: u32,
    monitor: u16,
    started: i64,
    finished: i64,
    canary: String,
    status: String,
    subjects: u32,
    families: String,
    vantage: String,
    vantage_asn: Option<u32>,
    clock_offset_s: Option<i64>,
}

/// The `rounds` row with the highest number, as the test reads it, with the words of each enum.
async fn newest_round(db: &TempDb) -> Option<StoredRound> {
    let row: Option<RoundWords> = db
        .clickhouse()
        .query(
            "SELECT round, monitor, toUnixTimestamp64Milli(started) AS started, \
               toUnixTimestamp64Milli(finished) AS finished, toString(canary) AS canary, toString(status) AS status, \
               subjects, toString(families) AS families, vantage, vantage_asn, clock_offset_s \
             FROM rounds WHERE round = (SELECT max(round) FROM rounds)",
        )
        .fetch_optional()
        .await
        .unwrap();
    row.map(|r| StoredRound {
        number: r.round,
        monitor: r.monitor,
        row: RoundRow {
            started_ms: r.started,
            finished_ms: r.finished,
            canary_ok: r.canary == "ok",
            unknown: r.status == "unknown",
            subjects: r.subjects,
            families: match r.families.as_str() {
                "v4" => Some(Families::V4),
                "v6" => Some(Families::V6),
                "v4v6" => Some(Families::V4V6),
                "" => None,
                w => panic!("{w}"),
            },
            vantage: r.vantage,
            vantage_asn: r.vantage_asn,
            clock_offset_s: r.clock_offset_s,
        },
    })
}

/// A `relay_latest` row of `kind` at `at_ms`.
async fn latest(db: &TempDb, kind: &str, relay: u32, at_ms: i64) {
    db.clickhouse()
        .query(
            "INSERT INTO relay_latest (host, relay, type, port, at, status, reason, health) \
             SELECT 1, ?, ?, 0, fromUnixTimestamp64Milli(?), 'ok', '', 'up'",
        )
        .bind(relay)
        .bind(kind)
        .bind(at_ms)
        .execute()
        .await
        .unwrap();
}

// Property: each field of `status census` equals the test's own count (docs/spec/census.md#reading, the v0.3 lines),
// read by the census with the ClickHouse user `census`: the relays of every state, health and network (the placeholder
// relay of an import is none of them, docs/spec/census.md#sources), with the `active` ones that have refused for 7
// days, whose word is `unknown`, and those that refuse since a shorter time (the runs of `dormant` ones are not among
// them), the `dormant` relays whose newest change has the reason `refused-30d` (not one that was refused earlier and is
// dormant with `down-7d` now), the candidates waiting and expired, the newest `rounds` row by number (inserted first),
// the rounds `unknown`, every `checks` row (of the census and of collect), and the newest `open` or `read` of
// `relay_latest` (a newer `nip11` row is not one). The holder: none with no lock, none for a session that holds the key
// shared, and with the census lock the `backend_start` of the pid that holds the key. Source of truth: the SQL of this
// file on the seeded rows, pg_locks and pg_stat_activity.
#[tokio::test]
async fn status_equals_sql() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let empty = census_status(&census).await.unwrap();
    assert_eq!(
        (
            empty.relays.len(),
            empty.dormant_refused,
            empty.candidates_waiting,
            empty.candidates_expired,
            empty.holder,
            &empty.newest_round,
            empty.rounds_unknown,
            empty.checks_rows,
            empty.last_check_ms
        ),
        (0, 0, 0, 0, None, &None, 0, 0, None)
    );

    db.postgres()
        .batch_execute(
            "INSERT INTO host (name, network) VALUES ('h.example.com', 'clearnet'); \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT 'wss://h.example.com/' || s || '/' || h || '/' || n, 1, (SELECT id FROM host), 'clearnet', s, h, \
               now(), now(), 'seed' \
             FROM unnest(ARRAY['active', 'dormant', 'alias', 'blocked']) WITH ORDINALITY AS st(s, i), \
                  unnest(ARRAY['up', 'down', 'unknown']) WITH ORDINALITY AS he(h, j), \
                  generate_series(1, (i + j)::integer % 3 + 1) AS n; \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT 'ws://' || n || '.onion', 1, (SELECT id FROM host), 'tor', 'active', 'up', now(), now(), 'seed' \
             FROM generate_series(1, 2) AS n; \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             VALUES ('import:x', 1, NULL, 'import', 'dormant', 'unknown', now(), now(), 'import:7'); \
             INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             SELECT 'wss://c' || n || '.example.com', 'clearnet', now(), 'seed', now(), \
               CASE WHEN n <= 3 THEN 'waiting' ELSE 'expired' END FROM generate_series(1, 5) AS n; \
             INSERT INTO relay_status (relay, at, socket, attempts, refused_since) \
             SELECT id, now(), 'refused', 0, \
               CASE WHEN health <> 'down' THEN to_timestamp(1796774400) - id * interval '1 day' END \
             FROM relay WHERE state IN ('active', 'dormant'); \
             INSERT INTO relay_state_log (relay, at, to_state, health, reason) \
             SELECT id, now() - n * interval '1 day', 'dormant', 'unknown', \
               CASE WHEN health = 'up' AND n = 1 THEN 'down-7d' ELSE 'refused-30d' END \
             FROM relay, generate_series(1, 2) AS n WHERE state = 'dormant' AND health IN ('up', 'down')",
        )
        .await
        .unwrap();
    db.census_measures(SystemTime::UNIX_EPOCH + Duration::from_secs(READ_S))
        .await;
    round_row(&db, 7, "fail", "unknown", "v4").await;
    for round in 1..=6 {
        let status = if round % 3 == 0 { "unknown" } else { "ok" };
        round_row(&db, round, "ok", status, "v4v6").await;
    }
    for (round, method) in [(5, 1), (6, 1), (6, 1), (0, 128), (0, 128)] {
        check(&db, round, method, T0 + i64::from(round) * ROUND_MS).await;
    }
    latest(&db, "open", 1, T0 + 5 * ROUND_MS).await;
    latest(&db, "read", 2, T0 + 6 * ROUND_MS).await;
    latest(&db, "open", 2, T0 + 4 * ROUND_MS).await;
    latest(&db, "nip11", 1, T0 + 9 * ROUND_MS).await;

    let got = census_status(&census).await.unwrap();
    let (relays, waiting, expired, unknown, rows) = counted(&db).await;
    assert_eq!(relays.len(), 13, "{relays:?}");
    assert_eq!(got.relays, relays);
    assert_eq!(
        (got.candidates_waiting, got.candidates_expired),
        (waiting, expired)
    );
    assert_eq!((waiting, expired), (3, 2));
    // The 5 `up` relays, 2 of them on Tor, and the 2 `unknown` ones are in a run of refusals.
    let runs = got
        .relays
        .iter()
        .map(|c| c.refusing + c.paused)
        .sum::<u64>();
    assert_eq!((runs, got.dormant_refused), (7, 2));
    let newest = newest_round(&db).await;
    assert_eq!(got.newest_round, newest);
    assert_eq!(newest.map(|r| (r.number, r.row.unknown)), Some((7, true)));
    assert_eq!((got.rounds_unknown, got.checks_rows), (unknown, rows));
    assert_eq!((unknown, rows), (3, 5));
    assert_eq!(got.last_check_ms, Some(T0 + 6 * ROUND_MS));
    assert_eq!(got.holder, None);

    // The sessions of the census's store end (a terminated backend): the next read opens a new one.
    let ended = db
        .postgres()
        .query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    assert!(!ended.is_empty());
    assert_eq!(census_status(&census).await.unwrap(), got);

    // Each value of `families` of a newer round.
    for (round, families) in [(8, ""), (9, "v6"), (10, "v4v6")] {
        round_row(&db, round, "ok", "ok", families).await;
        let newest = newest_round(&db).await;
        assert_eq!(newest.as_ref().map(|r| r.number), Some(round));
        assert_eq!(census_status(&census).await.unwrap().newest_round, newest);
    }

    let pg = session(&db).await;
    pg.execute("SELECT pg_advisory_lock_shared($1)", &[&KEY])
        .await
        .unwrap();
    assert_eq!(census_status(&census).await.unwrap().holder, None);
    pg.execute("SELECT pg_advisory_unlock_shared($1)", &[&KEY])
        .await
        .unwrap();

    let lock = db.store().census_lock().await.unwrap();
    let [(pid, _)] = holders(&pg).await[..] else {
        panic!("no single holder");
    };
    let started: SystemTime = pg
        .query_one(
            "SELECT backend_start FROM pg_stat_activity WHERE pid = $1",
            &[&pid],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        census_status(&census).await.unwrap().holder,
        Some(Holder {
            started: Some(started)
        })
    );
    drop(lock);
    key_free(&pg).await;
    assert_eq!(census_status(&census).await.unwrap().holder, None);
}

/// Whether a backend of the database `name` other than the caller's waits on a lock.
async fn waits(pg: &Client, name: &str) -> bool {
    let n: i64 = pg
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
             AND wait_event_type = 'Lock'",
            &[&name],
        )
        .await
        .unwrap()
        .get(0);
    n > 0
}

// Property: the PostgreSQL counts of `status census` come from one committed state (#1740: one REPEATABLE READ READ
// ONLY transaction). The read stops before its count of candidates, on a table lock of the test; a relay and a
// candidate committed meanwhile are in no count of that read, and in the next one. With a snapshot per statement (READ
// COMMITTED) the count of candidates, read after the wait, would hold the new candidate. Source of truth: the rows the
// test commits while pg_stat_activity shows the read waiting on a lock, and the count of the test's own SQL.
#[tokio::test]
async fn status_is_one_snapshot() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let holder = session(&db).await;
    let other = session(&db).await;
    holder
        .batch_execute("BEGIN; LOCK TABLE candidate IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let mut read = std::pin::pin!(census_status(&census));
    loop {
        tokio::select! {
            r = read.as_mut() => panic!("the read ended before it waited: {r:?}"),
            blocked = waits(&other, db.name()) => if blocked { break },
        }
    }
    other
        .batch_execute(
            "INSERT INTO host (name, network) VALUES ('h.example.com', 'clearnet'); \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT 'wss://h.example.com', 1, id, 'clearnet', 'active', 'up', now(), now(), 'seed' FROM host",
        )
        .await
        .unwrap();
    holder
        .batch_execute(
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             VALUES ('wss://c.example.com', 'clearnet', now(), 'seed', now(), 'waiting'); COMMIT",
        )
        .await
        .unwrap();
    let during = within("the read after the commit", read).await.unwrap();
    assert_eq!((during.relays, during.candidates_waiting), (Vec::new(), 0));
    db.census_measures(SystemTime::UNIX_EPOCH + Duration::from_secs(READ_S))
        .await;
    let after = census_status(&census).await.unwrap();
    let (relays, waiting, ..) = counted(&db).await;
    assert_eq!((after.relays, after.candidates_waiting), (relays, waiting));
    assert_eq!(waiting, 1);
}

/// A `relays` copy with the name of its host: id, URL, host, `norm_version`, `secret_path`, `discovered_at` in ms,
/// `discovered_source`, host name.
type CopyRow = (u32, String, u32, u8, u8, i64, String, String);

/// The `relays` and `hosts` copies of the registry rows of `ids` that have a host, in id order, read with SQL here:
/// `discovered_at` in ms rounded down, as `DateTime64(3)` holds it.
async fn copies_by_sql(pg: &Client, ids: &[i32]) -> Vec<(RelayCopy, HostCopy)> {
    pg.query(
        "SELECT r.id, r.url, r.network, r.host, h.name, h.network, r.norm_version, r.secret_path, \
           floor(extract(epoch FROM r.discovered_at) * 1000)::bigint, r.discovered_source \
         FROM relay r JOIN host h ON h.id = r.host WHERE r.id = ANY($1) ORDER BY r.id",
        &[&ids],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| {
        let network = |i: usize| match r.get::<_, &str>(i) {
            "clearnet" => Network::Clearnet,
            other => panic!("a network of this fixture: {other}"),
        };
        let host = u32::try_from(r.get::<_, i32>(3)).unwrap();
        (
            RelayCopy {
                id: RelayId(u32::try_from(r.get::<_, i32>(0)).unwrap()),
                url: r.get(1),
                network: network(2),
                host,
                norm_version: u8::try_from(r.get::<_, i16>(6)).unwrap(),
                secret_path: r.get(7),
                discovered_at_ms: r.get(8),
                discovered_source: r.get(9),
            },
            HostCopy {
                id: host,
                name: r.get(4),
                network: network(5),
            },
        )
    })
    .collect()
}

// Property: the census gets the `relays` and `hosts` copies of the relays it checked, each equal to its registry row:
// three relays on two hosts, one with a secret path and a `discovered_at` with microseconds; an id with no row and an
// import pseudo relay give none, and an id given twice gives one. A census epoch with these copies takes a census
// `open` row of each relay, and the `relays` and `hosts` copies in ClickHouse then equal the registry rows. A lock
// whose session ended reads none. Source of truth: the registry rows read with SQL of this file, the ClickHouse copies
// read with SQL, and `pg_locks` for the session of the lock.
#[tokio::test]
async fn copies_of_checked_relays() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let mut ids = Vec::new();
    for url in [
        "wss://copies.example.com/a",
        "wss://copies.example.com/b",
        "wss://other.example.com",
    ] {
        let id = db
            .store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await
            .unwrap();
        ids.push(i32::try_from(id.0).unwrap());
    }
    pg.execute(
        "UPDATE relay SET secret_path = true, discovered_source = 'seed', \
           discovered_at = '2026-12-09 22:13:20.123756+00' WHERE id = $1",
        &[&ids[1]],
    )
    .await
    .unwrap();
    let pseudo: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('import:1', 1, 'import', 'active', now(), now(), 'import:1') RETURNING id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let none = pseudo + 1_000;
    let expected = copies_by_sql(&pg, &ids).await;
    assert_eq!(expected.len(), 3);
    assert_eq!(
        expected[1].0.discovered_at_ms % 1_000,
        123,
        "rounded down: {expected:?}"
    );

    let lock = db.store().census_lock().await.unwrap();
    let asked: Vec<RelayId> = [ids[2], none, pseudo, ids[0], ids[1], ids[0], -1]
        .iter()
        .map(|&id| RelayId(u32::try_from(id).unwrap_or(u32::MAX)))
        .collect();
    let copies = lock.copies(&asked).await.unwrap();
    assert_eq!(copies, expected);
    assert!(lock.copies(&[]).await.unwrap().is_empty());

    let mut epoch = CensusEpoch::new();
    for (relay, host) in copies.clone() {
        epoch.push_host_copy(host).unwrap();
        epoch.push_relay_copy(relay).unwrap();
    }
    let round = Round::open(1, 1);
    for (relay, host) in &copies {
        let mut open = CheckRow::new(CheckKind::Open, host.id, relay.id.0, T0, CheckStatus::Ok);
        open.method = 1;
        epoch.push_check(&round, open).unwrap();
    }
    db.census_writer()
        .await
        .commit_census(&mut epoch)
        .await
        .unwrap();
    let stored: Vec<CopyRow> = db
        .clickhouse()
        .query(
            "SELECT r.id, r.url, r.host, r.norm_version, r.secret_path, toUnixTimestamp64Milli(r.discovered_at), \
               r.discovered_source, h.name FROM relays AS r FINAL JOIN hosts AS h FINAL ON h.id = r.host ORDER BY r.id",
        )
        .fetch_all()
        .await
        .unwrap();
    let registry: Vec<CopyRow> = expected
        .iter()
        .map(|(r, h)| {
            (
                r.id.0,
                r.url.clone(),
                r.host,
                r.norm_version,
                u8::from(r.secret_path),
                r.discovered_at_ms,
                r.discovered_source.clone(),
                h.name.clone(),
            )
        })
        .collect();
    assert_eq!(stored, registry);
    let checks: u64 = db
        .clickhouse()
        .query("SELECT count() FROM checks WHERE type = 'open'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(checks, 3);

    // A lock whose session ended reads no copy: it never opens another session.
    let (holder, _) = holders(&pg).await[0].clone();
    pg.execute("SELECT pg_terminate_backend($1)", &[&holder])
        .await
        .unwrap();
    within("the lock is lost", lock.lost()).await;
    assert!(matches!(
        lock.copies(&asked).await,
        Err(Error::Postgres { .. })
    ));
}
