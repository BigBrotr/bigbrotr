//! Two rules of the model hold on real rows: `src` in the key of `sightings`, and the relay map at read time. And each
//! table has a word in the specification.

use std::collections::BTreeSet;

use bigbrotr_store::testkit::TempDb;

// Property: `src` is in the key of `sightings`: rows of src 0 and src 7 on one key stay two rows after OPTIMIZE FINAL,
// each with the minimum first_seen of its own src, and one DELETE WHERE src = 7 removes only the rows of 7.
// Source of truth: the four rows written here, and the rule of docs/spec/data.md#sightings.
#[tokio::test]
async fn src_rows_stay_apart() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    const AT: i64 = 1_796_774_400_000;
    // Each insert is a part of its own; the earliest time of src 0 comes second, the one of src 7 first.
    for (src, ms) in [(0, 5_000), (7, 3_000), (0, 4_000), (7, 6_000)] {
        ch.query_raw(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES \
             (1796774400, unhex(repeat('ab', 32)), 42, 'req', {src}, fromUnixTimestamp64Milli(toInt64({}), 'UTC'), \
              20796, 1)",
            AT + ms
        ))
        .execute()
        .await
        .unwrap();
    }
    ch.query_raw("OPTIMIZE TABLE sightings FINAL")
        .execute()
        .await
        .unwrap();
    let rows = || async {
        ch.query("SELECT src, toUnixTimestamp64Milli(first_seen) FROM sightings ORDER BY src")
            .fetch_all::<(u16, i64)>()
            .await
            .unwrap()
    };
    assert_eq!(rows().await, [(0, AT + 4_000), (7, AT + 3_000)]);

    ch.query_raw("DELETE FROM sightings WHERE src = 7")
        .execute()
        .await
        .unwrap();
    assert_eq!(rows().await, [(0, AT + 4_000)]);
}

/// The relay map of the fixture: (address, canonical relay, map version). Address 13 changed its canonical relay at
/// version 2, so the map is the row of the highest version.
const MAP: [(u32, u32, u32); 4] = [(11, 1, 1), (12, 2, 1), (13, 3, 1), (13, 1, 2)];

// Property: the pair count from the address rows through dictGetOrDefault over the relay map equals the count from
// the merged rows, one row per canonical relay (docs/spec/data.md#canonical, the store-level gate of v0.2).
// Source of truth: the merged pairs computed here from the fixture and the map. The map table and the dictionary are
// the migrated ones.
#[tokio::test]
async fn canon_map_equals_merged() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let canonical = |relay: u32| {
        MAP.iter()
            .filter(|(a, _, _)| *a == relay)
            .max_by_key(|(_, _, v)| *v)
            .map_or(relay, |(_, c, _)| *c)
    };
    // 20 ids on 3 relays and 3 aliased addresses: an alias often has an id of its canonical relay, sometimes one
    // that the canonical relay lacks.
    let addresses: BTreeSet<(u32, u32)> = (0..20u32)
        .flat_map(|id| {
            [1, 2, 3, 11, 12, 13]
                .into_iter()
                .filter(move |r| (id + r) % 3 != 0)
                .map(move |r| (id, r))
        })
        .collect();
    let merged: BTreeSet<(u32, u32)> = addresses
        .iter()
        .map(|&(id, r)| (id, canonical(r)))
        .collect();
    let own: BTreeSet<&(u32, u32)> = addresses.iter().filter(|(_, r)| *r < 10).collect();
    assert!(addresses.len() > merged.len() && merged.len() > own.len());

    let row = |(id, relay): &(u32, u32)| {
        format!(
            "(1796774400, unhex('{id:064x}'), {relay}, 'req', 0, '2026-12-09 00:00:00', 20796, 1)"
        )
    };
    let values = |set: &BTreeSet<(u32, u32)>| set.iter().map(row).collect::<Vec<_>>().join(", ");
    ch.query_raw("CREATE TABLE merged AS sightings")
        .execute()
        .await
        .unwrap();
    for (table, set) in [("sightings", &addresses), ("merged", &merged)] {
        ch.query_raw(&format!(
            "INSERT INTO {table} (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            values(set)
        ))
        .execute()
        .await
        .unwrap();
    }

    // The migrated map table and dictionary, loaded as canon_loader.
    crate::canon_loader(&db).await;
    let map: Vec<String> = MAP
        .iter()
        .map(|(a, c, v)| format!("({a}, {c}, {v}, now64(3), 'alias-test')"))
        .collect();
    ch.query_raw(&format!(
        "INSERT INTO relay_canon VALUES {}",
        map.join(", ")
    ))
    .execute()
    .await
    .unwrap();
    let name = db.name();
    ch.query_raw(&format!("SYSTEM RELOAD DICTIONARY {name}.canon"))
        .execute()
        .await
        .unwrap();

    let through_map: u64 = ch
        .query(&format!(
            "SELECT count() FROM (SELECT DISTINCT id, \
               dictGetOrDefault('{name}.canon', 'canonical', toUInt64(relay), relay) FROM sightings)"
        ))
        .fetch_one()
        .await
        .unwrap();
    let from_merged: u64 = ch
        .query("SELECT count() FROM (SELECT DISTINCT id, relay FROM merged)")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(from_merged, u64::try_from(merged.len()).unwrap());
    assert_eq!(through_map, from_merged);
}

// Property: each table and sequence that the files of the two engines make is named in docs/spec/data.md or
// docs/spec/statistics.md. Source of truth: the names after CREATE in the files.
#[test]
fn each_table_has_a_text() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../");
    let read = |path: &str| std::fs::read_to_string(format!("{root}{path}")).unwrap();
    let texts = read("docs/spec/data.md") + &read("docs/spec/statistics.md");
    let words: BTreeSet<&str> = texts
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .collect();
    let mut found = 0;
    for file in [
        "clickhouse/0001_record.sql",
        "clickhouse/statistics.sql",
        "postgres/0001_record.sql",
    ] {
        for line in read(&format!("migrations/{file}")).lines() {
            let Some(made) = line.strip_prefix("CREATE ") else {
                continue;
            };
            let made = made.trim_start_matches("UNLOGGED ");
            let Some(name) = ["TABLE ", "SEQUENCE "]
                .iter()
                .find_map(|kind| made.strip_prefix(kind))
            else {
                continue;
            };
            let name = name.trim_start_matches("IF NOT EXISTS ");
            let name = name.split([' ', '(', ';']).next().unwrap();
            assert!(words.contains(name), "{name}: no word in the specification");
            found += 1;
        }
    }
    assert!(found > 100, "{found} objects read");
}
