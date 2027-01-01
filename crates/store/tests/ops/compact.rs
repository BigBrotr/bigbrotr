//! Compaction (docs/spec/data.md#compaction): the harm rules, the order and the room, the go-ahead of the governor,
//! exact counts at any part count (docs/spec/data.md#exact-counts), the part snapshot, and the runs beside it: a second
//! run, writes into the partition being rewritten, a kill after the rewrite, no room, a user without the grant, a
//! partition that a mutation holds, a rewrite that an earlier run left in the engine, and a run that outlasts a
//! `governor` row written once.
//! Rows are planted with SQL written here, one `INSERT` per part; the checks read `system.parts`, the tables and
//! `repeats` with SQL written here. Background merges of the two tables are held off by a merge size limit of one
//! byte, which `OPTIMIZE … FINAL` ignores (docs/spec/data.md#partitions), so each part count is the planted one. The
//! engine removes a replaced part about 2 s after its rewrite, not after 8 to 11 min, so each run waits for them
//! briefly (docs/spec/data.md#replaced-parts).

use std::time::Duration;

use bigbrotr_store::calendar::Month;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::compact::{self, Report, Step, Target};
use bigbrotr_store::pg::rows::repeats::{self, Table};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};

use super::governor::with_go_ahead;

/// `disk_free_min` of 1 byte: the history guard is 1 byte, so every partition of a test has room.
pub(crate) const ROOM: DiskFreeMin = DiskFreeMin::Bytes(1);

/// The partition value of a month, YYYYMM.
fn part(m: &str) -> i32 {
    i32::try_from(Month::parse(m).unwrap().value()).unwrap()
}

fn start(m: &str) -> u64 {
    Month::parse(m).unwrap().start_s()
}

/// A migrated pair whose `events` and `copy_changes` merge nothing in the background and remove a replaced part about
/// 2 s after it was replaced: its `old_parts_lifetime` is 2 s, and their cleanup runs each second, where the engine
/// waits 30 s to 300 s (measured on 26.8.59.11: 33 s with only the first two). The cleanup takes its period at the
/// start of the table, so the tables are loaded again.
async fn setup() -> TempDb {
    let db = TempDb::new().await;
    for table in ["events", "copy_changes"] {
        for sql in [
            format!(
                "ALTER TABLE {table} MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1, \
                 max_bytes_to_merge_at_min_space_in_pool = 1, old_parts_lifetime = 2, cleanup_delay_period = 1, \
                 cleanup_delay_period_random_add = 0, max_cleanup_delay_period = 1"
            ),
            format!("DETACH TABLE {table} SYNC"),
            format!("ATTACH TABLE {table}"),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
    }
    db
}

/// The wait for the replaced parts in a run of a test: far above the 2 s of `setup`.
const LIMIT: Duration = Duration::from_secs(60);

/// The runs of a round, as maintain makes them one after the other: what all of them rewrote, and the last
/// one, which ended or stopped the round.
struct Round {
    done: Vec<Target>,
    last: Report,
}

impl std::ops::Deref for Round {
    type Target = Report;

    fn deref(&self) -> &Report {
        &self.last
    }
}

/// A round with the wait `LIMIT`.
async fn run(store: &Store, min: DiskFreeMin) -> Result<Round, Error> {
    run_with(store, min, Hooks::default()).await
}

/// `run` with `hooks` in its first run.
async fn run_with(store: &Store, min: DiskFreeMin, hooks: Hooks<'_, Step>) -> Result<Round, Error> {
    let hooks = Hooks {
        bound: Some(LIMIT),
        ..hooks
    };
    let mut done = Vec::new();
    let mut last = compact::run_with(store, min, hooks).await?;
    loop {
        let goes_on = last.goes_on();
        done.extend(last.done.take());
        if !goes_on {
            return Ok(Round { done, last });
        }
        last = compact::run_with(store, min, Hooks::bounded(LIMIT)).await?;
    }
}

/// One part of `table`: the keys `from..from + n` at `created_at` = `at` + key. The same keys written again repeat
/// them.
async fn write(db: &TempDb, table: Table, at: u64, from: u64, n: u64) {
    let sql = match table {
        Table::Events => {
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) \
             SELECT 1, SHA256('pk'), ? + number, SHA256(toString(number)), toFixedString('', 64), [], '', 0, 20000 FROM numbers(?, ?)"
        }
        Table::CopyChanges => {
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) \
             SELECT ? + number, SHA256(toString(number)), 1, 'req', (20000, now64(3), ''), 1 FROM numbers(?, ?)"
        }
    };
    db.clickhouse()
        .query(sql)
        .bind(at)
        .bind(from)
        .bind(n)
        .execute()
        .await
        .unwrap();
}

/// The names of the active parts of one partition, sorted: a rewrite replaces them, so equal names are no rewrite.
async fn parts(db: &TempDb, table: Table, part: i32) -> Vec<String> {
    db.clickhouse()
        .query(
            "SELECT name FROM system.parts WHERE active AND database = currentDatabase() \
             AND table = ? AND partition_id = ? ORDER BY name",
        )
        .bind(table.as_str())
        .bind(part.to_string())
        .fetch_all()
        .await
        .unwrap()
}

/// `repeats.rows` of one partition; no row is no harm counted.
async fn counter(db: &TempDb, table: Table, part: i32) -> i64 {
    db.postgres()
        .query_opt(
            "SELECT rows FROM repeats WHERE tbl = $1 AND part = $2",
            &[&table.as_str(), &part],
        )
        .await
        .unwrap()
        .map_or(0, |r| r.get(0))
}

/// The three exact counts of the distinct keys of `events` (docs/spec/data.md#exact-counts) and the plain `count()`.
async fn counts(db: &TempDb) -> ([u64; 3], u64) {
    let (f, g, u, plain): (u64, u64, u64, u64) = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull((SELECT count() FROM events FINAL)), \
               assumeNotNull((SELECT count() FROM (SELECT 1 FROM events GROUP BY kind, pubkey, created_at, id))), \
               assumeNotNull((SELECT uniqExact(kind, pubkey, created_at, id) FROM events)), \
               assumeNotNull((SELECT count() FROM events))",
        )
        .fetch_one()
        .await
        .unwrap();
    ([f, g, u], plain)
}

/// The partitions in `done`, in order.
fn keys(targets: &[Target]) -> Vec<(Table, i32)> {
    targets
        .iter()
        .map(|t| (t.partition.table, t.partition.part))
        .collect()
}

// Property: generated rows written three times into one past month: before compaction the plain `count()` is 3 × the
// keys, while `FINAL`, `GROUP BY` the key and `uniqExact` each give the number of distinct keys; after compaction the
// three still give it. Source of truth: the number of keys that the test generates, and
// docs/spec/data.md#exact-counts.
#[tokio::test]
async fn exact_counts_unchanged() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let n = 1_000;
    for _ in 0..3 {
        write(&db, Table::Events, start("2025-01"), 0, n).await;
    }
    repeats::add(db.postgres(), Table::Events, part("2025-01"), 2 * n)
        .await
        .unwrap();
    let (exact, plain) = counts(&db).await;
    assert_eq!(exact, [n; 3]);
    assert_eq!(plain, 3 * n);
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(report.done.len(), 1);
    assert_eq!(counts(&db).await.0, [n; 3]);
}

// Property: rows that collect inserts into the partition while it is rewritten, and the repeats that the writer adds then,
// stay: the reset takes off only the counters read before the rewrite, and the
// exact counts hold the new keys. Source of truth: docs/spec/data.md#compaction (the counters are reset when the
// partition is compacted, not the rows that came after), the keys written here, `repeats`.
#[tokio::test]
async fn writes_during_rewrite_stay() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let m = "2025-01";
    for _ in 0..3 {
        write(&db, Table::Events, start(m), 0, 100).await;
    }
    repeats::add(db.postgres(), Table::Events, part(m), 200)
        .await
        .unwrap();
    let report = with_go_ahead(
        &db,
        &collect,
        run_with(
            db.store(),
            ROOM,
            Hooks::awaiting(Step::Rewritten, async {
                write(&db, Table::Events, start(m), 100, 50).await;
                write(&db, Table::Events, start(m), 100, 50).await;
                repeats::add(db.postgres(), Table::Events, part(m), 50)
                    .await
                    .unwrap();
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(report.done.len(), 1);
    assert_eq!(counter(&db, Table::Events, part(m)).await, 50);
    assert_eq!(counts(&db).await.0, [150; 3]);
    // The two parts written during the rewrite and its one part.
    assert_eq!(parts(&db, Table::Events, part(m)).await.len(), 3);
}

// Property: a run killed after its rewrite and before the reset leaves the record whole (the exact counts as before)
// and the counters as they were, so the next run rewrites the partition again and resets them. Source of truth:
// docs/spec/data.md#compaction (exact reads never depend on compaction), the keys written here, `repeats`.
#[tokio::test]
async fn killed_after_rewrite() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let m = "2025-01";
    for _ in 0..3 {
        write(&db, Table::Events, start(m), 0, 100).await;
    }
    repeats::add(db.postgres(), Table::Events, part(m), 200)
        .await
        .unwrap();
    let before = counts(&db).await.0;
    let killed = with_go_ahead(
        &db,
        &collect,
        run_with(db.store(), ROOM, Hooks::killed(Step::Rewritten)),
    )
    .await
    .unwrap();
    assert!(killed.done.is_empty());
    assert_eq!(counts(&db).await.0, before);
    assert_eq!(counter(&db, Table::Events, part(m)).await, 200);
    assert_eq!(parts(&db, Table::Events, part(m)).await.len(), 1);
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(keys(&report.done), vec![(Table::Events, part(m))]);
    assert_eq!(counter(&db, Table::Events, part(m)).await, 0);
    assert_eq!(counts(&db).await.0, [100; 3]);
}
