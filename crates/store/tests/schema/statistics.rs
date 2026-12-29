//! The settings of the statistics tables and of the tables beside them (docs/spec/statistics.md, docs/spec/data.md):
//! what is synced, that no table skips a repeated insert, and where the rows live.

use std::collections::BTreeMap;

use bigbrotr_store::testkit::TempDb;

/// The statistics tables of v0.4 and v0.5. Source of truth: the release lines of docs/spec/statistics.md, from
/// `kind_day` to `coverage_month`, and the two sets of its section "The tables that read authors, the current state
/// and time" without `expiration`.
pub(crate) const STATISTICS: [&str; 22] = [
    "active_authors",
    "author_day",
    "author_kind",
    "author_relay",
    "coverage_month",
    "coverage_span",
    "current",
    "delay_first",
    "deletion",
    "kind_day",
    "list_span",
    "overlap",
    "relay_day",
    "relay_declared",
    "relay_kind_month",
    "relay_lag",
    "relay_removal_month",
    "relay_span",
    "replication",
    "replication_month",
    "seen_only_here",
    "write_relay_span",
];

/// The statistics tables of docs/spec/statistics.md#v08 that no facet fills.
pub(crate) const V08: [&str; 6] = [
    "arrival_spread",
    "deletion_compliance",
    "id_checks",
    "no_holder_left",
    "selective_absence",
    "selective_absence_author",
];

/// The tables of docs/spec/statistics.md#v010, without `relay_reach`, which is a table of v0.5.
pub(crate) const V010: [&str; 7] = [
    "author_counts",
    "rank",
    "rank_edges",
    "rank_runs",
    "zap_invoice",
    "zap_month",
    "zap_signer_month",
];

/// The three of them that no rebuild gives again, each column with its codec: the runs are of the record; the keys and
/// the follows of a run are not, as the next run makes them (docs/spec/data.md#tables).
const RANKING: [(&str, &str); 3] = [
    ("rank", "derived"),
    ("rank_edges", "derived"),
    ("rank_runs", "record"),
];

/// The table of docs/spec/statistics.md#relay-reach, which names one codec per column.
pub(crate) const REACH: &str = "relay_reach";

/// The working tables of the day pass (docs/spec/statistics.md#day-job, #day-tags), of the month step of
/// `selective_absence` and of the ranking (#rank-steps), which each run makes new.
pub(crate) const WORKING: [&str; 15] = [
    "absence_pairs",
    "day_bodies",
    "day_events",
    "day_faults",
    "day_new",
    "day_pairs",
    "day_tags",
    "list_versions",
    "month_bodies",
    "month_events",
    "rank_follows",
    "rank_nodes",
    "rank_scores",
    "rank_seeds",
    "rank_targets",
];

/// The statistics tables of the questions q-108 to q-145 at v0.4, v0.5 and v0.8. Source of truth: the release lines of
/// docs/spec/statistics.md, `seen_day` to `relay_census_day`, `facet_day` and `cited_day`.
pub(crate) const QUESTIONS: [&str; 12] = [
    "author_cohort",
    "author_dist",
    "author_volume_month",
    "cited_day",
    "facet_day",
    "facet_month",
    "holder_month",
    "relay_list_stats",
    "seen_day",
    "relay_first",
    "restricted_served",
    "relay_census_day",
];

/// The tables beside them: the two logs of the closed days, the kind registry, and the working tables of
/// `author_volume_month` and `holder_month` (docs/spec/data.md#small-record, #kind-registry,
/// docs/spec/statistics.md#author-volume-month, #holder-month).
pub(crate) const BESIDE_QUESTIONS: [&str; 5] = [
    "author_month_work",
    "deletion_log",
    "headline_log",
    "holder_groups",
    "kinds",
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

// Property: every statistics table, imports, the logs of the closed days, by_arrival and the plain tables of the record write
// each part synced with its directory; a working table is not synced, nor is kinds, which migrate writes again from its
// file; every statistics table names its codec; and no table remembers its inserts, so none skips a repeated one: no table
// names the window, and the default of the engine for it is 0. Source of truth:
// docs/spec/data.md#equal-rows, docs/spec/statistics.md#sum-once ("no insert token"), the DDL of docs/spec/statistics.md#day-job,
// docs/spec/statistics.md#v08, #v010, #author-volume-month, #relay-first and #holder-month, docs/spec/data.md#transitions, #small-record, #kind-registry and
// #locators, and the policies and the codec rule of
// docs/spec/data.md#engines and #codec-rule.
#[tokio::test]
async fn stats_tables_sync() {
    let db = TempDb::new().await;
    let read = settings(&db).await;
    let of = |table: &str| read.get(table).unwrap().each_ref().map(String::as_str);
    for table in STATISTICS
        .into_iter()
        .chain(QUESTIONS)
        .chain(V08)
        .chain(V010)
    {
        if RANKING.iter().all(|(name, _)| *name != table) {
            assert_eq!(of(table), ["derived", "1", "1", "", "ZSTD(3)"], "{table}");
        }
    }
    for (table, class) in RANKING {
        assert_eq!(of(table), [class, "1", "1", "", ""], "{table}");
    }
    for table in WORKING
        .into_iter()
        .chain(["author_month_work", "holder_groups", "kinds"])
    {
        assert_eq!(of(table), ["derived", "", "", "", ""], "{table}");
    }
    for table in ["by_arrival", REACH] {
        assert_eq!(of(table), ["derived", "1", "1", "", ""], "{table}");
    }
    for table in ["imports", "headline_log", "deletion_log"] {
        assert_eq!(of(table), ["record", "1", "1", "", ""], "{table}");
    }
    for table in ["checks", "rounds", "relay_state_log", "retention"] {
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
        "CREATE TABLE tags_next AS tags SETTINGS min_free_disk_bytes_to_perform_insert = 0",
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
    for table in ["schema_migrations", "events_next", "tags_next", "day_pairs"] {
        assert!(tables.iter().any(|t| t.0 == table), "{table}");
    }
}

// Property: a horizon whose insert goes twice is there twice and is one row of bb.retention, and that of another session is
// a row of its own; a statistics table drops no repeated insert, so the mark of its step is what keeps a sum right.
// Source of truth: docs/spec/data.md#equal-rows, docs/spec/statistics.md#sum-once, and the rows written here.
#[tokio::test]
async fn a_repeated_insert_is_stored() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query("INSERT INTO relays (id, url) VALUES (7, 'wss://seven.example')")
        .execute()
        .await
        .unwrap();
    for session in [9, 9, 10] {
        ch.query(&format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) \
             VALUES (7, toDateTime64('2026-12-21 10:00:00.000', 3, 'UTC'), {session}, 'anon', 1700000000, 1710000000, 3)"
        ))
        .execute()
        .await
        .unwrap();
    }
    let rows: (u64, u64) = ch
        .query("SELECT (SELECT count() FROM retention) AS stored, (SELECT count() FROM bb.retention) AS shown")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, (3, 2));

    for _ in 0..2 {
        ch.query("INSERT INTO author_kind VALUES (unhex(repeat('ab', 32)), 1, 5, 100, 200, 20808)")
            .execute()
            .await
            .unwrap();
    }
    let (n, first_ca, last_ca, first_ins): (u64, u64, u64, u16) = ch
        .query("SELECT n, first_ca, last_ca, first_ins FROM author_kind FINAL")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((n, first_ca, last_ca, first_ins), (10, 100, 200, 20808));
}
