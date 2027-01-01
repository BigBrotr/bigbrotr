//! The registry writes on the engines of compose.yaml (docs/spec/census.md#registry-writes, docs/spec/data.md#postgresql):
//! the judgement of the census on the session of its lock, the copies of `relay_state_log`, the URL lock and the user
//! transitions. The rows are seeded and read with SQL written here, never with the functions under test; a race is
//! made with a lock that the test's own session holds in an open transaction, and a kill with `pg_terminate_backend`
//! of a session that waits on it, read in `pg_stat_activity` (the PostgreSQL manual, "pg_stat_activity": a session
//! that waits on a heavyweight lock has `wait_event_type` `Lock`).
#![allow(clippy::unwrap_used, clippy::panic)]

mod alias_journal;
mod census_writes;
mod log_copies;
#[path = "../lost_answer/mod.rs"]
mod lost_answer;
mod url_lock;
mod user_transitions;

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_store::pg::rows::candidate::{Candidate, Status};
use bigbrotr_store::testkit::TempDb;
use tokio_postgres::{Client, NoTls};

/// "bbur", the first key of the URL lock in docs/spec/data.md#postgresql.
pub(crate) const URL_LOCK: i32 = 0x6262_7572;

/// 2026-12-09 22:13:20 UTC in ms: the time of the seeded rows.
pub(crate) const T0_MS: i64 = 1_796_854_400_000;

/// `T0_MS` plus `s` seconds.
pub(crate) fn t(s: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(T0_MS + s * 1_000).unwrap())
}

/// The canonical form of `url`, which the test knows the rules accept.
pub(crate) fn url(url: &str) -> RelayUrl {
    canonical(url).unwrap()
}

/// The output of `wait`, or a panic that says `what` did not happen: a hang guard only, never a measure.
pub(crate) async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(600), wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in 600 s"))
}

/// A PostgreSQL session of its own on the database of `db`: another process.
pub(crate) async fn session(db: &TempDb) -> Client {
    let (client, connection) = tokio_postgres::connect(&db.postgres_url(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// Every row of `table` as text, sorted: the state that a failed or killed call must leave.
pub(crate) async fn dump(pg: &Client, table: &str) -> Vec<String> {
    pg.query(&format!("SELECT t::text FROM {table} t ORDER BY 1"), &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The registry tables, each as `dump` gives it.
pub(crate) async fn registry(pg: &Client) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for table in [
        "host",
        "relay_url",
        "candidate",
        "relay_state_log",
        "relay_status",
        "job",
    ] {
        out.push(dump(pg, table).await);
    }
    out
}

/// The pids of the other sessions of the database of `pg` that wait on a lock, in pid order.
async fn waiting(pg: &Client) -> Vec<i32> {
    // The statistics of an open transaction are a snapshot: clear it, so each call reads them again.
    pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
        .await
        .unwrap();
    pg.query(
        "SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() \
         AND wait_event_type = 'Lock' ORDER BY pid",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// Polls `call` until the pids that wait on a lock pass `ready`, and returns them; a call that ends before is a
/// failure of the test.
pub(crate) async fn until_waiting<T: std::fmt::Debug>(
    pg: &Client,
    call: &mut Pin<&mut impl Future<Output = T>>,
    ready: impl Fn(&[i32]) -> bool,
) -> Vec<i32> {
    within("the sessions wait on the test's lock", async {
        loop {
            tokio::select! {
                r = call.as_mut() => panic!("the call ended before it waited: {r:?}"),
                pids = waiting(pg) => if ready(&pids) { return pids },
            }
        }
    })
    .await
}

/// Ends the backend of `pid`, as a crash of its process or an operator does.
pub(crate) async fn terminate(pg: &Client, pid: i32) {
    let ended: bool = pg
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap()
        .get(0);
    assert!(ended, "backend {pid} was not there");
}

/// The pid of the session that holds the census lock, "bbcensus" of docs/spec/data.md#postgresql: a bigint key is
/// `classid`, the high half, and `objid`, the low half, with `objsubid` 1 (the PostgreSQL manual, "Advisory locks").
pub(crate) async fn census_pid(pg: &Client) -> i32 {
    let key: i64 = 0x6262_6365_6e73_7573;
    pg.query_one(
        "SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
         AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
         AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid",
        &[&key],
    )
    .await
    .unwrap()
    .get(0)
}

/// A relay of `url` on its host (inserted when new) in `state` and `health`, discovered by the seed at `T0_MS` minus
/// a day, inserted with SQL; its id.
pub(crate) async fn relay(pg: &Client, url: &str, state: &str, health: &str) -> i32 {
    let u = self::url(url);
    pg.execute(
        "INSERT INTO host (name, network) VALUES ($1, 'clearnet') ON CONFLICT (name) DO NOTHING",
        &[&u.host()],
    )
    .await
    .unwrap();
    pg.query_one(
        "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, secret_path, discovered_at, \
           discovered_source) \
         SELECT $1, 1, id, 'clearnet', $2, $3, $4, $5, $4::timestamptz - interval '1 day', 'seed' FROM host WHERE name = $6 \
         RETURNING id",
        &[&u.as_str(), &state, &health, &t(0), &u.secret_path(), &u.host()],
    )
    .await
    .unwrap()
    .get(0)
}

/// A candidate of `url` in `status`, found by NIP-65 in the event `[7; 32]` at `T0_MS` minus an hour, mentioned
/// last at `T0_MS` minus a minute, with 2 attempts, inserted with SQL.
pub(crate) async fn candidate(pg: &Client, url: &str, status: &str) {
    let u = self::url(url);
    pg.execute(
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, discovered_from, last_mentioned_at, \
           attempts, next_attempt_at, last_reason, status) \
         VALUES ($1, 'clearnet', $2, 'nip65', $3, $4, 2, $5, 'timeout', $6)",
        &[&u.as_str(), &t(-3_600), &vec![7u8; 32], &t(-60), &t(600), &status],
    )
    .await
    .unwrap();
}

/// The rows of `url` in `relay` and in `candidate`.
pub(crate) async fn rows_of(pg: &Client, url: &str) -> (i64, i64) {
    let r = pg
        .query_one(
            "SELECT (SELECT count(*) FROM relay_url WHERE url = $1), (SELECT count(*) FROM candidate WHERE url = $1)",
            &[&self::url(url).as_str()],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

/// The discovery columns of the relay of `url`: (discovered_at, discovered_source, discovered_from,
/// last_mentioned_at).
pub(crate) type Discovery = (SystemTime, String, Option<Vec<u8>>, Option<SystemTime>);

pub(crate) async fn discovery(pg: &Client, url: &str) -> Discovery {
    let r = pg
        .query_one(
            "SELECT discovered_at, discovered_source, discovered_from, last_mentioned_at FROM relay_url WHERE url = $1",
            &[&self::url(url).as_str()],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

/// The discovery columns that `candidate` writes.
pub(crate) fn nip65() -> Discovery {
    (
        t(-3_600),
        "nip65".to_owned(),
        Some(vec![7u8; 32]),
        Some(t(-60)),
    )
}

/// The log rows of `relay` as (at, from_state, to_state, health, round_outcome, reason, round), by time.
pub(crate) type Logged = (
    SystemTime,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<i32>,
);

pub(crate) async fn log_of(pg: &Client, relay: i32) -> Vec<Logged> {
    pg.query(
        "SELECT at, from_state, to_state, health, round_outcome, reason, round FROM relay_state_log \
         WHERE relay_url_id = $1 ORDER BY at",
        &[&relay],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5), r.get(6)))
    .collect()
}

/// The (state, health, state_at, recheck_at) of a relay.
pub(crate) async fn state_of(
    pg: &Client,
    relay: i32,
) -> (String, String, SystemTime, Option<SystemTime>) {
    let r = pg
        .query_one(
            "SELECT state, health, state_at, recheck_at FROM relay_url WHERE id = $1",
            &[&relay],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

/// A URL of the shipped list, as a seed gives it.
pub(crate) fn seeded(u: &str) -> Candidate {
    Candidate {
        url: url(u),
        discovered_at: t(-7_200),
        discovered_source: "seed".to_owned(),
        discovered_from: None,
        last_mentioned_at: t(-7_200),
        attempts: 0,
        next_attempt_at: None,
        last_reason: None,
        status: Status::Waiting,
    }
}

/// The id of the relay of `u`.
pub(crate) async fn id_of(pg: &Client, u: &str) -> i32 {
    pg.query_one(
        "SELECT id FROM relay_url WHERE url = $1",
        &[&url(u).as_str()],
    )
    .await
    .unwrap()
    .get(0)
}
