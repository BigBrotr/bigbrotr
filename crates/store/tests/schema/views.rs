//! The views of `bb` over the record: what they give of one made record, what a lookup reads, and the columns that they
//! declare, read as the user `reader` with its real grants.

use bigbrotr_store::testkit::TempDb;

use crate::fixture::{self, E1, E2, E3, E4, E5, E6, E7, E8, INS, INS_OLD, P1, P2};
use crate::statistics_views;

/// The rows of each view over the record, as text.
async fn scan_views(db: &TempDb) -> Vec<(&'static str, Vec<String>)> {
    let mut out = Vec::new();
    for view in [
        "event",
        "presence_change",
        "relay",
        "reading",
        "relay_check_latest",
        "derived_state",
    ] {
        let sql = format!("SELECT formatRowNoNewline('TSV', *) AS r FROM bb.{view} ORDER BY r");
        out.push((view, fixture::rows(db, &sql).await));
    }
    out
}

// Property: every view over the record is exact at any part count: three writes of the made record that no merge joined, and
// the merged parts, give the rows of one write. An event has the row of its best level, at its first insert day; a relay has
// the last state of its log, NULL with none; a check of a relay is the newest one of its addresses, and each names its
// canonical relay. Source of truth: the made record; what `bb.presence_change` and `bb.reading` say has its own test.
#[tokio::test]
async fn views_exact_after_replay() {
    let db = TempDb::without_fsync().await;
    fixture::write(&db).await;
    let once = scan_views(&db).await;
    fixture::again(&db).await;
    fixture::again(&db).await;
    let raw: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(raw, 3 * 21, "no merge joined the parts");
    assert_eq!(scan_views(&db).await, once, "three writes read as one");
    fixture::merge(&db).await;
    assert_eq!(scan_views(&db).await, once, "merged");

    let levels = "SELECT concat(id, ' ', toString(level), ' ', toString(content IS NULL), ' ', toString(sig IS NULL), ' ', \
                    toString(toUInt16(insert_day))) FROM bb.event WHERE pubkey IN ('{P1}', '{P2}') ORDER BY id"
        .replace("{P1}", P1)
        .replace("{P2}", P2);
    let mut want = [
        format!("{E1} full 0 0 {INS}"),
        format!("{E2} full 0 0 {INS}"), // a lean and a full row
        format!("{E3} meta 1 1 {INS}"),
        format!("{E4} full 0 0 {INS}"),
        format!("{E5} full 0 0 {INS_OLD}"),
        format!("{E6} full 0 0 {INS}"),
        format!("{E7} full 0 0 {INS}"),
        format!("{E8} full 0 0 {INS}"), // two full rows
    ];
    want.sort();
    assert_eq!(fixture::rows(&db, &levels).await, want);

    let relays = "SELECT concat(toString(relay_id), ' ', url, ' ', relay, ' ', ifNull(toString(state), '-'), ' ', \
                    ifNull(state_reason, '-'), ' ', ifNull(toString(health), '-'), ' ', ifNull(toString(round_outcome), '-'), ' ', \
                    ifNull(alias_of, '-')) FROM bb.relay WHERE relay_id <= 3 ORDER BY relay_id";
    assert_eq!(
        fixture::rows(&db, relays).await,
        [
            "1 wss://live.example wss://live.example dormant down-7d down refused -",
            "2 wss://main.example wss://main.example - - - - -",
            "3 ws://main.example wss://main.example alias alias-test up - wss://main.example",
        ]
    );
    let checks = "SELECT concat(relay, ' ', toString(type), ' ', toString(status), ' ', ifNull(reason, '-'), ' ', \
                    ifNull(toString(ms), '-'), ' ', ifNull(toString(health), '-')) AS r FROM bb.relay_check_latest ORDER BY r";
    assert_eq!(
        fixture::rows(&db, checks).await,
        [
            "wss://live.example dns ok - 5 up",
            "wss://live.example open ok - 40 up",
            "wss://main.example dns fail dns - down",
            "wss://main.example open fail timeout - down", // the newer row of its own address, not that of the alias
        ]
    );
}

// Property: an `ssl` row, whose key has the port of the handshake, is a check of the relays of that port alone, and the
// one of port 0 of the relays with no public certificate: two `wss` relays of a host on two ports, one with a port in its
// path, an IPv6 literal with a port and two with none, whose last group is no port, a `ws` relay and two overlay relays
// have one `ssl` row each, and the `dns` row of its host. Source of truth:
// docs/spec/census.md#checks ("Not applicable"); the rows written here.
#[tokio::test]
async fn an_ssl_check_is_of_its_port() {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    for sql in [
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://p.example', 'clearnet', 1), \
         (2, 'wss://p.example:8443', 'clearnet', 1), (3, 'ws://p.example', 'clearnet', 1), \
         (4, 'wss://[2001:db8::1]:444', 'clearnet', 2), (5, 'wss://x.onion', 'tor', 3), \
         (6, 'wss://[2a01:4f8::1]', 'clearnet', 4), (7, 'wss://[2606:4700::1111]/x', 'clearnet', 5), \
         (8, 'wss://x.onion:444', 'tor', 3), (9, 'wss://p.example/a:8443', 'clearnet', 1)",
        "INSERT INTO relay_latest (host, relay, type, port, at, status) VALUES \
         (1, 0, 'ssl', 443, now64(3), 'ok'), (1, 0, 'ssl', 8443, now64(3), 'fail'), (1, 0, 'ssl', 0, now64(3), 'skip'), \
         (2, 0, 'ssl', 444, now64(3), 'ok'), (3, 0, 'ssl', 0, now64(3), 'skip'), \
         (4, 0, 'ssl', 443, now64(3), 'ok'), (5, 0, 'ssl', 443, now64(3), 'fail'), \
         (4, 0, 'dns', 0, now64(3), 'skip'), (5, 0, 'dns', 0, now64(3), 'skip'), \
         (1, 0, 'dns', 0, now64(3), 'ok'), (2, 0, 'dns', 0, now64(3), 'skip'), (3, 0, 'dns', 0, now64(3), 'skip')",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    let rows: Vec<String> = fixture::rows(
        &db,
        "SELECT concat(relay, ' ', toString(type), ' ', toString(status)) AS r FROM bb.relay_check_latest ORDER BY r",
    )
    .await;
    assert_eq!(
        rows,
        [
            "ws://p.example dns ok",
            "ws://p.example ssl skip",
            "wss://[2001:db8::1]:444 dns skip",
            "wss://[2001:db8::1]:444 ssl ok",
            "wss://[2606:4700::1111]/x dns skip",
            "wss://[2606:4700::1111]/x ssl fail",
            "wss://[2a01:4f8::1] dns skip",
            "wss://[2a01:4f8::1] ssl ok",
            "wss://p.example dns ok",
            "wss://p.example ssl ok",
            "wss://p.example/a:8443 dns ok",
            "wss://p.example/a:8443 ssl ok",
            "wss://p.example:8443 dns ok",
            "wss://p.example:8443 ssl fail",
            "wss://x.onion dns skip",
            "wss://x.onion ssl skip",
            "wss://x.onion:444 dns skip",
            "wss://x.onion:444 ssl skip",
        ]
    );
}

// Property: each lookup view returns the rows of its key and no other: the full id, the author and the tag decide over a
// prefix that collides (E8 has the first 8 bytes of E1, E7 its first 4 and the same kind, created_at and author prefix); the
// order is newest first; a hostile parameter reads nothing and runs no SQL of its own. Source of truth: the made record.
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
        "SELECT id FROM bb.presence_changes_of(id = '')".to_owned(),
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
/// blocks is read whole, so each copy of the newest rows counts. Source: the parts of by_time, and the granules
/// of the two tables (0001_record.sql): 256 rows of events, 1,024 of by_time.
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
    2 * 100 * 256 + locators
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

/// A view whose help says that a filter makes the read fast: the insert of 400,000 rows into its table, the read with
/// this filter, and the rows of the answer.
const FAST: [(&str, &str, u64); 12] = [
    (
        "relay_day (relay, day, ins, n) SELECT 10 + number % 200, toDate('2020-01-01') + intDiv(number, 200), 1, 1",
        "bb.relay_day(relay = 'wss://r17.example')",
        2_000,
    ),
    (
        "relay_kind_month (relay, month, kind, ins, n) \
         SELECT 10 + number % 200, 202001 + intDiv(number, 200) % 10, intDiv(number, 2000), 1, 1",
        "bb.relay_kind_month(relay = 'wss://r17.example')",
        2_000,
    ),
    (
        "relay_health_day (relay, day, rounds) SELECT 10 + number % 200, toDate('2020-01-01') + intDiv(number, 200), 1",
        "bb.relay_health_day(relay = 'wss://r17.example')",
        2_000,
    ),
    (
        "overlap (r1, month, r2, n, as_of) \
         SELECT 10 + number % 200, toYYYYMM(toDate('2020-01-01') + INTERVAL intDiv(number, 20000) MONTH), \
                10 + intDiv(number, 200) % 100, 1, 1",
        "bb.overlap WHERE month = '2020-03-01'",
        100 * 99,
    ),
    (
        "facet_month (facet, month, kind, value, ins, events) \
         SELECT ['client', 'hashtag', 'tag', 'bridge'][number % 4 + 1], toDate('2020-01-01') + INTERVAL intDiv(number, 4) % 10 MONTH, \
                1, toString(number), 1, 1",
        "bb.facet_month WHERE facet = 'client' AND month = '2020-03-01'",
        10_000,
    ),
    (
        "facet_day (facet, day, value, ins, events, keys) \
         SELECT ['client', 'hashtag', 'bridge', 'note'][number % 4 + 1], toDate('2020-01-01') + intDiv(number, 4) % 10, \
                toString(number), 1, 1, 1",
        "bb.facet_day WHERE facet = 'client' AND day = '2020-01-03'",
        10_000,
    ),
    (
        "cited_day (ins, ref, target, authors, replies, quotes, reactions, reposts, zaps) \
         SELECT 18262 + number % 100, intDiv(number, 100) % 6, reinterpretAsFixedString(toUInt256(number)), 1, 1, 0, 0, 0, 0",
        "bb.cited_day WHERE insert_day = '2020-01-03' AND reference = 'any'",
        667,
    ),
    (
        "relay_census_day (day, scope, dim, value, relays, counted) \
         SELECT toDate('2020-01-01') + number % 100, 'answered', ['software', 'country'][intDiv(number, 100) % 2 + 1], \
                toString(number), 1, 1",
        "bb.relay_census_day WHERE day = '2020-01-03' AND dim = 'software'",
        2_000,
    ),
    (
        "author_day (day, pk8) SELECT toDate('2020-01-01') + number % 100, reinterpretAsFixedString(number)",
        "bb.author_day WHERE day >= '2020-04-01'",
        36_000,
    ),
    (
        "current (kind, pubkey, d, w, versions) \
         SELECT number % 40, toFixedString(reinterpretAsString(number + 1), 32), '', (1, toFixedString('', 32)), 1",
        "bb.current WHERE kind = 3",
        10_000,
    ),
    (
        "presence_changes (created_at, id, relay, method, noticed_at, insert_day, kind) \
         SELECT 1577836800 + number % 100 * 86400 + intDiv(number, 100) % 1000, SHA256(toString(number)), 10 + number % 200, \
                'req', now64(3), 18262, 1",
        "bb.presence_change WHERE created_at BETWEEN 1578009600 AND 1578095999 AND relay = 'wss://r2.example'",
        2_000,
    ),
    (
        "readings (relay, started_at, method, t_to, ended_at, outcome, insert_day) \
         SELECT 10 + number % 200, toDateTime64('2020-01-15 00:00:00', 3, 'UTC') + INTERVAL number % 10 MONTH + number, 'req', 1, \
                now64(3), 'complete', 18262",
        "bb.reading WHERE started_at >= '2020-10-15 00:00:00.000'",
        40_000,
    ),
];

// Property: the filter that `bb.help` names for a fast read reaches the key of the table: with 400,000 rows in the table
// the read takes at most a quarter of them, and gives every row that has the value. The same view with no filter reads
// them all. Source of truth: the rows written here, and the read_rows of the query log.
#[tokio::test]
async fn a_filter_of_the_help_reads_its_key() {
    const ROWS: u64 = 400_000;
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
    run("INSERT INTO relays (id, url, network, host) \
         SELECT 10 + number, concat('wss://r', toString(number), '.example'), 'clearnet', 10 + number FROM numbers(200)")
        .await;
    for (n, (insert, view, want)) in FAST.iter().enumerate() {
        let table = insert.split(' ').next().unwrap();
        run(&format!("INSERT INTO {insert} FROM numbers({ROWS})")).await;
        run(&format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
             VALUES ('{table}', 30000, 1, 0, NULL, [], 'ok', now64(3))"
        ))
        .await;
        let count = |of: &str| format!("SELECT toString(count()) FROM (SELECT * FROM {of})");
        let (rows, read, _) = read_cost(&db, &count(view), &format!("fast{n}")).await;
        assert_eq!(rows, [want.to_string()], "{view}");
        assert!(read <= ROWS / 4, "{view} read {read} rows");
        if let Some((view, _)) = view.split_once("(relay = ") {
            let all = count(&format!("{view}(relay = '')"));
            let (rows, read, _) = read_cost(&db, &all, &format!("all{n}")).await;
            assert_eq!(rows, [ROWS.to_string()], "{view}");
            assert!(read >= ROWS, "{view} read {read} rows");
        }
    }
}

// Property: bb.feed reads the newest 100 events of a kind, and bb.event_by_id one event, on their own key ranges, so
// their rows read and their memory do not grow with the size of the kind. With 250,000 events of kind 1, and then with
// 1,210,121 (older events; 200,000 more by the author of the newest event; an author with the 4-byte prefix of author
// 60, with an event at its created_at that has no locator row; 100,000 newer events of kind 7), the feed is the same
// 100 events, it reads at most the rows of feed_bound, and its memory at most doubles; bb.event_by_id of the newest
// event (of the author with 200,000 events) reads at most 4 granules, and one of each part of `id_index`. Then the
// locator rows of the head events are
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
    let places: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM system.parts WHERE database = ? AND table = 'id_index' AND active",
        )
        .bind(db.name())
        .fetch_one()
        .await
        .unwrap();
    assert!(
        read_one <= (4 + places) * 256,
        "bb.event_by_id read {read_one} rows, {places} parts of id_index"
    );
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
    const GRANULE: u64 = 256; // of events; tags has 8,192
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
            "INSERT INTO tags SELECT 't', '{value}', created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) \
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

// Property: bb.coverage joins stretches that overlap or touch, over the addresses of a relay, and leaves a hole of one
// second; readings that asked other kinds, another access or another method stand apart; a removed month is out, before 2020
// and from 2040 too, for the readings that began before its removal ended, also when it cuts one stretch in three; a prune
// by kind, author or id takes nothing out. Source of truth: the readings written here.
#[tokio::test]
async fn coverage_joins_what_was_read() {
    const T: u64 = 1_700_000_000; // 2023-11-14
    let (y2020, y2040): (u64, u64) = (1_577_836_800, 2_208_988_800);
    // [2023-10-01, 2023-11-01)
    let october = (1_696_118_400, 1_698_796_800);
    let db = TempDb::without_fsync().await;
    crate::canon_loader(&db).await;
    let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
    run(
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'ws://a.example', 'clearnet', 1), (3, 'wss://b.example', 'clearnet', 2)",
    )
    .await;
    run("INSERT INTO relay_canon VALUES (2, 1, 1, now64(3), 'alias-test')").await;
    run(&format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name())).await;
    // each began one minute after the one before it, on 2100-01-01
    let one = "[(1, 1)]";
    let every = "[(0, 65535)]";
    for (n, (relay, method, access, kinds, from, to)) in [
        (1, "req", "anon", every, T, T + 100),
        (2, "req", "anon", every, T + 50, T + 200),
        (1, "req", "anon", every, T + 200, T + 300),
        (1, "req", "anon", every, T + 301, T + 400),
        (1, "req", "anon", every, T + 310, T + 320),
        (1, "req", "anon", one, T, T + 1),
        (1, "req", "auth", every, T + 1_000, T + 1_001),
        (1, "neg", "anon", every, T + 2_000, T + 2_001),
        (3, "req", "anon", every, 0, u64::MAX),
    ]
    .into_iter()
    .enumerate()
    {
        run(&format!(
            "INSERT INTO readings (relay, started_at, method, access, kinds, t_from, t_to, reached, ended_at, outcome, insert_day) \
             SELECT {relay}, toDateTime64('2100-01-01 00:00:00', 3, 'UTC') + {n} * 60 AS s, '{method}', '{access}', {kinds}, {from}, \
                    {to}, {from}, s + 1, 'complete', 47482"
        ))
        .await;
    }
    let of = async |relay: &str, method: &str, access: &str| {
        let sql = format!(
            "SELECT concat(toString(t_from), ' ', toString(t_to), ' ', toString(kinds), ' ', toString(readings)) \
             FROM bb.coverage(relay = '{relay}', method = '{method}', access = '{access}') ORDER BY t_from, kinds DESC"
        );
        fixture::rows(&db, &sql).await
    };
    let line = |from: u64, to: u64, readings: u64| format!("{from} {to} [(0,65535)] {readings}");
    for url in ["wss://a.example", "ws://a.example"] {
        assert_eq!(
            of(url, "req", "anon").await,
            [
                format!("{T} {} [(1,1)] 1", T + 1),
                line(T, T + 300, 3),
                line(T + 301, T + 400, 2)
            ]
        );
    }
    assert_eq!(
        of("wss://a.example", "req", "auth").await,
        [line(T + 1_000, T + 1_001, 1)]
    );
    assert_eq!(
        of("wss://a.example", "neg", "anon").await,
        [line(T + 2_000, T + 2_001, 1)]
    );
    // the second in which the reading of `b` began: nothing later was asked
    let began = 4_102_444_800 + 8 * 60 + 1;
    assert_eq!(
        of("wss://b.example", "req", "anon").await,
        [line(0, began, 1)]
    );

    for (id, what, arg) in [
        (1, "kind", r#"{"kinds":[1],"before":210001}"#),
        (2, "author", r#""00""#),
        (3, "id", r#"["00"]"#),
        (4, "months", "[0,202310]"),
        (5, "provenance", "[1]"),
    ] {
        // the last one still runs, so no reading began after it
        let (state, end) = if id == 5 {
            ("running", "2020")
        } else {
            ("done", "2101")
        };
        run(&format!(
            "INSERT INTO prune_log VALUES ({id}, '2020-01-01 00:00:00.000', '{what}', '{arg}', ['presence_changes'], '{state}', 3, 1, \
             '{end}-01-01 00:00:00.000')"
        ))
        .await;
    }
    assert_eq!(
        of("wss://b.example", "req", "anon").await,
        [line(y2020, october.0, 1), line(october.1, y2040, 1)]
    );
    assert_eq!(of("wss://a.example", "neg", "anon").await.len(), 1);
}

/// The arguments that let a reader name the columns of each parametric view.
pub(crate) const ARGS: [(&str, &str); 12] = [
    ("event_by_id", "(id = '00')"),
    ("presence_changes_of", "(id = '00')"),
    ("events_of", "(author = '00', kinds = [])"),
    ("feed", "(kind = 1)"),
    ("tagged", "(name = 't', value = 'x')"),
    ("coverage", "(relay = 'x', method = 'req', access = 'anon')"),
    (
        "presence",
        "(relay = '', id = '00', at = '2026-12-01 00:00:00.000')",
    ),
    ("presence_of", "(id = '00', at = '2026-12-01 00:00:00.000')"),
    ("relay_reach", "(days = 30)"),
    ("relay_day", "(relay = '')"),
    ("relay_kind_month", "(relay = '')"),
    ("relay_health_day", "(relay = '')"),
];

// Property: a row of relay_health_day reads under the relay that the loaded map gives its address: its own URL before
// the map has the alias, the canonical URL after, and another one after a later version moves it. A canonical relay
// has one row per day: that of its own address, also when its alias has more rounds; with none of its own, that of
// the alias with the most rounds, and of two equal ones the lower address. A step that wrote a day twice reads once.
// State, health and document are NULL when the day has none, never an empty word. The rows of one relay, by the URL of
// any of its addresses, are those of it among the rows of all. The reader of the test selects it, and cannot insert into the table nor into the view. Source of truth: the rows and map versions written here, and
// docs/spec/data.md#canonical.
#[tokio::test]
async fn relay_health_day_canonical() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    crate::canon_loader(&db).await;
    let run = async |sql: &str| ch.query_raw(sql).execute().await.unwrap();
    let map = async |rows: &str| {
        run(&format!("INSERT INTO relay_canon VALUES {rows}")).await;
        run(&format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name())).await;
    };
    run(
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'ws://a.example', 'clearnet', 1), (3, 'wss://a.example/x', 'clearnet', 1), \
         (4, 'wss://b.example', 'clearnet', 2)",
    )
    .await;
    let days = "INSERT INTO relay_health_day (relay, day, rounds, answered, open_p50_ms, state, health, doc) VALUES \
        (2, '2026-12-01', 24, 20, 100, 'active', 'up', unhex(repeat('0a', 32))), \
        (1, '2026-12-02', 3, 3, 70, 'active', 'up', NULL), \
        (2, '2026-12-02', 24, 21, 90, 'alias', 'up', NULL), \
        (2, '2026-12-03', 4, 1, NULL, 'alias', 'down', NULL), \
        (3, '2026-12-03', 5, 2, NULL, 'alias', 'down', NULL), \
        (2, '2026-12-04', 5, 3, NULL, 'alias', 'up', NULL), \
        (3, '2026-12-04', 5, 4, NULL, 'alias', 'up', NULL), \
        (4, '2026-12-04', 0, 0, NULL, '', '', NULL)";
    run(days).await;
    let read = async || {
        fixture::rows(
            &db,
            "SELECT concat(relay, ' ', toString(day), ' ', toString(rounds), ' ', toString(answered), ' ', \
                      ifNull(toString(open_p50_ms), 'NULL'), ' ', ifNull(toString(state), 'NULL'), ' ', \
                      ifNull(toString(health), 'NULL'), ' ', ifNull(substring(doc, 1, 4), 'NULL')) \
             FROM bb.relay_health_day(relay = '') ORDER BY relay, day",
        )
        .await
    };
    let b = "wss://b.example 2026-12-04 0 0 NULL NULL NULL NULL";
    assert_eq!(
        read().await,
        [
            "ws://a.example 2026-12-01 24 20 100 active up 0a0a",
            "ws://a.example 2026-12-02 24 21 90 alias up NULL",
            "ws://a.example 2026-12-03 4 1 NULL alias down NULL",
            "ws://a.example 2026-12-04 5 3 NULL alias up NULL",
            "wss://a.example 2026-12-02 3 3 70 active up NULL",
            "wss://a.example/x 2026-12-03 5 2 NULL alias down NULL",
            "wss://a.example/x 2026-12-04 5 4 NULL alias up NULL",
            b,
        ]
    );
    map("(2, 1, 1, now64(3), 'alias-test'), (3, 1, 1, now64(3), 'alias-test')").await;
    let mapped = [
        "wss://a.example 2026-12-01 24 20 100 active up 0a0a",
        "wss://a.example 2026-12-02 3 3 70 active up NULL",
        "wss://a.example 2026-12-03 5 2 NULL alias down NULL",
        "wss://a.example 2026-12-04 5 3 NULL alias up NULL",
        b,
    ];
    assert_eq!(read().await, mapped);
    run("SYSTEM STOP MERGES relay_health_day").await;
    run(days).await;
    assert_eq!(read().await, mapped, "a day written twice");
    map("(2, 4, 2, now64(3), 'operator')").await;
    assert_eq!(
        read().await,
        [
            "wss://a.example 2026-12-02 3 3 70 active up NULL",
            "wss://a.example 2026-12-03 5 2 NULL alias down NULL",
            "wss://a.example 2026-12-04 5 4 NULL alias up NULL",
            "wss://b.example 2026-12-01 24 20 100 active up 0a0a",
            "wss://b.example 2026-12-02 24 21 90 alias up NULL",
            "wss://b.example 2026-12-03 4 1 NULL alias down NULL",
            b,
        ]
    );
    for (url, days) in [
        ("wss://a.example", 3),
        ("wss://a.example/x", 3),
        ("wss://b.example", 4),
        ("ws://a.example", 4),
        ("wss://none.example", 0),
    ] {
        let sql = format!(
            "SELECT concat(relay, ' ', toString(count())) FROM bb.relay_health_day(relay = '{url}') GROUP BY relay"
        );
        let relay = if days == 4 {
            "wss://b.example"
        } else {
            "wss://a.example"
        };
        let want: Vec<String> = (days > 0)
            .then(|| format!("{relay} {days}"))
            .into_iter()
            .collect();
        assert_eq!(fixture::rows(&db, &sql).await, want, "{url}");
    }

    let reader = db.clickhouse_as(&db.reader().await);
    for sql in [
        "INSERT INTO bigbrotr.relay_health_day (relay, day) VALUES (1, '2026-12-05')",
        "INSERT INTO bb.relay_health_day SELECT 1",
    ] {
        let e = reader
            .query_raw(&fixture::views(&db, sql))
            .execute()
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("READONLY") || e.contains("ACCESS_DENIED"),
            "{sql}: {e}"
        );
    }
}

// Property: bb.relay_removal_month counts the rows of every audit day of a month under each cause, and as `audited` the
// ids of one pass: per month of created_at the largest day, summed over those months. Two audit days over one window
// give the larger one. A relay with `audited` 0 has no share. A row written twice counts once, a row after the
// checkpoint is not read. Source of truth: the rows written here, summed by hand;
// docs/spec/statistics.md#relay-removal-month.
#[tokio::test]
async fn relay_removal_month_one_pass() {
    let db = statistics_views::database().await;
    let rows = "INSERT INTO relay_removal_month VALUES \
        (1, 202611, 202610, 20760, 1, 2, 3, 4, 5, 6, 100), (1, 202611, 202610, 20761, 0, 0, 0, 0, 5, 1, 140), \
        (1, 202611, 202609, 20760, 0, 0, 0, 0, 2, 0, 60), (1, 202612, 202610, 20790, 0, 0, 0, 0, 1, 0, 8), \
        (3, 202611, 202610, 20761, 0, 0, 0, 0, 7, 0, 0), (3, 202612, 202610, 20800, 0, 0, 0, 0, 9, 0, 9)";
    statistics_views::run(&db, rows).await;
    assert_eq!(
        statistics_views::read(&db, "relay_removal_month").await,
        [""; 0]
    );
    statistics_views::run(&db, rows).await;
    statistics_views::done(&db, "relay_removal_month", 20790).await;
    assert_eq!(
        statistics_views::read(&db, "relay_removal_month").await,
        [
            "wss://a.example 2026-11-01 1 2 3 4 12 7 200 0.06 2026-12-03",
            "wss://a.example 2026-12-01 0 0 0 0 1 0 8 0.125 2026-12-03",
            "wss://b.example 2026-11-01 0 0 0 0 7 0 0 \\N 2026-12-03",
        ]
    );
}

// Property: bb.delay_first and bb.relay_lag give their tables summed over the insert days up to the checkpoint, each bucket by
// its two bounds, with the arrivals before created_at under NULL; a row written twice counts once. Source of truth: the rows
// written here, summed by hand.
#[tokio::test]
async fn delays_sum_up_to_the_checkpoint() {
    use statistics_views::{done, read, run};
    let db = statistics_views::database().await;
    let delays = "INSERT INTO delay_first VALUES (202611, 1, -1, 'no', 20760, 2), (202611, 1, 0, 'no', 20760, 3), \
        (202611, 1, 0, 'no', 20761, 4), (202611, 1, 1, 'no', 20761, 5), (202611, 1, 12, 'sync', 20761, 6), \
        (202611, 1, 12, 'backdated', 20761, 7), (202611, 1, 31, 'unclassified', 20761, 1), (202611, 7, 0, 'no', 20762, 9)";
    let lags = "INSERT INTO relay_lag VALUES (1, 202611, 0, 20760, 2), (1, 202611, 0, 20761, 3), \
        (3, 202611, 4, 20761, 1), (3, 202611, 4, 20762, 9)";
    for (table, sql) in [("delay_first", delays), ("relay_lag", lags)] {
        run(&db, sql).await;
        run(&db, sql).await;
        assert_eq!(read(&db, table).await, [""; 0], "{table}");
        done(&db, table, 20761).await;
    }
    assert_eq!(
        read(&db, "delay_first").await,
        [
            "2026-11-01 1 \\N 0 no 2 2026-11-04",
            "2026-11-01 1 0 1 no 7 2026-11-04",
            "2026-11-01 1 1 2 no 5 2026-11-04",
            "2026-11-01 1 2048 4096 sync 6 2026-11-04",
            "2026-11-01 1 2048 4096 backdated 7 2026-11-04",
            "2026-11-01 1 1073741824 2147483648 unclassified 1 2026-11-04",
        ]
    );
    assert_eq!(
        read(&db, "relay_lag").await,
        [
            "wss://a.example 2026-11-01 0 1 5 2026-11-04",
            "wss://b.example 2026-11-01 8 16 1 2026-11-04",
        ]
    );
}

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

// Property: each view and each of its columns has a comment, and a reader gets each column under the name and the type that
// the view declares. Source of truth: the result columns that the engine gives the reader, against the text of the view.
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
    assert!(!views.is_empty());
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
                &format!(
                    "DESCRIBE (SELECT * FROM bb.{name}{args}) SETTINGS print_pretty_type_names = 0"
                ),
            ))
            .fetch_all()
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let got: Vec<(String, String)> = got.into_iter().map(|d| (d.0, d.1)).collect();
        let want: Vec<(String, String)> = columns.into_iter().map(|(n, t, _)| (n, t)).collect();
        assert_eq!(got, want, "{name}");
    }
}
