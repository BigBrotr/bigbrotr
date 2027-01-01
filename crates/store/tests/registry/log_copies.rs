//! The copies of `relay_state_log` to ClickHouse (docs/spec/census.md#registry-writes, docs/spec/data.md#postgresql,
//! "Log copies"): the census alone sends them, each row once, from the rows not `copied`.

use std::pin::pin;
use std::time::{Duration, SystemTime};

use bigbrotr_store::Store;
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{CensusEpoch, Families, Round, RoundRow, Writer};
use tokio_postgres::Client;

use crate::{T0_MS, relay, session, t, terminate, until_waiting};

/// A log row of `relay` at `at`, written with SQL as a round, the CLI or an import writes it.
#[allow(clippy::too_many_arguments)]
async fn log(
    pg: &Client,
    relay: i32,
    at: SystemTime,
    from: Option<&str>,
    to: &str,
    health: Option<&str>,
    outcome: Option<&str>,
    reason: &str,
    round: Option<i32>,
) {
    pg.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason, round) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        &[&relay, &at, &from, &to, &health, &outcome, &reason, &round],
    )
    .await
    .unwrap();
}

/// A round row of `round`: the census pushes it after the copies of its round.
fn round_row(round: u32) -> RoundRow {
    let started_ms = T0_MS + i64::from(round) * 300_000;
    RoundRow {
        started_ms,
        finished_ms: started_ms + 60_000,
        canary_ok: true,
        unknown: false,
        subjects: 2,
        families: Some(Families::V4V6),
        vantage: "u0".to_owned(),
        vantage_asn: None,
        clock_offset_s: None,
    }
}

/// One log row as both engines can give it: relay, ms, from, to, health, outcome, alias_of, reason, round. A value that
/// PostgreSQL holds as NULL is `''` or 0, as docs/spec/data.md#relays writes the copy.
type Row = (u32, i64, String, String, String, String, u32, String, u32);

/// The PostgreSQL rows, each as its copy must be, sorted.
async fn in_postgres(pg: &Client) -> Vec<Row> {
    let mut rows: Vec<Row> = pg
        .query(
            "SELECT relay_url_id, floor(extract(epoch FROM at) * 1000)::bigint, coalesce(from_state, ''), to_state, \
               coalesce(health, ''), coalesce(round_outcome, ''), coalesce(alias_of, 0), reason, coalesce(round, 0) \
             FROM relay_state_log",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (
                u32::try_from(r.get::<_, i32>(0)).unwrap(),
                r.get(1),
                r.get(2),
                r.get(3),
                r.get(4),
                r.get(5),
                u32::try_from(r.get::<_, i32>(6)).unwrap(),
                r.get(7),
                u32::try_from(r.get::<_, i32>(8)).unwrap(),
            )
        })
        .collect();
    rows.sort();
    rows
}

/// The ClickHouse rows, sorted.
async fn in_clickhouse(db: &TempDb) -> Vec<Row> {
    let mut rows = db
        .clickhouse()
        .query(
            "SELECT relay_url_id, toUnixTimestamp64Milli(at), toString(from_state), toString(to_state), toString(health), \
               toString(round_outcome), alias_of, toString(reason), round FROM relay_state_log",
        )
        .fetch_all::<Row>()
        .await
        .unwrap();
    rows.sort();
    rows
}

/// The rows of PostgreSQL not `copied`.
/// `in_clickhouse` with equal rows as one: for a test in which no two rows of PostgreSQL are equal.
async fn distinct(db: &TempDb) -> Vec<Row> {
    let mut rows = in_clickhouse(db).await;
    rows.dedup();
    rows
}

/// A merged part is on the disk, and its rows go no second time: no merge comes at a moment of its own.
async fn stop_merges(db: &TempDb) {
    let stop = format!("SYSTEM STOP MERGES {}.relay_state_log", db.name());
    db.clickhouse().query(&stop).execute().await.unwrap();
}

async fn unmarked(pg: &Client) -> i64 {
    pg.query_one("SELECT count(*) FROM relay_state_log WHERE NOT copied", &[])
        .await
        .unwrap()
        .get(0)
}

/// A count of ClickHouse.
async fn ch_count(db: &TempDb, sql: &str) -> u64 {
    db.clickhouse().query(sql).fetch_one::<u64>().await.unwrap()
}

/// One copy as the census makes it: `copy_missing` into a new epoch, then the commit; the rows put.
async fn copy(lock: &CensusLock, census: &Store, writer: &mut Writer) -> u64 {
    let mut epoch = CensusEpoch::new();
    let n = lock.copy_missing(census, &mut epoch).await.unwrap();
    if !epoch.is_empty() {
        writer.commit_census(&mut epoch).await.unwrap();
    }
    n
}

// Property: each PostgreSQL log row reaches ClickHouse once (docs/spec/census.md#registry-writes, "the census alone
// writes the ClickHouse copies of relay_state_log, each row once"), before the rounds row of its epoch
// (docs/spec/statistics.md#reach-cut), with the relays and hosts copies it cites (docs/spec/data.md#relays, "before
// the first row that cites it"). Rows of rounds and of round 0, written with SQL, one of a relay with a relays copy
// and one of a relay with none: with the insert of rounds refused, the log rows are in ClickHouse, no rounds row is,
// and no row is marked; the same epoch sent again adds the rounds row and no log row, and marks every row. Two equal
// rows of one relay in one ms, the second written after the first's mark, are two rows in ClickHouse. A call with
// nothing new puts nothing. Source of truth: both engines read with SQL here, the NULL-to-'' rule of data.md#relays.
#[tokio::test]
async fn each_row_once() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let copied = relay(&pg, "wss://copied.example.com", "active", "up").await;
    let fresh = relay(&pg, "wss://fresh.example.com", "active", "unknown").await;
    db.clickhouse()
        .query(
            "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
             SELECT id, url, 'clearnet', host, 1, 0, toDateTime64('2026-12-08 22:13:20', 3), 'seed' FROM \
             (SELECT toUInt32(?) AS id, 'wss://copied.example.com' AS url, toUInt32(?) AS host)",
        )
        .bind(u32::try_from(copied).unwrap())
        .bind(u32::try_from(host_of(&pg, copied).await).unwrap())
        .execute()
        .await
        .unwrap();
    let ms = |s: i64, us: u64| t(s) + Duration::from_micros(us);
    log(
        &pg,
        copied,
        ms(1, 123),
        Some("active"),
        "active",
        Some("up"),
        Some("answered"),
        "round",
        Some(5),
    )
    .await;
    log(
        &pg,
        copied,
        ms(2, 0),
        Some("active"),
        "active",
        Some("down"),
        Some("failed"),
        "round",
        Some(6),
    )
    .await;
    log(
        &pg,
        fresh,
        ms(3, 999),
        None,
        "active",
        Some("unknown"),
        None,
        "validated",
        None,
    )
    .await;
    log(
        &pg,
        fresh,
        ms(4, 0),
        Some("active"),
        "excluded",
        Some("unknown"),
        None,
        "relay-block",
        None,
    )
    .await;

    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.copy_missing(&census, &mut epoch).await.unwrap(), 4);
    epoch.push_round(Round::open(6, 1), round_row(6));
    db.revoke_insert_from("census", "rounds").await;
    assert!(writer.commit_census(&mut epoch).await.is_err());
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(ch_count(&db, "SELECT count() FROM rounds").await, 0);
    assert_eq!(unmarked(&pg).await, 4);
    db.grant_insert_to("census", "rounds").await;
    writer.commit_census(&mut epoch).await.unwrap();
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(ch_count(&db, "SELECT count() FROM rounds").await, 1);
    assert_eq!(unmarked(&pg).await, 0);
    let relays = db
        .clickhouse()
        .query("SELECT id FROM relay_urls FINAL ORDER BY id")
        .fetch_all::<u32>()
        .await
        .unwrap();
    assert_eq!(
        relays,
        [
            u32::try_from(copied).unwrap(),
            u32::try_from(fresh).unwrap()
        ]
    );
    let hosts = db
        .clickhouse()
        .query("SELECT id FROM hosts FINAL ORDER BY id")
        .fetch_all::<u32>()
        .await
        .unwrap();
    let mut cited =
        [host_of(&pg, copied).await, host_of(&pg, fresh).await].map(|h| u32::try_from(h).unwrap());
    cited.sort_unstable();
    assert_eq!(hosts, cited);

    // Two equal rows of one relay in one ms: the second, written after the first's mark, goes too.
    let twice = relay(&pg, "wss://twice.example.com", "active", "up").await;
    log(
        &pg,
        twice,
        ms(10, 100),
        Some("active"),
        "active",
        Some("down"),
        Some("failed"),
        "round",
        Some(7),
    )
    .await;
    assert_eq!(copy(&lock, &census, &mut writer).await, 1);
    log(
        &pg,
        twice,
        ms(10, 700),
        Some("active"),
        "active",
        Some("down"),
        Some("failed"),
        "round",
        Some(7),
    )
    .await;
    assert_eq!(copy(&lock, &census, &mut writer).await, 1);
    let ch = in_clickhouse(&db).await;
    assert_eq!(ch, in_postgres(&pg).await);
    assert_eq!(
        ch.iter()
            .filter(|r| i64::from(r.0) == i64::from(twice))
            .count(),
        2
    );
    assert_eq!(copy(&lock, &census, &mut writer).await, 0);
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(unmarked(&pg).await, 0);
}

// Property: every row not yet copied goes into the epoch of the copy, before that epoch's rounds row
// (docs/spec/statistics.md#reach-cut, "after that no row with at before {t1} can arrive": the rows of rounds up to
// {R}, and the rows with round = 0, "written at once"), however many rows sort before it: a backlog of an import
// (round 0) or of a census that was late (rows of rounds) puts no row after the rounds row. Hostile
// input, each larger than or equal to one read: 10,000 rows of a relay with no host and the lowest id, which have no
// census copy and stay unmarked; 10,000 rows of round 0 and 10,001 rows of round 6 of a relay with a lower id; one
// row of round 7 of a relay with a higher id. The last two rows of round 6 are equal in one ms and fall in two reads;
// ClickHouse holds one of them already, on the disk as it is in a merged part, so one of the two goes. Source of truth: the
// ClickHouse rows of each round counted with SQL after the commit of the epoch with the rounds row of round 7, and
// both engines read with SQL.
#[tokio::test]
async fn backlog_keeps_the_round_first() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let pseudo: i32 = pg
        .query_one(
            "INSERT INTO relay_url (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('import:1', 1, 'import', 'active', $1, $1, 'import:1') RETURNING id",
            &[&t(0)],
        )
        .await
        .unwrap()
        .get(0);
    let low = relay(&pg, "wss://low.example.com", "active", "up").await;
    let high = relay(&pg, "wss://high.example.com", "active", "up").await;
    assert!(pseudo < low && low < high);
    pg.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, to_state, reason) \
         SELECT $1, $2::timestamptz + g * interval '1 second', 'active', 'import:1' FROM generate_series(1, 10000) AS g",
        &[&pseudo, &t(0)],
    )
    .await
    .unwrap();
    let day = 86_400;
    for (round, reason, from) in [(None::<i32>, "import:1", t(0)), (Some(6), "round", t(day))] {
        pg.execute(
            "INSERT INTO relay_state_log (relay_url_id, at, to_state, health, reason, round) \
             SELECT $1, $2::timestamptz + g * interval '1 second', 'active', 'up', $3, $4 \
             FROM generate_series(1, 10000) AS g",
            &[&low, &from, &reason, &round],
        )
        .await
        .unwrap();
    }
    // The 10,000th row of round 6 is at T0 + 1 day + 10,000 s; this one falls in the same ms.
    log(
        &pg,
        low,
        t(day + 10_000) + Duration::from_micros(500),
        None,
        "active",
        Some("up"),
        None,
        "round",
        Some(6),
    )
    .await;
    // The row that it was merged with: of round 5, copied and marked long ago.
    log(
        &pg,
        low,
        t(day),
        None,
        "active",
        Some("up"),
        None,
        "round",
        Some(5),
    )
    .await;
    pg.execute(
        "UPDATE relay_state_log SET copied = true WHERE round = 5",
        &[],
    )
    .await
    .unwrap();
    for (at, round) in [(day, 5), (day + 10_000, 6)] {
        db.clickhouse()
            .query(
                "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, alias_of, \
                   reason, round) VALUES (?, fromUnixTimestamp64Milli(?), '', 'active', 'up', '', 0, 'round', ?)",
            )
            .bind(u32::try_from(low).unwrap())
            .bind(T0_MS + at * 1_000)
            .bind(round)
            .execute()
            .await
            .unwrap();
    }
    db.clickhouse()
        .query("OPTIMIZE TABLE relay_state_log FINAL")
        .execute()
        .await
        .unwrap();
    assert!(db.in_doubt("relay_state_log").await.is_empty());
    log(
        &pg,
        high,
        t(1),
        Some("active"),
        "active",
        Some("down"),
        Some("failed"),
        "round",
        Some(7),
    )
    .await;

    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let mut epoch = CensusEpoch::new();
    lock.copy_missing(&census, &mut epoch).await.unwrap();
    epoch.push_round(Round::open(7, 1), round_row(7));
    writer.commit_census(&mut epoch).await.unwrap();
    let of_round =
        |table: &str, round: u32| format!("SELECT count() FROM {table} WHERE round = {round}");
    assert_eq!(
        (
            ch_count(&db, &of_round("rounds", 7)).await,
            ch_count(&db, &of_round("relay_state_log", 7)).await,
            ch_count(&db, &of_round("relay_state_log", 6)).await,
            ch_count(&db, &of_round("relay_state_log", 0)).await,
        ),
        (1, 1, 10_001, 10_000)
    );
    // Only the rows with no census copy are left, and a later call puts nothing.
    let with_copy = |rows: Vec<Row>| -> Vec<Row> {
        rows.into_iter()
            .filter(|r| i64::from(r.0) != i64::from(pseudo))
            .collect()
    };
    assert_eq!(in_clickhouse(&db).await, with_copy(in_postgres(&pg).await));
    assert_eq!(unmarked(&pg).await, 10_000);
    assert_eq!(copy(&lock, &census, &mut writer).await, 0);
    assert_eq!(in_clickhouse(&db).await, with_copy(in_postgres(&pg).await));
}

// Property: a call that fails leaves the caller's epoch as it was, so the call made again puts each row once
// (docs/spec/census.md#registry-writes, "each row once"; the round end never skips a call, so it makes a failed call
// again). Hostile input: 10,000 rows of round 6, one read, and a later row whose health is no health word, so the
// second read of the call fails after the copies of the first read are built. Restricted: before that, the engine
// refuses the census's read of the ClickHouse copies. After each failure the epoch holds no row and no mark, and
// neither engine changed. With the row repaired, a second call on the same epoch and one commit: ClickHouse equals
// PostgreSQL, every row marked. Source of truth: both engines read with SQL here; the engine's refusal
// (ACCESS_DENIED) and PostgreSQL's own text of the row for the failures.
#[tokio::test]
async fn failed_call_leaves_the_epoch() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let r = relay(&pg, "wss://failed.example.com", "active", "up").await;
    pg.execute(
        "INSERT INTO relay_state_log (relay_url_id, at, to_state, health, reason, round) \
         SELECT $1, $2::timestamptz + g * interval '1 second', 'active', 'up', 'round', 6 \
         FROM generate_series(1, 10000) AS g",
        &[&r, &t(0)],
    )
    .await
    .unwrap();
    log(
        &pg,
        r,
        t(20_000),
        None,
        "active",
        Some("bogus"),
        None,
        "round",
        Some(6),
    )
    .await;
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let mut epoch = CensusEpoch::new();

    let on_copies = format!("SELECT ON {}.relay_state_log", db.name());
    let admin = db.clickhouse();
    let user = db.user("census");
    let revoke = format!("REVOKE {on_copies} FROM {user}");
    admin.query(&revoke).execute().await.unwrap();
    let refused = lock.copy_missing(&census, &mut epoch).await.unwrap_err();
    assert!(refused.to_string().contains("ACCESS_DENIED"), "{refused}");
    assert!(epoch.is_empty());
    let grant = format!("GRANT {on_copies} TO {user}");
    admin.query(&grant).execute().await.unwrap();

    assert!(lock.copy_missing(&census, &mut epoch).await.is_err());
    assert!(epoch.is_empty());
    assert!(in_clickhouse(&db).await.is_empty());
    assert_eq!(unmarked(&pg).await, 10_001);

    pg.execute(
        "UPDATE relay_state_log SET health = 'up' WHERE health = 'bogus'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        lock.copy_missing(&census, &mut epoch).await.unwrap(),
        10_001
    );
    epoch.push_round(Round::open(6, 1), round_row(6));
    writer.commit_census(&mut epoch).await.unwrap();
    assert_eq!(in_clickhouse(&db).await.len(), 10_001);
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(unmarked(&pg).await, 0);
    assert_eq!(copy(&lock, &census, &mut writer).await, 0);
}

// Property: two calls at once on one lock put each row once (docs/spec/census.md#registry-writes, "each row once"):
// the second reads the rows of the first as rows of an epoch not acknowledged yet, because the first holds the
// session of the lock from before its read of those rows until its own rows are among them. Race: both calls are
// polled before either reads a row. Source of truth: both engines read with SQL here.
#[tokio::test]
async fn two_calls_at_once() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let r = relay(&pg, "wss://at-once.example.com", "active", "up").await;
    for s in 1..=3 {
        answered(&pg, r, s).await;
    }
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let (mut a, mut b) = (CensusEpoch::new(), CensusEpoch::new());
    let (in_a, in_b) = tokio::join!(
        lock.copy_missing(&census, &mut a),
        lock.copy_missing(&census, &mut b)
    );
    assert_eq!(in_a.unwrap() + in_b.unwrap(), 3);
    for epoch in [&mut a, &mut b] {
        if !epoch.is_empty() {
            writer.commit_census(epoch).await.unwrap();
        }
    }
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(unmarked(&pg).await, 0);
}

/// An answered round of `relay` at `s` seconds.
async fn answered(pg: &Client, relay: i32, s: i64) {
    log(
        pg,
        relay,
        t(s),
        Some("active"),
        "active",
        Some("up"),
        Some("answered"),
        "round",
        Some(1),
    )
    .await;
}

/// The host of a relay.
async fn host_of(pg: &Client, relay: i32) -> i32 {
    pg.query_one("SELECT host FROM relay_url WHERE id = $1", &[&relay])
        .await
        .unwrap()
        .get(0)
}

// Property: every row is marked after the next acknowledged call, through each stop, and none that is marked goes again
// (docs/spec/census.md#registry-writes): a stop before any commit; a stop after the log rows reached ClickHouse and
// before the acknowledgement (the insert of rounds refused), whose row can be missing on the disk, so it goes again and
// is there twice; a call while an epoch of an earlier call waits, which
// puts none of that epoch's rows and the new row; a row committed between the read and the mark stays unmarked and
// goes with the next call. A stop is the drop of the epoch and of the lock, as an end of the process. Source of truth:
// both engines read with SQL here.
#[tokio::test]
async fn stop_and_wait() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let pg = session(&db).await;
    let r = relay(&pg, "wss://stop.example.com", "active", "up").await;
    let census = db.store_as("census").await;
    let mut writer = db.census_writer().await;

    // A stop before any commit.
    answered(&pg, r, 1).await;
    answered(&pg, r, 2).await;
    let lock = census.census_lock().await.unwrap();
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.copy_missing(&census, &mut epoch).await.unwrap(), 2);
    drop((epoch, lock));
    let lock = census.census_lock().await.unwrap();
    assert_eq!(copy(&lock, &census, &mut writer).await, 2);
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(unmarked(&pg).await, 0);

    // A stop after the log rows reached ClickHouse and before the acknowledgement.
    answered(&pg, r, 3).await;
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.copy_missing(&census, &mut epoch).await.unwrap(), 1);
    epoch.push_round(Round::open(1, 1), round_row(1));
    db.revoke_insert_from("census", "rounds").await;
    assert!(writer.commit_census(&mut epoch).await.is_err());
    db.grant_insert_to("census", "rounds").await;
    drop((epoch, lock));
    let mut writer = db.census_writer().await;
    let lock = census.census_lock().await.unwrap();
    assert_eq!(unmarked(&pg).await, 1);
    assert_eq!(copy(&lock, &census, &mut writer).await, 1);
    let twice = in_clickhouse(&db).await;
    assert_eq!((twice.len(), twice[2] == twice[3]), (4, true));
    assert_eq!(distinct(&db).await, in_postgres(&pg).await);
    assert_eq!(unmarked(&pg).await, 0);

    // A call while an epoch waits: it puts the new row only; then a row committed between a read and its mark.
    answered(&pg, r, 4).await;
    let mut waits = CensusEpoch::new();
    assert_eq!(lock.copy_missing(&census, &mut waits).await.unwrap(), 1);
    answered(&pg, r, 5).await;
    let mut next = CensusEpoch::new();
    assert_eq!(lock.copy_missing(&census, &mut next).await.unwrap(), 1);
    answered(&pg, r, 6).await;
    writer.commit_census(&mut waits).await.unwrap();
    writer.commit_census(&mut next).await.unwrap();
    let late: bool = pg
        .query_one(
            "SELECT copied FROM relay_state_log WHERE relay_url_id = $1 AND at = $2",
            &[&r, &t(6)],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!late);
    assert_eq!(unmarked(&pg).await, 1);
    assert_eq!(copy(&lock, &census, &mut writer).await, 1);
    assert_eq!(distinct(&db).await, in_postgres(&pg).await);
    assert_eq!(unmarked(&pg).await, 0);
    assert_eq!(copy(&lock, &census, &mut writer).await, 0);
    assert_eq!(in_clickhouse(&db).await.len(), 7);
}

// Property: a backend killed during the mark leaves its rows unmarked, and no row is lost or goes unmarked
// (docs/spec/data.md#postgresql, "Log copies"): the mark waits on a table lock that the test holds and its backend is
// ended there; while that epoch can still be sent, the next call puts nothing and marks nothing; the epoch sent again
// marks them. Killed again with the epoch dropped, the next call sends its row once more and marks it. Source of truth:
// both engines read with SQL here, pg_stat_activity for the waiting backend.
#[tokio::test]
async fn mark_killed() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let pg = session(&db).await;
    let r = relay(&pg, "wss://killed.example.com", "active", "up").await;
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    for (s, health) in [(1, "up"), (2, "down"), (3, "down")] {
        log(
            &pg,
            r,
            t(s),
            Some("active"),
            "active",
            Some(health),
            Some("failed"),
            "round",
            Some(2),
        )
        .await;
    }

    for keep in [true, false] {
        let mut epoch = CensusEpoch::new();
        let n = lock.copy_missing(&census, &mut epoch).await.unwrap();
        assert_eq!(n, if keep { 3 } else { 1 });
        pg.batch_execute("BEGIN; LOCK TABLE relay_state_log IN EXCLUSIVE MODE")
            .await
            .unwrap();
        {
            let mut call = pin!(writer.commit_census(&mut epoch));
            let pids = until_waiting(&pg, &mut call, |p| p.len() == 1).await;
            terminate(&pg, pids[0]).await;
            assert!(call.await.is_err());
        }
        pg.batch_execute("ROLLBACK").await.unwrap();
        assert_eq!(unmarked(&pg).await, i64::try_from(n).unwrap());
        assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
        if keep {
            // The epoch can still be sent: the next call puts and marks nothing; the epoch sent again marks.
            let mut beside = CensusEpoch::new();
            assert_eq!(lock.copy_missing(&census, &mut beside).await.unwrap(), 0);
            assert!(beside.is_empty());
            writer.commit_census(&mut epoch).await.unwrap();
            assert_eq!(unmarked(&pg).await, 0);
            assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
            log(
                &pg,
                r,
                t(4),
                Some("active"),
                "active",
                Some("up"),
                Some("answered"),
                "round",
                Some(3),
            )
            .await;
        } else {
            drop(epoch);
            assert_eq!(copy(&lock, &census, &mut writer).await, 1);
            assert_eq!(unmarked(&pg).await, 0);
            assert_eq!(in_clickhouse(&db).await.len(), 5);
            assert_eq!(distinct(&db).await, in_postgres(&pg).await);
        }
    }
}

// Property: every copy passes as the ClickHouse user census, and the user reader may insert none
// (docs/spec/deploy.md#services: cli has only reader and admin; migrations/clickhouse/views.sql: only census
// inserts into relays, hosts and relay_state_log). The census store and writer as census copy a host, a relay and a
// log row; the same inserts as reader are refused by the engine, and so is a log row as collect. Source of truth:
// the engine's refusal (ACCESS_DENIED, code 497) and the rows read as the admin of the test.
#[tokio::test]
async fn restricted() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let r = relay(&pg, "wss://restricted.example.com", "active", "up").await;
    log(
        &pg,
        r,
        t(1),
        None,
        "active",
        Some("unknown"),
        None,
        "validated",
        None,
    )
    .await;
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    assert_eq!(copy(&lock, &census, &mut writer).await, 1);
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM relay_urls FINAL").await,
        1
    );
    assert_eq!(ch_count(&db, "SELECT count() FROM hosts FINAL").await, 1);

    // The reader of this test: a refused query takes one of the 16 slots of its user too.
    let reader = db.reader().await;
    for (user, table, row) in [
        (
            reader.as_str(),
            "hosts",
            "(99, 'x.example.com', 'clearnet')",
        ),
        (
            &reader,
            "relay_urls",
            "(99, 'wss://x.example.com', 'clearnet', 99, 1, 0, 0, 'seed')",
        ),
        (
            &reader,
            "relay_state_log",
            "(99, 0, '', 'active', 'unknown', '', 0, 'validated', 0)",
        ),
        (
            "collect",
            "relay_state_log",
            "(99, 0, '', 'active', 'unknown', '', 0, 'validated', 0)",
        ),
    ] {
        let e = db
            .clickhouse_as(user)
            .query(&format!("INSERT INTO {table} VALUES {row}"))
            .execute()
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ACCESS_DENIED"), "{user} into {table}: {e}");
    }
    assert_eq!(in_clickhouse(&db).await, in_postgres(&pg).await);
    assert_eq!(
        ch_count(&db, "SELECT count() FROM relay_urls FINAL").await,
        1
    );
}
