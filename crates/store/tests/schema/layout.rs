//! The relay map: the whole relay of a URL, as the dictionary `relay_of_url_now` gives it to a read.

use bigbrotr_store::testkit::TempDb;

/// Some addresses, as the rows of the record name them.
const RELAYS: [u32; 4] = [1, 7, 42, 4_000_000_000];

/// `dictGetOrDefault` over the dictionary of `db` for each relay of `RELAYS`, in that order.
async fn relay_ids(db: &TempDb) -> Vec<u32> {
    let list = RELAYS.map(|r| r.to_string()).join(", ");
    db.clickhouse()
        .query(&format!(
            "SELECT dictGetOrDefault('{}.relay_of_url_now', 'relay_id', toUInt64(url), url) \
             FROM (SELECT arrayJoin([{list}]::Array(UInt32)) AS url)",
            db.name()
        ))
        .fetch_all()
        .await
        .unwrap()
}

// Property: with no relay_of_url row every URL is a relay of its own; one row and a reload map that relay and
// no other; relay_of_url is a plain MergeTree, so 4 versions of one address stay 4 rows after OPTIMIZE FINAL, and
// the map is the row of the highest version. Source of truth: docs/spec/data.md#canonical (the identity until aliases
// exist; "4 rows of 4 after OPTIMIZE FINAL") and the rows written here.
#[tokio::test]
async fn a_url_without_a_row_is_a_relay_of_its_own() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    crate::canon_loader(&db).await;
    assert_eq!(relay_ids(&db).await, RELAYS);

    let reload = format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name());
    ch.query_raw("INSERT INTO relay_of_url VALUES (7, 1, 1, now64(3), 'alias-test')")
        .execute()
        .await
        .unwrap();
    ch.query_raw(&reload).execute().await.unwrap();
    assert_eq!(relay_ids(&db).await, [1, 1, 42, 4_000_000_000]);

    // Versions 2 to 4 of address 42, each its own part; version 4 makes it its own relay again.
    for (relay_id, version) in [(1, 2), (7, 3), (42, 4)] {
        ch.query_raw(&format!(
            "INSERT INTO relay_of_url VALUES (42, {relay_id}, {version}, now64(3), 'operator')"
        ))
        .execute()
        .await
        .unwrap();
    }
    ch.query_raw("INSERT INTO relay_of_url VALUES (42, 7, 1, now64(3), 'alias-test')")
        .execute()
        .await
        .unwrap();
    ch.query_raw("OPTIMIZE TABLE relay_of_url FINAL")
        .execute()
        .await
        .unwrap();
    let versions: Vec<(u32, u32)> = ch
        .query(
            "SELECT version, relay_id FROM relay_of_url WHERE relay_url_id = 42 ORDER BY version",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(versions, [(1, 7), (2, 1), (3, 7), (4, 42)]);
    ch.query_raw(&reload).execute().await.unwrap();
    assert_eq!(relay_ids(&db).await, [1, 1, 42, 4_000_000_000]);
}
