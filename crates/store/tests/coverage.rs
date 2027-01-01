//! What collect reads of the record at its start and at its ticks, as the ClickHouse user `collect`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;

use bigbrotr_core::{RelayId, clock};
use bigbrotr_store::testkit::TempDb;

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
        (4, "past", 30 * 60, 6 * 60, 2_400),
    ] {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO readings (relay_url_id, started_at, ended_at, looks_at, with_auth, kinds, outcome, bytes_received, events_received) VALUES \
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
