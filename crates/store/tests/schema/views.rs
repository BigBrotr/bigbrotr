//! The base and lookup views of `bb` (docs/spec/data.md#views), read as the user `reader` with its real grants.

use bigbrotr_store::testkit::TempDb;

use crate::fixture::{
    self, C_MAX, C1, E1, E2, E3, E4, E5, E6, E7, E8, F1, HOUR, INS, INS_NEW, INS_OLD, NOV, P1, P2,
    S0,
};

/// Every row of each scan view, as TSV lines in a fixed order.
async fn scan_views(db: &TempDb) -> Vec<(&'static str, Vec<String>)> {
    let mut out = Vec::new();
    for view in [
        "event",
        "sighting",
        "relay",
        "session",
        "sample",
        "relay_check_latest",
        "derived_state",
    ] {
        let rows = fixture::rows(
            db,
            &format!("SELECT formatRowNoNewline('TSV', *) AS r FROM bb.{view} ORDER BY r"),
        )
        .await;
        out.push((view, rows));
    }
    out
}

// Property: every scan view is exact at any part count: after the same epoch fixture is written three times, each
// view returns the rows of one write, while the record tables hold three copies; and every relay column applies the
// relay map, so an alias address names its canonical relay, except bb.session and bb.relay.url, which name the
// address. Source of truth: the fixture (8 ids, the sightings grouped by hand by event, canonical relay, method,
// access and source, 11 addresses, 17 sessions, 1 sample, the latest check per relay and type, 1 derived row), and
// the record tables read with GROUP BY the key, an exact form other than the FINAL of the views.
#[tokio::test]
async fn views_exact_after_replay() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    let once = scan_views(&db).await;
    fixture::again(&db).await;
    fixture::again(&db).await;
    assert_eq!(scan_views(&db).await, once, "three writes read as one");

    let raw: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(
        raw,
        3 * 10,
        "the record holds every copy: the parts did not merge"
    );
    let counts: Vec<(&str, usize)> = once.iter().map(|(v, r)| (*v, r.len())).collect();
    assert_eq!(
        counts,
        [
            ("event", 8),
            ("sighting", 10),
            ("relay", 11),
            ("session", 17),
            ("sample", 1),
            ("relay_check_latest", 4),
            ("derived_state", 1),
        ]
    );

    // bb.event row for row against events grouped by its key, the version rule written out: the highest ver
    let event = "SELECT formatRowNoNewline('TSV', *) AS r FROM bb.event ORDER BY r";
    let grouped = "SELECT formatRowNoNewline('TSV', lower(hex(id)), lower(hex(pubkey)), kind, created_at, \
                     argMax(tags, ver), if(argMax(level, ver) = 'full', argMax(content, ver), NULL), \
                     if(argMax(level, ver) = 'meta', NULL, lower(hex(argMax(sig, ver)))), argMax(level, ver), \
                     argMax(content_len, ver), argMax(ins, ver)) AS r \
                   FROM bigbrotr.events GROUP BY kind, pubkey, created_at, id ORDER BY r";
    assert_eq!(
        fixture::rows(&db, event).await,
        fixture::rows(&db, grouped).await
    );
    let levels: Vec<(String, String, bool, bool, u16)> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT id, toString(level), content IS NULL, sig IS NULL, ins FROM bb.event ORDER BY id",
        ))
        .fetch_all()
        .await
        .unwrap();
    let want: Vec<(String, String, bool, bool, u16)> = [
        (E1, "full", false, false, INS),
        (E8, "full", false, false, INS), // two full rows: the first insert day
        (E7, "full", false, false, INS),
        (E2, "full", false, false, INS), // a lean and a full row: full
        (E3, "meta", true, true, INS),   // meta: no content, no sig
        (E4, "full", false, false, INS),
        (E5, "full", false, false, INS_OLD),
        (E6, "full", false, false, INS),
    ]
    .into_iter()
    .map(|(id, l, c, s, i)| (id.to_owned(), l.to_owned(), c, s, i))
    .collect();
    let mut want = want;
    want.sort();
    assert_eq!(levels, want);

    // bb.sighting: the sightings grouped by hand; address 3 is relay b
    let sightings: Vec<(String, String, String, String, u16, i64, u16)> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT id, relay_url, method, access, src, toUnixTimestamp64Milli(first_seen), ins FROM bb.sighting \
             ORDER BY id, relay_url, method, access, src",
        ))
        .fetch_all()
        .await
        .unwrap();
    let (a, b) = ("wss://a.example", "wss://b.example");
    let mut want: Vec<(String, String, String, String, u16, i64, u16)> = [
        (E1, a, "import", "anon", 1, F1 + 9_000, INS),
        (E1, a, "live", "anon", 0, F1, INS),
        (E1, b, "req", "anon", 0, F1 + 2_000, INS),
        (E1, b, "req", "auth", 0, F1 + 3_000, INS),
        (E2, b, "neg", "anon", 0, F1 + 20_000, INS),
        (E3, a, "req", "auth", 0, F1 + 30_000, INS),
        (E5, a, "live", "anon", 0, 1_791_000_050_000, INS_OLD),
        (E5, b, "live", "anon", 0, S0 + 10 * HOUR, INS_NEW),
        (E6, a, "live", "anon", 0, F1, INS),
        (E7, b, "req", "anon", 0, F1 + 7_000, INS),
    ]
    .into_iter()
    .map(|(i, r, m, x, s, f, n)| {
        (
            i.to_owned(),
            r.to_owned(),
            m.to_owned(),
            x.to_owned(),
            s,
            f,
            n,
        )
    })
    .collect();
    want.sort();
    assert_eq!(sightings, want);

    // the relay map in every relay column; the address in bb.session and bb.relay.url
    type Relay = (
        u32,
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
    );
    let relays: Vec<Relay> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT relay_id, url, canonical_url, toString(state), state_reason, toString(health), \
             toString(round_outcome), alias_of_url FROM bb.relay WHERE relay_id <= 3 ORDER BY relay_id",
        ))
        .fetch_all()
        .await
        .unwrap();
    let s = |x: &str| x.to_owned();
    assert_eq!(
        relays,
        [
            (
                1,
                s(a),
                s(a),
                s("dormant"),
                s("down-7d"),
                s("down"),
                s("refused"),
                None
            ),
            (2, s(b), s(b), s(""), s(""), s(""), s(""), None),
            (
                3,
                s("ws://b.example"),
                s(b),
                s("alias"),
                s("alias-test"),
                s("up"),
                s(""),
                Some(s(b))
            ),
        ]
    );
    let session: Vec<String> =
        fixture::rows(&db, "SELECT relay_url FROM bb.session WHERE id = 12").await;
    assert_eq!(session, ["ws://b.example"]);
    let sample: Vec<String> = fixture::rows(
        &db,
        "SELECT concat(id, ' ', relay_url, ' ', toString(claim), ' ', toString(outcome)) FROM bb.sample",
    )
    .await;
    assert_eq!(sample, [format!("{E1} {b} known served")]);
    let checks: Vec<String> = fixture::rows(
        &db,
        "SELECT concat(relay_url, ' ', toString(type), ' ', toString(status), ' ', reason, ' ', \
         ifNull(toString(ms), 'NULL'), ' ', toString(health)) AS r FROM bb.relay_check_latest ORDER BY r",
    )
    .await;
    assert_eq!(
        checks,
        [
            format!("{a} dns ok  5 up"),
            format!("{a} open ok  40 up"),
            format!("{b} dns fail dns NULL down"),
            format!("{b} open fail timeout NULL down"), // the newer row of relay 2, not the alias row with 30 ms
        ]
    );
    assert_eq!(
        fixture::rows(&db, "SELECT concat(tbl, ' ', toString(done_ins), ' ', toString(state)) FROM bb.derived_state").await,
        [format!("relay_latest {INS} ok")]
    );
}

// Property: each lookup view returns the rows of its key and no other: the full id, the author and the tag decide
// over a prefix that collides (E8 has the first 8 bytes of E1, E7 its first 4 and the same kind, created_at and
// author prefix); the order is newest first; a hostile parameter reads nothing and runs no SQL of its own; the delay
// of a created_at that no Int64 of milliseconds holds is NULL. Source of truth: the fixture and the column rules of
// docs/spec/data.md#views (delay_ms for local live sightings only).
#[tokio::test]
async fn lookups_hit_their_key() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    fixture::again(&db).await;

    let by_id = fixture::rows(
        &db,
        &format!(
            "SELECT formatRowNoNewline('TSV', *) FROM bb.event_by_id(id = '{}')",
            E1.to_uppercase()
        ),
    )
    .await;
    let scan = fixture::rows(
        &db,
        &format!("SELECT formatRowNoNewline('TSV', *) FROM bb.event WHERE id = '{E1}'"),
    )
    .await;
    assert_eq!(by_id, scan);
    assert_eq!(by_id.len(), 1);

    let sightings = fixture::rows(
        &db,
        &format!(
            "SELECT concat(relay_url, ' ', method, ' ', access, ' ', toString(src), ' ', \
             toString(toUnixTimestamp64Milli(first_seen)), ' ', ifNull(toString(delay_ms), 'NULL')) AS r \
             FROM bb.sightings_of(id = '{E1}') ORDER BY r"
        ),
    )
    .await;
    assert_eq!(
        sightings,
        [
            format!("wss://a.example import anon 1 {} NULL", F1 + 9_000),
            format!(
                "wss://a.example live anon 0 {F1} {}",
                F1 - i64::try_from(C1).unwrap() * 1_000
            ),
            format!("wss://b.example req anon 0 {} NULL", F1 + 2_000),
            format!("wss://b.example req auth 0 {} NULL", F1 + 3_000),
        ]
    );
    assert_eq!(
        fixture::rows(
            &db,
            &format!("SELECT concat(method, ' ', ifNull(toString(delay_ms), 'NULL')) FROM bb.sightings_of(id = '{E6}')")
        )
        .await,
        ["live NULL"],
        "created_at {C_MAX}"
    );

    let ids = |sql: String| {
        let db = &db;
        async move { fixture::rows(db, &sql).await }
    };
    assert_eq!(
        ids(format!(
            "SELECT id FROM bb.events_of(author = '{P1}', kinds = [])"
        ))
        .await,
        [E6, E2, E8, E1, E7]
    );
    assert_eq!(
        ids(format!(
            "SELECT id FROM bb.events_of(author = '{P2}', kinds = [0, 4])"
        ))
        .await,
        [E3, E4]
    );
    assert_eq!(
        ids(format!(
            "SELECT id FROM bb.events_of(author = '{P1}', kinds = [0])"
        ))
        .await,
        Vec::<String>::new()
    );
    assert_eq!(
        ids("SELECT id FROM bb.feed(kind = 1)".to_owned()).await,
        [E6, E2, E8, E1, E7, E5]
    );
    assert_eq!(
        ids("SELECT id FROM bb.tagged(name = 't', value = 'nostr') ORDER BY id".to_owned()).await,
        [E1, E2]
    );
    assert_eq!(
        ids("SELECT id FROM bb.tagged(name = 't', value = 'bitcoin')".to_owned()).await,
        [E7]
    );
    assert_eq!(
        ids(format!(
            "SELECT concat(id, ' ', pubkey) FROM bb.tagged(name = 'p', value = '{P2}')"
        ))
        .await,
        [format!("{E1} {P1}")]
    );

    // hostile parameters: not hex, a quote, an author of another length
    for sql in [
        "SELECT id FROM bb.event_by_id(id = 'zz'' OR 1 = 1 --')".to_owned(),
        "SELECT id FROM bb.sightings_of(id = '')".to_owned(),
        format!(
            "SELECT id FROM bb.events_of(author = '{}', kinds = [])",
            &P1[..16]
        ),
        "SELECT id FROM bb.tagged(name = 'tt', value = 'nostr')".to_owned(),
    ] {
        assert_eq!(ids(sql.clone()).await, Vec::<String>::new(), "{sql}");
    }
}

/// The 32 bytes that `salt` makes of `n` (an SQL expression): an id or an author of the feed fixture. The hash
/// depends on the type of its argument, so a literal and a `number` of `numbers()` both go through UInt64.
fn bytes32(n: &str, salt: &str) -> String {
    format!(
        "toFixedString(concat(sipHash128(toUInt64({n}), '{salt}'), sipHash128(toUInt64({n}), '{salt}2')), 32)"
    )
}

/// The id of event `n` of the batch `ins` of the feed fixture.
fn feed_id(n: &str, ins: u16) -> String {
    bytes32(&format!("{n} + {ins} * 10000000"), "id")
}

/// Write `rows` events of `kind` by SQL, row `number` by the author and at the created_at of the SQL expressions
/// given, with `ins` as the mark of the batch; then its locator rows `locators` times.
async fn feed_events(
    db: &TempDb,
    rows: u64,
    kind: u16,
    author: &str,
    created_at: &str,
    ins: u16,
    locators: u8,
) {
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT {kind}, {author}, {created_at}, {}, '', [], 'x', 1, 'full', {ins} FROM numbers({rows})",
            feed_id("number", ins),
        ))
        .execute()
        .await
        .unwrap();
    feed_locators(db, ins, locators).await;
}

/// Write the id_index and by_time rows of the batch `ins` `times` times, each time as an insert of its own: a
/// replayed epoch, a level raise and a rebuilt day each write a locator row again.
async fn feed_locators(db: &TempDb, ins: u16, times: u8) {
    for _ in 0..times {
        for sql in [
            "INSERT INTO by_time SELECT kind, created_at, substring(id, 1, 8), substring(pubkey, 1, 4)",
            "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4)",
        ] {
            db.clickhouse()
                .query_raw(&format!("{sql} FROM events WHERE ins = {ins}"))
                .execute()
                .await
                .unwrap();
        }
    }
}

/// Stops the merges of by_time, so that each write of a locator row stays a copy in a part of its own.
async fn keep_locator_copies(db: &TempDb) {
    db.clickhouse()
        .query_raw(&format!("SYSTEM STOP MERGES {}.by_time", db.name()))
        .execute()
        .await
        .unwrap();
}

/// The by_time rows of kind 1, every copy counted.
async fn locator_rows(db: &TempDb) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM by_time WHERE kind = 1")
        .fetch_one()
        .await
        .unwrap()
}

/// The most rows that bb.feed reads: 2 granules of events per event, and of by_time 4 blocks of one granule from each
/// stream of the read in key order (measured 2: the block in the merge of the parts and the block that waits before
/// it). A stream is a part, and 4 more because the 4 threads of reader split a large part. A part smaller than the 4
/// blocks is read whole, so each copy of the newest rows counts. Source: the parts of by_time, and the granule of
/// 1,024 rows of both tables (0001_record.sql).
async fn feed_bound(db: &TempDb) -> u64 {
    let locators: u64 = db
        .clickhouse()
        .query(
            "SELECT sum(least(rows, 4 * 1024)) + 4 * 4 * 1024 FROM system.parts \
             WHERE database = ? AND table = 'by_time' AND active",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap();
    2 * 100 * 1024 + locators
}

/// The rows of `sql` as `reader`, with the rows it read and its peak memory from the query log. The `QueryFinish` row
/// can come after the answer (`TempDb::query_log`), so the read waits for it.
async fn read_cost(db: &TempDb, sql: &str, phase: &str) -> (Vec<String>, u64, u64) {
    let ids: Vec<String> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(db, sql))
        .with_setting("query_id", format!("{}_{phase}", db.name()))
        .fetch_all()
        .await
        .unwrap();
    let log: Vec<(u64, u64)> = db
        .query_log(
            &format!(
                "SELECT read_rows, memory_usage FROM system.query_log \
                 WHERE query_id = concat(?, '_{phase}') AND type = 'QueryFinish'"
            ),
            1,
        )
        .await;
    let [(read, memory)] = log[..] else {
        panic!("the query log of {phase} has not one QueryFinish row: {log:?}")
    };
    (ids, read, memory)
}

// Property: bb.feed reads the newest 100 events of a kind, and bb.event_by_id one event, on their own key ranges, so
// their rows read and their memory do not grow with the size of the kind. With 250,000 events of kind 1, and then with
// 1,210,121 (older events; 200,000 more by the author of the newest event; an author with the 4-byte prefix of author
// 60, with an event at its created_at that has no locator row; 100,000 newer events of kind 7), the feed is the same
// 100 events, it reads at most the rows of feed_bound, and its memory at most doubles; bb.event_by_id of the newest
// event (of the author with 200,000 events) reads at most 4 granules. Then the locator rows of the head events are
// in 50 unmerged parts: the same 100 events, and feed_bound grows by the rows of the copies only; and a caller that
// sets the five settings of the view to their other values gets the same 100 events under the same bound. The views
// of the first review read every event of the kind twice (6,006,144 rows at 3 M, 180 B of memory per event) and every
// event of the kind and month. Source of truth: the head events written here (author i writes event i at T0 + i, i <
// 120, its locator rows twice: the feed is i = 119 down to 20), and the parts and granules of feed_bound.
#[tokio::test]
async fn lookups_do_not_grow_with_the_kind() {
    const T0: u64 = 1_734_000_000; // 2024-12-12
    let db = TempDb::new().await;
    keep_locator_copies(&db).await;
    let author = |n: &str| bytes32(n, "author");
    feed_events(
        &db,
        120,
        1,
        &author("number"),
        &format!("{T0} + number"),
        1,
        2,
    )
    .await;
    // 250,000 older events of 5,000 authors over the 40 days before T0
    let filler = bytes32("number % 5000", "filler");
    feed_events(
        &db,
        250_000,
        1,
        &filler,
        &format!("{T0} - 1 - number % 3456000"),
        2,
        1,
    )
    .await;
    let optimize = || async {
        db.clickhouse()
            .query("OPTIMIZE TABLE events FINAL")
            .execute()
            .await
            .unwrap();
    };
    optimize().await;
    let expected: Vec<String> = db
        .clickhouse()
        .query(&format!(
            "SELECT lower(hex({})) FROM numbers(20, 100) ORDER BY number DESC",
            feed_id("number", 1)
        ))
        .fetch_all()
        .await
        .unwrap();
    let feed = "SELECT id FROM bb.feed(kind = 1)";
    let (small, read_small, memory_small) = read_cost(&db, feed, "feed_small").await;
    assert_eq!(small, expected);
    let bound_small = feed_bound(&db).await;
    // a kind with no locator row: every term is the range of a row of zeros
    assert_eq!(
        fixture::rows(&db, "SELECT id FROM bb.feed(kind = 2)").await,
        Vec::<String>::new()
    );

    let filler = bytes32("number % 20000", "filler");
    feed_events(
        &db,
        750_000,
        1,
        &filler,
        &format!("{T0} - 1 - number * 7 % 34560000"),
        3,
        1,
    )
    .await;
    feed_events(
        &db,
        200_000,
        1,
        &author("119"),
        &format!("{T0} - 1 - number * 5"),
        4,
        1,
    )
    .await;
    let collide = format!(
        "toFixedString(concat(substring({}, 1, 4), substring({}, 5, 28)), 32)",
        author("60"),
        author("1000000")
    );
    feed_events(&db, 1, 1, &collide, &format!("{T0} + 60"), 5, 0).await;
    feed_events(
        &db,
        10_000,
        1,
        &collide,
        &format!("{T0} - 1 - number * 60"),
        6,
        1,
    )
    .await;
    let other = bytes32("number % 1000", "other");
    feed_events(
        &db,
        100_000,
        7,
        &other,
        &format!("{T0} + 1000 + number"),
        7,
        1,
    )
    .await;
    optimize().await;
    let kind: u64 = db
        .clickhouse()
        .query("SELECT count() FROM (SELECT id FROM events FINAL WHERE kind = 1)")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(kind, 120 + 250_000 + 750_000 + 200_000 + 1 + 10_000);
    let (large, read_large, memory_large) = read_cost(&db, feed, "feed_large").await;
    assert_eq!(large, expected);
    let (one, read_one, _) = read_cost(
        &db,
        &format!("SELECT id FROM bb.event_by_id(id = '{}')", expected[0]),
        "by_id",
    )
    .await;
    assert_eq!(one, &expected[..1]);
    assert!(read_one <= 4 * 1024, "bb.event_by_id read {read_one} rows");
    let bound = feed_bound(&db).await;
    assert!(
        read_small <= bound_small && read_large <= bound,
        "rows read {read_small}, then {read_large}; bounds {bound_small}, {bound}"
    );
    assert!(
        memory_large <= 2 * memory_small,
        "memory {memory_small} B, then {memory_large} B with 5 times the kind"
    );

    feed_locators(&db, 1, 48).await;
    assert_eq!(locator_rows(&db).await, 1_210_000 + 50 * 120);
    let (copies, read_copies, _) = read_cost(&db, feed, "feed_copies").await;
    assert_eq!(copies, expected);
    // the view sets each of the five: with one left out, this read passes the bound
    let (caller, read_caller, _) = read_cost(
        &db,
        &format!(
            "{feed} SETTINGS read_in_order_use_buffering = 1, max_block_size = 65409, optimize_read_in_order = 0, \
             query_plan_read_in_order = 0, query_plan_enable_optimizations = 0"
        ),
        "feed_caller",
    )
    .await;
    assert_eq!(caller, expected);
    let bound = feed_bound(&db).await;
    assert!(
        read_copies <= bound && read_caller <= bound,
        "rows read {read_copies} with 50 copies, {read_caller} with the settings of the caller; bound {bound}"
    );
}

// Property: bb.tagged reads the events key range of each author of the tag, so its rows read do not grow with the kind,
// for up to 100 authors; the answer is the same above that. 300,000 events of kind 1 in 5,000 authors over 32 days,
// the tag t = a on 100 of them by 100 authors, t = b on 101 by 101 authors, and t = c on 3 events of one author with
// 50,000 events. The reads of a and c stay under 2 granules for each tag row, 2% of the kind for c; b is read
// over the kind and the months. Hostile: a tag with no row, and an author whose 4-byte prefix is that of a tagged one, with an event at
// the same created_at, give nothing. Source of truth: the ids written here, and the read_rows of the query log.
#[tokio::test]
async fn tagged_reads_its_authors_only() {
    const T0: u64 = 1_734_000_000; // 2024-12-12
    const GRANULE: u64 = 1_024; // of events; tags has 8,192
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let at = format!("{T0} - number * 11");
    let filler = bytes32("number % 5000", "filler");
    feed_events(&db, 250_000, 1, &filler, &at, 1, 0).await;
    feed_events(&db, 50_000, 1, &bytes32("7", "busy"), &at, 2, 0).await;
    // The tagged events: author i has event i of its batch.
    for (value, rows, author, ins) in [
        ("a", 100, bytes32("number", "a"), 3),
        ("b", 101, bytes32("number", "b"), 4),
        ("c", 3, bytes32("7", "busy"), 5),
    ] {
        feed_events(&db, rows, 1, &author, &format!("{T0} - number"), ins, 0).await;
        ch.query_raw(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT kind, pubkey, created_at, id, sig, [['t', '{value}']], content, content_len, level, ins - 1 \
             FROM events WHERE ins = {ins}"
        ))
        .execute()
        .await
        .unwrap();
        ch.query_raw(&format!(
            "INSERT INTO tags SELECT 't', '{value}', created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4), ins \
             FROM events WHERE has(tags, ['t', '{value}'])"
        ))
        .execute()
        .await
        .unwrap();
    }
    let collide = format!(
        "toFixedString(concat(substring({}, 1, 4), substring({}, 5, 28)), 32)",
        bytes32("0", "a"),
        bytes32("0", "z")
    );
    feed_events(&db, 1, 1, &collide, &T0.to_string(), 9, 0).await;
    ch.query("OPTIMIZE TABLE events FINAL")
        .execute()
        .await
        .unwrap();

    let sql = |value: &str| {
        format!("SELECT id FROM bb.tagged(name = 't', value = '{value}') ORDER BY id")
    };
    let mut read = Vec::new();
    for (value, rows, ins) in [("a", 100, 3), ("b", 101, 4), ("c", 3, 5), ("none", 0, 6)] {
        let expected: Vec<String> = ch
            .query(&format!(
                "SELECT lower(hex({})) AS id FROM numbers({rows}) ORDER BY id",
                feed_id("number", ins)
            ))
            .fetch_all()
            .await
            .unwrap();
        let (ids, n, _) = read_cost(&db, &sql(value), &format!("tagged_{value}")).await;
        assert_eq!(ids, expected, "t = {value}");
        read.push(n);
    }
    // The tags table is one granule for each of its two reads.
    let locators = 2 * 204;
    assert!(read[0] <= 2 * 100 * GRANULE + locators, "{read:?}");
    assert!(read[2] <= 2 * 3 * GRANULE + locators, "{read:?}");
    assert!(read[3] <= 2 * GRANULE + locators, "{read:?}");
}

// Property: bb.feed is exact at any count of copies of a locator row. 200 events of kind 1, event i at T0 + i, with
// their by_time rows in N unmerged parts, N = 1 to 6 and then 50: at each N the feed is the same 100 events, i = 199
// down to 100. The view of the second review read a window of the newest 400 by_time rows, so it gave 80 events at
// N = 5. Source of truth: the ids written here, and the count of by_time rows, 200 N: no merge removed a copy.
#[tokio::test]
async fn feed_exact_at_any_copy_count() {
    const T0: u64 = 1_734_000_000; // 2024-12-12
    let db = TempDb::new().await;
    keep_locator_copies(&db).await;
    feed_events(
        &db,
        200,
        1,
        &bytes32("number", "author"),
        &format!("{T0} + number"),
        1,
        0,
    )
    .await;
    let expected: Vec<String> = db
        .clickhouse()
        .query(&format!(
            "SELECT lower(hex({})) FROM numbers(100, 100) ORDER BY number DESC",
            feed_id("number", 1)
        ))
        .fetch_all()
        .await
        .unwrap();
    let mut written = 0;
    for copies in [1, 2, 3, 4, 5, 6, 50] {
        feed_locators(&db, 1, copies - written).await;
        written = copies;
        assert_eq!(locator_rows(&db).await, 200 * u64::from(copies));
        assert_eq!(
            fixture::rows(&db, "SELECT id FROM bb.feed(kind = 1)").await,
            expected,
            "{copies} copies of each by_time row"
        );
    }
}

// Property: bb.coverage is the union of the written windows of the closed sessions of one method and access on every
// address of the canonical relay, less their saturated seconds and the months that a prune_log row removed; an open
// session and another access add nothing; two windows that touch join. Source of truth: the sessions of the fixture
// and the rules of docs/spec/data.md#sessions and #presence, worked out by hand.
#[tokio::test]
async fn coverage_unions_closed_windows() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    fixture::again(&db).await;
    let coverage = |relay: &'static str, method: &'static str, access: &'static str| {
        let db = &db;
        async move {
            db.clickhouse_as(&db.reader().await)
                .query(&fixture::views(
                    db,
                    &format!(
                        "SELECT t_from, t_to, sessions FROM bb.coverage(relay_url = '{relay}', method = '{method}', \
                         access = '{access}')"
                    ),
                ))
                .fetch_all::<(u64, u64, u64)>()
                .await
                .unwrap()
        }
    };
    assert_eq!(
        coverage("wss://c.example", "req", "anon").await,
        [
            (NOV, NOV + 100, 1), // [NOV - 100, NOV) was in the removed month 2026-10
            (C1 - 1_000, C1 + 1_000, 2),
            (C1 + 5_000, C1 + 5_500, 1), // the saturated second C1 + 5500 is a hole
            (C1 + 5_501, C1 + 6_000, 1),
        ]
    );
    assert_eq!(
        coverage("wss://c.example", "neg", "anon").await,
        [(C1 + 1_000, C1 + 2_000, 1)]
    );
    assert_eq!(
        coverage("wss://c.example", "req", "auth").await,
        [(C1 + 9_000, C1 + 9_500, 1)]
    );
    // the walk of address 3 counts for relay b, by either URL
    for url in ["wss://b.example", "ws://b.example"] {
        assert_eq!(
            coverage(url, "req", "anon").await,
            [(C1 - 5_000, C1 + 5_000, 1)]
        );
    }
    // live covers no created_at; a refused or inconsistent session covers nothing
    assert_eq!(
        coverage("wss://a.example", "live", "anon").await,
        Vec::<(u64, u64, u64)>::new()
    );
    assert_eq!(
        coverage("wss://d.example", "req", "anon").await,
        Vec::<(u64, u64, u64)>::new()
    );
    assert_eq!(
        coverage("wss://g.example", "neg", "anon").await,
        Vec::<(u64, u64, u64)>::new()
    );
    assert_eq!(
        coverage("wss://nowhere.example", "req", "anon").await,
        Vec::<(u64, u64, u64)>::new()
    );
}

/// The arguments that let a reader name the columns of each parametric view.
const ARGS: [(&str, &str); 8] = [
    ("event_by_id", "(id = '00')"),
    ("sightings_of", "(id = '00')"),
    ("events_of", "(author = '00', kinds = [])"),
    ("feed", "(kind = 1)"),
    ("tagged", "(name = 't', value = 'x')"),
    (
        "coverage",
        "(relay_url = 'x', method = 'req', access = 'anon')",
    ),
    (
        "presence",
        "(relay_url = '', id = '00', at = '2026-12-01 00:00:00.000')",
    ),
    ("presence_of", "(id = '00', at = '2026-12-01 00:00:00.000')"),
];

/// The column list of a `CREATE VIEW` text: name, type and comment of each column, in order.
fn declared(create: &str) -> Vec<(String, String, String)> {
    let open = create.find(" (").unwrap() + 2;
    let (mut depth, mut quoted, mut start) = (1, false, open);
    let mut pieces = Vec::new();
    let b = create.as_bytes();
    let mut i = open;
    while depth > 0 {
        match b[i] {
            b'\\' if quoted => i += 1,
            b'\'' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => depth -= 1,
            b',' if !quoted && depth == 1 => {
                pieces.push(&create[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    pieces.push(&create[start..i - 1]);
    pieces
        .into_iter()
        .map(|p| {
            let p = p.trim();
            let (name, rest) = p.trim_start_matches('`').split_once('`').unwrap();
            let (ty, comment) = rest
                .trim()
                .split_once(" COMMENT '")
                .unwrap_or((rest.trim(), ""));
            (
                name.to_owned(),
                ty.to_owned(),
                comment.trim_end_matches('\'').to_owned(),
            )
        })
        .collect()
}

// Property: the views of v0.3 are exactly the base and lookup views of the issue, each with a comment and a comment on
// every column, and each column a reader gets has the name and type that the view declares. Source of truth: the
// list of views of docs/spec/data.md#views for v0.3, and the result columns that the engine gives the reader
// (DESCRIBE of a SELECT * through the view), against the column list of its CREATE text.
#[tokio::test]
async fn views_declare_their_columns() {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await; // bb.presence reads the dictionary canon
    let views: Vec<(String, String, String)> = db
        .clickhouse()
        .query(
            "SELECT substring(name, 4), create_table_query, comment FROM system.tables \
             WHERE database = currentDatabase() AND engine = 'View' AND startsWith(name, 'bb_') ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let names: Vec<&str> = views.iter().map(|v| v.0.as_str()).collect();
    assert_eq!(
        names,
        [
            "coverage",
            "derived_state",
            "event",
            "event_by_id",
            "events_of",
            "feed",
            "presence",
            "presence_of",
            "relay",
            "relay_check_latest",
            "sample",
            "session",
            "sighting",
            "sightings_of",
            "tagged",
        ]
    );
    for (name, create, comment) in &views {
        assert!(!comment.is_empty(), "{name}: no comment");
        let columns = declared(create);
        for (column, _, c) in &columns {
            assert!(!c.is_empty(), "{name}.{column}: no comment");
        }
        let args = ARGS.iter().find(|(v, _)| v == name).map_or("", |a| a.1);
        type Describe = (String, String, String, String, String, String, String);
        let got: Vec<Describe> = db
            .clickhouse_as(&db.reader().await)
            .query(&fixture::views(
                &db,
                &format!("DESCRIBE (SELECT * FROM bb.{name}{args})"),
            ))
            .fetch_all()
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let got: Vec<(String, String)> = got.into_iter().map(|d| (d.0, d.1)).collect();
        let want: Vec<(String, String)> = columns.into_iter().map(|(n, t, _)| (n, t)).collect();
        assert_eq!(got, want, "{name}");
    }
}
