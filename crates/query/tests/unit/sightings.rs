//! The number of sightings on the first day, with the end of its time given by the test: the module `tests` of
//! `crates/query/src/sightings.rs`.

use bigbrotr_store::Store;
use bigbrotr_store::testkit::TempDb;

use super::*;

/// So many pairs of one relay, each one row.
const PAIRS: u64 = 100_000;

/// A record with no closed day, and its reads as `reader`.
async fn a_first_day() -> (TempDb, Store) {
    let db = TempDb::new().await;
    let loader = format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name());
    let rows = format!(
        "INSERT INTO presence_changes SELECT 1700000000 + number, toFixedString(toString(number), 32), 1, 'live', 0, \
         now64(3), 1, 1 FROM numbers({PAIRS})"
    );
    // the user of the dictionary of the relay map (docs/spec/security.md#secrets), which every test makes
    let user = "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'";
    for sql in [user, &loader, &rows] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    let store = db.store_as(&db.reader().await).await;
    (db, store)
}

fn limited_by(ch: &Client) -> impl Limited {
    move |sql: &str, left: Duration, rows: Option<u64>| {
        Reading::from(ch.clone()).limited(left, rows).query(sql)
    }
}

// Property: the number of the rows is not below the pairs, and no row of the table is read for it, also after a prune,
// which hides rows with a lightweight delete. Source of truth: the rows written here, and the `read_rows` of the
// engine.
#[tokio::test]
async fn the_rows_are_known_with_no_read_of_them() {
    let (db, store) = a_first_day().await;
    let limited = limited_by(store.clickhouse());
    for pairs in [PAIRS, PAIRS / 2] {
        let prune =
            format!("DELETE FROM presence_changes WHERE created_at >= 1700000000 + {pairs}");
        db.clickhouse().query(&prune).execute().await.unwrap();
        let read = limited(SIGHTING_ROWS, WITHIN, ROWS);
        let (rows, read) = read.fetch_counted::<(u64, u64)>().await.unwrap();
        assert!(rows[0].0 >= pairs, "{rows:?} of {pairs}");
        assert!(read < 1_000, "{read} rows are read for {pairs} pairs");
    }
}

// Property: where the time of all ends in the read of the pairs, the answer is the most that the count can be, and no
// failure of the engine. Source of truth: the rows written here.
#[tokio::test]
async fn the_most_is_said_when_the_time_ends_in_the_scan() {
    let (_db, store) = a_first_day().await;
    let limited = limited_by(store.clickhouse());
    let found = first_day(&limited, Instant::now()).await.unwrap();
    let at = found.so_far_ms.unwrap();
    assert_eq!(found, Sightings::at_most(PAIRS, at));
}
