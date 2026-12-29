//! The rows of the alias tests on their way to ClickHouse (docs/spec/census.md#alias-journal): they wait in the PostgreSQL
//! table `alias_journal`, and the census epoch of a round sends each once, all as one insert.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::RelayId;
use bigbrotr_core::url::canonical;
use bigbrotr_store::alias::{AliasTest, Step, Verdict};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{CensusEpoch, Families, Round, RoundRow, Writer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_postgres::Client;

use crate::{T0_MS, session, terminate, until_waiting, url};

/// The test of `wss://h<n>.test/x` against the relay `n`, `s` seconds after `T0_MS`.
fn test(n: u32, s: i64) -> AliasTest {
    AliasTest {
        relay: Some(RelayId(1_000 + n)),
        url: url(&format!("wss://h{n}.test/x")),
        reference: RelayId(n),
        at_ms: T0_MS + s * 1_000 + 123,
        step: Step::Content,
        catch_all: Some(true),
        doc_norms: [Some([7; 32]), None],
        events: [20, 19],
        overlap: 0.3,
        access: ["auth-required".to_owned(), String::new()],
        verdict: Verdict::Separate,
    }
}

/// `test(n, s)` as ClickHouse gives it: `relay|url|reference|ms|step|catch_all|documents|events|overlap|access|verdict`.
fn row(n: u32, s: i64) -> String {
    let doc = "07".repeat(32);
    format!(
        "{}|wss://h{n}.test/x|{n}|{}|content|1|{doc},-|20,19|0.3|auth-required,|separate",
        1_000 + n,
        T0_MS + s * 1_000 + 123
    )
}

/// The rows of ClickHouse, one of each key, sorted by their time.
async fn stored(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT concat(toString(relay), '|', url, '|', toString(reference), '|', \
               toString(toUnixTimestamp64Milli(at)), '|', toString(step), '|', ifNull(toString(catch_all), '-'), '|', \
               ifNull(lower(hex(doc_norm_relay)), '-'), ',', ifNull(lower(hex(doc_norm_ref)), '-'), '|', \
               toString(n_relay), ',', toString(n_ref), '|', toString(overlap), '|', access_relay, ',', access_ref, \
               '|', toString(verdict)) FROM alias_tests FINAL WHERE method = 'live-v1' ORDER BY at, reference, step",
        )
        .fetch_all()
        .await
        .unwrap()
}

/// The rows that wait in PostgreSQL.
async fn waiting(pg: &Client) -> i64 {
    pg.query_one("SELECT count(*) FROM alias_journal", &[])
        .await
        .unwrap()
        .get(0)
}

/// What the end of a round does: the rows that it sent.
async fn round(lock: &CensusLock, writer: &mut Writer) -> u64 {
    let mut epoch = CensusEpoch::new();
    let n = lock.take_tests(&mut epoch).await.unwrap();
    if !epoch.is_empty() {
        writer.commit_census(&mut epoch).await.unwrap();
    }
    n
}

/// A `rounds` row, which its epoch writes after the rows of the tests.
fn round_row() -> RoundRow {
    RoundRow {
        started_ms: T0_MS,
        finished_ms: T0_MS + 300_000,
        canary_ok: true,
        unknown: false,
        subjects: 1,
        families: Some(Families::V4V6),
        vantage: "u0".to_owned(),
        vantage_asn: None,
        clock_offset_s: None,
    }
}

// Property: every column of a test comes through the journal as the test had it, two tests of one URL at one time against
// one reference are two rows, the oldest rows go first, and a round with no test sends nothing: its epoch is empty.
// A row that is no test, as another version of the program could leave it, stays and holds back no other. Source of
// truth: docs/spec/data.md#census-tables (`alias_tests`), the rows written here by hand and read with SQL.
#[tokio::test]
async fn each_test_as_it_was() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let mut empty = CensusEpoch::new();
    assert_eq!(lock.take_tests(&mut empty).await.unwrap(), 0);
    assert!(empty.is_empty());

    pg.batch_execute(r#"INSERT INTO alias_journal (test) VALUES ('{"url": "wss://h9.test/x"}')"#)
        .await
        .unwrap();
    lock.alias_tests(&[test(1, 1), test(2, 2)]).await.unwrap();
    let path = AliasTest {
        relay: None,
        step: Step::RandomPath,
        catch_all: None,
        doc_norms: [None, None],
        events: [0, 0],
        overlap: 0.0,
        access: [String::new(), String::new()],
        verdict: Verdict::Inconclusive,
        ..test(2, 2)
    };
    lock.alias_tests(&[path]).await.unwrap();
    lock.alias_tests(&[]).await.unwrap();
    assert_eq!(waiting(&pg).await, 4);
    assert!(stored(&db).await.is_empty());

    assert_eq!(round(&lock, &mut writer).await, 3);
    let of_path = format!(
        "0|wss://h2.test/x|2|{}|random-path|-|-,-|0,0|0|,|inconclusive",
        T0_MS + 2_123
    );
    assert_eq!(stored(&db).await, [row(1, 1), of_path, row(2, 2)]);
    assert_eq!(waiting(&pg).await, 1);
    assert_eq!(round(&lock, &mut writer).await, 0);
    assert_eq!(stored(&db).await.len(), 3);
}

// Property: two tests never merge, however near they are: tests against one reference in one ms that differ in the URL
// alone, in the step alone, and in `catch_all` alone (a pair test has none) each keep their row, and the same rows sent
// again a second time add none. Source of truth: docs/spec/data.md#alias-tests-key; the rows after a full merge, read with
// SQL.
#[tokio::test]
async fn near_tests_stay_apart() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let of = |path: &str, step, catch_all| AliasTest {
        url: canonical(&format!("wss://h1.test/{path}")).unwrap(),
        step,
        catch_all,
        ..test(1, 1)
    };
    let near = [
        of("x", Step::Content, Some(true)),
        of("y", Step::Content, Some(true)),
        of("x", Step::Document, Some(true)),
        of("x", Step::Content, Some(false)),
        of("x", Step::Content, None),
    ];
    let rows = async || -> Vec<String> {
        let ch = db.clickhouse();
        ch.query("OPTIMIZE TABLE alias_tests FINAL")
            .execute()
            .await
            .unwrap();
        ch.query(
            "SELECT concat(url, ' ', toString(step), ' ', ifNull(toString(catch_all), '-')) AS t FROM alias_tests ORDER BY t",
        )
        .fetch_all()
        .await
        .unwrap()
    };
    let want = [
        "wss://h1.test/x content -",
        "wss://h1.test/x content 0",
        "wss://h1.test/x content 1",
        "wss://h1.test/x document 1",
        "wss://h1.test/y content 1",
    ];
    for _ in 0..2 {
        lock.alias_tests(&near).await.unwrap();
        assert_eq!(round(&lock, &mut writer).await, 5);
        assert_eq!(rows().await, want);
    }
}

// Property: each test is once in ClickHouse and none is lost, through each stop: before any commit; after the insert and
// before the delete (the insert of `rounds`, which comes after it, is refused; then the backend of the delete is
// killed), with the epoch sent again, and with the epoch and the census gone; a call while the epoch of the one before
// can still be sent takes nothing, and the next one takes what came meanwhile. A stop is the drop of the epoch and of the
// lock, as an end of the process; the rows of a census that was off for a week are sent as any other. Source of truth:
// docs/spec/census.md#alias-journal; both engines read with SQL, `pg_stat_activity` for the backend
// that waits.
#[tokio::test]
async fn a_stop_loses_no_test() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let census = db.store_as("census").await;
    let mut writer = db.census_writer().await;
    let mut want = vec![row(1, -7 * 86_400), row(2, 2)];

    // Before any commit, with a row of last week.
    let lock = census.census_lock().await.unwrap();
    let old = [test(1, -7 * 86_400), test(2, 2)];
    lock.alias_tests(&old).await.unwrap();
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.take_tests(&mut epoch).await.unwrap(), 2);
    drop((epoch, lock));
    let lock = census.census_lock().await.unwrap();
    assert_eq!(round(&lock, &mut writer).await, 2);
    assert_eq!(stored(&db).await, want);
    assert_eq!(waiting(&pg).await, 0);

    // After the insert and before the delete: the same epoch again, with a call beside it.
    let refused = async |lock: &CensusLock, writer: &mut Writer| {
        let mut epoch = CensusEpoch::new();
        assert_eq!(lock.take_tests(&mut epoch).await.unwrap(), 1);
        epoch.push_round(Round::open(1, 1), round_row());
        db.revoke_insert_from("census", "rounds").await;
        assert!(writer.commit_census(&mut epoch).await.is_err());
        db.grant_insert_to("census", "rounds").await;
        epoch
    };
    lock.alias_tests(&[test(3, 3)]).await.unwrap();
    want.push(row(3, 3));
    let mut epoch = refused(&lock, &mut writer).await;
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 1));
    lock.alias_tests(&[test(4, 4)]).await.unwrap();
    assert_eq!(round(&lock, &mut writer).await, 0);
    writer.commit_census(&mut epoch).await.unwrap();
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 1));
    assert_eq!(round(&lock, &mut writer).await, 1);
    want.push(row(4, 4));
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 0));

    // The same stop with the census gone, and a new test before the next round.
    lock.alias_tests(&[test(5, 5)]).await.unwrap();
    drop((refused(&lock, &mut writer).await, lock));
    let lock = census.census_lock().await.unwrap();
    lock.alias_tests(&[test(6, 6)]).await.unwrap();
    assert_eq!(waiting(&pg).await, 2);
    assert_eq!(round(&lock, &mut writer).await, 2);
    want.extend([row(5, 5), row(6, 6)]);
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 0));

    // The backend of the delete is killed, and the epoch is gone.
    lock.alias_tests(&[test(7, 7)]).await.unwrap();
    want.push(row(7, 7));
    let mut epoch = CensusEpoch::new();
    lock.take_tests(&mut epoch).await.unwrap();
    pg.batch_execute("BEGIN; LOCK TABLE alias_journal IN SHARE ROW EXCLUSIVE MODE")
        .await
        .unwrap();
    {
        let mut call = pin!(writer.commit_census(&mut epoch));
        let pids = until_waiting(&pg, &mut call, |p| p.len() == 1).await;
        terminate(&pg, pids[0]).await;
        assert!(call.await.is_err());
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 1));
    drop(epoch);
    assert_eq!(round(&lock, &mut writer).await, 1);
    assert_eq!((stored(&db).await, waiting(&pg).await), (want, 0));
}

// Property: a round reads at most 10,000 waiting rows, so its memory has a bound with any number of them, and the rows
// that stay go with the next round, in one insert each. The census before this one put the first 5 into ClickHouse and stopped: they go
// again and are one row each. Source of truth: docs/spec/census.md#alias-journal; the
// rows written here with SQL, the counts of both engines and the inserts of `system.query_log` as the admin user.
#[tokio::test]
async fn ten_thousand_a_round() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    pg.execute(
        "INSERT INTO alias_journal (test) SELECT jsonb_build_object('relay', 0, 'url', 'wss://many.test/' || n, \
           'reference', 1, 'at', $1::bigint + n, 'method', 'live-v1', 'step', 3, 'catch_all', null, \
           'doc_norm_relay', null, 'doc_norm_ref', null, 'n_relay', 0, 'n_ref', 0, 'overlap', 0.5, \
           'access_relay', '', 'access_ref', '', 'verdict', 3) FROM generate_series(1, 10007) AS n",
        &[&T0_MS],
    )
    .await
    .unwrap();
    db.clickhouse()
        .query(
            "INSERT INTO alias_tests SELECT 0, 'wss://many.test/' || toString(number + 1), 1, \
               fromUnixTimestamp64Milli(? + toInt64(number) + 1), 'live-v1', 'content', NULL, NULL, NULL, 0, 0, 0.5, \
               '', '', 'inconclusive' FROM numbers(5)",
        )
        .bind(T0_MS)
        .execute()
        .await
        .unwrap();
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = db.census_writer().await;
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.push((round(&lock, &mut writer).await, waiting(&pg).await));
    }
    assert_eq!(sent, [(10_000, 7), (7, 0), (0, 0)]);
    let counts: (u64, u64) = db
        .clickhouse()
        .query("SELECT count(), uniqExact(url) FROM alias_tests FINAL")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(counts, (10_007, 10_007));
    let inserts = "SELECT written_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
        AND query_kind = 'Insert' AND startsWith(query_id, 'census:') AND query LIKE '%alias_tests%' \
        ORDER BY event_time_microseconds";
    assert_eq!(db.query_log::<u64>(inserts, 2).await, [10_000, 7]);
}

/// ClickHouse behind a socket that cuts one connection: with `armed`, the first answer to an `INSERT` into `alias_tests`
/// is taken from ClickHouse and not handed on, so the rows are there and the writer reads an error.
async fn losing_one_answer(db: &TempDb) -> (std::net::SocketAddr, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let (to, arm) = (db.clickhouse_addr().to_owned(), Arc::clone(&armed));
    tokio::spawn(async move {
        while let Ok((mut from, _)) = listener.accept().await {
            let (to, arm) = (to.clone(), Arc::clone(&arm));
            tokio::spawn(async move {
                let mut engine = TcpStream::connect(to).await.unwrap();
                let (mut asked, mut answer) = (vec![0; 65_536], vec![0; 65_536]);
                let mut cut = false;
                loop {
                    tokio::select! {
                        n = from.read(&mut asked) => match n {
                            Ok(n) if n > 0 => {
                                let text = String::from_utf8_lossy(&asked[..n]);
                                if text.contains("INSERT") && text.contains("alias_tests") {
                                    cut = arm.swap(false, Ordering::SeqCst);
                                }
                                engine.write_all(&asked[..n]).await.unwrap();
                            }
                            _ => return,
                        },
                        n = engine.read(&mut answer) => match n {
                            Ok(n) if n > 0 && !cut => from.write_all(&answer[..n]).await.unwrap(),
                            _ => return,
                        },
                    }
                }
            });
        }
    });
    (addr, armed)
}

// Property: an insert that ClickHouse took and whose answer is lost is not made again: the epoch sent again leaves each
// test once. Source of truth: docs/spec/census.md#alias-journal ("each row goes once"); both engines read with SQL.
#[tokio::test]
async fn a_lost_answer_makes_no_test_twice() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let (addr, armed) = losing_one_answer(&db).await;
    let census = db.store_through("census", addr).await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = census.writer().await.unwrap();
    lock.alias_tests(&[test(1, 1), test(2, 2)]).await.unwrap();
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.take_tests(&mut epoch).await.unwrap(), 2);
    epoch.push_round(Round::open(1, 1), round_row());
    armed.store(true, Ordering::SeqCst);
    let lost = writer.commit_census(&mut epoch).await;
    assert!(lost.is_err() && !armed.load(Ordering::SeqCst), "{lost:?}");
    assert_eq!(stored(&db).await, [row(1, 1), row(2, 2)]);
    assert_eq!(waiting(&pg).await, 2);

    // The chain sends the epoch again after its wait; ClickHouse can still list the first insert (code 216).
    while writer.commit_census(&mut epoch).await.is_err() {}
    drop(epoch);
    round(&lock, &mut writer).await;
    assert_eq!(stored(&db).await, [row(1, 1), row(2, 2)]);
    assert_eq!(waiting(&pg).await, 0);
}

// Property: an insert that still runs when its census is gone is stopped by the start of the next one, and its tests are
// in ClickHouse once. A view that sleeps keeps the insert running. Source of truth: docs/spec/data.md#census-ids and
// docs/spec/census.md#alias-journal; `system.processes` as the admin user, both engines read with SQL.
#[tokio::test]
async fn the_next_census_stops_the_insert() {
    let db = TempDb::new().await;
    let pg = session(&db).await;
    let ch = db.clickhouse();
    let census = db.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    lock.alias_tests(&[test(1, 1), test(2, 2)]).await.unwrap();
    ch.query(
        "CREATE MATERIALIZED VIEW held ENGINE = Null AS SELECT relay FROM alias_tests CROSS JOIN \
         (SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100) AS slept",
    )
    .execute()
    .await
    .unwrap();
    let mut writer = db.census_writer().await;
    let mut epoch = CensusEpoch::new();
    lock.take_tests(&mut epoch).await.unwrap();
    let run = tokio::spawn(async move { writer.commit_census(&mut epoch).await });
    let inserts = async || -> u64 {
        ch.query(
            "SELECT count() FROM system.processes WHERE current_database = ? AND query_kind = 'Insert'",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap()
    };
    while inserts().await == 0 {}
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    drop(lock);
    assert_eq!(inserts().await, 1, "the server goes on");
    let lock = loop {
        match census.census_lock().await {
            Ok(lock) => break lock,
            Err(bigbrotr_store::Error::CensusLocked) => {}
            Err(e) => panic!("{e}"),
        }
    };
    assert_eq!(inserts().await, 0);
    ch.query("DROP TABLE held SYNC").execute().await.unwrap();
    let mut writer = db.census_writer().await;
    round(&lock, &mut writer).await;
    assert_eq!(stored(&db).await, [row(1, 1), row(2, 2)]);
    assert_eq!(waiting(&pg).await, 0);
}
