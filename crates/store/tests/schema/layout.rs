//! The behaviour of the v0.3 tables that the physical layout settles at the v0.3 close: the relay map and its
//! dictionary (docs/spec/data.md#canonical), and the merge of `samples` (docs/spec/data.md#samples).

use bigbrotr_store::testkit::TempDb;

/// The relays of the fixture, as `sightings` rows name them.
const RELAYS: [u32; 4] = [1, 7, 42, 4_000_000_000];

/// `dictGetOrDefault` over the dictionary of `db` for each relay of `RELAYS`, in that order.
async fn canonical(db: &TempDb) -> Vec<u32> {
    let list = RELAYS.map(|r| r.to_string()).join(", ");
    db.clickhouse()
        .query(&format!(
            "SELECT dictGetOrDefault('{}.canon', 'canonical', toUInt64(relay), relay) \
             FROM (SELECT arrayJoin([{list}]::Array(UInt32)) AS relay)",
            db.name()
        ))
        .fetch_all()
        .await
        .unwrap()
}

// Property: with no relay_canon row every relay is its own canonical relay; one row and a reload map that relay and
// no other; relay_canon is a plain MergeTree, so 4 versions of one address stay 4 rows after OPTIMIZE FINAL, and
// the map is the row of the highest version. Source of truth: docs/spec/data.md#canonical (the identity until aliases
// exist; "4 rows of 4 after OPTIMIZE FINAL") and the rows written here.
#[tokio::test]
async fn canon_identity_when_empty() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    crate::canon_loader(&db).await;
    assert_eq!(canonical(&db).await, RELAYS);

    let reload = format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name());
    ch.query_raw("INSERT INTO relay_canon VALUES (7, 1, 1, now64(3), 'alias-test')")
        .execute()
        .await
        .unwrap();
    ch.query_raw(&reload).execute().await.unwrap();
    assert_eq!(canonical(&db).await, [1, 1, 42, 4_000_000_000]);

    // Versions 2 to 4 of address 42, each its own part; version 4 makes it its own relay again.
    for (canonical, version) in [(1, 2), (7, 3), (42, 4)] {
        ch.query_raw(&format!(
            "INSERT INTO relay_canon VALUES (42, {canonical}, {version}, now64(3), 'operator')"
        ))
        .execute()
        .await
        .unwrap();
    }
    ch.query_raw("INSERT INTO relay_canon VALUES (42, 7, 1, now64(3), 'alias-test')")
        .execute()
        .await
        .unwrap();
    ch.query_raw("OPTIMIZE TABLE relay_canon FINAL")
        .execute()
        .await
        .unwrap();
    let versions: Vec<(u32, u32)> = ch
        .query("SELECT version, canonical FROM relay_canon WHERE relay = 42 ORDER BY version")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(versions, [(1, 7), (2, 1), (3, 7), (4, 42)]);
    ch.query_raw(&reload).execute().await.unwrap();
    assert_eq!(canonical(&db).await, [1, 1, 42, 4_000_000_000]);
}

// Property: a replayed epoch writes the same samples rows again, and the merge keeps one row per (relay, session, id):
// 60 rows inserted twice read 60 with FINAL and 60 after OPTIMIZE FINAL. Source of truth: the rule "a replayed epoch
// writes the same rows, and the merge keeps one" of docs/spec/data.md#samples, and the 60 distinct keys written here.
#[tokio::test]
async fn samples_replay_merges() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    // The 60 rows of one neg session: 20 have ids (known), 20 need ids (announced), 20 held elsewhere, over two
    // asked_at months, so the rows of one key fall in one partition and the keys span two.
    let rows: Vec<String> = (0..60usize)
        .map(|i| {
            let claim = ["known", "announced", "elsewhere"][i / 20];
            let month = if i % 2 == 0 {
                "2026-11-30"
            } else {
                "2026-12-01"
            };
            format!(
                "(42, 9001, unhex('{i:064x}'), 1796774400, 1, '{claim}', 'served', \
                 toDateTime64('{month} 12:00:00.000', 3, 'UTC'), 20796)"
            )
        })
        .collect();
    let insert = format!("INSERT INTO samples VALUES {}", rows.join(", "));
    for _ in 0..2 {
        ch.query_raw(&insert).execute().await.unwrap();
    }
    let count = |sql: &'static str| async move { ch.query(sql).fetch_one::<u64>().await.unwrap() };
    assert_eq!(count("SELECT count() FROM samples").await, 120);
    assert_eq!(count("SELECT count() FROM samples FINAL").await, 60);
    let partitions = count(
        "SELECT uniqExact(partition) FROM system.parts \
         WHERE database = currentDatabase() AND table = 'samples' AND active",
    );
    assert_eq!(partitions.await, 2);
    ch.query_raw("OPTIMIZE TABLE samples FINAL")
        .execute()
        .await
        .unwrap();
    assert_eq!(count("SELECT count() FROM samples").await, 60);
    assert_eq!(
        count("SELECT uniqExact(relay, session, id) FROM samples").await,
        60
    );
}
