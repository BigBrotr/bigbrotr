//! The views of the questions q-108 to q-145 (docs/spec/statistics.md#view-names, #summary-views), read as the readers
//! read them. The rows of the tables are written here by hand, and so are the rows expected of a view.

use bigbrotr_store::testkit::TempDb;

use crate::statistics_views::{done, in_order, run};

/// 2026-11-03, 2026-11-04 and 2026-11-05.
const D1: u16 = 20_760;
const D2: u16 = 20_761;
const D3: u16 = 20_762;

/// The views of this file, each with an order that no two of its rows share.
const VIEWS: [(&str, &str); 16] = [
    ("author_cohort", "class, month, key"),
    ("author_dist", "metric, value_min, insert_month"),
    ("author_relay", "pubkey_prefix, relay"),
    (
        "author_volume_month",
        "month, scope, kind, nip, family, events_min NULLS FIRST",
    ),
    ("cited_day", "insert_day, reference, authors DESC, id"),
    ("deletion_log", "insert_day"),
    ("facet_day", "facet, day, value"),
    ("facet_month", "facet, month, kind, value"),
    ("headline_log", "name, start, insert_day"),
    ("holder_month", "month, dim, position, key"),
    ("kind_day", "day, kind"),
    ("overlap", "month, relay_a, relay_b"),
    ("relay_cover", "month, position"),
    ("relay_list_stats", "class, key"),
    ("replication_summary", "month, kind"),
    ("seen_day", "insert_day, month"),
];

/// The tables that these views read, whose parts no merge of the test may join.
const TABLES: [&str; 13] = [
    "author_cohort",
    "author_dist",
    "author_relay",
    "author_volume_month",
    "cited_day",
    "deletion_log",
    "facet_day",
    "facet_month",
    "headline_log",
    "holder_month",
    "kind_day",
    "relay_list_stats",
    "seen_day",
];

async fn database() -> TempDb {
    let db = TempDb::with_views().await;
    crate::canon_loader(&db).await;
    for table in TABLES {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    run(
        &db,
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'wss://b.example', 'clearnet', 2), (3, 'wss://c.example', 'tor', 3)",
    )
    .await;
    run(&db, "INSERT INTO hosts VALUES (1, 'a.example', 'clearnet')").await;
    db
}

async fn read(db: &TempDb, view: &str) -> Vec<String> {
    let order = VIEWS.iter().find(|(v, _)| *v == view).unwrap().1;
    in_order(db, view, order).await
}

/// The rows of `view` with `column = 'value'`, read by that filter and with every expression compiled, as the engine does
/// for a statement that it saw three times. A compiled shift by 64 gives 0 in the rows that the processor takes four at a
/// time, and every bit in the one to three rows after them: so the filter leaves fewer than four rows.
async fn compiled(db: &TempDb, view: &str, column: &str, value: &str) -> Vec<String> {
    let order = VIEWS.iter().find(|(v, _)| *v == view).unwrap().1;
    let sql = format!(
        "SELECT replaceAll(formatRowNoNewline('TSV', *), '\t', ' ') \
         FROM (SELECT * FROM bb.{view} WHERE {column} = '{value}' ORDER BY {order}) \
         SETTINGS min_count_to_compile_expression = 0"
    );
    crate::fixture::rows(db, &sql).await
}

async fn insert(db: &TempDb, table: &str, inserts: &[String]) {
    for rows in inserts {
        run(db, &format!("INSERT INTO {table} VALUES {rows}")).await;
    }
}

// Property: a view of an empty table has no row, never a row of zeros, also with a checkpoint. Source of truth:
// docs/spec/statistics.md#reads and the empty tables of a new database.
#[tokio::test]
async fn question_views_of_empty_tables() {
    let db = database().await;
    for (view, _) in VIEWS {
        assert_eq!(read(&db, view).await, [""; 0], "{view}");
    }
    for table in TABLES.into_iter().chain(["replication"]) {
        done(&db, table, D1).await;
    }
    for (view, _) in VIEWS {
        assert_eq!(read(&db, view).await, [""; 0], "{view} with a checkpoint");
    }
}

// Property: a view of a table with `ins` in its key gives one row per key with the sum of its insert days up to as_of: a
// row written twice counts once, and a day after the checkpoint is not in. A view of a monthly or a whole table adds the
// rows of the slices and the chunks of its run. A bucket is its two bounds, up to 2^64 - 1; the marker of a table is NULL;
// a relay is its URL and a host its name, its id while the registry does not name it. Source of truth: the rows written
// here, summed by hand; the tables of docs/spec/statistics.md from #seen-day to #relay-list-stats, and #view-names.
#[tokio::test]
async fn v04_question_views_exact() {
    let db = database().await;
    let twice = format!("({D2}, '2026-11-01', 2, 20, 3)");
    insert(
        &db,
        "seen_day",
        &[
            format!("({D1}, '2026-11-01', 5, 500, 9), ({D1}, '1970-01-01', 1, 0, 0), ({D3}, '2026-11-01', 7, 7, 7)"),
            twice.clone(),
            twice,
        ],
    )
    .await;
    assert_eq!(read(&db, "seen_day").await, [""; 0], "no checkpoint");
    done(&db, "seen_day", D2).await;
    assert_eq!(
        read(&db, "seen_day").await,
        [
            "2026-11-03 1970-01-01 1 0 0 2026-11-04",
            "2026-11-03 2026-11-01 5 500 9 2026-11-04",
            "2026-11-04 2026-11-01 2 20 3 2026-11-04",
        ]
    );

    let twice = format!("('hour', '2026-11-01', 1, '167', {D2}, 3)");
    insert(
        &db,
        "facet_month",
        &[
            format!(
                "('size', '2026-11-01', 1, '0', {D1}, 3), ('size', '2026-11-01', 1, '1', {D1}, 1), \
                 ('size', '2026-11-01', 1, '32', {D1}, 1), ('size', '2040-01-01', 1, '10', {D1}, 4), \
                 ('hour', '2026-11-01', 1, '167', {D1}, 2), ('hour', '2026-11-01', 7, '167', {D1}, 1), \
                 ('hour', '2026-11-01', 1, '167', {D3}, 50), ('tag', '2026-11-01', 1, 'a\\tb\\'c', {D1}, 4), \
                 ('tag', '2026-11-01', 1, '', {D1}, 7), ('tag', '2026-11-01', 1, '', {D2}, 1)"
            ),
            twice.clone(),
            twice,
        ],
    )
    .await;
    done(&db, "facet_month", D2).await;
    assert_eq!(
        read(&db, "facet_month").await,
        [
            r"hour 2026-11-01 1 167 \N \N 5 5 2026-11-04",
            r"hour 2026-11-01 7 167 \N \N 1 1 2026-11-04",
            "size 2026-11-01 1 0 0 0 3 3 2026-11-04",
            "size 2026-11-01 1 1 1 1 1 1 2026-11-04",
            "size 2026-11-01 1 32 2147483648 4294967295 1 1 2026-11-04",
            "size 2040-01-01 1 10 512 1023 4 4 2026-11-04",
            r"tag 2026-11-01 1 a\tb\'c \N \N 4 4 2026-11-04",
            r"tag 2026-11-01 1 \N \N \N \N 8 2026-11-04",
        ]
    );
    let empty = compiled(&db, "facet_month", "value", "0").await;
    assert_eq!(empty, ["size 2026-11-01 1 0 0 0 3 3 2026-11-04"]);

    insert(
        &db,
        "author_volume_month",
        &[
            format!(
                "('2026-11-01', 'all', 0, '', 0, 2, 9, 2, [6, 3], {D2}), ('2026-11-01', 'all', 0, '', 3, 1, 6, 1, [], {D2}), \
                 ('2026-11-01', 'family', 0, 'note', 0, 1, 3, 1, [3], {D2}), ('2026-11-01', 'nip', 0, '', 0, 1, 1, 0, [1], {D2}), \
                 ('2026-11-01', 'nip', 0, '10', 64, 1, 18446744073709551615, 1, [], {D2}), \
                 ('2026-12-01', 'kind', 7, '', 0, 1001, 11101, 0, arrayMap(x -> toUInt64(multiIf(x < 10, 1000, x < 101, 2, 1)), range(1001)), {D3})"
            ),
            format!(
                "('2026-11-01', 'all', 0, '', 0, 1, 1, 1, [1], {D2}), ('2026-11-01', 'all', 0, '', 1, 1, 1, 1, [], {D2})"
            ),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "author_volume_month").await,
        [
            r"2026-11-01 all \N \N \N \N \N 3 10 3 10 10 10 2026-11-04",
            r"2026-11-01 all \N \N \N 1 1 1 1 1 \N \N \N 2026-11-04",
            r"2026-11-01 all \N \N \N 4 7 1 6 1 \N \N \N 2026-11-04",
            r"2026-11-01 family \N \N note \N \N 1 3 1 3 3 3 2026-11-04",
            r"2026-11-01 nip \N 10 \N 9223372036854775808 18446744073709551615 1 18446744073709551615 1 \N \N \N 2026-11-04",
            r"2026-11-01 nip \N \N \N \N \N 1 1 0 1 1 1 2026-11-04",
            r"2026-12-01 kind 7 \N \N \N \N 1001 11101 0 10000 10180 11081 2026-11-05",
        ]
    );

    insert(
        &db,
        "author_cohort",
        &[
            format!("('cohort', '2026-11-01', '2026-10', 3, {D2}), ('flow', '2026-11-01', 'left', 1, {D2})"),
            format!("('cohort', '2026-11-01', '2026-10', 4, {D2})"),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "author_cohort").await,
        [
            "cohort 2026-11-01 2026-10 7 2026-11-04",
            "flow 2026-11-01 left 1 2026-11-04",
        ]
    );

    insert(
        &db,
        "author_dist",
        &[
            format!(
                "('events', 1, 5, {D2}), ('events', 2, 1, {D2}), ('events', 64, 1, {D2}), ('kinds', 1, 5, {D2}), \
                 ('kinds', 50, 1, {D2}), ('lifetime', 0, 5, {D2}), ('lifetime', 64, 1, {D2}), \
                 ('first_ins', 202611, 7, {D2}), ('one_time_keys', 0, 9, {D2}), ('seen_on_relays', 50, 2, {D2}), \
                 ('seen_on_relays', 100, 1, {D2}), ('followers', 0, 4, {D2}), ('followers', 3, 2, {D2}), \
                 ('follows', 16, 1, {D2}), ('muted_by', 1, 3, {D2}), ('reports_recd', 0, 6, {D2}), \
                 ('mutual', 0, 9, {D2}), ('mutual', 1, 2, {D2}), ('list_age', 2, 1, {D2}), ('list_age', 50, 1, {D2}), \
                 ('list_age', 100, 1, {D2})"
            ),
            format!("('events', 1, 2, {D2}), ('one_time_keys', 0, 1, {D2})"),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "author_dist").await,
        [
            r"events 1 1 \N 7 2026-11-04",
            r"events 2 3 \N 1 2026-11-04",
            r"events 9223372036854775808 18446744073709551615 \N 1 2026-11-04",
            r"first_ins \N \N 2026-11-01 7 2026-11-04",
            r"followers 0 0 \N 4 2026-11-04",
            r"followers 4 7 \N 2 2026-11-04",
            r"follows 32768 65535 \N 1 2026-11-04",
            r"kinds 1 1 \N 5 2026-11-04",
            r"kinds 50 \N \N 1 2026-11-04",
            r"lifetime 0 0 \N 5 2026-11-04",
            r"lifetime 9223372036854775808 18446744073709551615 \N 1 2026-11-04",
            r"list_age 2 2 \N 1 2026-11-04",
            r"list_age 50 50 \N 1 2026-11-04",
            r"list_age 100 100 \N 1 2026-11-04",
            r"muted_by 1 1 \N 3 2026-11-04",
            r"mutual 0 0 \N 9 2026-11-04",
            r"mutual 1 1 \N 2 2026-11-04",
            r"one_time_keys \N \N \N 10 2026-11-04",
            r"reports_recd 0 0 \N 6 2026-11-04",
            r"seen_on_relays 50 50 \N 2 2026-11-04",
            r"seen_on_relays 100 \N \N 1 2026-11-04",
        ]
    );
    for metric in ["lifetime", "followers", "reports_recd"] {
        let rows = compiled(&db, "author_dist", "metric", metric).await;
        assert!(rows.len() < 4, "{rows:?}");
        assert!(rows[0].starts_with(&format!("{metric} 0 0 ")), "{rows:?}");
    }

    insert(
        &db,
        "holder_month",
        &[
            format!(
                "('2026-11-01', 'rank', '3', 1, 9, 0, 0, {D2}), ('2026-11-01', 'cover', '3', 1, 5, 4, 0, {D2}), \
                 ('2026-11-01', 'no_other_host', '1', 0, 2, 1, 1, {D2}), ('2026-11-01', 'no_other_host', '2', 0, 1, 0, 1, {D2}), \
                 ('2026-11-01', 'no_other_network', 'tor', 0, 3, 3, 2, {D2}), \
                 ('2026-11-01', 'no_other_operator', 'relay:3', 0, 1, 1, 1, {D2}), \
                 ('2026-11-01', 'no_other_asn', 'cdn:edge', 0, 2, 0, 0, {D2})"
            ),
            format!(
                "('2026-11-01', 'cover', '3', 1, 3, 1, 2, {D2}), ('2026-11-01', 'no_other_network', 'tor', 0, 1, 0, 1, {D2})"
            ),
        ],
    )
    .await;
    let none = r"\N \N \N \N 2026-11-04";
    assert_eq!(
        read(&db, "holder_month").await,
        [
            format!("2026-11-01 cover wss://c.example 1 8 5 2 {none}"),
            format!(r"2026-11-01 no_other_asn cdn:edge \N 2 0 0 {none}"),
            format!(r"2026-11-01 no_other_host 2 \N 1 0 1 {none}"),
            format!(r"2026-11-01 no_other_host a.example \N 2 1 1 {none}"),
            format!(r"2026-11-01 no_other_network tor \N 4 3 3 {none}"),
            format!(r"2026-11-01 no_other_operator wss://c.example \N 1 1 1 {none}"),
            format!(r"2026-11-01 rank wss://c.example 1 9 \N \N {none}"),
        ]
    );

    insert(
        &db,
        "relay_list_stats",
        &[
            format!(
                "('relay', '2', 4, 5, 3, 0, {D2}), ('size', '2', 6, 0, 0, 0, {D2}), ('age', '0', 6, 0, 0, 0, {D2}), \
                 ('known', 'not_known', 1, 0, 0, 0, {D2}), ('active', 'not_listed', 8, 0, 0, 0, {D2})"
            ),
            format!("('relay', '2', 1, 1, 0, 1, {D2})"),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "relay_list_stats").await,
        [
            "relay wss://b.example 5 6 3 1 2026-11-04",
            r"size 2 6 \N \N \N 2026-11-04",
            r"age 0 6 \N \N \N 2026-11-04",
            r"known not_known 1 0 \N \N 2026-11-04",
            r"active not_listed 8 \N \N \N 2026-11-04",
        ]
    );

    insert(
        &db,
        "headline_log",
        &[
            "('2026-11-03', 'events_total', '1970-01-01', 10, 0, 0, 0, '2026-11-04 00:20:00.000')".to_owned(),
            "('2026-11-03', 'events_total', '1970-01-01', 12, 0, 0, 0, '2026-11-04 00:20:01.000'), \
             ('2026-11-03', 'events_month', '2026-10-01', 7.5, 0, 9, 1, '2026-11-04 00:20:01.000')"
                .to_owned(),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "headline_log").await,
        [
            "2026-11-03 events_month 2026-10-01 7.5 0 9 true 2026-11-04 00:20:01.000",
            r"2026-11-03 events_total \N 12 \N \N \N 2026-11-04 00:20:01.000",
        ]
    );

    insert(
        &db,
        "deletion_log",
        &[
            "('2026-11-03', 1, 2, 3, 4, 5, 6, 7, '2026-11-04 00:20:00.000')".to_owned(),
            "('2026-11-03', 8, 2, 3, 4, 5, 6, 7, '2026-11-04 00:20:01.000')".to_owned(),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "deletion_log").await,
        ["2026-11-03 8 2 3 4 5 6 7 2026-11-04 00:20:01.000"]
    );
}

// Property: bb.replication_summary gives of each histogram its events, their mean, the nearest-rank median and 90th
// percentile and the share on one relay, over the signed changes of the insert days up to as_of; with 10 events the
// ninth is the 90th percentile, and with 3 the third. Source of truth: the events on 1, 2 and 7 relays written here,
// ranked by hand.
#[tokio::test]
async fn replication_summary_equals_histogram() {
    let db = database().await;
    insert(
        &db,
        "replication",
        &[
            format!("(202611, 1, 1, {D1}, 6), (202611, 1, 2, {D1}, 3), (202611, 1, 7, {D1}, 1)"),
            format!("(202611, 1, 1, {D2}, -1), (202611, 1, 2, {D2}, 1), (202611, 1, 7, {D3}, 90)"),
            format!("(202611, 7, 1, {D1}, 1), (202611, 7, 2, {D1}, 1), (202611, 7, 7, {D1}, 1)"),
            format!("(202612, 7, 7, {D1}, 1)"),
        ],
    )
    .await;
    done(&db, "replication", D2).await;
    let none = r"\N \N \N \N 2026-11-04";
    assert_eq!(
        read(&db, "replication_summary").await,
        [
            format!("2026-11-01 1 10 2 1 2 5 0.5 {none}"),
            format!("2026-11-01 7 3 3.3333333333333335 2 7 1 0.3333333333333333 {none}"),
            format!("2026-12-01 7 1 7 7 7 0 0 {none}"),
        ]
    );
}

// Property: bb.relay_cover adds the events that each relay brings, in the order of size: the last share is 1, also of a
// month with one row, a relay that adds none has no row, and the smallest position that reaches half is that of the
// direct count. Source of truth: the holders of the ten events written here: 5 events on c, 4 on a and 4 on b, where 1
// of the 4 of a is on c too, and 2 of the 4 of b are on a or c.
#[tokio::test]
async fn relay_cover_cumulates() {
    let db = database().await;
    insert(
        &db,
        "holder_month",
        &[
            format!(
                "('2026-11-01', 'rank', '3', 1, 5, 0, 0, {D2}), ('2026-11-01', 'rank', '1', 2, 4, 0, 0, {D2}), \
                 ('2026-11-01', 'rank', '2', 3, 4, 0, 0, {D2}), ('2026-11-01', 'cover', '3', 1, 4, 1, 1, {D2}), \
                 ('2026-11-01', 'cover', '1', 2, 3, 3, 1, {D2}), ('2026-11-01', 'cover', '2', 3, 2, 0, 2, {D2}), \
                 ('2026-12-01', 'rank', '1', 1, 2, 0, 0, {D2}), ('2026-12-01', 'rank', '2', 2, 1, 0, 0, {D2}), \
                 ('2026-12-01', 'cover', '1', 1, 2, 2, 1, {D2})"
            ),
            format!("('2026-11-01', 'cover', '3', 1, 1, 0, 1, {D2})"),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "relay_cover").await,
        [
            "2026-11-01 1 wss://c.example 5 5 1 5 0.5 2026-11-04",
            "2026-11-01 2 wss://a.example 4 3 3 8 0.8 2026-11-04",
            "2026-11-01 3 wss://b.example 4 2 0 10 1 2026-11-04",
            "2026-12-01 1 wss://a.example 2 2 2 2 1 2026-11-04",
        ]
    );
    let half = "SELECT toString(min(position)) FROM bb.relay_cover WHERE share_cum >= 0.5 AND month = '2026-11-01'";
    assert_eq!(crate::fixture::rows(&db, half).await, ["1"]);
}

// Property: bb.kind_day names each kind as the registry does, and a kind with no line reads the family `other` with no
// name; bb.author_relay gives the smaller of the insert days of a pair, up to as_of. Source of truth: the lines of the
// kinds 1 and 40 of config/kinds.tsv, which has none for 65535, and the rows written here.
#[tokio::test]
async fn kind_day_names_kinds() {
    let db = database().await;
    insert(
        &db,
        "kind_day",
        &[
            format!("('2026-11-03', 1, {D1}, 2, 20, 0), ('2026-11-03', 65535, {D1}, 1, 5, 0)"),
            format!("('2026-11-03', 1, {D2}, 1, 10, 0)"),
        ],
    )
    .await;
    done(&db, "kind_day", D2).await;
    assert_eq!(
        read(&db, "kind_day").await,
        [
            "2026-11-03 1 short text note 10 note 3 30 2026-11-04",
            r"2026-11-03 65535 \N \N other 1 5 2026-11-04",
        ]
    );
    insert(
        &db,
        "author_relay",
        &[
            format!("('aaaaaaaa', 1, {D2}, 0, 1), ('aaaaaaaa', 2, {D2}, 0, 4), ('aaaaaaaa', 3, {D3}, 0, 4)"),
            format!("('aaaaaaaa', 1, {D1}, 0, 2)"),
        ],
    )
    .await;
    done(&db, "author_relay", D2).await;
    assert_eq!(
        read(&db, "author_relay").await,
        [
            "6161616161616161 wss://a.example 3 2026-11-03 2026-11-04",
            "6161616161616161 wss://b.example 4 2026-11-04 2026-11-04",
        ]
    );
}

// Property: bb.overlap gives beside a pair the share of the month that the sessions covered on each of the two relays,
// by the best access and method, and NULL for a relay whose month no session asked or history does not ask for. Source of
// truth: the seconds written here.
#[tokio::test]
async fn overlap_says_the_coverage_of_both() {
    let db = database().await;
    insert(
        &db,
        "overlap",
        &[format!(
            "(1, 202611, 1, 4, {D2}), (2, 202611, 2, 4, {D2}), (3, 202611, 3, 4, {D2}), (1, 202611, 2, 2, {D2}), \
             (2, 202611, 1, 2, {D2}), (2, 202611, 3, 1, {D2}), (3, 202611, 2, 1, {D2})"
        )],
    )
    .await;
    insert(
        &db,
        "coverage_month",
        &[
            format!("(1, 202611, 'anon', 'req', [], 10, 100, [], map(), {D1})"),
            format!(
                "(1, 202611, 'anon', 'req', [], 25, 100, [], map(), {D2}), \
                 (1, 202611, 'auth', 'neg', [], 75, 100, [], map(), {D2}), \
                 (1, 202610, 'anon', 'req', [], 100, 100, [], map(), {D2}), \
                 (3, 202611, 'anon', 'req', [], 0, 0, [], map(), {D2}), \
                 (2, 202611, 'anon', 'req', [], 0, 100, [], map(), {D2})"
            ),
        ],
    )
    .await;
    assert_eq!(
        read(&db, "overlap").await,
        [
            "2026-11-01 wss://a.example wss://b.example 2 4 4 0.3333333333333333 0.5 0.5 0.75 0 2026-11-04",
            "2026-11-01 wss://b.example wss://a.example 2 4 4 0.3333333333333333 0.5 0.5 0 0.75 2026-11-04",
            r"2026-11-01 wss://b.example wss://c.example 1 4 4 0.14285714285714285 0.25 0.25 0 \N 2026-11-04",
            r"2026-11-01 wss://c.example wss://b.example 1 4 4 0.14285714285714285 0.25 0.25 \N 0 2026-11-04",
        ]
    );
}

// Property: a month with no denominator reads NULL in each view that joins one, never 0 or false, and a relay that the
// registry does not name keeps its row, for a session that ignores the SETTINGS of a view as for `reader`,
// so no view turns NULL on by one. Source of truth: docs/spec/data.md#views, and the rows written here for months that
// no relay was asked for.
#[tokio::test]
async fn views_need_no_setting() {
    let db = database().await;
    insert(&db, "replication", &[format!("(202611, 1, 1, {D1}, 6)")]).await;
    insert(
        &db,
        "replication_month",
        &[format!("(202611, 1, 'content_groups', 1, 6, {D1})")],
    )
    .await;
    insert(
        &db,
        "seen_only_here",
        &[format!("(1, 202611, 'unknown', 6, {D1})")],
    )
    .await;
    done(&db, "replication", D1).await;
    let none = r"\N \N \N \N 2026-11-03";
    assert_eq!(
        in_order(&db, "replication", "month").await,
        [format!("2026-11-01 1 1 6 {none}")]
    );
    assert_eq!(
        in_order(&db, "replication_month", "month").await,
        [format!("2026-11-01 1 content_groups 1 6 {none}")]
    );
    assert_eq!(
        in_order(&db, "seen_on_no_other", "month").await,
        [format!("wss://a.example 2026-11-01 unknown 6 {none}")]
    );
    let sql = format!(
        "SELECT name FROM system.tables WHERE database = '{}' AND engine = 'View' \
         AND match(create_table_query, 'join_use_nulls = [^0]')",
        db.name()
    );
    let turned_on: Vec<String> = db.clickhouse().query_raw(&sql).fetch_all().await.unwrap();
    assert_eq!(turned_on, [""; 0]);
}

// Property: an event that was cited on an insert day has its id in hex, the authors of its reference, those of them in the
// ranking with its run, none for a day with no ranking, and the five counts; a row written twice is one, equal numbers go
// by id, and an insert day after as_of has none. Source of truth: the rows written here, and
// docs/spec/statistics.md#cited-day.
#[tokio::test]
async fn cited_day_by_authors() {
    let db = database().await;
    let row = |ins: u16, reference: &str, id: &str, n: &str| {
        format!("({ins}, '{reference}', unhex(repeat('{id}', 32)), {n})")
    };
    insert(
        &db,
        "cited_day",
        &[
            [
                row(D1, "any", "cd", "3, 0, 2, 0, 3, 0, 0, 0"),
                row(D1, "any", "ab", "3, 0, 0, 0, 3, 1, 0, 0"),
                row(D1, "reply", "cd", "2, 0, 2, 0, 3, 0, 0, 0"),
                row(D2, "reply", "ab", "4, 0, 4, 0, 0, 0, 0, 31"),
                row(D2, "zap", "00", "7, 1, 0, 0, 0, 0, 7, 31"),
            ]
            .join(", "),
            row(D2, "zap", "00", "7, 1, 0, 0, 0, 0, 7, 31"),
            row(D3, "any", "ab", "9, 0, 9, 0, 0, 0, 0, 0"),
        ],
    )
    .await;
    done(&db, "cited_day", D2).await;
    let id = |byte: &str| byte.repeat(32);
    assert_eq!(
        read(&db, "cited_day").await,
        [
            format!("2026-11-03 any {} 3 \\N 0 0 3 1 0 \\N 2026-11-04", id("ab")),
            format!("2026-11-03 any {} 3 \\N 2 0 3 0 0 \\N 2026-11-04", id("cd")),
            format!(
                "2026-11-03 reply {} 2 \\N 2 0 3 0 0 \\N 2026-11-04",
                id("cd")
            ),
            format!("2026-11-04 reply {} 4 0 4 0 0 0 0 31 2026-11-04", id("ab")),
            format!("2026-11-04 zap {} 7 1 0 0 0 0 7 31 2026-11-04", id("00")),
        ]
    );
}

// Property: the keys of a value on a day of created_at are given as two bounds over its insert days, because one key can
// be in each of them: the largest count of one insert day and the sum. The row of the values that the table left out
// has its uses and no value, events or keys. A value of 64 characters with a tab and a quote reads back as it is, a row
// written twice counts once, and an insert day after as_of counts in none of the numbers. Source of truth: the rows
// written here, and docs/spec/statistics.md#facet-day.
#[tokio::test]
async fn facet_day_key_bounds() {
    let db = database().await;
    // 62 characters of 3 bytes, a tab and a quote
    let text = "concat(repeat('\u{65e5}', 62), '\\t', '\\'')";
    let twice = format!("('hashtag', '2026-11-02', 'nostr', {D2}, 2, 1)");
    insert(
        &db,
        "facet_day",
        &[
            format!(
                "('hashtag', '2026-11-02', 'nostr', {D1}, 10, 4), ('hashtag', '2026-11-02', '', {D1}, 9, 0), \
                 ('client', '2026-11-02', {text}, {D1}, 3, 3), ('hashtag', '2026-11-03', 'nostr', {D3}, 5, 5)"
            ),
            twice.clone(),
            twice,
            format!(
                "('hashtag', '2026-11-02', '', {D2}, 1, 0), ('hashtag', '2026-11-02', 'nostr', {D3}, 70, 60)"
            ),
        ],
    )
    .await;
    assert_eq!(read(&db, "facet_day").await, [""; 0], "no checkpoint");
    done(&db, "facet_day", D2).await;
    let long = "\u{65e5}".repeat(62);
    assert_eq!(
        read(&db, "facet_day").await,
        [
            format!(r"client 2026-11-02 {long}\t\' 3 3 3 3 1 2026-11-04"),
            "hashtag 2026-11-02 nostr 12 12 4 5 2 2026-11-04".to_owned(),
            r"hashtag 2026-11-02 \N \N 10 \N \N 2 2026-11-04".to_owned(),
        ]
    );
    let sql = format!(
        "SELECT value = {text} ? 'same' : 'other' FROM bb.facet_day WHERE facet = 'client'"
    );
    assert_eq!(crate::fixture::rows(&db, &sql).await, ["same"]);
}
