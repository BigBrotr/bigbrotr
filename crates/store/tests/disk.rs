//! The disk thresholds of `disk_free_min` as case tables, and the guards on the free space of a real ClickHouse
//! (docs/spec/flow.md#disk).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_store::disk::{self, DiskFreeMin, Guards, Volume};
use bigbrotr_store::governor::{self as gov, Bulk, Disk, Governor, Live, Signals, State};
use bigbrotr_store::metrics;
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use prometheus_client::registry::Registry;
use tokio::sync::{mpsc, watch};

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
        let g = Guards::from(min, volume);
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
    let g = Guards::from(DiskFreeMin::Bytes(u64::MAX), tb);
    assert_eq!(
        (g.collection, g.history, g.alert),
        (u64::MAX, u64::MAX, u64::MAX)
    );
}

// Property: the `disk` object of the status document carries the three thresholds as byte values, and the used and
// free space of the volume.
// Source of truth: `disk.refuse_bytes`, `disk.collection_stop_bytes` and `disk.history_stop_bytes` of
// docs/spec/flow.md#disk, the 180 GB column of its table.
#[test]
fn status_values() {
    let v = Volume {
        free: 400 * GB,
        total: TB,
    };
    let d = Guards::from(DiskFreeMin::Bytes(180 * GB), v).status(v);
    assert_eq!(
        (
            d.used_bytes,
            d.free_bytes,
            d.refuse_bytes,
            d.collection_stop_bytes,
            d.history_stop_bytes
        ),
        (600 * GB, 400 * GB, 180 * GB, 240 * GB, 300 * GB)
    );
    assert_eq!(d.days_to_history_stop, None);
}

// Property: free space that moves ±5 GB around a guard changes the guard once, not at each tick, and the live state
// with it.
// Source of truth: the resume margin of docs/spec/flow.md#disk (12 GB with 180 GB, more than the 10 GB swing).
#[test]
fn no_flip_at_the_edge() {
    let g = Guards::from(DiskFreeMin::Bytes(180 * GB), Volume::default());
    // (the edge, GB; the state before; the guard after the first dip)
    let cases = [
        (300, State::START, Disk::History),
        (
            240,
            State {
                credit: 0,
                live: Live::SoleClosed,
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
            let next = gov::decide(&s, &now, GB, &g);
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
    let (_ended, ended_rx) = mpsc::channel(1);
    let (_running, running_rx) = watch::channel(None);
    let (epoch_tx, _epoch) = watch::channel(Duration::ZERO);
    let mut g = Governor::new(
        pool.credit(),
        GB,
        min,
        ended_rx,
        running_rx,
        epoch_tx,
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
    let v = disk::volume(db.store()).await.unwrap();
    let free: u64 = ch
        .query("SELECT free_space FROM system.disks WHERE name = 'default'")
        .fetch_one()
        .await
        .unwrap();
    // Other tests write beside this one: within 1 GB.
    assert!(v.free.abs_diff(free) < GB, "{v:?} against {free}");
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
    ch.query(&table("full", free.saturating_mul(2)))
        .execute()
        .await
        .unwrap();
    let refused = ch.query("INSERT INTO full VALUES (1)").execute().await;
    assert!(
        refused.is_err(),
        "an insert with less free space than the setting went in"
    );
}
