//! The disk thresholds of `disk_free_min` as case tables, and the guards on the free space of a real ClickHouse
//! (docs/spec/flow.md#disk).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::DiskGuard;
use bigbrotr_core::permit::Pool;
use bigbrotr_store::disk::{self, DiskFreeMin, Guards, PartitionSize, Volume};
use bigbrotr_store::governor::{
    self as gov, Bulk, ChainTimes, Disk, Governor, Limits, Live, Signals, State, WANTED_MAX,
};
use bigbrotr_store::metrics;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::Received;
use prometheus_client::registry::Registry;
use tokio::sync::watch;

const GB: u64 = 1_000_000_000;
const TB: u64 = 1_000 * GB;

// Property: `disk_free_min` gives the engine refusal, the collection guard, the history guard and the alert floor at
// × 1, × 4/3, × 5/3 and × 2, a percent of the volume total, and a guard is left only 1/15 of `disk_free_min` above
// it: 12 GB with 180 GB, 1 point with "15%".
// Source of truth: the threshold table and the resume rule of docs/spec/flow.md#disk (180 GB: 180, 240, 300, 360 GB,
// resume above 252 and 312 GB; "15%": 15%, 20%, 25%, 30%).
#[test]
fn thresholds_table() {
    let tb = Volume {
        free: 400 * GB,
        total: TB,
    };
    // (disk_free_min, volume, refuse, collection, history, alert, collection resumes at, history resumes at; GB)
    let cases = [
        (
            DiskFreeMin::Bytes(180 * GB),
            tb,
            [180, 240, 300, 360, 252, 312],
        ),
        // A size does not depend on the volume.
        (
            DiskFreeMin::Bytes(180 * GB),
            Volume::default(),
            [180, 240, 300, 360, 252, 312],
        ),
        (DiskFreeMin::Percent(15), tb, [150, 200, 250, 300, 210, 260]),
        (
            DiskFreeMin::Percent(15),
            Volume {
                free: 0,
                total: 2 * TB,
            },
            [300, 400, 500, 600, 420, 520],
        ),
    ];
    for (min, volume, [refuse, collection, history, alert, c_back, h_back]) in cases {
        let g = disk::thresholds(min.value(volume, &[]));
        let want = Guards {
            refuse: refuse * GB,
            collection: collection * GB,
            history: history * GB,
            alert: alert * GB,
            resume: (h_back - history) * GB,
        };
        assert_eq!(g, want, "{min:?} on {volume:?}");
        // At the resume level a guard is left, one byte below it the guard holds.
        let edges = [
            (c_back * GB - 1, Disk::Collection, Disk::Collection),
            (c_back * GB, Disk::Collection, Disk::History),
            (h_back * GB - 1, Disk::History, Disk::History),
            (h_back * GB, Disk::History, Disk::None),
            (history * GB - 1, Disk::None, Disk::History),
            (collection * GB - 1, Disk::None, Disk::Collection),
        ];
        for (free, prev, want) in edges {
            assert_eq!(g.disk(free, prev), want, "{min:?}: {free} B after {prev:?}");
        }
    }
    // The largest size saturates and does not overflow.
    let g = disk::thresholds(u64::MAX);
    assert_eq!(
        (g.collection, g.history, g.alert),
        (u64::MAX, u64::MAX, u64::MAX)
    );
}

// Property: the `disk` object of the status document carries the three thresholds as byte values, the used bytes and the
// volume as given, and the guard that holds.
// Source of truth: `disk.refuse_bytes`, `disk.collection_guard_bytes` and `disk.history_guard_bytes` of
// docs/spec/flow.md#disk, the 180 GB column of its table.
#[test]
fn status_values() {
    let volume = Volume {
        free: 400 * GB,
        total: 1_200 * GB,
    };
    let status = |growth| disk::thresholds(180 * GB).status(600 * GB, volume, growth, Disk::None);
    let d = status(None);
    assert_eq!(
        (
            d.used_bytes,
            d.free_bytes,
            d.volume_bytes,
            d.refuse_bytes,
            d.collection_guard_bytes,
            d.history_guard_bytes
        ),
        (600 * GB, 400 * GB, 1_200 * GB, 180 * GB, 240 * GB, 300 * GB)
    );
    // 100 GB above the history guard: 33 whole days at 3 GB a day, none counted while the growth is 0 or not known.
    for (growth, days) in [
        (None, None),
        (Some(0), None),
        (Some(3 * GB), Some(33)),
        (Some(1), Some(u32::MAX)),
    ] {
        assert_eq!(status(growth).days_to_history_guard, days, "{growth:?}");
    }
    let under = Volume {
        free: 299 * GB,
        ..volume
    };
    let d = disk::thresholds(180 * GB).status(600 * GB, under, Some(GB), Disk::None);
    assert_eq!(
        (d.days_to_history_guard, d.guard),
        (Some(0), DiskGuard::History)
    );
    // A guard ends 12 GB above its start: until then the one of the last tick holds.
    for (free, prev, guard) in [
        (400, Disk::None, DiskGuard::None),
        (300, Disk::None, DiskGuard::None),
        (311, Disk::History, DiskGuard::History),
        (312, Disk::History, DiskGuard::None),
        (251, Disk::Collection, DiskGuard::Collection),
        (252, Disk::Collection, DiskGuard::History),
        (239, Disk::None, DiskGuard::Collection),
    ] {
        let volume = Volume {
            free: free * GB,
            ..volume
        };
        let d = disk::thresholds(180 * GB).status(600 * GB, volume, None, prev);
        assert_eq!(d.guard, guard, "{free} GB after {prev:?}");
    }
}

// Property: free space that moves ±5 GB around a guard changes the guard once, not at each tick, and the live state
// with it.
// Source of truth: the resume margin of docs/spec/flow.md#disk (12 GB with 180 GB, more than the 10 GB swing).
#[test]
fn no_flip_at_the_edge() {
    let g = disk::thresholds(180 * GB);
    // (the edge, GB; the state before; the guard after the first dip)
    let cases = [
        (300, State::START, Disk::History),
        (
            240,
            State {
                credit: 0,
                live: Live::NoOtherClosed,
                bulk: Bulk::Pause,
                disk: Disk::History,
                ..State::START
            },
            Disk::Collection,
        ),
    ];
    for (edge, start, after) in cases {
        let mut now = start;
        let mut changes = Vec::new();
        for tick in 0..30u64 {
            let free = if tick % 2 == 0 { edge + 5 } else { edge - 5 };
            let s = Signals {
                parts: 100,
                merge_pool: 0.5,
                chain_ratio: 0.1,
                delayed_inserts: 0,
                rejected_inserts: 0,
                disk_free: free * GB,
                wanted: 0,
            };
            let next = gov::decide(&s, &now, GB, WANTED_MAX, &g);
            if (next.disk, next.live) != (now.disk, now.live) {
                changes.push((tick, next.disk));
            }
            now = next;
        }
        assert_eq!(changes, [(1, after)], "around {edge} GB");
    }
}

fn time(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

/// Ticks a governor with `min` on its own pools until its row holds `want`, at most two ticks; the metrics text.
async fn guard_within_two_ticks(db: &TempDb, min: DiskFreeMin, want: Disk, from: u64) -> String {
    let pool = Pool::new(GB, GB, GB);
    let mut registry = Registry::default();
    let (_ended, ended_rx) = watch::channel(ChainTimes::default());
    let (_running, running_rx) = watch::channel(None);
    let mut g = Governor::new(
        pool.credit(),
        Limits {
            max: GB,
            disk_free_min: min,
            transfer_per_month: 0,
        },
        Received::default(),
        ended_rx,
        running_rx,
        watch::channel(serde_json::Value::Null).1,
        metrics::register(&mut registry),
    );
    let mut got = None;
    for t in [from, from + 10] {
        g.tick(db.store(), time(t)).await.unwrap();
        got = row::read(db.postgres()).await.unwrap().map(|r| r.guard);
        if got == Some(want) {
            break;
        }
    }
    assert_eq!(got, Some(want), "{min:?}");
    let mut text = String::new();
    prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
    text
}

// Property: on the free space that ClickHouse reports, `disk_free_min` at 0.66 × free puts free below the history
// guard (1.1 × free) and above the collection guard (0.88 × free), so the governor row says `history`; at 0.8 × free
// free is below the collection guard (1.07 × free) and the row says `collection`; each within 2 ticks. A table that
// refuses inserts below `disk_free_min`, as the engine does, still takes an insert, and `bb_store_disk_free_min_bytes`
// is the value set.
// Source of truth: `free_space` of `system.disks` for the disk `default`, which compose.yaml gives both storage
// policies; the factors 4/3 and 5/3 of docs/spec/flow.md#disk; the engine's own refusal
// (`min_free_disk_bytes_to_perform_insert`), shown to fire above free space.
#[tokio::test]
async fn guards_on_real_engine() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let v = db
        .between_free_reads(async || {
            let v = disk::volume(db.store()).await.unwrap();
            (v.free, v)
        })
        .await;
    assert!(v.total >= v.free && v.free > 10 * GB, "{v:?}");

    let history = v.free / 100 * 66;
    let text = guard_within_two_ticks(&db, DiskFreeMin::Bytes(history), Disk::History, 1_000).await;
    assert!(
        text.contains(&format!("bb_store_disk_free_min_bytes {history}\n")),
        "{text}"
    );
    let collection = v.free / 100 * 80;
    let text =
        guard_within_two_ticks(&db, DiskFreeMin::Bytes(collection), Disk::Collection, 2_000).await;
    assert!(
        text.contains(&format!("bb_store_disk_free_min_bytes {collection}\n")),
        "{text}"
    );
    let r = row::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!((r.live, r.bulk, r.credit), (Live::Closed, Bulk::Stop, 0));

    // The engine refusal at the value of the collection case: the guards fired, the insert goes in.
    let table = |name: &str, min: u64| {
        format!(
            "CREATE TABLE {name} (x UInt64) ENGINE = MergeTree ORDER BY x \
             SETTINGS storage_policy = 'record', min_free_disk_bytes_to_perform_insert = {min}"
        )
    };
    ch.query(&table("guarded", collection))
        .execute()
        .await
        .unwrap();
    ch.query("INSERT INTO guarded VALUES (1)")
        .execute()
        .await
        .unwrap();
    let rows: u64 = ch
        .query("SELECT count() FROM guarded")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 1);
    // The same setting above free space refuses: it is in force, so the insert above proves no refusal.
    ch.query(&table("full", v.free.saturating_mul(2)))
        .execute()
        .await
        .unwrap();
    let refused = ch.query("INSERT INTO full VALUES (1)").execute().await;
    assert!(
        refused.is_err(),
        "an insert with less free space than the setting went in"
    );
}

fn partition(table: &str, bytes: u64, record: bool) -> PartitionSize {
    PartitionSize {
        table: table.to_owned(),
        partition: "202603".to_owned(),
        parts: 1,
        bytes,
        record,
    }
}

// Property: the size of the tables counts each table of the record and each derived one, and none that a step of a run
// fills and then drops: a run of 20 GB at the reading of a day is no growth. Source of truth: docs/spec/flow.md#growth, the
// names of docs/spec/statistics.md (#in-place, #parts, #slice-cut).
#[test]
fn tables_of_a_step_are_no_growth() {
    let of = |table: &str| partition(table, 20 * GB, false);
    let stay = ["sightings", "author_dist", "partners"].map(of);
    assert_eq!(disk::table_bytes(&stay), 60 * GB);
    let step = ["author_dist_next", "author_dist_part", "day_pairs_slice"].map(of);
    assert_eq!(disk::table_bytes(&step), 0);
    assert_eq!(disk::table_bytes(&[&stay[..], &step].concat()), 60 * GB);
}

// Property: `"auto"` is max(10 GB, 1.2 × the largest partition of a record table); a derived table's partition does
// not count; a partition that grows between two ticks moves the guards at the second.
// Source of truth: docs/spec/flow.md#disk (the 150 GB column of its table: 180, 240, 300 GB), docs/spec/config.md
// (a month of 25.7 GB gives about 31 GB, the history guard about 52 GB), the 10 GB floor (start value).
#[test]
fn auto_value() {
    let mb = 1_000_000;
    // (partitions, disk_free_min; bytes)
    let cases = [
        (vec![], 10 * GB),
        (vec![partition("events", 5 * GB, true)], 10 * GB),
        (vec![partition("events", 8_300 * mb, true)], 10 * GB),
        (vec![partition("events", 9 * GB, true)], 10_800 * mb),
        (
            vec![
                partition("sightings", 40 * GB, true),
                partition("events", 150 * GB, true),
            ],
            180 * GB,
        ),
        (vec![partition("events", 25_700 * mb, true)], 30_840 * mb),
        (
            vec![
                partition("events", 100 * GB, true),
                partition("tags", 500 * GB, false),
            ],
            120 * GB,
        ),
    ];
    for (parts, want) in cases {
        assert_eq!(disk::auto_value(&parts), want, "{parts:?}");
        let v = Volume::default();
        assert_eq!(DiskFreeMin::Auto.value(v, &parts), want, "{parts:?}");
    }
    assert_eq!(disk::AUTO_FLOOR, 10 * GB);
    let g = disk::thresholds(disk::auto_value(&[partition("events", 150 * GB, true)]));
    assert_eq!(
        (g.refuse, g.collection, g.history),
        (180 * GB, 240 * GB, 300 * GB)
    );
    let month = disk::thresholds(disk::auto_value(&[partition("events", 25_700 * mb, true)]));
    assert_eq!(month.history, 51_400 * mb);

    // 250 GB free: with a 100 GB month the guards are 160 and 200 GB, nothing holds; the month grows to 160 GB before
    // the next tick, the guards are 256 and 320 GB, and that tick closes collection.
    let v = Volume {
        free: 250 * GB,
        total: TB,
    };
    let calm = Signals {
        parts: 100,
        merge_pool: 0.5,
        chain_ratio: 0.1,
        delayed_inserts: 0,
        rejected_inserts: 0,
        disk_free: v.free,
        wanted: 0,
    };
    let mut now = State::START;
    for (month, want) in [(100, Disk::None), (160, Disk::Collection)] {
        let parts = [partition("events", month * GB, true)];
        let g = disk::thresholds(DiskFreeMin::Auto.value(v, &parts));
        now = gov::decide(&calm, &now, GB, WANTED_MAX, &g);
        assert_eq!(now.disk, want, "a {month} GB month");
    }
}

/// A table of this database with merges stopped, so each insert block is one part.
async fn stopped_table(ch: &clickhouse::Client, name: &str, partition: &str, policy: &str) {
    ch.query(&format!(
        "CREATE TABLE {name} (x UInt64, s String) ENGINE = MergeTree PARTITION BY {partition} ORDER BY x \
         SETTINGS storage_policy = '{policy}'"
    ))
    .execute()
    .await
    .unwrap();
    ch.query(&format!("SYSTEM STOP MERGES {name}"))
        .execute()
        .await
        .unwrap();
}

// Property: the partitions that the governor reads at each tick give the parts and the bytes of each partition and mark
// those of record tables (the policy `record` and a partition key); 1 MB of random bytes inserted grows the partition
// by at least 1 MB at the next read. With `"auto"` a tick sets `bb_store_disk_free_min_bytes` to the value of those
// partitions: the 10 GB floor on a test database. Source of truth: the insert blocks (one part each, merges stopped),
// the size of the random strings (1,000 rows of 1,000 random bytes do not compress), the storage policy and the
// partition key each table was made with.
#[tokio::test]
async fn partitions_on_real_engine() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    stopped_table(ch, "grow", "x % 2", "record").await;
    stopped_table(ch, "side", "x % 2", "derived").await;
    stopped_table(ch, "flat", "tuple()", "record").await;
    for x in [0, 2, 4, 1] {
        ch.query(&format!("INSERT INTO grow VALUES ({x}, 'a')"))
            .execute()
            .await
            .unwrap();
    }
    for table in ["side", "flat"] {
        ch.query(&format!("INSERT INTO {table} VALUES (0, 'a')"))
            .execute()
            .await
            .unwrap();
    }
    let find = |parts: &[PartitionSize], table: &str, partition: &str| {
        parts
            .iter()
            .find(|p| p.table == table && p.partition == partition)
            .cloned()
            .unwrap()
    };
    let before = disk::partitions(db.store()).await.unwrap();
    let even = find(&before, "grow", "0");
    assert_eq!((even.parts, even.record), (3, true));
    assert_eq!(find(&before, "grow", "1").parts, 1);
    assert!(!find(&before, "side", "0").record);
    assert!(!find(&before, "flat", "tuple()").record);

    ch.query("INSERT INTO grow SELECT 0, randomString(1000) FROM numbers(1000)")
        .execute()
        .await
        .unwrap();
    let after = disk::partitions(db.store()).await.unwrap();
    let grown = find(&after, "grow", "0");
    assert_eq!(grown.parts, 4);
    assert!(
        grown.bytes >= even.bytes + 1_000_000,
        "{} after {}",
        grown.bytes,
        even.bytes
    );
    assert_eq!(disk::auto_value(&after), disk::AUTO_FLOOR);

    let text = guard_within_two_ticks(&db, DiskFreeMin::Auto, Disk::None, 3_000).await;
    assert!(
        text.contains(&format!(
            "bb_store_disk_free_min_bytes {}\n",
            disk::AUTO_FLOOR
        )),
        "{text}"
    );
}

/// The `engine_full` of each table of the `record` policy.
async fn engine_settings(ch: &clickhouse::Client) -> Vec<(String, String)> {
    ch.query(
        "SELECT name, engine_full FROM system.tables WHERE database = currentDatabase() \
         AND storage_policy = 'record' ORDER BY name",
    )
    .fetch_all()
    .await
    .unwrap()
}

/// Every record table shows `bytes` and `ratio` in its settings.
async fn shows(ch: &clickhouse::Client, tables: &[String], bytes: u64, ratio: &str) {
    let got = engine_settings(ch).await;
    let names: Vec<&String> = got.iter().map(|(n, _)| n).collect();
    assert_eq!(names, tables.iter().collect::<Vec<_>>());
    for (name, engine) in &got {
        let settings: Vec<&str> = engine
            .rsplit_once(" SETTINGS ")
            .map_or(vec![], |(_, s)| s.split(", ").collect());
        for want in [
            format!("min_free_disk_bytes_to_perform_insert = {bytes}"),
            format!("min_free_disk_ratio_to_perform_insert = {ratio}"),
        ] {
            assert!(
                settings.contains(&want.as_str()),
                "{name}: {want}: {engine}"
            );
        }
    }
}

// Property: `apply_engine_setting` writes the engine refusal of `disk_free_min` into every record table: `"auto"` its
// value, a size that grows the new size, a percent the ratio with the bytes at 0; a second call with the same value
// changes no table; the engine refuses an insert below the size written and takes it again after `"auto"`.
// Source of truth: the tables of the `record` policy in `system.tables`, read before the first call (the migrations
// make them, so a new record table changes no line here), and the test's own record table; the largest record
// partition of a new test database is far below 10 GB / 1.2, so `"auto"` is the 10 GB floor; the free space of the
// disk `default` from `system.disks`; the engine's own refusal.
#[tokio::test]
async fn engine_setting_follows_auto() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    stopped_table(ch, "grow", "x % 2", "record").await;
    let tables: Vec<String> = ch
        .query(
            "SELECT name FROM system.tables WHERE database = currentDatabase() \
             AND storage_policy = 'record' ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    // The migrations make record tables beside `grow`: an empty read cannot pass.
    assert!(tables.len() > 1, "{tables:?}");
    assert!(tables.iter().any(|t| t == "grow"), "{tables:?}");
    let largest: u64 = ch
        .query(
            "SELECT max(b) FROM (SELECT sum(bytes_on_disk) AS b FROM system.parts \
             WHERE active AND database = currentDatabase() GROUP BY table, partition)",
        )
        .fetch_one()
        .await
        .unwrap();
    assert!(largest < GB, "{largest}");
    let free: u64 = ch
        .query("SELECT free_space FROM system.disks WHERE name = 'default'")
        .fetch_one()
        .await
        .unwrap();
    assert!(free > 2 * disk::AUTO_FLOOR, "{free}");

    let changed = disk::apply_engine_setting(db.store(), DiskFreeMin::Auto)
        .await
        .unwrap();
    assert_eq!(changed, tables);
    shows(ch, &tables, disk::AUTO_FLOOR, "0").await;
    let changed = disk::apply_engine_setting(db.store(), DiskFreeMin::Auto)
        .await
        .unwrap();
    assert!(changed.is_empty(), "{changed:?}");
    ch.query("INSERT INTO grow VALUES (0, 'a')")
        .execute()
        .await
        .unwrap();

    // The value grows past the free space: every record table refuses.
    let grown = free.saturating_mul(2);
    let changed = disk::apply_engine_setting(db.store(), DiskFreeMin::Bytes(grown))
        .await
        .unwrap();
    assert_eq!(changed, tables);
    shows(ch, &tables, grown, "0").await;
    let refused = ch.query("INSERT INTO grow VALUES (2, 'a')").execute().await;
    assert!(refused.is_err(), "an insert below the setting went in");

    disk::apply_engine_setting(db.store(), DiskFreeMin::Percent(20))
        .await
        .unwrap();
    shows(ch, &tables, 0, "0.2").await;

    disk::apply_engine_setting(db.store(), DiskFreeMin::Auto)
        .await
        .unwrap();
    shows(ch, &tables, disk::AUTO_FLOOR, "0").await;
    ch.query("INSERT INTO grow VALUES (4, 'a')")
        .execute()
        .await
        .unwrap();
}
