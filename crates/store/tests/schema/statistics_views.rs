//! The views of the question tables of v0.5, of the statistics tables of v0.8 and v0.10, and of the summaries
//! (docs/spec/data.md#views, docs/spec/statistics.md#reads), read as the readers read them. The rows of the tables are written here by hand, and so are the rows expected of a view.

use bigbrotr_store::testkit::TempDb;

use crate::fixture;

/// 2026-11-03, 2026-11-04 and 2026-11-05: 20,788 is 2026-12-01.
const D1: u16 = 20_760;
const D2: u16 = 20_761;
const D3: u16 = 20_762;

/// The views of this file, each with the name of its table and an order that no two of its rows share.
const VIEWS: [(&str, &str); 20] = [
    ("arrival_spread", "month, kind, k_band, from_ms"),
    ("author_counts", "pubkey"),
    ("delay_first", "month, kind, to_s, late"),
    ("deletion_compliance", "month, relay, kind"),
    ("follow_span", "followed, follower, t_from, list_id"),
    ("gone_month", "month, window_month"),
    ("id_checks", "relay, month"),
    ("mutes", "muted, muter"),
    ("no_holder_left", "month, kind"),
    ("rank", "position"),
    ("rank_runs", "run"),
    ("relay_census_day", "day, scope, dim, value"),
    ("relay_first", "relay, month, declared"),
    ("relay_lag", "relay, month, from_ms"),
    ("relay_removal_month", "relay, month"),
    ("restricted_served", "relay, month, kind"),
    ("selective_absence", "month, relay, kind"),
    ("selective_absence_author", "month, relay, author, kind"),
    ("zap_month", "month, target_type, target"),
    ("zap_signer_month", "month, signer"),
];

/// The views of a table of another name, those that sum up one, and the one with a parameter, each with such an order.
const SUMMARIES: [(&str, &str); 10] = [
    ("delay_summary", "month, kind"),
    ("relay", "relay_id"),
    ("relay_lag_summary", "relay, month"),
    ("relay_reach(days = 0)", "relay"),
    ("relay_reach(days = 1)", "relay"),
    ("relay_reach(days = 30)", "relay"),
    ("relay_reach(days = 65535)", "relay"),
    ("retention", "observed_at, relay"),
    ("retention_horizon", "relay, access, kind"),
    ("transition", "created_at, id, observed_at, relay"),
];

/// A pair whose tables keep every row of an insert until a read merges them.
pub(crate) async fn database() -> TempDb {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    for (table, _) in VIEWS {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    run(
        &db,
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'ws://a.example', 'clearnet', 1), (3, 'wss://b.example', 'clearnet', 2)",
    )
    .await;
    db
}

/// Runs `sql` as the user of the engine URL. An insert keeps two rows of one key as they are.
pub(crate) async fn run(db: &TempDb, sql: &str) {
    db.clickhouse()
        .clone()
        .with_setting("optimize_on_insert", "0")
        .query_raw(sql)
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Writes the checkpoint of `table`: its job has ended insert day `day`.
pub(crate) async fn done(db: &TempDb, table: &str, day: u16) {
    run(
        db,
        &format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
             VALUES ('{table}', {day}, 1, 0, NULL, [], 'ok', now64(3))"
        ),
    )
    .await;
}

/// The rows of `bb.<view>`, one line each, the columns with a space between; NULL is `\N`. `reader`
/// reads the same as the `reader_public` of this test, which gets a grant on every view here: its session ignores the
/// SETTINGS of a view.
pub(crate) async fn read(db: &TempDb, view: &str) -> Vec<String> {
    columns(db, view, "*").await
}

/// The `columns` of these rows.
pub(crate) async fn columns(db: &TempDb, view: &str, columns: &str) -> Vec<String> {
    let mut views = VIEWS.iter().chain(&SUMMARIES);
    let order = views.find(|(v, _)| *v == view).unwrap().1;
    sorted(db, view, columns, order).await
}

/// The rows of a view of another file, in the order `order`.
pub(crate) async fn in_order(db: &TempDb, view: &str, order: &str) -> Vec<String> {
    sorted(db, view, "*", order).await
}

async fn sorted(db: &TempDb, view: &str, columns: &str, order: &str) -> Vec<String> {
    let sql = format!(
        "SELECT replaceAll(formatRowNoNewline('TSV', *), '\t', ' ') \
         FROM (SELECT {columns} FROM bb.{view} ORDER BY {order})"
    );
    let rows = fixture::rows(db, &sql).await;
    let public = db.reader_public().await;
    let grant = format!("GRANT SELECT ON {}.* TO {public}", db.name());
    db.clickhouse().query(&grant).execute().await.unwrap();
    let public: Vec<String> = db
        .clickhouse_as(&public)
        .query_raw(&fixture::views(db, &sql))
        .fetch_all()
        .await
        .unwrap_or_else(|e| panic!("{view} as reader_public: {e}"));
    assert_eq!(public, rows, "{view} as reader_public");
    rows
}

/// 32 bytes `b`, as SQL and as the views show them.
fn key(b: u8) -> String {
    format!("unhex(repeat('{b:02x}', 32))")
}

fn hex(b: u8) -> String {
    format!("{b:02x}").repeat(32)
}

// Property: a view of an empty table has no row, never a row of zeros, with no checkpoint and with one; and rows of a
// step that wrote no checkpoint yet are in no view that sums insert days. Source of truth: docs/spec/statistics.md#reads
// ("such a table with no checkpoint gives no row") and the empty tables of a new database.
#[tokio::test]
async fn views_of_empty_tables() {
    let db = database().await;
    for (view, _) in VIEWS {
        assert_eq!(read(&db, view).await, [""; 0], "{view}");
        done(&db, view, D1).await;
        assert_eq!(read(&db, view).await, [""; 0], "{view} with a checkpoint");
    }

    let db = database().await;
    for (view, row) in [
        ("arrival_spread", format!("(202611, 1, 2, 0, {D1}, 1)")),
        ("id_checks", format!("(1, 202611, 'known', {D1}, 1, 1, 1)")),
        (
            "relay_first",
            format!("(1, '2026-11-01', 'yes', {D1}, 1, 1)"),
        ),
        (
            "restricted_served",
            format!("(1, '2026-11-01', 1059, {D1}, 1)"),
        ),
        (
            "author_counts",
            format!("({}, {D1}, 1, 1, 1, 1, 1, 1)", key(1)),
        ),
        (
            "zap_month",
            format!(
                "(202611, 'p', {}, {D1}, 1, 9, [9], 0, 0, 0, 0, 0, 0, 0)",
                key(1)
            ),
        ),
        (
            "zap_signer_month",
            format!("(202611, {}, {D1}, 1, 0, 0, 0, 0, 0, 0)", key(1)),
        ),
    ] {
        run(&db, &format!("INSERT INTO {view} VALUES {row}")).await;
        assert_eq!(read(&db, view).await, [""; 0], "{view} with no checkpoint");
        done(&db, view, D1).await;
        assert_eq!(read(&db, view).await.len(), 1, "{view}");
    }
}

// Property: bb.arrival_spread and bb.id_checks sum the insert days up to as_of: a key written twice counts once, the
// day after the checkpoint is not in, two bands of k and two buckets stay apart, a sum reaches 2^64 - 1, and the first
// and the last month of a created_at read as their first days. bb.id_checks adds the rows of an alias to its canonical
// relay, keeps the two rates apart, each over its own classified answers, NULL (never 0) when there is none, and leaves
// deleted_target out. Source of truth: the rows written here, summed by hand; docs/spec/statistics.md#arrival-spread
// and #id-checks.
#[tokio::test]
async fn v08_views_sum_over_ins() {
    let db = database().await;
    let twice = format!("INSERT INTO arrival_spread VALUES (202611, 1, 3, 0, {D2}, 7)");
    for sql in [
        &format!(
            "INSERT INTO arrival_spread VALUES (202611, 1, 3, 0, {D1}, 5), (202611, 1, 3, 10, {D2}, 2), \
             (202611, 1, 5, 10, {D1}, 1), (197001, 1, 2, 1, {D1}, 1), (210602, 1, 2, 30, {D1}, 1), \
             (202611, 1, 3, 0, {D3}, 100), \
             (202612, 65535, 50, 1, {D1}, 18446744073709551614), (202612, 65535, 50, 1, {D2}, 1)"
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "arrival_spread", D2).await;
    assert_eq!(
        read(&db, "arrival_spread").await,
        [
            "1970-01-01 1 2 1 2 1 2026-11-04",
            "2026-11-01 1 3 0 1 12 2026-11-04",
            "2026-11-01 1 3 512 1024 2 2026-11-04",
            "2026-11-01 1 5 512 1024 1 2026-11-04",
            "2026-12-01 65535 50 1 2 18446744073709551615 2026-11-04",
            "2106-02-01 1 2 536870912 1073741824 1 2026-11-04",
        ]
    );
    done(&db, "arrival_spread", D3).await;
    assert_eq!(
        read(&db, "arrival_spread").await[1],
        "2026-11-01 1 3 0 1 112 2026-11-05",
        "the next day ended"
    );

    run(
        &db,
        "INSERT INTO relay_canon VALUES (2, 1, 1, now64(3), 'alias-test')",
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;
    let twice = format!("INSERT INTO id_checks VALUES (2, 202611, 'announced', {D2}, 1, 1, 0)");
    for sql in [
        &format!(
            "INSERT INTO id_checks VALUES (1, 202611, 'announced', {D1}, 8, 2, 1), (1, 202611, 'known', {D1}, 1, 30, 0), \
             (1, 202611, 'elsewhere', {D2}, 2, 7, 4), (1, 202611, 'deleted_target', {D1}, 100, 100, 100), \
             (1, 202611, 'known', {D3}, 1000, 0, 0), (3, 202610, 'deleted_target', {D1}, 5, 5, 5), \
             (3, 202611, 'known', {D1}, 0, 5, 0), (3, 202612, 'announced', {D1}, 0, 0, 9)"
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "id_checks", D2).await;
    assert_eq!(
        read(&db, "id_checks").await,
        [
            "wss://a.example 2026-11-01 9 3 1 0.25 3 37 4 0.075 2026-11-04",
            "wss://b.example 2026-11-01 0 0 0 \\N 0 5 0 0 2026-11-04",
            "wss://b.example 2026-12-01 0 0 9 \\N 0 0 0 \\N 2026-11-04",
        ]
    );
}

// Property: bb.relay_first and bb.restricted_served sum the insert days up to as_of: a key written twice counts once,
// the day after the checkpoint is not in, a class and a kind stay apart, and the two overflow months of mon_date keep
// their dates. bb.gone_month sums relay_removal_month over the relays, with the ids of one pass of each relay, and its
// share only where a relay was audited, over the audited relays alone; bb.relay_census_day gives NULL for no value and as_of only after a checkpoint. Source of truth:
// the rows written here, summed by hand; docs/spec/statistics.md#relay-first, #restricted-served, #gone-month and
// #relay-census-day.
#[tokio::test]
async fn v05_question_views_exact() {
    let db = database().await;
    let twice = format!("INSERT INTO relay_first VALUES (1, '2026-11-01', 'yes', {D2}, 1, 2)");
    for sql in [
        &format!(
            "INSERT INTO relay_first VALUES (1, '2026-11-01', 'yes', {D1}, 3, 5), (1, '2026-11-01', 'no', {D1}, 0, 4), \
             (1, '2026-11-01', 'yes', {D3}, 100, 100), (3, '1970-01-01', 'unknown', {D1}, 1, 1), \
             (3, '2040-01-01', 'unknown', {D2}, 18446744073709551615, 18446744073709551615)"
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "relay_first", D2).await;
    assert_eq!(
        read(&db, "relay_first").await,
        [
            "wss://a.example 2026-11-01 yes 4 7 2026-11-04",
            "wss://a.example 2026-11-01 no 0 4 2026-11-04",
            "wss://b.example 1970-01-01 unknown 1 1 2026-11-04",
            "wss://b.example 2040-01-01 unknown 18446744073709551615 18446744073709551615 2026-11-04",
        ]
    );
    done(&db, "relay_first", D3).await;
    assert_eq!(
        read(&db, "relay_first").await[0],
        "wss://a.example 2026-11-01 yes 104 107 2026-11-05",
        "the next day ended"
    );

    let twice = format!("INSERT INTO restricted_served VALUES (1, '2026-11-01', 1059, {D2}, 2)");
    for sql in [
        &format!(
            "INSERT INTO restricted_served VALUES (1, '2026-11-01', 1059, {D1}, 5), (1, '2026-11-01', 4, {D1}, 1), \
             (3, '2026-12-01', 30078, {D2}, 9), (3, '2026-12-01', 30078, {D3}, 9)"
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "restricted_served", D2).await;
    assert_eq!(
        read(&db, "restricted_served").await,
        [
            "wss://a.example 2026-11-01 4 1 2026-11-04",
            "wss://a.example 2026-11-01 1059 7 2026-11-04",
            "wss://b.example 2026-12-01 30078 9 2026-11-04",
        ]
    );

    // Relay 1 has 100 ids in one pass and 90 in the next one; relay 3 is paged in one window, so nothing there has a share.
    run(
        &db,
        &format!(
            "INSERT INTO relay_removal_month VALUES (1, 202611, 202610, {D1}, 1, 2, 3, 4, 1, 5, 100), \
             (1, 202611, 202610, {D2}, 0, 0, 0, 0, 0, 0, 90), (3, 202611, 202610, {D1}, 0, 0, 0, 0, 5, 0, 0), \
             (3, 202611, 202611, {D2}, 2, 0, 0, 0, 0, 0, 40), (1, 202611, 202610, {D3}, 50, 0, 0, 0, 0, 0, 900)"
        ),
    )
    .await;
    done(&db, "relay_removal_month", D2).await;
    assert_eq!(
        read(&db, "gone_month").await,
        [
            "2026-11-01 2026-10-01 1 2 3 4 6 5 100 1 0.01 1 2026-11-04",
            "2026-11-01 2026-11-01 2 0 0 0 0 0 40 0 0 1 2026-11-04",
        ]
    );

    let row = "INSERT INTO relay_census_day VALUES ('2026-11-03', 'answered', 'software', 'strfry', 7, 10, 5, 1)";
    for sql in [
        "INSERT INTO relay_census_day VALUES ('2026-11-03', 'known', 'all', '', 12, 12, 9, 2), \
         ('2026-11-03', 'answered', 'all', '', 10, 10, 8, 1), ('2026-11-04', 'known', 'all', '', 13, 13, 9, 2)",
        row,
        row,
    ] {
        run(&db, sql).await;
    }
    assert_eq!(
        read(&db, "relay_census_day").await[0],
        "2026-11-03 known all \\N 12 12 9 2 \\N",
        "before a checkpoint"
    );
    done(&db, "relay_census_day", D2).await;
    assert_eq!(
        read(&db, "relay_census_day").await,
        [
            "2026-11-03 known all \\N 12 12 9 2 2026-11-04",
            "2026-11-03 answered all \\N 10 10 8 1 2026-11-04",
            "2026-11-03 answered software strfry 7 10 5 1 2026-11-04",
            "2026-11-04 known all \\N 13 13 9 2 2026-11-04",
        ]
    );
}

// Property: bb.delay_summary gives the events of a month and kind from kind_day, those with a live arrival from
// delay_first, both up to the last insert day that the two tables hold, and the bounds of the buckets of the nearest-rank
// median and 95th percentile of the second number: an arrival before created_at has no lower bound, a month with no live
// arrival, or with none on its first day, has NULL bounds, a rank on the edge of a bucket stays in it, kind 1059 has no
// row. bb.relay_lag_summary gives the same two buckets of relay_lag. Source of truth: the rows written here, ranked by
// hand; docs/spec/statistics.md#summary-views.
#[tokio::test]
async fn delay_summary_denominator() {
    let db = database().await;
    for table in ["kind_day", "delay_first", "relay_lag"] {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    // Kind 1: 10 events; ranks 3 and 6 of the 6 delays 1 x (-1), 3 x 3, 2 x 10. Kind 7: rank 19 of 20 is the last of
    // bucket 1. Kind 6: its one arrival came before created_at. Kind 0 has none. The first live arrival of all is of
    // 2026-11-01, so nothing heard the whole of October.
    const FIRST: u16 = 20_758;
    let twice = format!("INSERT INTO delay_first VALUES (202611, 1, 10, 'sync', {D2}, 1)");
    for sql in [
        &format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes) VALUES ('2026-11-01', 1, {D1}, 4, 0), \
             ('2026-11-30', 1, {D1}, 3, 0), ('2026-11-30', 1, {D2}, 3, 0), ('2026-11-30', 1, {D3}, 90, 0), \
             ('2026-11-02', 7, {D1}, 20, 0), ('2026-11-02', 6, {D1}, 1, 0), ('2026-11-02', 0, {D1}, 2, 0), \
             ('2026-11-02', 1059, {D1}, 8, 0), ('2026-12-01', 1, {D1}, 1, 0), ('2026-10-31', 7, {FIRST}, 9, 0)"
        ),
        &format!(
            "INSERT INTO delay_first VALUES (202611, 1, -1, 'no', {FIRST}, 1), (202611, 1, 3, 'no', {D1}, 2), \
             (202611, 1, 3, 'no', {D2}, 1), (202611, 1, 10, 'unclassified', {D1}, 1), \
             (202611, 7, 1, 'no', {D1}, 19), (202611, 7, 2, 'no', {D1}, 1), (202611, 6, -1, 'no', {D1}, 1), \
             (202610, 7, 1, 'no', {FIRST}, 4), (202612, 1, 0, 'no', {D3}, 1)"
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "kind_day", D3).await;
    assert_eq!(read(&db, "delay_summary").await, [""; 0], "one table built");
    done(&db, "delay_first", D2).await;
    assert_eq!(
        read(&db, "delay_summary").await,
        [
            "2026-10-01 7 9 4 \\N \\N \\N \\N 2026-11-04",
            "2026-11-01 0 2 0 \\N \\N \\N \\N 2026-11-04",
            "2026-11-01 1 10 6 4 8 512 1024 2026-11-04",
            "2026-11-01 6 1 1 \\N 0 \\N 0 2026-11-04",
            "2026-11-01 7 20 20 1 2 1 2 2026-11-04",
            "2026-12-01 1 1 0 \\N \\N \\N \\N 2026-11-04",
        ]
    );

    assert_eq!(read(&db, "relay_lag_summary").await, [""; 0]);
    run(
        &db,
        &format!(
            "INSERT INTO relay_lag VALUES (1, 202611, 0, {D1}, 9), (1, 202611, 0, {D2}, 1), (1, 202611, 11, {D2}, 9), \
             (1, 202611, 20, {D2}, 1), (1, 202611, 30, {D3}, 100), (3, 202612, 5, {D1}, 1)"
        ),
    )
    .await;
    done(&db, "relay_lag", D2).await;
    assert_eq!(
        read(&db, "relay_lag_summary").await,
        [
            "wss://a.example 2026-11-01 20 0 1 1024 2048 2026-11-04",
            "wss://b.example 2026-12-01 1 16 32 16 32 2026-11-04",
        ]
    );
}

/// Writes the row of the latest `nip11` check of `relay` at `at`, with the document whose hash is 32 bytes `doc`.
async fn nip11(db: &TempDb, relay: u32, at: &str, doc: Option<u8>) {
    let doc = doc.map_or("NULL".to_owned(), key);
    run(
        db,
        &format!(
            "INSERT INTO relay_latest (host, relay, type, port, at, status, reason, ms, doc, health) \
             VALUES (1, {relay}, 'nip11', 0, '{at}', 'ok', '', 9, {doc}, '')"
        ),
    )
    .await;
}

// Property: bb.relay gives per address the software and the version that its latest NIP-11 document states, by the
// newest rules that read it; NULL for an address that no check asked, whose latest check got no document, and for a
// field that the document does not state. Source of truth: the documents written here; docs/spec/data.md#views.
#[tokio::test]
async fn relay_reads_its_latest_document() {
    let db = database().await;
    let facts = "relay_id, software, version";
    assert_eq!(
        columns(&db, "relay", facts).await,
        ["1 \\N \\N", "2 \\N \\N", "3 \\N \\N"]
    );
    for (doc, facts, rule) in [
        (1, r#"{"software":"old","version":"0"}"#, 1),
        (
            1,
            r#"{"software":"https://a.example/x","version":"1.0"}"#,
            2,
        ),
        (2, r#"{"software":"y"}"#, 1),
        (3, "", 0),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO docs VALUES ({}, '{{}}', now64(3), '{facts}', {rule})",
                key(doc)
            ),
        )
        .await;
    }
    nip11(&db, 1, "2026-11-01 00:00:00.000", Some(2)).await;
    nip11(&db, 1, "2026-11-02 00:00:00.000", Some(1)).await;
    nip11(&db, 2, "2026-11-01 00:00:00.000", Some(2)).await;
    nip11(&db, 3, "2026-11-01 00:00:00.000", Some(3)).await;
    assert_eq!(
        columns(&db, "relay", facts).await,
        ["1 https://a.example/x 1.0", "2 y \\N", "3 \\N \\N"]
    );
    nip11(&db, 1, "2026-11-03 00:00:00.000", None).await;
    assert_eq!(
        columns(&db, "relay", facts).await[0],
        "1 \\N \\N",
        "the latest check got no document"
    );
}

// Property: bb.relay_reach gives per canonical relay the four second counts, the checks, both medians and the number of
// their values, summed over the last `days` days up to the last day that the table holds, each second of a day once: on
// a day with a row of the relay and one of its alias, the row of the relay stands; on a day with the alias alone, that of
// the alias. The share is NULL under 5 checks and with no judged second, a median with no value; a row written twice
// counts once; a day before the window, a day after the checkpoint and a pseudo relay change nothing; a table with no
// checkpoint gives no row. Source of truth: the rows written here, mapped and summed by hand;
// docs/spec/statistics.md#relay-reach.
#[tokio::test]
async fn relay_reach_view() {
    let db = database().await;
    run(&db, "SYSTEM STOP MERGES relay_reach").await;
    run(
        &db,
        "INSERT INTO relays (id, url, network, host) VALUES (4, 'ws://t.onion', 'tor', 3), \
         (5, 'wss://refuses.example', 'clearnet', 4)",
    )
    .await;
    run(
        &db,
        "INSERT INTO relay_canon VALUES (2, 1, 1, now64(3), 'alias-test')",
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;
    // relay 2 is an alias of relay 1: alone on the day before the last, beside it on the last
    let twice = format!(
        "INSERT INTO relay_reach VALUES (1, {D2}, 80000, 400, 5000, 1000, 5, [30, 10, 20, 40], [])"
    );
    for sql in [
        &format!(
            "INSERT INTO relay_reach VALUES (2, {D2}, 86400, 0, 0, 0, 9, [1, 1, 1], [1]), \
             (2, {D1}, 1200, 80400, 4800, 0, 3, [50], [70, 60]), \
             (1, {D3}, 86400, 0, 0, 0, 48, [9], [9]), (1, {D2} - 30, 0, 86400, 0, 0, 48, [], []), \
             (3, {D2}, 86400, 0, 0, 0, 4, [7], [8]), \
             (4, {D1}, 43200, 0, 43200, 0, 5, [4000000000], [900]), (4, {D2}, 0, 43200, 43200, 0, 6, [], []), \
             (5, {D2}, 0, 0, 0, 86400, 0, [], [])"
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    for days in [0, 30, 65_535] {
        assert_eq!(
            read(&db, &format!("relay_reach(days = {days})")).await,
            [""; 0]
        );
    }
    done(&db, "relay_reach", D2).await;
    let month = [
        "ws://t.onion tor 43200 43200 86400 0 0.5 11 4000000000 1 900 1 2026-11-04",
        "wss://a.example clearnet 81200 80800 9800 1000 0.5012345679012346 8 30 5 60 2 2026-11-04",
        "wss://b.example clearnet 86400 0 0 0 \\N 4 7 1 8 1 2026-11-04",
        "wss://refuses.example clearnet 0 0 0 86400 \\N 0 \\N 0 \\N 0 2026-11-04",
    ];
    assert_eq!(read(&db, "relay_reach(days = 30)").await, month);
    assert_eq!(read(&db, "relay_reach(days = 0)").await, [""; 0]);
    assert_eq!(
        read(&db, "relay_reach(days = 1)").await[..2],
        [
            "ws://t.onion tor 0 43200 43200 0 0 6 \\N 0 \\N 0 2026-11-04",
            "wss://a.example clearnet 80000 400 5000 1000 0.9950248756218906 5 20 4 \\N 0 2026-11-04",
        ]
    );
    assert_eq!(
        read(&db, "relay_reach(days = 65535)").await[1],
        "wss://a.example clearnet 81200 167200 9800 1000 0.32689210950080516 56 30 5 60 2 2026-11-04",
        "every day of the table"
    );
}

// Property: bb.retention_horizon gives per canonical relay and access, and per kind that has horizons of its own, the
// row with the newest horizon of the latest audit day: not a newer horizon of an earlier day, nor another window of
// that day, nor one of 3 days or less; the rows of an alias count for its relay, anon and auth stay apart, the kind 0
// and the kind 65535 are kinds too, and a relay with no horizon has no row. declared is what the latest document of the
// relay states, NULL with none. Source of truth: the rows written here; docs/spec/statistics.md#summary-views.
#[tokio::test]
async fn retention_horizon_latest() {
    let db = database().await;
    run(
        &db,
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) VALUES (1, '2026-11-03 10:00:00.000', 1, 'anon', 1000, 1790000000, 9), \
         (1, '2026-11-04 10:00:00.900', 2, 'anon', 1000, 1780000000, 3), \
         (1, '2026-11-04 09:00:00.000', 3, 'anon', 2000, 1785000000, 3), \
         (1, '2026-11-05 10:00:00.000', 7, 'anon', 1793491200, 1793491260, 1), \
         (1, '2026-11-02 09:00:00.000', 4, 'auth', 0, 1000005, 0), \
         (2, '2026-11-05 09:00:00.000', 5, 'anon', 0, 1770000000, 0), \
         (3, '2026-11-05 23:59:59.999', 6, 'anon', 7, 1000008, 0)",
    )
    .await;
    run(
        &db,
        "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) VALUES \
         (1, '2026-11-04 08:00:00.000', 8, 'anon', 2000, 1786000000, 3, [(0, 6), (8, 65535)]), \
         (1, '2026-11-03 08:00:00.000', 9, 'anon', 2000, 1787000000, 3, [(0, 6), (8, 65535)]), \
         (3, '2026-11-04 08:00:00.000', 10, 'anon', 7, 1000008, 3, [(1, 65535)]), \
         (3, '2026-11-04 08:00:00.000', 10, 'anon', 7, 1000008, 3, [(0, 65534)]), \
         (3, '2026-11-04 08:00:00.000', 10, 'anon', 7, 1000007, 3, [(0, 0), (9, 9), (65535, 65535)])",
    )
    .await;
    run(
        &db,
        &format!(
            r#"INSERT INTO docs VALUES ({}, '{{}}', now64(3), '{{"retention":[{{"kinds":[1],"time":3600}},{{"time":null}}]}}', 1),
               ({}, '{{}}', now64(3), '{{"software":"x"}}', 1)"#,
            key(1),
            key(2)
        ),
    )
    .await;
    nip11(&db, 1, "2026-11-01 00:00:00.000", Some(1)).await;
    nip11(&db, 3, "2026-11-01 00:00:00.000", Some(2)).await;
    let declared = r#"[{"kinds":[1],"time":3600},{"time":null}]"#;
    // 2026-11-04 00:00:00 is 1,793,750,400
    let auth = format!(
        "wss://a.example auth \\N 2026-11-02 09:00:00.000 4 0 1000005 1792609995 [] {declared}"
    );
    let seven = format!(
        "wss://a.example anon 7 2026-11-04 08:00:00.000 8 2000 1786000000 7779200 [(0,6),(8,65535)] {declared}"
    );
    let b = [
        "wss://b.example anon 0 2026-11-04 08:00:00.000 10 7 1000008 1792779192 [(1,65535)] \\N",
        "wss://b.example anon 65535 2026-11-04 08:00:00.000 10 7 1000008 1792779192 [(0,65534)] \\N",
        "wss://b.example anon \\N 2026-11-05 23:59:59.999 6 7 1000008 1792923191 [] \\N",
    ]
    .map(str::to_owned);
    assert_eq!(
        read(&db, "retention_horizon").await,
        [
            "ws://a.example anon \\N 2026-11-05 09:00:00.000 5 0 1770000000 23869200 [] \\N"
                .to_owned(),
            seven.clone(),
            format!(
                "wss://a.example anon \\N 2026-11-04 09:00:00.000 3 2000 1785000000 8782800 [] {declared}"
            ),
            auth.clone(),
            b[0].clone(),
            b[1].clone(),
            b[2].clone(),
        ]
    );
    run(
        &db,
        "INSERT INTO relay_canon VALUES (2, 1, 1, now64(3), 'alias-test')",
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;
    assert_eq!(
        read(&db, "retention_horizon").await,
        [
            seven,
            format!(
                "wss://a.example anon \\N 2026-11-05 09:00:00.000 5 0 1770000000 23869200 [] {declared}"
            ),
            auth,
            b[0].clone(),
            b[1].clone(),
            b[2].clone(),
        ],
        "the latest audit day is that of the alias"
    );
}

// Property: a view of a month table gives the newest run of each month and nothing of an earlier one, not even a key
// that only the earlier run wrote; the slices of a run add up; a month that the job replaces, by the statement of the
// job, reads as the new one, and the other months stay. `unknown` is told less the three classes, up to 2^64 - 1; a
// `still_served` is NULL while no spot check had asked the relay for a target of a request; a share is NULL when expected is 0, else the missing events over the expected ones; `removed` is NULL when none of them
// was audited, and the share too when none was refused either; the cells per author are not summed. A row of an address
// that a later relay map makes an alias keeps its name. Source of truth: the rows written here, summed by hand;
// docs/spec/statistics.md#month-replace, #deletion-compliance, #no-holder-left and #selective-absence.
#[tokio::test]
async fn v08_month_views_latest_state() {
    let db = database().await;
    run(
        &db,
        &format!(
            "INSERT INTO deletion_compliance VALUES (202610, 1, 1, 99, 9, 9, 9, {D1}), (202610, 3, 1, 5, 5, 0, 0, {D1}), \
             (202609, 2, 1, 3, 1, 1, 1, {D1}), (0, 1, 1, 18446744073709551615, 0, 0, 0, {D1})"
        ),
    )
    .await;
    for slice in ["4, 1, 0, 1", "6, 0, 1, 1"] {
        run(
            &db,
            &format!("INSERT INTO deletion_compliance VALUES (202610, 1, 1, {slice}, {D2})"),
        )
        .await;
    }
    let of_october = |row: &str| {
        [
            r"1970-01-01 wss://a.example 1 18446744073709551615 \N 0 0 18446744073709551615 2026-11-03",
            "2026-09-01 ws://a.example 1 3 1 1 1 0 2026-11-03",
            row,
        ]
        .map(str::to_owned)
    };
    let newest = of_october("2026-10-01 wss://a.example 1 10 1 1 2 6 2026-11-04");
    assert_eq!(read(&db, "deletion_compliance").await, newest);
    run(
        &db,
        "INSERT INTO relay_canon VALUES (2, 1, 1, now64(3), 'alias-test')",
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;
    assert_eq!(read(&db, "deletion_compliance").await, newest, "a new map");
    for sql in [
        "CREATE TABLE deletion_compliance_next AS deletion_compliance",
        &format!("INSERT INTO deletion_compliance_next VALUES (202610, 3, 7, 2, 0, 0, 2, {D3})"),
        "ALTER TABLE deletion_compliance REPLACE PARTITION 202610 FROM deletion_compliance_next",
    ] {
        run(&db, sql).await;
    }
    assert_eq!(
        read(&db, "deletion_compliance").await,
        of_october(r"2026-10-01 wss://b.example 7 2 \N 0 2 0 2026-11-05")
    );
    // `still_served` is 0 only after a check of the claim: not one of another claim or relay, nor one after the run
    for (check, is_first) in [
        (format!("1, 202610, 'announced', {D1}"), false),
        (format!("3, 202610, 'deleted_target', {D1}"), false),
        (format!("1, 202611, 'deleted_target', {D2}"), false),
        (format!("1, 202610, 'deleted_target', {D1}"), true),
    ] {
        run(
            &db,
            &format!("INSERT INTO id_checks VALUES ({check}, 0, 1, 0)"),
        )
        .await;
        let served = if is_first { "0" } else { r"\N" };
        assert_eq!(
            read(&db, "deletion_compliance").await[0],
            format!(
                "1970-01-01 wss://a.example 1 18446744073709551615 {served} 0 0 18446744073709551615 2026-11-03"
            ),
            "{check}"
        );
    }

    for sql in [
        format!(
            "INSERT INTO no_holder_left VALUES (202610, 1, 50, 5, 5, 5, {D1}), (202610, 6, 9, 9, 0, 0, {D1}), \
             (202610, 1, 10, 4, 1, 2, {D2})"
        ),
        format!("INSERT INTO no_holder_left VALUES (202610, 1, 5, 0, 5, 0, {D2})"),
        format!(
            "INSERT INTO selective_absence VALUES (202610, 1, 1, 77, 7, 7, 7, {D1}), (202610, 1, 1, 6, 1, 0, 2, {D2}), \
             (202610, 1, 4, 0, 0, 0, 0, {D2}), (202610, 1, 5, 10, 4, 0, 0, {D2}), (202610, 1, 7, 9, 0, 0, 0, {D2})"
        ),
        format!("INSERT INTO selective_absence VALUES (202610, 1, 1, 2, 0, 1, 1, {D2})"),
        format!(
            "INSERT INTO selective_absence_author VALUES (202610, 1, {a}, 1, 40, 9, 40, 0, 0, {D1}), \
             (202610, 1, {a}, 1, 20, 5, 15, 3, 4, {D2}), (202610, 1, {b}, 1, 25, 6, 0, 0, 25, {D2}), \
             (202610, 1, {b}, 5, 20, 5, 19, 0, 0, {D2}), \
             (202610, 1, {gone}, 1, 25, 6, 0, 0, 25, {D2})",
            a = key(0xa1),
            b = key(0xb0),
            gone = key(0xc0)
        ),
        // the author 0xc0, whom a person removed by name
        format!(
            "INSERT INTO prune_log VALUES (1, now64(3), 'author', '\"{}\"', ['events'], 'running', 0, 0, now64(3))",
            hex(0xc0)
        ),
    ] {
        run(&db, &sql).await;
    }
    assert_eq!(
        read(&db, "no_holder_left").await,
        ["2026-10-01 1 15 2 6 4 2026-11-04"]
    );
    assert_eq!(
        read(&db, "selective_absence").await,
        [
            "2026-10-01 wss://a.example 1 8 1 1 3 0.25 2026-11-04",
            "2026-10-01 wss://a.example 4 0 0 0 0 \\N 2026-11-04",
            // none audited: whether one was removed is not known, and a refusal is the least of what is missing
            "2026-10-01 wss://a.example 5 10 4 \\N 0 0.4 2026-11-04",
            "2026-10-01 wss://a.example 7 9 \\N \\N 0 \\N 2026-11-04",
        ]
    );
    assert_eq!(
        read(&db, "selective_absence_author").await,
        [
            format!(
                "2026-10-01 wss://a.example {} 1 20 5 15 3 4 0.9 2026-11-04",
                hex(0xa1)
            ),
            format!(
                "2026-10-01 wss://a.example {} 1 25 6 0 0 25 0 2026-11-04",
                hex(0xb0)
            ),
            format!(
                "2026-10-01 wss://a.example {} 5 20 5 19 \\N 0 0.95 2026-11-04",
                hex(0xb0)
            ),
        ]
    );
}

// Property: bb.author_counts sums the insert days up to as_of, a key written twice once, with the smallest created_at of
// all days, 0 included, and NULL for a key with no stored event; its notes hold its replies. bb.follow_span gives NULL
// for the end of the newest list and for the followed key of the row of a list; bb.mutes gives the edges. bb.rank_runs
// gives every run, the last write of each. bb.rank gives the newest run that converged and no other: not the run after
// it that did not converge, not the converged one before; with no converged run it has no row. Source of truth: the
// rows written here by hand; docs/spec/statistics.md#v010.
#[tokio::test]
async fn v010_graph_views() {
    const NONE: u64 = u64::MAX;
    let db = database().await;
    let twice = format!(
        "INSERT INTO author_counts VALUES ({}, {D2}, 900, 1, 1, 0, 3, 0)",
        key(1)
    );
    for sql in [
        &format!(
            "INSERT INTO author_counts VALUES ({k1}, {D1}, 1000, 2, 1, 5, 0, 1), ({k1}, {D3}, 0, 50, 50, 50, 50, 50), \
             ({k2}, {D1}, {NONE}, 0, 0, 7, 0, 0), ({k2}, {D2}, {NONE}, 0, 0, 18446744073709551608, 0, 0), \
             ({k3}, {D1}, 0, 0, 0, 0, 0, 0)",
            k1 = key(1),
            k2 = key(2),
            k3 = key(3)
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "author_counts", D2).await;
    assert_eq!(
        read(&db, "author_counts").await,
        [
            format!("{} 5 2 5 3 1 900 2026-11-04", hex(1)),
            format!("{} 0 0 18446744073709551615 0 0 \\N 2026-11-04", hex(2)),
            format!("{} 0 0 0 0 0 0 2026-11-04", hex(3)),
        ]
    );

    let zero = key(0);
    run(
        &db,
        &format!(
            "INSERT INTO list_span VALUES (3, {b}, {a}, 100, {l1}, 200, {D1}, 1, {D2}, 0), \
             (3, {zero}, {a}, 100, {l1}, 200, {D1}, 1, {D2}, 0), (3, {zero}, {a}, 200, {l2}, {NONE}, {D2}, 0, {D2}, 0)",
            a = key(0xa1),
            b = key(0xb0),
            l1 = key(0x11),
            l2 = key(0x22)
        ),
    )
    .await;
    let spans = |as_of: &str| {
        let (a, l1, l2) = (hex(0xa1), hex(0x11), hex(0x22));
        [
            format!("{} {a} 100 200 {l1} 2026-11-03 true {as_of}", hex(0xb0)),
            format!("\\N {a} 100 200 {l1} 2026-11-03 true {as_of}"),
            format!("\\N {a} 200 \\N {l2} 2026-11-04 false {as_of}"),
        ]
    };
    assert_eq!(
        read(&db, "follow_span").await,
        spans("\\N"),
        "no checkpoint"
    );
    done(&db, "list_span", D2).await;
    assert_eq!(read(&db, "follow_span").await, spans("2026-11-04"));
    run(
        &db,
        &format!(
            "INSERT INTO list_span VALUES (10000, {m}, {one}, 100, {one}, {NONE}, {D1}, 1, {D2}, 0), \
             (10000, {m}, {two}, 100, {two}, {NONE}, {D1}, 1, {D2}, 0), \
             (10000, {m}, {three}, 100, {three}, 200, {D1}, 1, {D2}, 0), \
             (10000, {m}, {four}, 100, {four}, {NONE}, {D1}, 1, {D2}, 1)",
            m = key(9),
            one = key(1),
            two = key(2),
            three = key(3),
            four = key(4)
        ),
    )
    .await;
    assert_eq!(
        read(&db, "mutes").await,
        [1, 2].map(|muter| format!("{} {} 2026-11-04", hex(9), hex(muter)))
    );

    let write_run = async |run_id: u32, end: u8, converged: u8, service: u8| {
        run(
            &db,
            &format!(
                "INSERT INTO rank_runs VALUES ({run_id}, {D1}, '2026-11-04 02:00:00.000', '2026-11-04 02:00:{end}.500', \
                 [{}, {}], {}, 1, 3, 2, 1, 4, 1, 80, 0.5, {converged}, 2, 0.625, {})",
                key(1),
                key(2),
                key(0xee),
                key(service)
            ),
        )
        .await;
    };
    let shown = |run_id: u32, end: u8, converged: bool, service: &str| {
        format!(
            "{run_id} 2026-11-03 2026-11-04 02:00:00.000 2026-11-04 02:00:{end}.500 ['{}','{}'] {} 1 3 2 1 4 1 80 0.5 \
             {converged} 2 0.625 {service}",
            hex(1),
            hex(2),
            hex(0xee)
        )
    };
    write_run(6, 10, 0, 0).await;
    let ranked = |run_id: u32, by: u32| {
        format!(
            "INSERT INTO rank VALUES ({run_id}, 0, {}, 1, 0.625, 100, 1, {by}, 77, 3, 2, 1, 1, 4), \
             ({run_id}, 1, {}, 0, 0.375, 0, 2, 0, {NONE}, 0, 0, 0, 0, 0)",
            key(2),
            key(1)
        )
    };
    let keys = |by: u32, run: &str| {
        [
            format!("{} 1 100 0.625 {by} 5 2 1 1 4 77 {run}", hex(2)),
            format!("{} 2 0 0.375 0 0 0 0 0 0 \\N {run}", hex(1)),
        ]
    };
    assert_eq!(read(&db, "rank_runs").await, [shown(6, 10, false, "\\N")]);
    assert_eq!(read(&db, "rank").await, [""; 0], "no run converged");
    run(&db, &ranked(7, 40)).await;
    assert_eq!(read(&db, "rank").await, [""; 0], "keys with no run");
    write_run(7, 11, 1, 0).await;
    assert_eq!(
        read(&db, "rank").await,
        keys(40, &shown(7, 11, true, "\\N"))
    );
    run(&db, &ranked(8, 41)).await;
    write_run(8, 12, 1, 0x5e).await;
    write_run(8, 13, 1, 0x5e).await;
    write_run(9, 14, 0, 0x5e).await;
    let newest = shown(8, 13, true, &hex(0x5e));
    assert_eq!(read(&db, "rank").await, keys(41, &newest));
    assert_eq!(
        read(&db, "rank_runs").await,
        [
            shown(6, 10, false, "\\N"),
            shown(7, 11, true, "\\N"),
            newest,
            shown(9, 14, false, &hex(0x5e)),
        ]
    );
    run(&db, "ALTER TABLE rank DROP PARTITION 8").await;
    let before = keys(40, &shown(7, 11, true, "\\N"));
    assert_eq!(read(&db, "rank").await, before, "the newest has no key");
}

// Property: bb.zap_month gives the receipts and the msat of the insert days up to as_of, a key written twice once, and
// the nearest-rank median of the amounts of these days together: the lower of the two middle amounts of an even number,
// the middle one of an odd number, NULL when no receipt counts; each other class has its own count; a sum reaches
// 2^64 - 1. The three target types of one receipt stay apart. The table answers for the first day alone.
// bb.zap_signer_month sums each count per month and signer. Source of truth: the amounts written here, sorted and summed by hand;
// docs/spec/statistics.md#zap-month.
#[tokio::test]
async fn zap_views() {
    let db = database().await;
    let twice = format!(
        "INSERT INTO zap_month VALUES (202611, 'p', {}, {D2}, 1, 2000, [2000], 0, 1, 1, 1, 9, 1, 7)",
        key(1)
    );
    for sql in [
        &format!(
            "INSERT INTO zap_month VALUES \
             (202611, 'p', {k1}, {D1}, 3, 9000, [5000, 1000, 3000], 2, 0, 0, 1, 50, 0, 0), \
             (202611, 'p', {k1}, {D3}, 1, 1, [1], 0, 0, 0, 0, 0, 0, 0), \
             (202611, 'e', {k1}, {D1}, 1, 9, [9], 0, 0, 0, 0, 0, 0, 0), \
             (202611, 'e', {k1}, {D2}, 2, 8, [7, 1], 0, 0, 0, 0, 0, 0, 0), \
             (202611, 'P', {k1}, {D1}, 0, 0, [], 3, 0, 0, 0, 0, 0, 0), \
             (202610, 'p', {k2}, {D1}, 1, 18446744073709551614, [18446744073709551614], 0, 0, 0, 0, 0, 0, 0), \
             (202610, 'p', {k2}, {D2}, 1, 1, [1], 0, 0, 0, 0, 0, 0, 0)",
            k1 = key(1),
            k2 = key(2)
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    let expected = |first: String| {
        [
            format!(
                "2026-10-01 p {} 2 18446744073709551615 1 0 0 0 0 0 0 0 2026-11-04",
                hex(2)
            ),
            first,
            format!("2026-11-01 e {} 3 17 7 0 0 0 0 0 0 0 2026-11-04", hex(1)),
            format!("2026-11-01 P {} 0 0 \\N 3 0 0 0 0 0 0 2026-11-04", hex(1)),
        ]
    };
    done(&db, "zap_month", D2).await;
    assert_eq!(
        read(&db, "zap_month").await,
        expected(format!(
            "2026-11-01 p {} 4 11000 2000 2 1 1 2 59 1 7 2026-11-04",
            hex(1)
        ))
    );
    let first_day = format!(
        "SELECT concat(toString(sum(receipts)), ' ', toString(sum(msat)), ' ', toString(sum(invalid))) \
         FROM bigbrotr.zap_month FINAL WHERE month = 202611 AND target_type = 'p' AND target = {} AND ins <= {D1}",
        key(1)
    );
    assert_eq!(fixture::rows(&db, &first_day).await, ["3 9000 2"]);

    let twice = format!(
        "INSERT INTO zap_signer_month VALUES (202611, {}, {D2}, 4, 1, 0, 0, 0, 0, 9)",
        key(1)
    );
    for sql in [
        &format!(
            "INSERT INTO zap_signer_month VALUES (202611, {k1}, {D1}, 3, 1, 2, 3, 4, 5, 6), \
             (202611, {k1}, {D3}, 100, 100, 100, 100, 100, 100, 100), (202611, {k2}, {D1}, 1, 0, 0, 0, 0, 0, 0), \
             (202610, {k1}, {D1}, 0, 2, 0, 0, 0, 0, 0)",
            k1 = key(1),
            k2 = key(2)
        ),
        &twice,
        &twice,
    ] {
        run(&db, sql).await;
    }
    done(&db, "zap_signer_month", D2).await;
    assert_eq!(
        read(&db, "zap_signer_month").await,
        [
            format!("2026-10-01 {} 0 2 0 0 0 0 0 2026-11-04", hex(1)),
            format!("2026-11-01 {} 7 2 2 3 4 5 15 2026-11-04", hex(1)),
            format!("2026-11-01 {} 1 0 0 0 0 0 0 2026-11-04", hex(2)),
        ]
    );
}
