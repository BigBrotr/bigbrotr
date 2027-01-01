//! What collect reads of the record at its start and at its ticks, as the ClickHouse user `collect`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::policy::Removed;
use bigbrotr_core::{EventId, PubKey, RelayId, clock};
use bigbrotr_store::testkit::TempDb;

/// 2026-12-09 00:00:00 UTC, in ms.
const AT: i64 = 1_796_774_400_000;

// Property: `pruned_partitions` names the months that a prune by whole months, by provenance or by `keep` took, and the
// partition below which one by kind took events: that of its `before`, or, with none, the month after the one in which it
// began. A prune by author, by id, of an import or to a level names none. Read as the user `collect`. Source of truth:
// docs/spec/data.md#small-record (the `arg` of each form) and #presence ("Removed data").
#[tokio::test]
async fn pruned_partitions_by_form() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let none = collect.pruned_partitions().await.unwrap();
    assert_eq!((none.0.len(), none.1), (0, 0));
    let write = async |rows: &[(u64, &str, &str)]| {
        for (id, what, arg) in rows {
            db.clickhouse()
                .query_raw(&format!(
                    "INSERT INTO prune_log (id, at, what, arg, state, updated) \
                     VALUES ({id}, fromUnixTimestamp64Milli({AT}), '{what}', '{arg}', 'done', now64(3))"
                ))
                .execute()
                .await
                .unwrap();
        }
    };
    let author = format!("\"{}\"", "ab".repeat(32));
    write(&[
        (1, "months", "[202601,202602]"),
        (2, "provenance", "[202605]"),
        (3, "keep", "[0,202601]"),
        (4, "author", &author),
        (5, "level", r#"{"kinds":[1],"to":"meta"}"#),
        (6, "kind", r#"{"kinds":[7],"before":202604}"#),
    ])
    .await;
    let (months, below) = collect.pruned_partitions().await.unwrap();
    assert_eq!(
        BTreeSet::from_iter(months),
        BTreeSet::from([0, 202_601, 202_602, 202_605])
    );
    assert_eq!(below, 202_604);
    write(&[(7, "kind", r#"{"kinds":[7]}"#)]).await;
    assert_eq!(collect.pruned_partitions().await.unwrap().1, 202_701);
}

// Property: `removed` names what a prune by author took, up to the second of the newest one, and what one by id took, of a
// row in each state; no other form names an event. Read as the user `collect`. Source of truth: the rows written here;
// docs/spec/data.md#small-record (the `arg` of each form) and #stays-removed.
#[tokio::test]
async fn removed_by_name() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    assert!(collect.removed().await.unwrap().is_empty());
    let hex = |n: u8| hex::encode([n; 32]);
    let author = |n: u8| format!("\"{}\"", hex(n));
    for (id, later_s, what, arg, state) in [
        (1, 50, "author", author(1), "done"),
        (2, 10, "author", author(1), "done"),
        (3, 0, "author", author(2), "running"),
        (4, 0, "id", format!("[{}]", author(3)), "done"),
        (5, 0, "id", format!("[{}]", author(4)), "running"),
        (6, 0, "months", "[202601]".to_owned(), "done"),
        (7, 0, "kind", r#"{"kinds":[7]}"#.to_owned(), "done"),
    ] {
        db.clickhouse()
            .query_raw(&format!(
                "INSERT INTO prune_log (id, at, what, arg, state, updated) VALUES \
                 ({id}, fromUnixTimestamp64Milli({AT} + 1000 * {later_s}), '{what}', '{arg}', '{state}', now64(3))"
            ))
            .execute()
            .await
            .unwrap();
    }
    let at = u64::try_from(AT / 1_000).unwrap();
    let want = Removed {
        authors: HashMap::from([(PubKey([1; 32]), at + 50), (PubKey([2; 32]), at)]),
        ids: HashSet::from([EventId([3; 32]), EventId([4; 32])]),
    };
    assert_eq!(collect.removed().await.unwrap(), want);
}

// Property: what a relay sends live in a day is the mean of its live readings of the 7 days before its last end. A reading
// of history, or less than an hour of live, gives no number. The events of the last 24 hours are those of the live readings
// in them, of one that began before them its share by time. Source of truth: the rows, by hand.
#[tokio::test]
async fn what_a_relay_gives_live() {
    let db = TempDb::without_fsync().await;
    let now_s = clock::now_ms() / 1_000;
    // (relay, method, from and to in minutes before now, bytes)
    for (relay, method, from, to, bytes) in [
        (1, "live", 30 * 60, 6 * 60, 2_400),
        (1, "live", 6 * 60, 0, 1_200),
        // 9 days before the last end of the relay.
        (1, "live", 240 * 60, 216 * 60, 9_000_000),
        (2, "live", 30 * 60, 6 * 60, 2_400),
        (3, "live", 30, 0, 1_000),
        (4, "req", 30 * 60, 6 * 60, 2_400),
    ] {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO readings (relay_url_id, started_at, ended_at, looks_at, with_login, kinds, outcome, bytes_received, events_received) VALUES \
                 ({relay}, {}, {}, '{method}', false, [(0, 65535)], 'complete', {bytes}, {bytes})",
                now_s - from * 60,
                now_s - to * 60
            ))
            .execute()
            .await
            .unwrap();
    }
    let collect = db.store_as("collect").await;
    let days = collect.live_day_bytes().await.unwrap();
    assert_eq!(
        days,
        HashMap::from([(RelayId(1), 2_880), (RelayId(2), 2_400)])
    );
    let events = collect.gave_last_day().await.unwrap();
    let mut events: Vec<(u32, u64)> = events.into_iter().map(|(r, n)| (r.0, n)).collect();
    events.sort_unstable();
    let relays: Vec<u32> = events.iter().map(|(relay, _)| *relay).collect();
    assert_eq!(relays, [1, 2, 3]);
    // the clock goes on between the rows and the read
    for ((_, n), want) in events.iter().zip([3_000, 1_800, 1_000]) {
        assert!((want - 10..=want).contains(n), "{events:?}");
    }
}
