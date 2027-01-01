//! The views of what a day and the ranking fill, and of the relays, read as the readers read them. The rows of the tables are
//! written here by hand, and so are the rows expected of a view.

use bigbrotr_store::testkit::TempDb;

use crate::fixture;

/// 2026-11-03, 2026-11-04 and 2026-11-05: 20,788 is 2026-12-01.
const D1: u16 = 20_760;
const D2: u16 = 20_761;
const D3: u16 = 20_762;

/// The views of this file, each with an order that no two of its rows share. All but the last have the name of their table.
const VIEWS: [(&str, &str); 6] = [
    ("author_counts", "pubkey"),
    ("follow_spans", "followed, follower, valid_from, list_id"),
    ("mutes", "muted, muter"),
    ("rank", "position"),
    ("rank_runs", "run"),
    ("relay_urls", "relay_url_id"),
];

/// A pair whose tables keep every row of an insert until a read merges them.
async fn database() -> TempDb {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    for table in ["author_counts", "list_span", "rank", "rank_runs"] {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'ws://a.example', 'clearnet', 1), (3, 'wss://b.example', 'clearnet', 2)",
    )
    .await;
    db
}

/// Runs `sql` as the user of the engine URL. An insert keeps two rows of one key as they are.
async fn run(db: &TempDb, sql: &str) {
    db.clickhouse()
        .clone()
        .with_setting("optimize_on_insert", "0")
        .query_raw(sql)
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Writes the checkpoint of `table`: its job has ended insert day `day`.
async fn done(db: &TempDb, table: &str, day: u16) {
    run(
        db,
        &format!(
            "INSERT INTO derived_state (tbl, done_insert_day, epoch, map_version, oldest_map_version, kept_months, state, updated) \
             VALUES ('{table}', {day}, 1, 0, NULL, [], 'ok', now64(3))"
        ),
    )
    .await;
}

/// The rows of `bb.<view>`, one line each, the columns with a space between; NULL is `\N`. `reader`
/// reads the same as the `reader_public` of this test, which gets a grant on every view here: its session ignores the
/// SETTINGS of a view.
async fn read(db: &TempDb, view: &str) -> Vec<String> {
    columns(db, view, "*").await
}

/// The `columns` of these rows.
async fn columns(db: &TempDb, view: &str, columns: &str) -> Vec<String> {
    let order = VIEWS.iter().find(|(v, _)| *v == view).unwrap().1;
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

// Property: a view of an empty table has no row, never a row of zeros, with no checkpoint and with one; and rows of a day
// that has no checkpoint yet are in no view that sums insert days.
#[tokio::test]
async fn views_of_empty_tables() {
    let db = database().await;
    for view in [
        "author_counts",
        "follow_spans",
        "mutes",
        "rank",
        "rank_runs",
    ] {
        assert_eq!(read(&db, view).await, [""; 0], "{view}");
        done(&db, view, D1).await;
        assert_eq!(read(&db, view).await, [""; 0], "{view} with a checkpoint");
    }

    let db = database().await;
    let row = format!("({}, {D1}, 1, 1, 1, 1, 1, 1)", key(1));
    run(&db, &format!("INSERT INTO author_counts VALUES {row}")).await;
    assert_eq!(read(&db, "author_counts").await, [""; 0], "no checkpoint");
    done(&db, "author_counts", D1).await;
    assert_eq!(read(&db, "author_counts").await.len(), 1);
}

/// Writes the row of the latest `nip11` check of `relay` at `at`, with the document whose hash is 32 bytes `doc`.
async fn nip11(db: &TempDb, relay: u32, at: &str, doc: Option<u8>) {
    let doc = doc.map_or("NULL".to_owned(), key);
    run(
        db,
        &format!(
            "INSERT INTO relay_latest (host, relay_url_id, type, port, at, status, reason, ms, doc, health) \
             VALUES (1, {relay}, 'nip11', 0, '{at}', 'ok', '', 9, {doc}, '')"
        ),
    )
    .await;
}

// Property: bb.relay_urls gives per address the software and the version that its latest NIP-11 document states, by the
// newest rules that read it; NULL for an address that no check asked, whose latest check got no document, and for a
// field that the document does not state. Source of truth: the documents written here; the views.
#[tokio::test]
async fn relay_reads_its_latest_document() {
    let db = database().await;
    let facts = "relay_url_id, software, version";
    assert_eq!(
        columns(&db, "relay_urls", facts).await,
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
        columns(&db, "relay_urls", facts).await,
        ["1 https://a.example/x 1.0", "2 y \\N", "3 \\N \\N"]
    );
    nip11(&db, 1, "2026-11-03 00:00:00.000", None).await;
    assert_eq!(
        columns(&db, "relay_urls", facts).await[0],
        "1 \\N \\N",
        "the latest check got no document"
    );
}

// Property: bb.author_counts sums the insert days up to as_of, a key written twice once, with the smallest created_at of
// all days, 0 included, and NULL for a key with no stored event; its notes hold its replies. bb.follow_spans gives NULL
// for the end of the newest list and for the followed key of the row of a list; bb.mutes gives the edges. bb.rank_runs
// gives every run, the last write of each. bb.rank gives the newest run that converged and no other: not the run after
// it that did not converge, not the converged one before; with no converged run it has no row. Source of truth: the
// rows written here by hand.
#[tokio::test]
async fn the_counts_the_lists_and_the_ranking() {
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
        read(&db, "follow_spans").await,
        spans("\\N"),
        "no checkpoint"
    );
    done(&db, "list_span", D2).await;
    assert_eq!(read(&db, "follow_spans").await, spans("2026-11-04"));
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
