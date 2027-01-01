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

use std::time::{Duration, SystemTime};

use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self, Bulk, Disk};
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::compact::{self, Partition, Replaced, Report, Step, Target};
use bigbrotr_store::ops::prune::{Month, Poorer};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::pg::rows::repeats::{self, Repeats, Table};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};
use proptest::prelude::*;

use super::another_store;
use super::doctor::within;
use super::governor::{Held, at_guard, with_go_ahead};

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

/// The runs of a round, as maintain makes them one after the other: what all of them rewrote and held, and the last
/// one, which ended or stopped the round.
struct Round {
    done: Vec<Target>,
    held: Vec<Target>,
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
    let (mut done, mut held) = (Vec::new(), Vec::new());
    let mut last = compact::run_with(store, min, hooks).await?;
    loop {
        let goes_on = last.goes_on();
        done.extend(last.done.take());
        held.append(&mut last.held);
        if !goes_on {
            return Ok(Round { done, held, last });
        }
        last = compact::run_with(store, min, Hooks::bounded(LIMIT)).await?;
    }
}

/// One part of `table`: the keys `from..from + n` at `created_at` = `at` + key. The same keys written again repeat
/// them.
async fn write(db: &TempDb, table: Table, at: u64, from: u64, n: u64) {
    let sql = match table {
        Table::Events => {
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, SHA256('pk'), ? + number, SHA256(toString(number)), toFixedString('', 64), [], '', 0, 'full', \
             20000 FROM numbers(?, ?)"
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

/// `count` parts of `n` new keys each into the month `m` of `table`.
async fn parts_of_keys(db: &TempDb, table: Table, m: &str, count: u64, n: u64) {
    for i in 0..count {
        write(db, table, start(m), i * n, n).await;
    }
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

/// `repeats.rows` and `pruned_at` of one partition; no row is no harm counted, `(0, None)`.
async fn counters(db: &TempDb, table: Table, part: i32) -> (i64, Option<SystemTime>) {
    db.postgres()
        .query_opt(
            "SELECT rows, pruned_at FROM repeats WHERE tbl = $1 AND part = $2",
            &[&table.as_str(), &part],
        )
        .await
        .unwrap()
        .map_or((0, None), |r| (r.get(0), r.get(1)))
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

// Property: of four past months, the one with 31 parts, the one with known repeats at 6% of its rows and the pruned
// one are rewritten, the pruned one first and then the larger harm (6% is 1.2 × its rule, 31 parts 1.03 ×); the one
// with repeats at 4% and 10 parts is not, and the current month never, whatever its harm. The rewritten ones have one
// part of a higher level and counters 0. Source of truth: the rules and the order of docs/spec/data.md#compaction,
// and `system.parts`.
#[tokio::test]
async fn harm_rules() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let pg = db.postgres();
    let (a, b, c, d) = ("2025-01", "2025-02", "2025-03", "2025-04");
    parts_of_keys(&db, Table::Events, a, 31, 10).await;
    parts_of_keys(&db, Table::Events, b, 1, 100).await;
    repeats::add(pg, Table::Events, part(b), 6).await.unwrap();
    parts_of_keys(&db, Table::Events, c, 10, 10).await;
    repeats::add(pg, Table::Events, part(c), 4).await.unwrap();
    parts_of_keys(&db, Table::Events, d, 1, 10).await;
    let pruned = SystemTime::now();
    repeats::mark_pruned(pg, Table::Events, part(d), pruned)
        .await
        .unwrap();
    // The current month meets every rule.
    let now: u64 = db
        .clickhouse()
        .query("SELECT toUInt64(toUnixTimestamp(toStartOfMonth(now(), 'UTC')))")
        .fetch_one()
        .await
        .unwrap();
    let current: i32 = db
        .clickhouse()
        .query("SELECT toInt32(toYYYYMM(now(), 'UTC'))")
        .fetch_one()
        .await
        .unwrap();
    for i in 0..31 {
        write(&db, Table::Events, now, i * 10, 10).await;
    }
    repeats::add(pg, Table::Events, current, 300).await.unwrap();
    repeats::mark_pruned(pg, Table::Events, current, pruned)
        .await
        .unwrap();

    let mut before = Vec::new();
    for m in [a, b, c, d] {
        before.push(parts(&db, Table::Events, part(m)).await);
    }
    let current_parts = parts(&db, Table::Events, current).await;
    assert_eq!(current_parts.len(), 31);

    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();

    let ev = |m: &str| (Table::Events, part(m));
    assert_eq!(keys(&report.done), vec![ev(d), ev(b), ev(a)]);
    assert!(report.no_room.is_empty() && report.stopped.is_none() && !report.busy);
    for (m, before) in [(a, &before[0]), (b, &before[1]), (d, &before[3])] {
        let after = parts(&db, Table::Events, part(m)).await;
        assert_eq!(after.len(), 1, "{m}");
        assert_ne!(&after, before, "{m}: not rewritten");
        assert_eq!(
            counters(&db, Table::Events, part(m)).await,
            (0, None),
            "{m}"
        );
    }
    assert_eq!(parts(&db, Table::Events, part(c)).await, before[2]);
    assert_eq!(counters(&db, Table::Events, part(c)).await, (4, None));
    assert_eq!(parts(&db, Table::Events, current).await, current_parts);
    assert_eq!(counters(&db, Table::Events, current).await.0, 300);
}

/// The partition of the kinds that stand apart from the months.
const PART_OF_STANDING: i32 = 2;

/// The parts that are harm: none of the partition that gets new ones in every epoch.
fn parts_left(p: &Partition) -> u64 {
    if p.part == PART_OF_STANDING {
        0
    } else {
        p.parts
    }
}

/// A partition and its counters as the proptest draws them.
fn drawn() -> impl Strategy<Value = (Partition, Repeats)> {
    (
        prop_oneof![Just(Table::Events), Just(Table::CopyChanges)],
        prop_oneof![Just(PART_OF_STANDING), 0i32..400],
        1u64..60,
        0u64..10_000,
        0u64..1_000_000,
        0i64..2_000,
        any::<bool>(),
    )
        .prop_map(|(table, part, parts, rows, bytes, rep, pruned)| {
            (
                Partition {
                    table,
                    part,
                    parts,
                    rows,
                    bytes,
                },
                Repeats {
                    table,
                    part,
                    rows: rep,
                    pruned_at: pruned.then_some(SystemTime::UNIX_EPOCH),
                    compacted_at: None,
                },
            )
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    // Property: the plan holds exactly the partitions that meet a rule, split into targets and no room; the targets
    // put every pruned partition before every other and then go from the larger harm to the smaller; no target leaves
    // the free space minus its size, nor minus 1.4 × its size, at or under the history guard, and each partition of
    // no room would. Source of truth: the rules, the order and the room of docs/spec/data.md#compaction, computed
    // here again in exact integer arithmetic.
    #[test]
    fn order_and_room(
        drawn in prop::collection::vec(drawn(), 0..40),
        free in 0u64..3_000_000,
        guard in 0u64..2_000_000,
    ) {
        let mut seen = std::collections::BTreeSet::new();
        let drawn: Vec<_> = drawn
            .into_iter()
            .filter(|(p, _)| seen.insert((p.table.as_str(), p.part)))
            .collect();
        let partitions: Vec<Partition> = drawn.iter().map(|(p, _)| p.clone()).collect();
        let reps: Vec<Repeats> = drawn.iter().map(|(_, r)| r.clone()).collect();
        let plan = compact::plan(&partitions, &reps, free, guard);
        let harmed = drawn
            .iter()
            .filter(|(p, r)| r.pruned_at.is_some() || parts_left(p) > 30 || r.rows * 20 > i64::try_from(p.rows).unwrap())
            .count();
        prop_assert_eq!(plan.targets.len() + plan.no_room.len(), harmed);
        let fits = |t: &Target| {
            u128::from(free) * 5 > u128::from(guard) * 5 + u128::from(t.partition.bytes) * 7
        };
        for t in &plan.targets {
            prop_assert!(fits(t));
            prop_assert!(free.saturating_sub(t.partition.bytes) > guard);
        }
        for t in &plan.no_room {
            prop_assert!(!fits(t));
        }
        for w in plan.targets.windows(2) {
            let (x, y) = (&w[0], &w[1]);
            prop_assert!(x.pruned_at.is_some() || y.pruned_at.is_none());
            if x.pruned_at.is_some() == y.pruned_at.is_some() {
                prop_assert!(at_least(harm(x), harm(y)), "{:?} before {:?}", x, y);
            }
        }
    }
}

/// The harm of docs/spec/data.md#compaction, max(parts / 30, share / 5%), as a fraction over 30 × rows; `None` is
/// infinite: repeats in a partition of no rows.
fn harm(t: &Target) -> Option<(u128, u128)> {
    let p = &t.partition;
    let (parts, rows, rep) = (
        u128::from(parts_left(p)),
        u128::from(p.rows),
        u128::try_from(t.repeats).unwrap(),
    );
    match (rows, rep) {
        (0, 0) => Some((parts, 30)),
        (0, _) => None,
        _ => Some(((parts * rows).max(600 * rep), 30 * rows)),
    }
}

fn at_least(x: Option<(u128, u128)>, y: Option<(u128, u128)>) -> bool {
    match (x, y) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some((xn, xd)), Some((yn, yd))) => xn * yd >= yn * xd,
    }
}

// Property: with `bulk = pause` or `stop`, or a row with `may_start` that is 31 s old, no `OPTIMIZE` runs: the parts
// stay and the partitions wait; a fresh `may_start` then rewrites them. Source of truth: the go-ahead of
// docs/spec/flow.md#give-up-order (a row older than 30 s is none), the governor rows written here, `system.parts`.
#[tokio::test]
async fn waits_for_bulk() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let m = "2025-01";
    parts_of_keys(&db, Table::Events, m, 31, 10).await;
    let before = parts(&db, Table::Events, part(m)).await;
    for (bulk, guard) in [
        (Bulk::Days, Some(Disk::History)),
        (Bulk::Stop, Some(Disk::Collection)),
        (Bulk::Pause, None),
    ] {
        let run = run(db.store(), ROOM);
        let report = match guard {
            Some(guard) => {
                Held::new(&db, &collect, guard, bulk)
                    .await
                    .during(run)
                    .await
            }
            None => {
                // Written once: the row only gets older.
                let mut stale = at_guard(Disk::None, Bulk::MayStart);
                stale.at = SystemTime::now() - Duration::from_secs(31);
                row::upsert(db.postgres(), &stale).await.unwrap();
                run.await
            }
        }
        .unwrap();
        assert_eq!(report.stopped, Some(bulk));
        assert!(report.done.is_empty());
        assert_eq!(keys(&report.waiting), vec![(Table::Events, part(m))]);
        assert_eq!(parts(&db, Table::Events, part(m)).await, before);
    }
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(keys(&report.done), vec![(Table::Events, part(m))]);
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

/// `part_snapshot` as `(tbl, partition, min_block, max_block, rows)`, sorted.
async fn snapshot_rows(db: &TempDb) -> Vec<(String, String, i64, i64, i64)> {
    db.postgres()
        .query(
            "SELECT tbl, partition, min_block, max_block, rows FROM part_snapshot ORDER BY 1, 2, 3",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect()
}

// Property: after a run, `part_snapshot` equals the active parts of every table of the storage policy `record`
// (partition, block range, rows), also those of an unpartitioned table and those that the run rewrote; a second
// snapshot replaces the first whole. Source of truth: `system.parts` and `system.tables`, read here.
#[tokio::test]
async fn snapshot_matches_parts() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    parts_of_keys(&db, Table::Events, "2025-01", 31, 10).await;
    parts_of_keys(&db, Table::CopyChanges, "2025-02", 3, 10).await;
    db.clickhouse()
        .query("INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) VALUES (1, 'wss://a.example.com', 'clearnet', 1, 1, 0, now64(3), 'test')")
        .execute()
        .await
        .unwrap();
    let engine = || async {
        db.clickhouse()
            .query(
                "SELECT table, partition_id, min_block_number, max_block_number, toInt64(rows) FROM system.parts \
                 WHERE active AND database = currentDatabase() AND table IN (SELECT name FROM system.tables \
                   WHERE database = currentDatabase() AND storage_policy = 'record') ORDER BY 1, 2, 3",
            )
            .fetch_all::<(String, String, i64, i64, i64)>()
            .await
            .unwrap()
    };
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    let parts = engine().await;
    assert_eq!(report.snapshot, u64::try_from(parts.len()).unwrap());
    assert!(parts.iter().any(|p| p.0 == "relay_urls"));
    assert!(
        parts
            .iter()
            .any(|p| p.0 == "events" && p.1 == "202501" && p.2 < p.3)
    );
    assert_eq!(snapshot_rows(&db).await, parts);
    write(&db, Table::CopyChanges, start("2025-03"), 0, 5).await;
    compact::snapshot(db.store()).await.unwrap();
    assert_eq!(snapshot_rows(&db).await, engine().await);
}

// Property: a second run while the first holds the job lock `compact` changes nothing and says busy; the first goes
// on and ends. Source of truth: the job lock of docs/spec/data.md#postgresql and `system.parts`.
#[tokio::test]
async fn second_run_is_busy() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    parts_of_keys(&db, Table::Events, "2025-01", 31, 10).await;
    parts_of_keys(&db, Table::Events, "2025-02", 31, 10).await;
    let other = another_store(&db).await;
    let report = with_go_ahead(
        &db,
        &collect,
        run_with(
            db.store(),
            ROOM,
            Hooks::awaiting(Step::Rewritten, async {
                let second = run(&other, ROOM).await.unwrap();
                assert!(second.busy);
                assert!(second.done.is_empty() && second.snapshot == 0);
                // The first run rewrote one partition so far; the second left the other.
                let left = parts(&db, Table::Events, part("2025-01")).await.len()
                    + parts(&db, Table::Events, part("2025-02")).await.len();
                assert_eq!(left, 32);
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(report.done.len(), 2);
    assert!(!run(&other, ROOM).await.unwrap().busy);
}

// Property: rows that collect inserts into the partition while it is rewritten, the repeats that the writer adds then
// and a prune mark of that time all stay: the reset takes off only the counters read before the rewrite, and the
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
    repeats::mark_pruned(
        db.postgres(),
        Table::Events,
        part(m),
        SystemTime::UNIX_EPOCH,
    )
    .await
    .unwrap();
    let later = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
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
                repeats::mark_pruned(db.postgres(), Table::Events, part(m), later)
                    .await
                    .unwrap();
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(report.done.len(), 1);
    assert_eq!(
        counters(&db, Table::Events, part(m)).await,
        (50, Some(later))
    );
    assert_eq!(counts(&db).await.0, [150; 3]);
    // The two parts written during the rewrite and its one part.
    assert_eq!(parts(&db, Table::Events, part(m)).await.len(), 3);
}

// compact::lowered_leaves. Property: the compaction of a partition with lowered events takes their old rows, with the
// content, off the parts, leaves one row for each event, and writes when it ended; so it does for a partition that is
// compacted for its parts and has no counter. Source of truth: docs/spec/data.md#marked-gone and #compaction, the
// content written here, and `events` read without `FINAL`.
#[tokio::test]
async fn lowered_leaves() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let m = "2025-01";
    let key = &bigbrotr_replay::fixtures::keys()[0];
    let event = |n: u64| {
        let kind = bigbrotr_core::Kind(1);
        bigbrotr_replay::fixtures::signed(key, start(m) + n, kind, Vec::new(), format!("text {n}"))
    };
    let events = [event(1), event(2)];
    super::rebuild::commit(&db, 1, &events, 20_000).await;
    db.lower_to(&[events[0].id], Poorer::Lean).await;
    repeats::mark_pruned(db.postgres(), Table::Events, part(m), SystemTime::now())
        .await
        .unwrap();
    parts_of_keys(&db, Table::Events, "2025-02", 31, 1).await;
    let content = async || -> Vec<String> {
        let sql = "SELECT content FROM events WHERE _partition_id = '202501' ORDER BY content";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    assert_eq!(content().await, ["", "text 1", "text 2"]);
    let from = SystemTime::now() - Duration::from_secs(2);
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(report.done.len(), 2);
    assert_eq!(content().await, ["", "text 2"]);
    let read = repeats::list(db.postgres()).await.unwrap();
    let ended: Vec<_> = read.iter().map(|r| (r.part, r.pruned_at)).collect();
    assert_eq!(ended, [(part(m), None), (part("2025-02"), None)]);
    for r in read {
        let at = r.compacted_at.unwrap();
        assert!(from <= at && at <= SystemTime::now(), "{r:?}");
    }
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
    assert_eq!(counters(&db, Table::Events, part(m)).await, (200, None));
    assert_eq!(parts(&db, Table::Events, part(m)).await.len(), 1);
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(keys(&report.done), vec![(Table::Events, part(m))]);
    assert_eq!(counters(&db, Table::Events, part(m)).await, (0, None));
    assert_eq!(counts(&db).await.0, [100; 3]);
}

// Property: when free space minus 1.4 × the partition is at or under the history guard, nothing is rewritten and the
// partition is reported without room; the parts and counters stay. Source of truth: the room rule of
// docs/spec/data.md#compaction, the history guard of docs/spec/flow.md#disk (5/3 of `disk_free_min`), and the free
// space of `system.disks`, read here.
#[tokio::test]
async fn no_room_no_rewrite() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let m = "2025-01";
    parts_of_keys(&db, Table::Events, m, 31, 10).await;
    let before = parts(&db, Table::Events, part(m)).await;
    let free: u64 = db
        .clickhouse()
        .query("SELECT min(free_space) FROM system.disks")
        .fetch_one()
        .await
        .unwrap();
    // `disk_free_min` = the free space: the history guard is 5/3 of it, far above what a rewrite of a few KB leaves.
    let report = with_go_ahead(&db, &collect, run(db.store(), DiskFreeMin::Bytes(free)))
        .await
        .unwrap();
    assert!(report.done.is_empty());
    assert_eq!(keys(&report.no_room), vec![(Table::Events, part(m))]);
    assert_eq!(parts(&db, Table::Events, part(m)).await, before);
}

// Property: as `collect`, which has no grant to rewrite, the run fails and changes no part and no counter; the
// admin user of maintain then compacts. Source of truth: docs/spec/deploy.md (maintain runs `OPTIMIZE` as `admin`), the
// grants of the migrations, `system.parts`.
#[tokio::test]
async fn user_without_grant() {
    let db = setup().await;
    let lock = db.store().collect_lock().await.unwrap();
    let m = "2025-01";
    parts_of_keys(&db, Table::Events, m, 31, 10).await;
    repeats::add(db.postgres(), Table::Events, part(m), 1)
        .await
        .unwrap();
    let before = parts(&db, Table::Events, part(m)).await;
    let collect = db.store_as("collect").await;
    assert!(
        with_go_ahead(&db, &lock, run(&collect, ROOM))
            .await
            .is_err()
    );
    assert_eq!(parts(&db, Table::Events, part(m)).await, before);
    assert_eq!(counters(&db, Table::Events, part(m)).await, (1, None));
    let report = with_go_ahead(&db, &lock, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(report.done.len(), 1);
}

// Property: after the first rewrite the governor gives `pause`; the round reads the go-ahead again before its second
// `OPTIMIZE`, so the second partition is not rewritten and waits, and the round says `pause`. Source of truth: the go-ahead
// before each `OPTIMIZE` of docs/spec/data.md#compaction, the governor row written here, `system.parts`.
#[tokio::test]
async fn pause_after_a_rewrite() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 32, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let before = parts(&db, Table::Events, part(b)).await;
    let held = Held::new(&db, &collect, Disk::None, Bulk::MayStart).await;
    let report = held
        .during(run_with(
            db.store(),
            ROOM,
            Hooks::awaiting(Step::Rewritten, held.set(Disk::History, Bulk::Pause)),
        ))
        .await
        .unwrap();
    assert_eq!(keys(&report.done), vec![(Table::Events, part(a))]);
    assert_eq!(report.stopped, Some(Bulk::Pause));
    assert_eq!(keys(&report.waiting), vec![(Table::Events, part(b))]);
    assert_eq!(parts(&db, Table::Events, part(b)).await, before);
    assert!(report.snapshot > 0);
}

// Property (hostile: a slow host): a run that lasts longer than a `governor` row stays fresh goes on to its end while
// the test holds the row as collect does. After the first rewrite the test sets the row 31 s old: a row written once
// is that old on a host that took 31 s to get there. The step goes on only after a renewal; then the run rewrites the
// second partition too and is not stopped. Nothing waits on a clock: the hook waits for a renewal, then reads the
// go-ahead. Source of truth: the go-ahead rule of docs/spec/flow.md#governor (a row older than 30 s is none), the
// renewals of the held row, `system.parts`.
#[tokio::test]
async fn run_outlasts_a_row() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 32, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let held = Held::new(&db, &collect, Disk::None, Bulk::MayStart).await;
    let mut renewed = held.renewed();
    let aged = async {
        let mut old = at_guard(Disk::None, Bulk::MayStart);
        old.at -= Duration::from_secs(31);
        row::upsert(db.postgres(), &old).await.unwrap();
        within("a renewal of the row", async {
            while governor::go_ahead(db.store(), ROOM).await != Bulk::MayStart {
                renewed.changed().await.unwrap();
            }
        })
        .await;
    };
    let report = held
        .during(run_with(
            db.store(),
            ROOM,
            Hooks::awaiting(Step::Rewritten, aged),
        ))
        .await
        .unwrap();
    assert_eq!(
        keys(&report.done),
        vec![(Table::Events, part(a)), (Table::Events, part(b))]
    );
    assert_eq!(report.stopped, None);
    for m in [a, b] {
        assert_eq!(parts(&db, Table::Events, part(m)).await.len(), 1, "{m}");
    }
}

// Property: a partition that prune marks after the first rewrite is rewritten in the same round, before the one that
// waited with less harm: the parts and the counters are read again before each `OPTIMIZE`. Source of truth: the
// re-read and the order (pruned first) of docs/spec/data.md#compaction, the marks written here, `system.parts`.
#[tokio::test]
async fn plan_read_again() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b, c) = ("2025-01", "2025-02", "2025-03");
    parts_of_keys(&db, Table::Events, a, 32, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    parts_of_keys(&db, Table::CopyChanges, c, 2, 10).await;
    let report = with_go_ahead(
        &db,
        &collect,
        run_with(
            db.store(),
            ROOM,
            Hooks::awaiting(Step::Rewritten, async {
                repeats::mark_pruned(
                    db.postgres(),
                    Table::CopyChanges,
                    part(c),
                    SystemTime::now(),
                )
                .await
                .unwrap();
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        keys(&report.done),
        vec![
            (Table::Events, part(a)),
            (Table::CopyChanges, part(c)),
            (Table::Events, part(b))
        ]
    );
    assert_eq!(parts(&db, Table::CopyChanges, part(c)).await.len(), 1);
    assert_eq!(counters(&db, Table::CopyChanges, part(c)).await, (0, None));
}

/// What `system.mutations` says of the mutations of `events` that are not done: how many, and their fail reasons.
async fn open_mutations(db: &TempDb) -> (u64, String) {
    db.clickhouse()
        .query(
            "SELECT count(), arrayStringConcat(groupArray(latest_fail_reason)) FROM system.mutations \
             WHERE database = currentDatabase() AND table = 'events' AND NOT is_done",
        )
        .fetch_one()
        .await
        .unwrap()
}

/// A mutation of every row of the partition `p` of `events` that sleeps 2 ms per row: it holds the parts of the
/// partition for 2 ms of engine time per row or until the test kills it, so an `OPTIMIZE … FINAL` of the partition
/// waits for it, here 1 s. The engine reads a block of at most one granule (256 rows, about 0.5 s) and refuses a
/// block that asks for more than 3 s of sleep: such a mutation fails, is tried again and leaves gaps, so this returns
/// only once the mutation has read rows and has no fail reason. The engine also passes the mutation over each part of
/// the other partitions that was there before it (`untouched`): write those partitions after this.
async fn hold_partition(db: &TempDb, p: i32) {
    db.clickhouse()
        .query(
            "ALTER TABLE events MODIFY SETTING lock_acquire_timeout_for_background_operations = 1",
        )
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(&format!(
            "ALTER TABLE events UPDATE content = 'held' IN PARTITION ID '{p}' WHERE sleepEachRow(0.002) = 0"
        ))
        .with_setting("allow_nondeterministic_mutations", "1")
        .execute()
        .await
        .unwrap();
    within("the mutation reads rows", async {
        loop {
            let read: u64 = db
                .clickhouse()
                .query(
                    "SELECT sum(rows_read) FROM system.merges WHERE database = currentDatabase() \
                     AND table = 'events' AND is_mutation AND partition_id = ?",
                )
                .bind(p.to_string())
                .fetch_one()
                .await
                .unwrap();
            if read > 0 || open_mutations(db).await != (1, String::new()) {
                break;
            }
        }
    })
    .await;
    assert_eq!(open_mutations(db).await, (1, String::new()));
}

/// The active parts of the partition `p` of `events` that no mutation has passed over or has left to do: their
/// `data_version` is above the version of each mutation. `IN PARTITION` does not keep a mutation off the other
/// partitions: the engine clones each older part to the version of the mutation, one task per part. On a busy server
/// these tasks are still open when the run comes, and an `OPTIMIZE` of that partition then answers 388 as well.
async fn untouched(db: &TempDb, p: i32) -> u64 {
    db.clickhouse()
        .query(
            "SELECT count() FROM system.parts WHERE active AND database = currentDatabase() AND table = 'events' \
               AND partition_id = ? AND data_version > (SELECT max(arrayMax(block_numbers.number)) \
                 FROM system.mutations WHERE database = currentDatabase() AND table = 'events')",
        )
        .bind(p.to_string())
        .fetch_one()
        .await
        .unwrap()
}

// Property: an `OPTIMIZE` that merges nothing, because a mutation of the partition runs past the table's
// `lock_acquire_timeout_for_background_operations`, is no rewrite and no error: the parts and the counters of that
// partition stay, the run lists it in `held`, rewrites the next partition and writes the part snapshot; once the
// mutation is gone the next run rewrites it. Source of truth: the engine's answer to an `OPTIMIZE … FINAL` with
// `optimize_throw_if_noop = 1` (code 388; measured on 26.8.59.11: a silent OK without it), `system.mutations` (the
// mutation ran, with no fail reason, before and after the run), `system.parts`, `repeats`. The next partition is written
// after the mutation, so the mutation has no task in it that a busy server could leave open.
#[tokio::test]
async fn noop_is_no_rewrite() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    // One part of 500,000 rows: the mutation holds the partition for 1,000 s of engine time, far past the run.
    write(&db, Table::Events, start(a), 0, 500_000).await;
    repeats::add(db.postgres(), Table::Events, part(a), 1_000)
        .await
        .unwrap();
    repeats::mark_pruned(db.postgres(), Table::Events, part(a), SystemTime::now())
        .await
        .unwrap();
    let (before, harm) = (
        parts(&db, Table::Events, part(a)).await,
        counters(&db, Table::Events, part(a)).await,
    );
    assert!(harm.0 == 1_000 && harm.1.is_some());
    hold_partition(&db, part(a)).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    assert_eq!(untouched(&db, part(b)).await, 31);
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(open_mutations(&db).await, (1, String::new()));
    assert_eq!(keys(&report.held), vec![(Table::Events, part(a))]);
    assert_eq!(keys(&report.done), vec![(Table::Events, part(b))]);
    assert_eq!(parts(&db, Table::Events, part(a)).await, before);
    assert_eq!(counters(&db, Table::Events, part(a)).await, harm);
    assert_eq!(parts(&db, Table::Events, part(b)).await.len(), 1);
    assert!(report.snapshot > 0);
    // The kill takes the mutation off the queue; only a stop of the merges ends the pass that already runs.
    for sql in [
        "KILL MUTATION WHERE database = currentDatabase() AND table = 'events' SYNC",
        "SYSTEM STOP MERGES events",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    within("the mutation ends", async {
        loop {
            let n: u64 = db
                .clickhouse()
                .query("SELECT count() FROM system.merges WHERE database = currentDatabase() AND table = 'events'")
                .fetch_one()
                .await
                .unwrap();
            if n == 0 {
                break;
            }
        }
    })
    .await;
    db.clickhouse()
        .query("SYSTEM START MERGES events")
        .execute()
        .await
        .unwrap();
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(keys(&report.done), vec![(Table::Events, part(a))]);
    assert!(report.held.is_empty());
    assert_eq!(counters(&db, Table::Events, part(a)).await, (0, None));
}

/// A read with the id `id` that runs until the test kills it: 6,000 blocks of 100 rows, 0.1 s of engine time each,
/// so the read of a failed test ends.
fn hold(db: &TempDb, id: &str) -> tokio::task::JoinHandle<()> {
    let (ch, id) = (db.clickhouse().clone(), id.to_owned());
    tokio::spawn(async move {
        // Killed by the test: its error is the expected end.
        let _ = ch
            .query("SELECT count() FROM numbers(600000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100")
            .with_setting("query_id", id)
            .execute()
            .await;
    })
}

async fn until_running(db: &TempDb, id: &str) {
    within("the held query runs", async {
        loop {
            let n: u64 = db
                .clickhouse()
                .query("SELECT count() FROM system.processes WHERE query_id = ?")
                .bind(id)
                .fetch_one()
                .await
                .unwrap();
            if n > 0 {
                break;
            }
        }
    })
    .await;
}

async fn kill(db: &TempDb, id: &str) {
    db.clickhouse()
        .query("KILL QUERY WHERE query_id = ? SYNC")
        .bind(id)
        .execute()
        .await
        .unwrap();
}

// Property: while a query with the id `compact_<database>_copy_changes` runs (the `OPTIMIZE` of a killed maintain, which
// the engine goes on with), the run starts no `OPTIMIZE`, also none of `events`, whose partition is the first target:
// its partitions wait, the table is reported, and the part snapshot is still written. A query with the id of a database whose name starts with this
// one's stops nothing. Source of truth: docs/spec/data.md#compaction (no rewrite beside one that runs), the ids
// started here, `system.parts`.
#[tokio::test]
async fn waits_for_a_left_rewrite() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 31, 10).await;
    parts_of_keys(&db, Table::CopyChanges, b, 31, 10).await;
    let other = format!("compact_{}_x_events", db.name());
    let decoy = hold(&db, &other);
    until_running(&db, &other).await;
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    assert_eq!(keys(&report.done).len(), 2);
    assert!(report.running.is_empty());
    kill(&db, &other).await;
    decoy.await.unwrap();

    parts_of_keys(&db, Table::Events, a, 31, 10).await;
    parts_of_keys(&db, Table::CopyChanges, b, 31, 10).await;
    let (ev, si) = (
        parts(&db, Table::Events, part(a)).await,
        parts(&db, Table::CopyChanges, part(b)).await,
    );
    let left = format!("compact_{}_copy_changes", db.name());
    let orphan = hold(&db, &left);
    until_running(&db, &left).await;
    let report = with_go_ahead(&db, &collect, run(db.store(), ROOM))
        .await
        .unwrap();
    kill(&db, &left).await;
    orphan.await.unwrap();
    assert!(report.done.is_empty());
    assert_eq!(report.running, vec![Table::CopyChanges]);
    assert_eq!(report.stopped, None);
    assert_eq!(
        keys(&report.waiting),
        vec![(Table::CopyChanges, part(b)), (Table::Events, part(a))]
    );
    assert_eq!(parts(&db, Table::Events, part(a)).await, ev);
    assert_eq!(parts(&db, Table::CopyChanges, part(b)).await, si);
    assert!(report.snapshot > 0);
}

/// A read of `events` that holds every part that was active at its start, so the engine keeps them on disk when a
/// rewrite replaces them, until the test ends it (`release`) or drops it. The time is in the other side of a cross
/// join: 7,200 rows of `numbers`, one per block, with 0.5 s of sleep each (1 h), which the engine builds before it reads
/// `events`; the query takes its parts when it starts. So the time does not depend on the rows of `events`: a sleep in
/// the read of `events` would ask for more than the 3 s per block that the engine allows, since a part of a few hundred
/// rows is one block, and fail at once (measured on 26.8.59.11: a part of 340 rows held for as long as the query ran).
struct HeldRead {
    id: String,
    /// A client that no request used yet, for the kill of `drop` on a runtime of its own.
    killer: clickhouse::Client,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl HeldRead {
    /// Starts the read and returns once it holds each active part of `events`: its `refcount` is 1 with no read.
    async fn start(db: &TempDb) -> HeldRead {
        let id = format!("hold_{}", db.name());
        let (ch, query_id) = (db.clickhouse().clone(), id.clone());
        let task = tokio::spawn(async move {
            // Killed by the test: its error is the expected end.
            let _ = ch
                .query(
                    "SELECT count() FROM events AS e CROSS JOIN \
                       (SELECT number FROM numbers(7200) WHERE sleepEachRow(0.5) = 0 SETTINGS max_block_size = 1) \
                       AS n \
                     WHERE NOT ignore(e.content)",
                )
                .with_setting("query_id", query_id)
                .execute()
                .await;
        });
        until_running(db, &id).await;
        within("the read holds the parts of events", async {
            loop {
                let free: u64 = db
                    .clickhouse()
                    .query(
                        "SELECT countIf(refcount < 2) FROM system.parts \
                         WHERE active AND database = currentDatabase() AND table = 'events'",
                    )
                    .fetch_one()
                    .await
                    .unwrap();
                if free == 0 {
                    break;
                }
            }
        })
        .await;
        let user: String = db
            .clickhouse()
            .query("SELECT currentUser()")
            .fetch_one()
            .await
            .unwrap();
        HeldRead {
            id,
            killer: db.clickhouse_as(&user),
            task: Some(task),
        }
    }

    /// Kills the read, which must still run: what it held was on disk until here.
    async fn release(mut self, db: &TempDb) {
        let running: u64 = db
            .clickhouse()
            .query("SELECT count() FROM system.processes WHERE query_id = ?")
            .bind(&self.id)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(
            running, 1,
            "the held read {} ended before the test killed it",
            self.id
        );
        kill(db, &self.id).await;
        self.task.take().unwrap().await.unwrap();
    }
}

impl Drop for HeldRead {
    /// A test that fails before `release` kills the read here: else the drop of `TempDb` (`DROP DATABASE … SYNC`)
    /// waits for its hour. Drop cannot await, and the runtime of a test is single-threaded: the kill runs on a thread
    /// with a runtime of its own, as the drop of `TempDb` does, with a client of its own.
    fn drop(&mut self) {
        let Some(task) = self.task.take() else {
            return;
        };
        task.abort();
        let (ch, id) = (self.killer.clone(), self.id.clone());
        let killed = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(
                ch.query("KILL QUERY WHERE query_id = ? SYNC")
                    .bind(id)
                    .execute(),
            )
            .map_err(|e| e.to_string())
        })
        .join();
        if !matches!(killed, Ok(Ok(()))) {
            eprintln!("held read {}: not killed: {killed:?}", self.id);
        }
    }
}

/// The bytes on disk of the active parts of one partition: the bytes that its rewrite replaces.
async fn bytes(db: &TempDb, table: Table, part: i32) -> u64 {
    db.clickhouse()
        .query(
            "SELECT sum(bytes_on_disk) FROM system.parts WHERE active AND database = currentDatabase() \
             AND table = ? AND partition_id = ?",
        )
        .bind(table.as_str())
        .bind(part.to_string())
        .fetch_one()
        .await
        .unwrap()
}

/// The table, the partition and the end (s) in the checkpoint of each job row `compact`.
async fn checkpoints(db: &TempDb) -> Vec<(String, i32, i64)> {
    db.postgres()
        .query(
            "SELECT checkpoint->>'table', (checkpoint->>'part')::int4, (checkpoint->>'end_s')::int8 FROM job \
             WHERE name = 'compact' ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

/// 800 parts in the month `m` of `events` whose removal takes the engine long: each column of a part is in files of its
/// own, and the engine removes one part after the other. One `INSERT` writes 100 parts of one key each, with no fsync;
/// each `ATTACH PARTITION` of the table from itself then links every part once more. An `INSERT` waits from 1,000 parts
/// in one partition on.
async fn slow_to_remove(db: &TempDb, m: &str) {
    let ch = db.clickhouse();
    ch.query(
        "ALTER TABLE events MODIFY SETTING min_bytes_for_wide_part = 0, min_rows_for_wide_part = 0, \
         concurrent_part_removal_threshold = 1000000, fsync_after_insert = 0, fsync_part_directory = 0",
    )
    .execute()
    .await
    .unwrap();
    ch.query(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT 1, SHA256('pk'), ? + number, SHA256(toString(number)), toFixedString('', 64), [], '', 0, 'full', \
         20000 FROM numbers(100) \
         SETTINGS max_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 1",
    )
    .bind(start(m))
    .execute()
    .await
    .unwrap();
    for _ in 0..3 {
        ch.query(&format!(
            "ALTER TABLE events ATTACH PARTITION ID '{}' FROM events",
            part(m)
        ))
        .execute()
        .await
        .unwrap();
    }
    assert_eq!(parts(db, Table::Events, part(m)).await.len(), 800);
}

/// The replaced parts of the partition `p` of `events` that are on disk: those that wait for their removal (`Outdated`)
/// and those that the engine removes now (`Deleting`). `system.parts` lists the second only to a read of `_state`.
async fn old_parts(db: &TempDb, p: i32) -> (u64, u64) {
    db.clickhouse()
        .query(
            "SELECT countIf(_state = 'Outdated'), countIf(_state = 'Deleting') FROM system.parts \
             WHERE database = currentDatabase() AND table = 'events' AND partition_id = ?",
        )
        .bind(p.to_string())
        .fetch_one()
        .await
        .unwrap()
}

/// The table of a partition and its value.
type Name = (Table, i32);

/// The rewrite of a run, and the partitions that it leaves to the next ones.
fn step(report: &Report) -> (Option<Name>, Vec<Name>) {
    let done = report.done.as_slice();
    (keys(done).first().copied(), keys(&report.waiting))
}

// Property: a run rewrites one partition, the most harm first, and leaves the others to the next runs, so another job can
// go between two. The run after the last one rewrites nothing, ends the round and writes the part snapshot. A partition
// that has harm again after its rewrite waits for the next round, which begins when this one has ended, or a day after its
// start. A run after that, with nothing new, rewrites nothing and leaves the row `compact` as it is. Source of truth:
// docs/spec/data.md#compaction and the names of the parts.
#[tokio::test]
async fn one_partition_a_run() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    let ev = |m: &str| (Table::Events, part(m));
    parts_of_keys(&db, Table::Events, a, 32, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let other = parts(&db, Table::Events, part(b)).await;
    let run = || {
        // With a wait of 0 no run waits for the replaced parts.
        let run = compact::run_with(db.store(), ROOM, Hooks::bounded(Duration::ZERO));
        with_go_ahead(&db, &collect, run)
    };
    let first = run().await.unwrap();
    assert_eq!(step(&first), (Some(ev(a)), vec![ev(b)]));
    assert!(first.goes_on() && first.snapshot == 0);
    assert_eq!(parts(&db, Table::Events, part(b)).await, other);
    let prune = async || {
        repeats::mark_pruned(db.postgres(), Table::Events, part(a), SystemTime::now())
            .await
            .unwrap();
    };
    prune().await;
    let second = run().await.unwrap();
    assert_eq!(step(&second), (Some(ev(b)), vec![]));
    let end = run().await.unwrap();
    assert_eq!(step(&end), (None, vec![]));
    assert!(!end.goes_on() && end.snapshot > 0);

    let next = run().await.unwrap();
    assert_eq!(step(&next), (Some(ev(a)), vec![]));
    prune().await;
    let day_ago = "UPDATE job SET checkpoint = jsonb_set(checkpoint, '{began}', \
        to_jsonb((checkpoint ->> 'began')::int8 - 86400000)) WHERE name = 'compact'";
    assert_eq!(db.postgres().execute(day_ago, &[]).await.unwrap(), 1);
    let after_a_day = run().await.unwrap();
    assert_eq!(step(&after_a_day), (Some(ev(a)), vec![]));
    run().await.unwrap();

    let row = async || -> String {
        let sql = "SELECT concat(xmin, job::text) FROM job WHERE name = 'compact'";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    let before = (row().await, parts(&db, Table::Events, part(a)).await);
    assert_eq!(step(&run().await.unwrap()), (None, vec![]));
    let after = (row().await, parts(&db, Table::Events, part(a)).await);
    assert_eq!(after, before);
}

// Property: a partition whose `OPTIMIZE` fails ends its run with the error, keeps its parts and its counters, and holds
// back no other one: the next run rewrites the others, though this one has the most harm, and the run after them tries it
// again. `waits_since` stays until it is rewritten. The part snapshot is written once only such a partition is left.
// Source of truth: docs/spec/data.md#compaction; the error of the engine for an index whose expression divides by zero for
// the rows of that month alone.
#[tokio::test]
async fn a_failed_partition_holds_back_no_other() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 40, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let index = async |sql: &str| {
        db.clickhouse().query(sql).execute().await.unwrap();
    };
    index(&format!(
        "ALTER TABLE events ADD INDEX fails intDiv(1, toUInt8(created_at >= {})) TYPE minmax",
        start(b)
    ))
    .await;
    let before = parts(&db, Table::Events, part(a)).await;
    let run = || {
        let run = compact::run_with(db.store(), ROOM, Hooks::bounded(Duration::ZERO));
        with_go_ahead(&db, &collect, run)
    };
    let waits = async || -> bool {
        let sql = "SELECT checkpoint ->> 'waits_since' IS NOT NULL FROM job WHERE name = 'compact'";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    let failed = |of: Result<Report, Error>| {
        let error = std::error::Error::source(&of.unwrap_err())
            .unwrap()
            .to_string();
        assert!(error.contains("Code: 153"), "{error}");
    };
    let snapshot = async || -> i64 {
        let sql = "SELECT count(*) FROM part_snapshot";
        db.postgres().query_one(sql, &[]).await.unwrap().get(0)
    };
    failed(run().await);
    let next = run().await.unwrap();
    assert_eq!(step(&next).0, Some((Table::Events, part(b))));
    assert_eq!(keys(&next.waiting), [(Table::Events, part(a))]);
    assert_eq!(snapshot().await, 0);
    failed(run().await);
    assert!(snapshot().await > 0);
    assert_eq!(parts(&db, Table::Events, part(a)).await, before);
    assert!(waits().await);

    index("ALTER TABLE events DROP INDEX fails").await;
    let last = run().await.unwrap();
    assert_eq!(step(&last), (Some((Table::Events, part(a))), vec![]));
    assert!(run().await.unwrap().snapshot > 0);
    assert!(!waits().await);
}

// Property: of two partitions whose `OPTIMIZE` fails, the runs try the one, then the other: the one with less harm, which
// can be rewritten again, is not held back by the one that always fails. Source of truth: docs/spec/data.md#compaction;
// the error of the engine for an index whose expression divides by zero for the rows of a month alone.
#[tokio::test]
async fn failed_partitions_take_turns() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 40, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let sql = async |sql: &str| {
        db.clickhouse().query(sql).execute().await.unwrap();
    };
    let add = "ALTER TABLE events ADD INDEX";
    sql(&format!(
        "{add} both intDiv(1, toUInt8(kind = 9)) TYPE minmax"
    ))
    .await;
    let run = || {
        let run = compact::run_with(db.store(), ROOM, Hooks::bounded(Duration::ZERO));
        with_go_ahead(&db, &collect, run)
    };
    assert!(run().await.is_err());
    assert!(run().await.is_err());

    sql(&format!(
        "{add} first intDiv(1, toUInt8(created_at >= {})) TYPE minmax",
        start(b)
    ))
    .await;
    sql("ALTER TABLE events DROP INDEX both").await;
    assert!(run().await.is_err());
    let next = run().await.unwrap();
    assert_eq!(step(&next).0, Some((Table::Events, part(b))));
    assert_eq!(keys(&next.waiting), [(Table::Events, part(a))]);
}

// Property: with two partitions to rewrite, the `OPTIMIZE` of the second starts only after the engine removed the last
// part that the rewrite of the first replaced, so the old parts of one rewrite and the new part of the next are never on
// disk together. A run that finds one says so and rewrites nothing, also one in the removal itself: the engine then lists
// the part in the state `Deleting` alone. The checkpoint of the job row `compact` names the last rewrite. Source of truth:
// docs/spec/data.md#replaced-parts, the state of each part in `system.parts` (`_state`) before and after each run.
#[tokio::test]
async fn waits_for_replaced_parts() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    slow_to_remove(&db, a).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let other = parts(&db, Table::Events, part(b)).await;
    let held = Held::new(&db, &collect, Disk::None, Bulk::MayStart).await;
    let done = held
        .during(async {
            // A wait of 5 min: far above the removal on a slow host too.
            let run =
                || compact::run_with(db.store(), ROOM, Hooks::bounded(Duration::from_secs(300)));
            let first = run().await.unwrap();
            assert_eq!(step(&first).0, Some((Table::Events, part(a))));
            assert_eq!(checkpoints(&db).await[0].1, part(a));
            loop {
                let before = old_parts(&db, part(a)).await;
                let next = run().await.unwrap();
                let after = old_parts(&db, part(a)).await;
                let Some(done) = next.done else {
                    // A part that is there at the read was there before it.
                    assert_ne!(before, (0, 0));
                    assert_eq!(next.replaced.unwrap().part, part(a));
                    assert_eq!(keys(&next.waiting), [(Table::Events, part(b))]);
                    assert_eq!(parts(&db, Table::Events, part(b)).await, other);
                    continue;
                };
                assert_eq!(
                    after,
                    (0, 0),
                    "a rewrite beside the old parts of the last one"
                );
                break done;
            }
        })
        .await;
    assert_eq!(keys(&[done]), [(Table::Events, part(b))]);
    assert_eq!(checkpoints(&db).await.len(), 1);
    assert_eq!(checkpoints(&db).await[0].1, part(b));
}

// Property (restricted: a read holds the old parts): while a read holds the parts that the first rewrite replaced, each run
// says so, with the bytes of them, and rewrites nothing; a run with no go-ahead too. Once the wait is over, here one of 0,
// a run rewrites the second partition beside them. Source of truth: docs/spec/data.md#replaced-parts, the bytes of the
// active parts in `system.parts` before the runs, `system.parts` of the second partition.
#[tokio::test]
async fn replaced_wait_limit() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 32, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let (old, other) = (
        bytes(&db, Table::Events, part(a)).await,
        parts(&db, Table::Events, part(b)).await,
    );
    let read = HeldRead::start(&db).await;
    let run = |wait: Duration| compact::run_with(db.store(), ROOM, Hooks::bounded(wait));
    let long = Duration::from_secs(600);
    let first = with_go_ahead(&db, &collect, run(long)).await.unwrap();
    assert_eq!(step(&first).0, Some((Table::Events, part(a))));
    let left = Some(Replaced {
        table: "events".to_owned(),
        part: part(a),
        bytes: old,
    });
    let second = with_go_ahead(&db, &collect, run(long)).await.unwrap();
    let paused = Held::new(&db, &collect, Disk::History, Bulk::Pause).await;
    let third = paused.during(run(long)).await.unwrap();
    for waits in [second, third] {
        assert_eq!(waits.replaced, left);
        assert_eq!(step(&waits), (None, vec![(Table::Events, part(b))]));
        assert!(waits.goes_on());
    }
    assert_eq!(parts(&db, Table::Events, part(b)).await, other);
    let over = with_go_ahead(&db, &collect, run(Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(step(&over).0, Some((Table::Events, part(b))));
    read.release(&db).await;
}

// Property (hostile: a merge in the partition during the wait): parts of the rewritten partition that a later merge
// replaces do not count, even when a read keeps them on disk: the next run waits only for the parts that the rewrite
// replaced, and finds none, while the 3 later parts are on disk all along: the read that holds them still runs when the
// test counts them and kills it. The later merge is an `OPTIMIZE` of the test, once the parts that the rewrite replaced
// are gone and the clock of the engine is past the end of the rewrite, while a read holds the parts that it replaces.
// Source of truth: docs/spec/data.md#replaced-parts (`remove_time` at or before the end of the rewrite), the names of the
// parts listed before the run, `system.parts` after the run.
#[tokio::test]
async fn later_merge_not_waited() {
    let db = setup().await;
    let collect = db.store().collect_lock().await.unwrap();
    let (a, b) = ("2025-01", "2025-02");
    parts_of_keys(&db, Table::Events, a, 32, 10).await;
    parts_of_keys(&db, Table::Events, b, 31, 10).await;
    let replaced = parts(&db, Table::Events, part(a)).await;
    let run = || {
        let run = compact::run_with(db.store(), ROOM, Hooks::bounded(Duration::from_secs(600)));
        with_go_ahead(&db, &collect, run)
    };
    let first = run().await.unwrap();
    assert_eq!(step(&first).0, Some((Table::Events, part(a))));
    let end = checkpoints(&db).await[0].2;
    within(
        "the replaced parts are gone and the clock of the engine is past the end",
        async {
            loop {
                let (left, past): (u64, u8) = db
                    .clickhouse()
                    .query(
                        "SELECT count(), toUInt8(toUnixTimestamp(now()) > ?) FROM system.parts \
                         WHERE database = currentDatabase() AND table = 'events' AND _state != 'Active' \
                           AND has(?, name)",
                    )
                    .bind(end)
                    .bind(&replaced)
                    .fetch_one()
                    .await
                    .unwrap();
                if left == 0 && past == 1 {
                    break;
                }
            }
        },
    )
    .await;
    write(&db, Table::Events, start(a), 1_000, 10).await;
    write(&db, Table::Events, start(a), 2_000, 10).await;
    let read = HeldRead::start(&db).await;
    db.clickhouse()
        .query(&format!(
            "OPTIMIZE TABLE events PARTITION ID '{}' FINAL",
            part(a)
        ))
        .execute()
        .await
        .unwrap();
    let second = run().await.unwrap();
    let later: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM system.parts WHERE NOT active AND database = currentDatabase() \
             AND table = 'events' AND partition_id = ?",
        )
        .bind(part(a).to_string())
        .fetch_one()
        .await
        .unwrap();
    read.release(&db).await;
    assert_eq!(second.replaced, None);
    assert_eq!(step(&second).0, Some((Table::Events, part(b))));
    // The part of the rewrite and the two written after it.
    assert_eq!(later, 3);
}
