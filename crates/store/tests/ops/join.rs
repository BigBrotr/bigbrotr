//! The months in many parts, as the worker joins them. Each part is one row planted with SQL, and the merges of the engine
//! are held off, so the parts are the planted ones.

use bigbrotr_core::Kind;
use bigbrotr_core::clock;
use bigbrotr_core::time::Date;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::upkeep::{Turn, Waits, join};

use super::ROOM;
use super::bulk::hold;

/// One part for each of `n` new events of `kind` from `day` on, or for each of their copies.
async fn parts(db: &TempDb, table: &str, kind: Kind, day: &str, n: u64) {
    let (columns, row) = match table {
        "events" => (
            "kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day",
            "?, SHA256('pk'), ? + number, SHA256(toString(number)), toFixedString('', 64), [], '', 0, 20000",
        ),
        _ => (
            "kind, created_at, id, relay_url_id, method, first",
            "?, ? + number, SHA256(toString(number)), 1, 'req', (20000, now64(3), '')",
        ),
    };
    let sql = format!(
        "INSERT INTO {table} ({columns}) SELECT {row} FROM numbers(?) \
         SETTINGS max_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 1, max_insert_threads = 1"
    );
    let insert = db.clickhouse().query(&sql).bind(kind.0);
    let day = Date::parse_day(day).unwrap();
    insert
        .bind(day.start_ms() / 1_000)
        .bind(n)
        .execute()
        .await
        .unwrap();
}

/// `(table, partition, parts, rows)`.
type Held = Vec<(String, String, u64, u64)>;

async fn held(db: &TempDb) -> Held {
    let sql = "SELECT table, partition_id, count(), sum(rows) FROM system.parts \
               WHERE active AND database = currentDatabase() AND table IN ('events', 'copy_changes') \
               GROUP BY table, partition_id ORDER BY table, partition_id";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

// Property: a month with more than 30 parts becomes one part and keeps its rows, the one with the most first; not the month
// that runs, nor the profiles, which get a part with every epoch, nor one whose parts are young, nor with no room, nor
// beside a join that still runs in the engine. Then there is nothing to do. Source of truth: the parts planted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_month_in_many_parts_becomes_one() {
    let db = TempDb::new().await;
    for table in ["events", "copy_changes"] {
        let sql = format!(
            "ALTER TABLE {table} MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1, \
             max_bytes_to_merge_at_min_space_in_pool = 1"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let today = Date::from_days(clock::now_ms().div_euclid(86_400_000)).to_string();
    parts(&db, "events", Kind(1), "2025-01-01", 31).await;
    parts(&db, "events", Kind(1), "2025-02-01", 30).await;
    parts(&db, "events", Kind(0), "2025-02-01", 40).await;
    parts(&db, "events", Kind(1), &today, 40).await;
    parts(&db, "copy_changes", Kind(1), "2025-03-01", 32).await;
    let mut want = held(&db).await;
    let planted: Vec<u64> = want.iter().map(|(_, _, parts, _)| *parts).collect();
    assert_eq!(planted, [32, 40, 31, 30, 40], "{want:?}");

    let step = async |min, rests_s| join::step(db.store(), min, rests_s).await.unwrap();
    assert_eq!(step(ROOM, 3_600).await, Turn::Done);
    let none = DiskFreeMin::Bytes(1 << 60);
    assert!(matches!(step(none, 0).await, Turn::Waits(Waits::Room(_))));
    let id = format!("bulk:{}:join.0", db.name());
    let runs = hold(db.clickhouse(), &id);
    let asked = "SELECT count() FROM system.processes WHERE query_id = ?";
    let is_there = async || -> u64 {
        let count = db.clickhouse().query(asked).bind(&id);
        count.fetch_one().await.unwrap()
    };
    while is_there().await == 0 {
        tokio::task::yield_now().await;
    }
    assert_eq!(step(ROOM, 0).await, Turn::Waits(Waits::Engine));
    assert_eq!(held(&db).await, want);
    bigbrotr_store::ops::bulk::cancel(db.store()).await.unwrap();
    runs.await.unwrap();

    for (table, month) in [("copy_changes", "202503"), ("events", "202501")] {
        assert_eq!(step(ROOM, 0).await, Turn::More);
        let joined = want.iter_mut().find(|w| (&*w.0, &*w.1) == (table, month));
        joined.unwrap().2 = 1;
        assert_eq!(held(&db).await, want);
    }
    assert_eq!(step(ROOM, 0).await, Turn::Done);
}
