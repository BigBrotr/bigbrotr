//! The settings of the statistics tables and of the tables beside them (docs/spec/statistics.md, docs/spec/data.md):
//! what is synced, that no table skips a repeated insert, and where the rows live.

use std::collections::BTreeMap;

use bigbrotr_store::testkit::TempDb;

/// The tables that the job of a day fills.
pub(crate) const STATISTICS: [&str; 6] = [
    "author_counts",
    "author_kind",
    "current",
    "deletion",
    "list_span",
    "write_relay_span",
];

/// The three of the ranking, each column with its codec: the runs are of the record; the keys and the follows of a run are
/// not, as the next run makes them.
pub(crate) const RANKING: [(&str, &str); 3] = [
    ("rank", "derived"),
    ("rank_edges", "derived"),
    ("rank_runs", "record"),
];

/// The working tables of the day pass and of the ranking, which each run makes new.
pub(crate) const WORKING: [&str; 10] = [
    "day_bodies",
    "day_events",
    "day_faults",
    "day_new",
    "list_versions",
    "rank_follows",
    "rank_nodes",
    "rank_scores",
    "rank_seeds",
    "rank_targets",
];

/// Table name to its storage policy, then its values of `fsync_after_insert`, `fsync_part_directory`,
/// `non_replicated_deduplication_window` and `default_compression_codec`, as `system.tables` shows them; empty when
/// the table does not name one.
async fn settings(db: &TempDb) -> BTreeMap<String, [String; 5]> {
    let rows: Vec<(String, String, String, String, String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, storage_policy, extract(engine_full, 'fsync_after_insert = (\\\\d+)'), \
                    extract(engine_full, 'fsync_part_directory = (\\\\d+)'), \
                    extract(engine_full, 'non_replicated_deduplication_window = (\\\\d+)'), \
                    extract(engine_full, 'default_compression_codec = .([^,]+).(,|$)') \
             FROM system.tables WHERE database = currentDatabase()",
        )
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(|(name, policy, insert, directory, window, codec)| {
            (name, [policy, insert, directory, window, codec])
        })
        .collect()
}

// Property: every table that a job fills, imports, by_arrival and the plain tables of the record write each part synced with
// its directory; a working table is not synced, nor is kinds, which migrate writes again from its file; every table that a day
// fills names its codec; and no table remembers its inserts, so none skips a repeated one: no table names the window, and
// the default of the engine for it is 0. Source of truth: the settings as `system.tables` shows them.
#[tokio::test]
async fn stats_tables_sync() {
    let db = TempDb::new().await;
    let read = settings(&db).await;
    let of = |table: &str| read.get(table).unwrap().each_ref().map(String::as_str);
    for table in STATISTICS {
        assert_eq!(of(table), ["derived", "1", "1", "", "ZSTD(3)"], "{table}");
    }
    for (table, class) in RANKING {
        assert_eq!(of(table), [class, "1", "1", "", ""], "{table}");
    }
    for table in WORKING.into_iter().chain(["kinds"]) {
        assert_eq!(of(table), ["derived", "", "", "", ""], "{table}");
    }
    assert_eq!(of("by_arrival"), ["derived", "1", "1", "", ""]);
    for table in [
        "imports",
        "checks",
        "rounds",
        "relay_state_log",
        "copy_changes",
        "readings",
    ] {
        assert_eq!(of(table), ["record", "1", "1", "", ""], "{table}");
    }
    let remember: Vec<&String> = read
        .iter()
        .filter(|(_, of)| !of[3].is_empty())
        .map(|(t, _)| t)
        .collect();
    assert_eq!(remember, [""; 0]);
    let default: String = db
        .clickhouse()
        .query(
            "SELECT value FROM system.merge_tree_settings WHERE name = 'non_replicated_deduplication_window'",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(default, "0");
}

// Property: ClickHouse syncs each part that a merge or a mutation makes, whatever its size, in every table, the ledger
// and the copies that a job makes too. Source of truth: docs/spec/flow.md#one-sync, and the settings as `system.tables`
// shows them.
#[tokio::test]
async fn each_merge_is_synced() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    for copy in [
        "CREATE TABLE events_next AS events",
        "CREATE TABLE lists_next AS lists SETTINGS min_free_disk_bytes_to_perform_insert = 0",
    ] {
        ch.query(copy).execute().await.unwrap();
    }
    let tables: Vec<(String, bool)> = ch
        .query(
            "SELECT name, match(engine_full, 'min_rows_to_fsync_after_merge = 1(,|$)') FROM system.tables \
             WHERE database = currentDatabase() AND endsWith(engine, 'MergeTree') ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let without: Vec<&String> = tables.iter().filter(|t| !t.1).map(|t| &t.0).collect();
    assert_eq!(without, [""; 0]);
    for table in ["schema_migrations", "events_next", "lists_next", "day_new"] {
        assert!(tables.iter().any(|t| t.0 == table), "{table}");
    }
}

// Property: a statistics table drops no repeated insert, so the mark of its step is what keeps a sum right. Source of
// truth: docs/spec/statistics.md#sum-once, and the rows written here.
#[tokio::test]
async fn a_repeated_insert_is_stored() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    for _ in 0..2 {
        ch.query("INSERT INTO author_kind VALUES (unhex(repeat('ab', 32)), 1, 5, 100, 200, 20808)")
            .execute()
            .await
            .unwrap();
    }
    let (n, first_ca, last_ca, first_insert_day): (u64, u64, u64, u16) = ch
        .query("SELECT n, first_ca, last_ca, first_insert_day FROM author_kind FINAL")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        (n, first_ca, last_ca, first_insert_day),
        (10, 100, 200, 20808)
    );
}
