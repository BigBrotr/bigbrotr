//! The rows of the alias tests on their way to ClickHouse (docs/spec/census.md#alias-journal): they wait in the PostgreSQL
//! table `alias_journal`, and the census epoch of a round sends each once, all as one insert.

use std::pin::pin;

use bigbrotr_core::RelayId;
use bigbrotr_store::Store;
use bigbrotr_store::alias::{AliasTest, Step, Verdict};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{CensusEpoch, Families, Round, RoundRow, Writer};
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

/// The rows of ClickHouse, sorted by their time.
async fn stored(db: &TempDb) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT concat(toString(relay), '|', url, '|', toString(reference), '|', \
               toString(toUnixTimestamp64Milli(at)), '|', toString(step), '|', ifNull(toString(catch_all), '-'), '|', \
               ifNull(lower(hex(doc_norm_relay)), '-'), ',', ifNull(lower(hex(doc_norm_ref)), '-'), '|', \
               toString(n_relay), ',', toString(n_ref), '|', toString(overlap), '|', access_relay, ',', access_ref, \
               '|', toString(verdict)) FROM alias_tests WHERE method = 'live-v1' ORDER BY at, reference, step",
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
async fn round(lock: &CensusLock, census: &Store, writer: &mut Writer) -> u64 {
    let mut epoch = CensusEpoch::new();
    let n = lock.take_tests(census, &mut epoch).await.unwrap();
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
    assert_eq!(lock.take_tests(&census, &mut empty).await.unwrap(), 0);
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

    assert_eq!(round(&lock, &census, &mut writer).await, 3);
    let of_path = format!(
        "0|wss://h2.test/x|2|{}|random-path|-|-,-|0,0|0|,|inconclusive",
        T0_MS + 2_123
    );
    assert_eq!(stored(&db).await, [row(1, 1), of_path, row(2, 2)]);
    assert_eq!(waiting(&pg).await, 1);
    assert_eq!(round(&lock, &census, &mut writer).await, 0);
    assert_eq!(stored(&db).await.len(), 3);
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
    assert_eq!(lock.take_tests(&census, &mut epoch).await.unwrap(), 2);
    drop((epoch, lock));
    let lock = census.census_lock().await.unwrap();
    assert_eq!(round(&lock, &census, &mut writer).await, 2);
    assert_eq!(stored(&db).await, want);
    assert_eq!(waiting(&pg).await, 0);

    // After the insert and before the delete: the same epoch again, with a call beside it.
    let refused = async |lock: &CensusLock, writer: &mut Writer| {
        let mut epoch = CensusEpoch::new();
        assert_eq!(lock.take_tests(&census, &mut epoch).await.unwrap(), 1);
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
    assert_eq!(round(&lock, &census, &mut writer).await, 0);
    writer.commit_census(&mut epoch).await.unwrap();
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 1));
    assert_eq!(round(&lock, &census, &mut writer).await, 1);
    want.push(row(4, 4));
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 0));

    // The same stop with the census gone, and a new test before the next round.
    lock.alias_tests(&[test(5, 5)]).await.unwrap();
    drop((refused(&lock, &mut writer).await, lock));
    let lock = census.census_lock().await.unwrap();
    lock.alias_tests(&[test(6, 6)]).await.unwrap();
    assert_eq!(waiting(&pg).await, 2);
    assert_eq!(round(&lock, &census, &mut writer).await, 1);
    want.extend([row(5, 5), row(6, 6)]);
    assert_eq!((stored(&db).await, waiting(&pg).await), (want.clone(), 0));

    // The backend of the delete is killed, and the epoch is gone.
    lock.alias_tests(&[test(7, 7)]).await.unwrap();
    want.push(row(7, 7));
    let mut epoch = CensusEpoch::new();
    lock.take_tests(&census, &mut epoch).await.unwrap();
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
    assert_eq!(round(&lock, &census, &mut writer).await, 0);
    assert_eq!((stored(&db).await, waiting(&pg).await), (want, 0));
}

// Property: a round reads at most 10,000 waiting rows, so its memory has a bound with any number of them, and the rows
// that stay go with the next round, in one insert each. A row that came with one of them before is not sent again: the
// census before this one put the first 5 into ClickHouse and stopped. Source of truth: docs/spec/census.md#alias-journal; the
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
        sent.push((round(&lock, &census, &mut writer).await, waiting(&pg).await));
    }
    assert_eq!(sent, [(9_995, 7), (7, 0), (0, 0)]);
    let counts: (u64, u64) = db
        .clickhouse()
        .query("SELECT count(), uniqExact(url) FROM alias_tests")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(counts, (10_007, 10_007));
    let inserts = "SELECT written_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
        AND query_kind = 'Insert' AND startsWith(query_id, 'census:') AND query LIKE '%alias_tests%' \
        ORDER BY event_time_microseconds";
    assert_eq!(db.query_log::<u64>(inserts, 2).await, [9_995, 7]);
}
