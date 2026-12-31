//! The base and lookup views of `bb` (docs/spec/data.md#views), read as the user `reader` with its real grants.

use std::collections::BTreeMap;

use bigbrotr_core::{EventId, Level, PubKey};
use bigbrotr_store::ops::prune::{self, Action, History, KindList, Month, Poorer};
use bigbrotr_store::testkit::TempDb;

use crate::fixture::{
    self, C_MAX, C1, E1, E2, E3, E4, E5, E6, E7, E8, F1, HOUR, INS, INS_NEW, INS_OLD, NOV, P1, P2,
    PRUNE_DAY, S0,
};
use crate::presence::{Answer, presence, presence_of, removal};
use crate::statistics_views;

/// Every row of each scan view, as TSV lines in a fixed order.
async fn scan_views(db: &TempDb) -> Vec<(&'static str, Vec<String>)> {
    let mut out = Vec::new();
    for view in [
        "event",
        "sighting",
        "relay",
        "session",
        "spot_check",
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
// access and import run, 11 addresses, 17 sessions, 1 spot check, the latest check per relay and type, 1 derived row), and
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
            ("spot_check", 1),
            ("relay_check_latest", 4),
            ("derived_state", 1),
        ]
    );

    // bb.event row for row against events grouped by its key, the version rule written out: the highest ver. The marks
    // have a test beside the job that fills their table.
    let event = "SELECT formatRowNoNewline('TSV', * EXCEPT (deletion_requested, expired, vanish_requested)) AS r \
                 FROM bb.event ORDER BY r";
    let grouped = "SELECT formatRowNoNewline('TSV', lower(hex(id)), lower(hex(pubkey)), kind, created_at, \
                     argMax(tags, ver), if(argMax(level, ver) = 'full', argMax(content, ver), NULL), \
                     if(argMax(level, ver) = 'meta', NULL, lower(hex(argMax(sig, ver)))), argMax(level, ver), \
                     argMax(content_len, ver), toDate(argMax(ins, ver))) AS r \
                   FROM bigbrotr.events GROUP BY kind, pubkey, created_at, id ORDER BY r";
    assert_eq!(
        fixture::rows(&db, event).await,
        fixture::rows(&db, grouped).await
    );
    let levels: Vec<(String, String, bool, bool, u16)> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT id, toString(level), content IS NULL, sig IS NULL, toUInt16(insert_day) FROM bb.event ORDER BY id",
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
    type Copy = (String, String, String, String, Option<u16>, i64, u16);
    let sightings: Vec<Copy> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT id, relay, method, access, import_id, toUnixTimestamp64Milli(first_seen), toUInt16(insert_day) \
             FROM bb.sighting ORDER BY id, relay, method, access, import_id",
        ))
        .fetch_all()
        .await
        .unwrap();
    let (a, b) = ("wss://a.example", "wss://b.example");
    let mut want: Vec<Copy> = [
        (E1, a, "import", "anon", Some(1), F1 + 9_000, INS),
        (E1, a, "live", "anon", None, F1, INS),
        (E1, b, "req", "anon", None, F1 + 2_000, INS),
        (E1, b, "req", "auth", None, F1 + 3_000, INS),
        (E2, b, "neg", "anon", None, F1 + 20_000, INS),
        (E3, a, "req", "auth", None, F1 + 30_000, INS),
        (E5, a, "live", "anon", None, 1_791_000_050_000, INS_OLD),
        (E5, b, "live", "anon", None, S0 + 10 * HOUR, INS_NEW),
        (E6, a, "live", "anon", None, F1, INS),
        (E7, b, "req", "anon", None, F1 + 7_000, INS),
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
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let relays: Vec<Relay> = db
        .clickhouse_as(&db.reader().await)
        .query(&fixture::views(
            &db,
            "SELECT relay_id, url, relay, toString(state), state_reason, toString(health), \
             toString(round_outcome), alias_of FROM bb.relay WHERE relay_id <= 3 ORDER BY relay_id",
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
                Some(s("dormant")),
                Some(s("down-7d")),
                Some(s("down")),
                Some(s("refused")),
                None
            ),
            (2, s(b), s(b), None, None, None, None, None),
            (
                3,
                s("ws://b.example"),
                s(b),
                Some(s("alias")),
                Some(s("alias-test")),
                Some(s("up")),
                None,
                Some(s(b))
            ),
        ]
    );
    let session: Vec<String> = fixture::rows(&db, "SELECT url FROM bb.session WHERE id = 12").await;
    assert_eq!(session, ["ws://b.example"]);
    let spot_check: Vec<String> = fixture::rows(
        &db,
        "SELECT concat(id, ' ', relay, ' ', toString(claim), ' ', toString(outcome)) FROM bb.spot_check",
    )
    .await;
    assert_eq!(spot_check, [format!("{E1} {b} known served")]);
    let checks: Vec<String> = fixture::rows(
        &db,
        "SELECT concat(relay, ' ', toString(type), ' ', toString(status), ' ', ifNull(reason, 'NULL'), ' ', \
         ifNull(toString(ms), 'NULL'), ' ', ifNull(toString(health), 'NULL')) AS r FROM bb.relay_check_latest ORDER BY r",
    )
    .await;
    assert_eq!(
        checks,
        [
            format!("{a} dns ok NULL 5 up"),
            format!("{a} open ok NULL 40 up"),
            format!("{b} dns fail dns NULL down"),
            format!("{b} open fail timeout NULL down"), // the newer row of relay 2, not the alias row with 30 ms
        ]
    );
    assert_eq!(
        fixture::rows(
            &db,
            "SELECT concat(table_name, ' ', toString(toUInt16(assumeNotNull(as_of))), ' ', toString(state)) \
             FROM bb.derived_state"
        )
        .await,
        [format!("relay_latest {INS} ok")]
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

// Property: each lookup view returns the rows of its key and no other: the full id, the author and the tag decide
// over a prefix that collides (E8 has the first 8 bytes of E1, E7 its first 4 and the same kind, created_at and
// author prefix); the order is newest first; a hostile parameter reads nothing and runs no SQL of its own; the delay
// of a created_at that no Int64 of milliseconds holds is NULL. Source of truth: the fixture and the column rules of
// docs/spec/data.md#views (delay_ms for a live sighting of this installation only).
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
            "SELECT concat(relay, ' ', method, ' ', access, ' ', ifNull(toString(import_id), 'NULL'), ' ', \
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
                "wss://a.example live anon NULL {F1} {}",
                F1 - i64::try_from(C1).unwrap() * 1_000
            ),
            format!("wss://b.example req anon NULL {} NULL", F1 + 2_000),
            format!("wss://b.example req auth NULL {} NULL", F1 + 3_000),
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
const FAST: [(&str, &str, u64); 11] = [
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
        "samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
         SELECT 10 + number % 200, number, reinterpretAsFixedString(toUInt256(number)), 1, 1, 'known', 'served', \
                toDateTime64('2020-01-15 00:00:00', 3, 'UTC') + INTERVAL number % 10 MONTH, 1",
        "bb.spot_check WHERE asked_at >= '2020-10-02'",
        40_000,
    ),
];

/// `bb.sighting` grouped by the text of the address, as the reference: the same rows from one plain statement.
const BY_ADDRESS: &str = "(SELECT lower(hex(s.id)) AS id, s.created_at AS created_at, CAST(any(s.kind) AS UInt16) AS kind, \
       r.url AS relay, replaceOne(toString(s.method), '_auth', '') AS method, \
       if(endsWith(toString(s.method), '_auth'), 'auth', 'anon') AS access, nullIf(s.src, 0) AS import_id, \
       CAST(min(s.first_seen) AS DateTime64(3)) AS first_seen, toDate(min(s.ins)) AS insert_day \
     FROM {db}.sightings AS s \
     INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM {db}.relays GROUP BY id) AS r \
             ON r.id = dictGetOrDefault('{db}.canon', 'canonical', toUInt64(s.relay), s.relay) \
     GROUP BY s.created_at, s.id, r.url, method, access, s.src)";

// Property: `bb.sighting` has one row for each event, canonical relay, method, access and import run, with the first arrival
// over the addresses of the relay: the rows of `BY_ADDRESS`, each column the same. The rows are random: no merge has joined
// the parts, many first arrivals share a millisecond, a third of the addresses are aliases, some events are removed, and
// none has a body. A filter by time, by kind, by relay and by id reads as many rows of `sightings` as with the reference, and a
// day at most a tenth of them. Source of truth: the reference statement, and `read_rows` of `system.query_log`.
#[tokio::test]
async fn sighting_groups_by_the_canonical_relay() {
    const ROWS: u64 = 120_000;
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    let ch = db.clickhouse();
    let run = async |sql: &str| ch.query_raw(sql).execute().await.unwrap();
    run("INSERT INTO relays (id, url, network, host) \
         SELECT number, concat('wss://r', toString(number), '.example'), 'clearnet', number FROM numbers(1, 60)")
    .await;
    run("INSERT INTO relay_canon (relay, canonical, version, at, reason) \
         SELECT number, if(number % 3 = 0, number - 1, number), 1, now64(3), 'test' FROM numbers(1, 60)")
    .await;
    run(&format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name())).await;
    // 4,000 events of 30 days, with one of the year 1970 and one of the last second that there is
    for part in 0..4 {
        run(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT multiIf(n = 0, 0, n = 1, 18446744073709551615, {NOV} + cityHash64(n) % 2592000), SHA256(toString(n)), \
                    1 + cityHash64(number, 'relay', {part}) % 60, \
                    ['live', 'req', 'neg', 'import', 'live_auth', 'req_auth', 'neg_auth'][cityHash64(number, 'how', {part}) % 7 + 1], \
                    cityHash64(number, 'src', {part}) % 3, \
                    fromUnixTimestamp64Milli(toInt64({NOV}000 + cityHash64(number, 'ms', {part}) % 5)), \
                    {INS} + cityHash64(number, 'ins', {part}) % 4, n % 5 \
             FROM (SELECT number, cityHash64(number, 'event', {part}) % 4000 AS n FROM numbers({})) \
             WHERE {part} = 0 OR n >= 350 OR n % 7 != 0",
            ROWS / 4
        ))
        .await;
        // the removed events are in the first part alone, which has no other to merge with
        if part == 0 {
            let removed = "SELECT SHA256(toString(number * 7)) FROM numbers(50)";
            run(&format!("DELETE FROM sightings WHERE id IN ({removed})")).await;
            run("SYSTEM STOP MERGES sightings").await;
        }
    }

    let by_address = BY_ADDRESS.replace("{db}", db.name());
    let day = format!("created_at BETWEEN {NOV} AND {NOV} + 86399");
    let one = format!("SELECT created_at, id FROM {by_address} WHERE {day} ORDER BY 1, 2 LIMIT 1");
    let (second, id): (u64, String) = ch.query(&one).fetch_one().await.unwrap();
    let mut read = Vec::new();
    for (n, cond) in [
        "1".to_owned(),
        day.clone(),
        format!("kind = 3 AND {day}"),
        format!("relay = 'wss://r2.example' AND {day}"),
        format!("relay = 'wss://r3.example' AND {day}"),
        format!("id = '{id}' AND created_at = {second}"),
        "method = 'live' AND access = 'auth' AND import_id = 2".to_owned(),
    ]
    .iter()
    .enumerate()
    {
        let sql = |from: &str| {
            format!(
                "SELECT concat(toString(count()), ' ', toString(sum(h)), ' ', toString(uniqExact(h))) \
                 FROM (SELECT sipHash64(formatRowNoNewline('TSV', *)) AS h FROM {from} WHERE {cond})"
            )
        };
        let (rows, of_view, _) = read_cost(&db, &sql("bb.sighting"), &format!("view_{n}")).await;
        let (expected, of_reference, _) =
            read_cost(&db, &sql(&by_address), &format!("text_{n}")).await;
        assert_eq!(rows, expected, "{cond}");
        assert_eq!(
            rows[0].starts_with("0 "),
            cond.contains("r3."),
            "{cond}: {rows:?}"
        );
        assert_eq!(of_view, of_reference, "{cond}");
        read.push(of_view);
    }
    assert!(
        read[0] > ROWS / 2 && read[1..6].iter().all(|n| *n < read[0] / 10),
        "{read:?}"
    );
}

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

// Property: no stranger decides what the marks of a lookup cost. While nothing left a request with no tags, the requests of
// the author are not read, 200,000 of them here. Once an import brought some, a lookup reads those of the authors of its page
// and no other: 200,000, one of each of 200,000 authors, cost less than a tenth of their rows, and make no mark unknown but
// those of their own authors. Source of truth: the rows written here, and the read_rows of the query log.
#[tokio::test]
async fn the_marks_of_a_lookup_read_its_authors_alone() {
    const T0: u64 = 1_734_000_000; // 2024-12-12
    let db = TempDb::new().await;
    let [asked, busy] = ["7", "8"].map(|n| bytes32(n, "author"));
    let other = bytes32("number", "other");
    let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
    let requests = async |author: &str, level: &str, ins: u16| {
        let id = feed_id("number", ins);
        run(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 5, {author}, {T0} - 2, {id}, '', [], '', 1, '{level}', {ins} FROM numbers(200000)"
        ))
        .await;
    };
    let look = async |view: String, want: &[&str]| {
        let sql = format!(
            "SELECT ifNull(toString(deletion_requested), 'null') FROM {view} ORDER BY created_at DESC"
        );
        let phase = format!("marks{}", hex::encode(&view).replace("20", ""));
        let (marks, read, _) = read_cost(&db, &sql, &phase).await;
        assert_eq!(marks, want, "{view}");
        assert!(read < 20_000, "{view} read {read} rows");
    };
    feed_events(&db, 1, 1, &asked, &T0.to_string(), 1, 1).await;
    feed_events(&db, 1, 1, &other, &format!("{T0} - 1"), 2, 1).await;
    feed_events(&db, 1, 2, &busy, &T0.to_string(), 3, 1).await;
    run("INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events").await;
    run(
        "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
         VALUES ('deletion', 5, 1, 0, NULL, [], 'ok', now64(3))",
    )
    .await;
    let read = "SELECT lower(hex(id)), lower(hex(pubkey)) FROM events ORDER BY ins";
    let events: Vec<(String, String)> = db.clickhouse().query(read).fetch_all().await.unwrap();
    let [(known, author), (bare, of_other), (of_busy, busy_key)] = &events[..] else {
        panic!("{events:?}");
    };

    requests(&busy, "full", 4).await;
    for view in [
        format!("bb.event_by_id(id = '{of_busy}')"),
        format!("bb.events_of(author = '{busy_key}', kinds = [2])"),
        "bb.feed(kind = 2)".to_owned(),
    ] {
        look(view, &["false"]).await;
    }

    run("INSERT INTO imports (id, meta_kinds) VALUES (1, [5])").await;
    requests(&other, "meta", 5).await;
    for (view, want) in [
        (format!("bb.event_by_id(id = '{known}')"), &["false"][..]),
        (format!("bb.event_by_id(id = '{bare}')"), &["null"]),
        (
            format!("bb.events_of(author = '{author}', kinds = [])"),
            &["false"],
        ),
        (
            format!("bb.events_of(author = '{of_other}', kinds = [1])"),
            &["null"],
        ),
        ("bb.feed(kind = 1)".to_owned(), &["false", "null"]),
    ] {
        look(view, want).await;
    }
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

// Property: bb.coverage is the union of the written windows of the closed sessions of one method and access on every
// address of the canonical relay, less their saturated seconds and the months that a prune_log row removed, with their
// events or their sightings only; an open session and another access add nothing; two windows that touch join; a prune
// of some events of a window, by kind, author or id, leaves it covered. The rows of coverage_span are of the day before
// the removal, and that of relay b still stands under its alias, as before the next rebuild. Source of truth: the
// sessions of the fixture and the rules of docs/spec/data.md#sessions and #presence, worked out by hand; the job has
// its own test.
#[tokio::test]
async fn coverage_unions_closed_windows() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    fixture::again(&db).await;
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO coverage_span (relay, access, method, spans, holes, as_of) VALUES \
             (4, 'anon', 'req', [({NOV} - 100, {NOV} + 100, []), ({C1} - 1000, {C1} + 1000, []), \
                                 ({C1} + 5000, {C1} + 6000, [])], [{C1} + 5500], {PRUNE_DAY}), \
             (4, 'anon', 'neg', [({C1} + 1000, {C1} + 2000, [])], [], {PRUNE_DAY}), \
             (4, 'auth', 'req', [({C1} + 9000, {C1} + 9500, [])], [], {PRUNE_DAY}), \
             (3, 'anon', 'req', [({C1} - 5000, {C1} + 5000, [])], [], {PRUNE_DAY})"
        ))
        .execute()
        .await
        .unwrap();
    let coverage = |relay: &'static str, method: &'static str, access: &'static str| {
        let db = &db;
        async move {
            db.clickhouse_as(&db.reader().await)
                .query(&fixture::views(
                    db,
                    &format!(
                        "SELECT t_from, t_to, sessions FROM bb.coverage(relay = '{relay}', method = '{method}', \
                         access = '{access}') WHERE as_of = '2026-12-01'"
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

    let prune = |id: u32, what: &'static str, arg: String| {
        let db = &db;
        async move {
            db.clickhouse()
                .query_raw(&format!(
                    "INSERT INTO prune_log VALUES ({id}, now64(3), '{what}', '{arg}', ['sightings'], 'done', 3, 1, \
                     now64(3))"
                ))
                .execute()
                .await
                .unwrap();
        }
    };
    prune(2, "kind", r#"{"kinds":[1],"before":202612}"#.to_owned()).await;
    prune(3, "author", format!("\"{P1}\"")).await;
    prune(4, "id", format!("[\"{E1}\"]")).await;
    assert_eq!(
        coverage("wss://c.example", "neg", "anon").await,
        [(C1 + 1_000, C1 + 2_000, 1)]
    );
    prune(5, "provenance", "[202611]".to_owned()).await;
    assert_eq!(
        coverage("wss://c.example", "neg", "anon").await,
        Vec::<(u64, u64, u64)>::new()
    );
}

/// The relays of the prune test: S serves every event, and Q's closed session covers every `created_at` without one.
const S: &str = "wss://s.example";
const Q: &str = "wss://q.example";
/// 2100-01-01, ms: an instant after every row of the prune test.
const LATE: i64 = 4_102_444_800_000;
/// The authors of the prune test. PC has the first 4 bytes of PA, which the locators hold.
const PA: &str = "aaaaaaaa11111111111111111111111111111111111111111111111111111111";
const PB: &str = "bbbbbbbb22222222222222222222222222222222222222222222222222222222";
const PC: &str = "aaaaaaaa33333333333333333333333333333333333333333333333333333333";

/// One event of the prune test: its name, whose bytes make the id, its author, kind and created_at.
type Pruned = (&'static str, &'static str, u16, u64);

fn id_of(name: &str) -> String {
    hex::encode(format!("{name:_<32}"))
}

fn bytes(hex_text: &str) -> [u8; 32] {
    hex::decode(hex_text).unwrap().try_into().unwrap()
}

fn start(month: &str) -> u64 {
    Month::parse(month).unwrap().start_s()
}

/// The events as collect writes them at `seen` ms, served by S: the bodies, their `id_index` rows and the sightings.
async fn arrive(db: &TempDb, events: &[Pruned], seen: i64) {
    let ins = seen / 86_400_000;
    let rows = |row: &dyn Fn(String, &Pruned) -> String| -> String {
        let rows: Vec<String> = events.iter().map(|e| row(id_of(e.0), e)).collect();
        rows.join(", ")
    };
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
            rows(&|id, (_, author, kind, created_at)| format!(
                "({kind}, unhex('{author}'), {created_at}, unhex('{id}'), unhex(repeat('00', 64)), [], 'x', 1, 'full', \
                 {ins})"
            ))
        ),
        format!(
            "INSERT INTO id_index VALUES {}",
            rows(&|id, (_, author, kind, created_at)| format!(
                "(substring(unhex('{id}'), 1, 8), {created_at}, {kind}, substring(unhex('{author}'), 1, 4))"
            ))
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            rows(&|id, (_, _, kind, created_at)| format!(
                "({created_at}, unhex('{id}'), 1, 'req', 0, fromUnixTimestamp64Milli({seen}), {ins}, {kind})"
            ))
        ),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

/// The answers of the prune test: per event and relay the word, or for `unknown` its reason and proof.
type Words = BTreeMap<(&'static str, String), String>;

/// The answer of each row of `rows`, the presence rows of the event `name`.
fn words(name: &'static str, rows: Vec<Answer>) -> Words {
    rows.into_iter()
        .map(|(relay, word, reason, _, proof)| {
            let text = match reason {
                Some(reason) => format!("{reason} {proof}"),
                None => word,
            };
            ((name, relay), text)
        })
        .collect()
}

/// The answers of `bb.presence_of` for each event; none for an event with no row.
async fn all_words(db: &TempDb, events: &[Pruned]) -> Words {
    let mut out = Words::new();
    for (name, ..) in events {
        out.extend(words(name, presence_of(db, &id_of(name), LATE).await));
    }
    out
}

/// The start of the `prune_log` row `id`, ms.
async fn started(db: &TempDb, id: u64) -> i64 {
    db.clickhouse()
        .query("SELECT toUnixTimestamp64Milli(any(at)) FROM prune_log FINAL WHERE id = ?")
        .bind(id)
        .fetch_one()
        .await
        .unwrap()
}

// Property: after each v0.5 form of prune, run on one record, bb.presence and bb.presence_of answer `unknown` with the
// reason `removed`, and the prune_log row as the proof, for each event whose sightings the form removed, on S, which
// served it, and on Q, whose closed session covered it; every other event keeps its answers: the first second after
// the month of --before, a created_at from 2040, an author with the same first 4 bytes, a `level` row. An event that
// arrives after the prune, on the day of the prune, is `served` on S, and stays `removed` on Q only when the action can
// have removed it: `--kinds` with no month and `--author` end at their start. After maintain has built id_index again
// only `--id`, whose row names the event, still answers for an event with no body. Source of truth: docs/spec/data.md
// #presence (removed data), docs/spec/config.md#prune (what each form deletes) and the events written here.
#[tokio::test]
async fn presence_reads_prune_forms() {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    let jan = start("2025-01");
    let mut events: Vec<Pruned> = vec![
        ("before_2020", PB, 1, 1_500_000_000),
        ("october", PB, 1, start("2024-10") + 86_400),
        ("kind_7_december", PB, 7, jan - 1),
        ("kind_7_january", PB, 7, jan),
        ("kind_7_from_2040", PB, 7, 4_000_000_000),
        ("kind_9", PB, 9, jan + 10),
        ("author", PA, 1, jan + 20),
        ("author_future", PA, 1, 4_000_000_001),
        ("author_prefix", PC, 1, jan + 30),
        ("id", PB, 1, jan + 40),
        ("id_again", PB, 1, jan + 50),
        ("level", PB, 30, jan + 60),
        ("kept", PB, 1, jan + 70),
    ];
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES \
             (1, '{S}', 'clearnet', 1, fromUnixTimestamp64Milli({S0}), 'listed'), \
             (2, '{Q}', 'clearnet', 2, fromUnixTimestamp64Milli({S0}), 'listed')"
        ))
        .execute()
        .await
        .unwrap();
    // the walk of S returned the events, the walk of Q none of them
    db.clickhouse()
        .query_raw(&format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT number, number, 'anon', 'req', '{{\"since\":0}}', 0, {C_MAX}, fromUnixTimestamp64Milli({S0}), \
             fromUnixTimestamp64Milli({}), 'ok' FROM numbers(1, 2)",
            S0 + HOUR
        ))
        .execute()
        .await
        .unwrap();
    arrive(&db, &events, F1).await;

    let mut want = Words::new();
    for (name, ..) in &events {
        want.insert((*name, S.to_owned()), "served".to_owned());
        want.insert((*name, Q.to_owned()), "absent".to_owned());
    }
    assert_eq!(all_words(&db, &events).await, want);

    let kind = |kind: u16, before: Option<&str>, to: Option<_>| Action::Kinds {
        list: KindList::parse(&kind.to_string()).unwrap(),
        to,
        before: before.map(|m| Month::parse(m).unwrap()),
        stores: vec![if to.is_some() {
            Level::Lean
        } else {
            Level::Skip
        }],
    };
    let november = Action::Provenance {
        month: Month::parse("2024-11").unwrap(),
        since: History::LiveOnly,
        sightings: Some(true),
    };
    let forms: [(Action, &str, &[&str]); 7] = [
        (november, "provenance", &["before_2020", "october"]),
        (kind(7, Some("2025-01"), None), "kind", &["kind_7_december"]),
        (kind(9, None, None), "kind", &["kind_9"]),
        (
            Action::Author(PubKey(bytes(PA))),
            "author",
            &["author", "author_future"],
        ),
        (Action::Id(EventId(bytes(&id_of("id")))), "id", &["id"]),
        (
            Action::Id(EventId(bytes(&id_of("id_again")))),
            "id",
            &["id_again"],
        ),
        (kind(30, None, Some(Poorer::Lean)), "level", &[]),
    ];
    for (n, (action, what, gone)) in (1..).zip(forms) {
        let name = action.name();
        let doc = prune::apply(db.store(), action, Some(&name), false)
            .await
            .unwrap();
        // Each kind of a list has an id of its own.
        let id = doc.id.or(doc.kinds.first().and_then(|k| k.id));
        assert_eq!((id, doc.what.as_str()), (Some(n), what));
        let proof = format!("removed {}", removal(n, what, started(&db, n).await));
        for name in gone {
            for relay in [S, Q] {
                want.insert((name, relay.to_owned()), proof.clone());
            }
        }
    }
    assert_eq!(all_words(&db, &events).await, want);

    // S sends five of them again just after the last prune, the same day; with provenance the body was never gone. It
    // also sends events that the record never had: of the second in which `--kinds 9` and `--author` started, and of
    // the next one.
    let now = started(&db, 7).await + 1;
    let back = ["october", "kind_7_december", "kind_9", "author", "id_again"];
    let mut sent = events.clone();
    sent.retain(|e| back.contains(&e.0));
    let kind_at = u64::try_from(started(&db, 3).await).unwrap() / 1_000;
    let author_at = u64::try_from(started(&db, 4).await).unwrap() / 1_000;
    for (e, on_q) in [
        (("kind_9_at", PB, 9, kind_at), "kind_9"),
        (("kind_9_after", PB, 9, kind_at + 1), "kept"),
        (("author_at", PA, 1, author_at), "author"),
        (("author_after", PA, 1, author_at + 1), "kept"),
    ] {
        let word = want[&(on_q, Q.to_owned())].clone();
        want.insert((e.0, Q.to_owned()), word);
        events.push(e);
        sent.push(e);
    }
    arrive(&db, &sent, now).await;
    for (name, ..) in sent {
        want.insert((name, S.to_owned()), "served".to_owned());
    }
    assert_eq!(all_words(&db, &events).await, want);
    let mut one_relay = Words::new();
    for (name, ..) in &events {
        for relay in [S, Q] {
            let rows = presence(&db, relay, &id_of(name), LATE).await;
            one_relay.extend(words(name, rows));
        }
    }
    assert_eq!(one_relay, want);

    // what the rebuild that the prunes queued leaves in id_index: the rows of the stored bodies
    for sql in [
        "TRUNCATE TABLE id_index",
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    ] {
        db.clickhouse().query_raw(sql).execute().await.unwrap();
    }
    want.retain(|(name, _), _| *name != "author_future");
    assert_eq!(all_words(&db, &events).await, want);
}

/// The arguments that let a reader name the columns of each parametric view.
const ARGS: [(&str, &str); 12] = [
    ("event_by_id", "(id = '00')"),
    ("sightings_of", "(id = '00')"),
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

/// The id of the event `n` of `presence_reads_removals`: no two share their first 8 bytes.
fn removed_id(n: u64) -> String {
    format!("{n:02x}").repeat(32)
}

/// The rows of bb.presence_of for the event `n` of `presence_reads_removals`, `hour` hours and `ms` ms after S0, as
/// `relay presence reason cause as_of` with the hours of `absent_as_of`, and the proofs beside them. bb.presence gives
/// one relay, each in its turn, the same row.
async fn after_removals(db: &TempDb, n: u64, hour: i64, ms: i64) -> Vec<(String, String)> {
    let at = S0 + hour * HOUR + ms;
    let id = removed_id(n);
    let of = |from: String| {
        format!(
            "SELECT concat(relay, ' ', presence, ' ', ifNull(reason, '-'), ' ', ifNull(cause, '-'), ' ', \
             ifNull(toString((toUnixTimestamp64Milli(absent_as_of) - {S0}) / {HOUR}), '-'), '|', proof) \
             FROM bb.{from} ORDER BY relay"
        )
    };
    let all = fixture::rows(db, &of(format!("presence_of(id = '{id}', at = {at})"))).await;
    let turn = usize::try_from(at.unsigned_abs() + n).unwrap() % 3;
    let relay = ["wss://a.example", "wss://b.example", "wss://c.example"][turn];
    let one = format!("presence(relay = '{relay}', id = '{id}', at = {at})");
    assert_eq!(
        fixture::rows(db, &of(one)).await,
        all[turn..=turn],
        "event {n} at {hour} h {ms} ms"
    );
    all.into_iter()
        .map(|r| {
            let (answer, proof) = r.split_once('|').unwrap();
            (answer.to_owned(), proof.to_owned())
        })
        .collect()
}

// Property: a removal of an event on a relay, a `gone` row of any address of the relay or a horizon above its
// created_at, makes the answer `absent` as of the start of its session, with its cause, from the end of that session
// on, until a later `back` or a sighting at or after that start, by any method; the newest removal counts, and a horizon is the cause before any other. An
// event at the horizon is not below it. A horizon proves absence also on a relay that never gave the event; a session
// that proves absence has no cause, and proves none of a replaced version. A kind of the restricted set has no removal
// and no absence. An event that a prune
// removed is `unknown` also after a gone row, and one that came again after the prune has its removals. bb.presence_of
// gives the answers of bb.presence. Source of truth: docs/spec/data.md#presence and the rows written here, answered by
// hand.
#[tokio::test]
async fn presence_reads_removals() {
    let db = TempDb::new().await;
    crate::canon_loader(&db).await;
    let h = |hour: i64| format!("fromUnixTimestamp64Milli({})", S0 + hour * HOUR);
    // Each session that found something ran for half an hour, up to its hour below.
    let begin = |hour: i64| S0 + hour * HOUR - HOUR / 2;
    let began = |hour: i64| format!("fromUnixTimestamp64Milli({})", begin(hour));
    let run = async |sql: String| {
        db.clickhouse()
            .query_raw(&sql)
            .execute()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    };
    // address 4 is an alias of relay 2; relay 3 answered a walk over every second from 1 h to 2 h
    for sql in [
        "INSERT INTO relays (id, url, network, host) VALUES (1, 'wss://a.example', 'clearnet', 1), \
         (2, 'wss://b.example', 'clearnet', 2), (3, 'wss://c.example', 'clearnet', 3), (4, 'ws://b.example', 'clearnet', 2)"
            .to_owned(),
        "INSERT INTO relay_canon VALUES (4, 2, 1, now64(3), 'alias-test')".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES (1, 1, 'anon', 'live', '{{}}', 0, 0, {S}, {S}, 'ok'), (2, 2, 'anon', 'live', '{{}}', 0, 0, {S}, {S}, 'ok'), \
             (3, 3, 'anon', 'req', '{{\"since\":0,\"until\":{C1}}}', 0, {C1}, {}, {}, 'ok')",
            h(1),
            h(2),
            S = h(0),
        ),
    ] {
        run(sql).await;
    }
    // the events: number, kind, created_at, tags
    let events = [
        (1, 1, 1_600_000_001_u64, "[]"),
        (2, 1, 1_600_000_002, "[]"),
        (3, 1, 1_600_000_003, "[]"),
        (4, 1, 1_700_000_000, "[]"),
        (5, 1, 1_700_000_999, "[]"),
        (6, 1, 1_700_001_000, "[]"),
        (7, 1059, 1_700_000_500, "[]"),
        (8, 1, 1_600_000_008, "[]"),
        (9, 0, 1_600_000_009, "[]"),
        (10, 1, 1_600_000_010, "[]"),
        // it expires a quarter of an hour before the end of the session that finds it gone
        (11, 1, 1_600_000_011, "[['expiration', '1796100300']]"),
        (12, 1, 1_600_000_012, "[]"),
        (13, 1, 1_600_000_013, "[]"),
        (14, 1, 1_600_000_014, "[]"),
    ];
    for (n, kind, ca, tags) in events {
        run(format!(
            "INSERT INTO events (id, pubkey, kind, created_at, level, ins, content, tags) VALUES \
             (unhex('{}'), unhex('{P1}'), {kind}, {ca}, 'full', {INS}, 'x', {tags})",
            removed_id(n)
        ))
        .await;
        run(format!(
            "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
             WHERE id = unhex('{}')",
            removed_id(n)
        ))
        .await;
    }
    let ca = |n: u64| events.iter().find(|e| e.0 == n).unwrap().2;
    // the sightings: event, address, method, hour
    for (n, relay, method, hour) in [
        (1, 1, "req", 1),
        (2, 1, "req", 1),
        (2, 1, "live", 7),
        (3, 1, "req", 1),
        (3, 1, "live", 5),
        (4, 1, "req", 1),
        (5, 1, "req", 1),
        (6, 1, "req", 1),
        (7, 1, "req", 1),
        (8, 4, "live", 1),
        (8, 2, "req", 7),
        (9, 1, "neg", 1),
        (10, 1, "req", 1),
        (11, 1, "req", 1),
        (13, 1, "live", 3),
        (14, 1, "req", 1),
        (14, 1, "live", 9),
    ] {
        run(format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, kind, first_seen, ins) \
             SELECT created_at, id, {relay}, '{method}', 0, kind, {}, {INS} FROM events WHERE id = unhex('{}')",
            h(hour),
            removed_id(n)
        ))
        .await;
    }
    // the gone and back rows: event, address, state, hour, session
    for (n, relay, state, hour, session) in [
        (1, 1, "gone", 5, 100),
        (1, 1, "back", 9, 101),
        (1, 1, "gone", 12, 102),
        (2, 1, "gone", 5, 100),
        (3, 1, "gone", 5, 100),
        (4, 1, "gone", 5, 100),
        (7, 1, "gone", 5, 100),
        (8, 4, "gone", 5, 103),
        (9, 1, "gone", 5, 100),
        (10, 1, "gone", 5, 100),
        (11, 1, "gone", 5, 100),
        (12, 1, "gone", 5, 100),
        (13, 1, "gone", 5, 100),
        (14, 1, "gone", 5, 100),
        (14, 1, "back", 6, 104),
        (14, 1, "gone", 7, 105),
    ] {
        run(format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) \
             VALUES ({}, unhex('{}'), {relay}, {}, {}, '{state}', {session})",
            ca(n),
            removed_id(n),
            began(hour),
            h(hour)
        ))
        .await;
    }
    for sql in [
        // the horizons of relay 1, the second lower than the first, and one of relay 2 at its alias
        format!(
            "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n) VALUES \
             (1, {}, {}, 200, 'anon', 1700000000, 1700001000, 3), (1, {}, {}, 201, 'auth', 1700000000, 1700000999, 0), \
             (4, {}, {}, 202, 'anon', 1700000000, 1700001000, 0)",
            began(8),
            h(8),
            began(10),
            h(10),
            began(8),
            h(8)
        ),
        // a newer profile, a request to delete event 10, and the prune of the events 12 and 13 at 2 h
        format!(
            "INSERT INTO current VALUES (0, unhex('{P1}'), '', (1600000100, unhex('{}')), 2)",
            "f".repeat(64)
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) VALUES ('e', unhex('{}'), unhex('{P1}'), '', 1600000100)",
            removed_id(10)
        ),
        format!(
            "INSERT INTO prune_log VALUES (1, {at}, 'id', '[\"{}\",\"{}\"]', ['sightings'], 'done', 3, 1, {at})",
            removed_id(12),
            removed_id(13),
            at = h(2)
        ),
    ] {
        run(sql).await;
    }

    let gone = |hour: i64, session: u64, cause: &str, method: &str| {
        format!(
            r#"{{"transition":{{"change":"gone","at_ms":{},"ended_ms":{},"session":{session},"cause":"{cause}"}},"served_before":{{"method":"{method}","first_seen_ms":{}}}}}"#,
            begin(hour),
            S0 + hour * HOUR,
            S0 + HOUR
        )
    };
    let below = |hour: i64, session: u64, access: &str, t_min: u64, before: &str| {
        format!(
            r#"{{"retention":{{"at_ms":{},"ended_ms":{},"session":{session},"access":"{access}","t_from":1700000000,"t_min":{t_min},"kind":null,"cause":"retention"}},"served_before":{before}}}"#,
            begin(hour),
            S0 + hour * HOUR
        )
    };
    let req = format!(r#"{{"method":"req","first_seen_ms":{}}}"#, S0 + HOUR);
    // event, hour, ms, relay a, relay b, the proof on a when it is a removal
    let cases: &[(u64, i64, i64, &str, &str, String)] = &[
        (
            1,
            5,
            -1,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            1,
            5,
            0,
            "absent - unexplained 4.5",
            "unknown not_asked - -",
            gone(5, 100, "unexplained", "req"),
        ),
        (
            1,
            9,
            -1,
            "absent - unexplained 4.5",
            "unknown not_asked - -",
            gone(5, 100, "unexplained", "req"),
        ),
        (
            1,
            9,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            1,
            12,
            0,
            "absent - unexplained 11.5",
            "unknown not_asked - -",
            gone(12, 102, "unexplained", "req"),
        ),
        (
            2,
            6,
            0,
            "absent - unexplained 4.5",
            "unknown not_asked - -",
            gone(5, 100, "unexplained", "req"),
        ),
        (
            2,
            7,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            2,
            20,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            3,
            5,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            4,
            7,
            0,
            "absent - unexplained 4.5",
            "unknown not_asked - -",
            gone(5, 100, "unexplained", "req"),
        ),
        (
            4,
            8,
            0,
            "absent - retention 7.5",
            "absent - retention 7.5",
            below(8, 200, "anon", 1_700_001_000, &req),
        ),
        (
            4,
            10,
            0,
            "absent - retention 9.5",
            "absent - retention 7.5",
            below(10, 201, "auth", 1_700_000_999, &req),
        ),
        (
            5,
            10,
            0,
            "absent - retention 7.5",
            "absent - retention 7.5",
            below(8, 200, "anon", 1_700_001_000, &req),
        ),
        (
            6,
            10,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            7,
            10,
            0,
            "served - - -",
            "unknown restricted_kind - -",
            String::new(),
        ),
        (
            8,
            4,
            0,
            "unknown not_asked - -",
            "served - - -",
            String::new(),
        ),
        (
            8,
            6,
            0,
            "unknown not_asked - -",
            "absent - unexplained 4.5",
            String::new(),
        ),
        (
            8,
            7,
            0,
            "unknown not_asked - -",
            "served - - -",
            String::new(),
        ),
        (
            9,
            4,
            0,
            "announced - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            9,
            5,
            0,
            "absent - superseded 4.5",
            "unknown not_asked - -",
            gone(5, 100, "superseded", "neg"),
        ),
        (
            10,
            5,
            0,
            "absent - deleted 4.5",
            "unknown not_asked - -",
            gone(5, 100, "deleted", "req"),
        ),
        (
            11,
            5,
            0,
            "absent - expired 4.5",
            "unknown not_asked - -",
            gone(5, 100, "expired", "req"),
        ),
        (
            12,
            6,
            0,
            "unknown removed - -",
            "unknown removed - -",
            String::new(),
        ),
        (
            13,
            4,
            0,
            "served - - -",
            "unknown removed - -",
            String::new(),
        ),
        (
            13,
            6,
            0,
            "absent - unexplained 4.5",
            "unknown removed - -",
            String::new(),
        ),
        (
            14,
            6,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
        (
            14,
            8,
            0,
            "absent - unexplained 6.5",
            "unknown not_asked - -",
            gone(7, 105, "unexplained", "req"),
        ),
        (
            14,
            9,
            0,
            "served - - -",
            "unknown not_asked - -",
            String::new(),
        ),
    ];
    for (n, hour, ms, a, b, proof) in cases {
        let got = after_removals(&db, *n, *hour, *ms).await;
        let words: Vec<&str> = got.iter().map(|r| r.0.as_str()).collect();
        let c = match n {
            7 => "unknown restricted_kind - -",
            12 | 13 => "unknown removed - -",
            // The record holds a newer profile, so the walk of the relay says nothing of this one.
            9 => "unknown not_provable - -",
            _ => "absent - - 1",
        };
        let want = [
            format!("wss://a.example {a}"),
            format!("wss://b.example {b}"),
            format!("wss://c.example {c}"),
        ];
        assert_eq!(words, want, "event {n} at {hour} h {ms} ms");
        if !proof.is_empty() {
            assert_eq!(got[0].1, *proof, "event {n} at {hour} h {ms} ms");
        }
    }
    // a relay that never gave the event is below its horizon all the same
    assert_eq!(
        after_removals(&db, 4, 9, 0).await[1].1,
        below(8, 202, "anon", 1_700_001_000, "null")
    );
}

// Property: bb.relay_removal_month counts the rows of every audit day of a month under each cause, and as `audited` the
// ids of one pass: per month of created_at the largest day, summed over those months. Two audit days over one window
// give the larger one. The share has the unexplained of these months alone, so it is no more than 1 where the walks found
// more gone in a month with no audit. A relay with `audited` 0 has no share. A row written twice counts once, a row after the
// checkpoint is not read. Source of truth: the rows written here, summed by hand;
// docs/spec/statistics.md#relay-removal-month.
#[tokio::test]
async fn relay_removal_month_one_pass() {
    let db = statistics_views::database().await;
    let rows = "INSERT INTO relay_removal_month VALUES \
        (1, 202611, 202610, 20760, 1, 2, 3, 4, 5, 6, 100), (1, 202611, 202610, 20761, 0, 0, 0, 0, 5, 1, 140), \
        (1, 202611, 202609, 20760, 0, 0, 0, 0, 2, 0, 60), (1, 202611, 202608, 20760, 0, 0, 0, 0, 900, 0, 0), (1, 202612, 202610, 20790, 0, 0, 0, 0, 1, 0, 8), \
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
            "wss://a.example 2026-11-01 1 2 3 4 912 7 200 0.06 2026-12-03",
            "wss://a.example 2026-12-01 0 0 0 0 1 0 8 0.125 2026-12-03",
            "wss://b.example 2026-11-01 0 0 0 0 7 0 0 \\N 2026-12-03",
        ]
    );
}

// Property: the key of `retention` holds every column, so two horizons of one audit that differ in one column alone, `n` or
// `skipped` too, are two rows of bb.retention, before and after a full merge, and each that is there twice is one. Source of
// truth: docs/spec/data.md#retention-key; the rows written here by hand; the columns and the key in `system.columns` and
// `system.tables`.
#[tokio::test]
async fn near_horizons_stay_apart() {
    use statistics_views::{read, run};
    let db = statistics_views::database().await;
    let left_out = "SELECT name FROM system.columns WHERE database = currentDatabase() AND table = 'retention' \
                    AND NOT has((SELECT splitByRegexp('[^a-z0-9_]+', sorting_key) FROM system.tables \
                                 WHERE database = currentDatabase() AND name = 'retention'), name)";
    assert_eq!(fixture::rows(&db, left_out).await, [""; 0]);

    run(&db, "SYSTEM STOP MERGES retention").await;
    let near = [
        "(1, 5, 7, 8, 'anon', 100, 200, 4, [])",
        "(3, 5, 7, 8, 'anon', 100, 200, 4, [])",
        "(1, 6, 7, 8, 'anon', 100, 200, 4, [])",
        "(1, 5, 6, 8, 'anon', 100, 200, 4, [])",
        "(1, 5, 7, 9, 'anon', 100, 200, 4, [])",
        "(1, 5, 7, 8, 'auth', 100, 200, 4, [])",
        "(1, 5, 7, 8, 'anon', 101, 200, 4, [])",
        "(1, 5, 7, 8, 'anon', 100, 201, 4, [])",
        "(1, 5, 7, 8, 'anon', 100, 200, 5, [])",
        "(1, 5, 7, 8, 'anon', 100, 200, 4, [(4, 4)])",
        "(1, 5, 7, 8, 'anon', 100, 200, 4, [(0, 3), (5, 65535)])",
        "(1, 5, 7, 8, 'anon', 100, 200, 4, [(0, 4), (6, 65535)])",
    ];
    let columns = "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) VALUES";
    for row in near.iter().chain(&near) {
        run(&db, &format!("{columns} {row}")).await;
    }
    let stored = "SELECT toString(count()) FROM retention";
    assert_eq!(fixture::rows(&db, stored).await, ["24"]);
    let mut before = read(&db, "retention").await;
    before.sort();
    let mut distinct = before.clone();
    distinct.dedup();
    assert_eq!((before.len(), distinct.len()), (12, 12), "{before:?}");

    run(&db, "SYSTEM START MERGES retention").await;
    run(&db, "OPTIMIZE TABLE retention FINAL").await;
    assert_eq!(fixture::rows(&db, stored).await, ["12"]);
    let mut after = read(&db, "retention").await;
    after.sort();
    assert_eq!(after, before);
}

// Property: a row of `transitions` or of `retention` written twice reads as one row of its view; the rows of an alias address name its
// canonical relay in bb.transition, bb.retention and bb.presence; bb.delay_first and bb.relay_lag give their tables
// summed over the insert days up to the checkpoint, each bucket by its two bounds, with the arrivals before created_at
// under NULL. Source of truth: the rows written here, mapped and summed by hand; docs/spec/data.md#views.
#[tokio::test]
async fn v05_scan_views_canonical() {
    use statistics_views::{done, read, run};
    let db = statistics_views::database().await;
    let id = format!("{:064x}", 0xab);
    run(&db, "SYSTEM STOP MERGES transitions").await;
    run(&db, "SYSTEM STOP MERGES retention").await;
    for sql in [
        "INSERT INTO relay_canon VALUES (2, 1, 1, now64(3), 'alias-test')".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
        format!(
            "INSERT INTO events (id, pubkey, kind, created_at, level, ins) \
             VALUES (unhex('{id}'), unhex('{P1}'), 1, 1600000000, 'lean', {INS})"
        ),
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events"
            .to_owned(),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, kind, first_seen, ins) \
             VALUES (1600000000, unhex('{id}'), 2, 'req', 0, 1, '2026-12-01 00:00:00.000', {INS})"
        ),
    ] {
        run(&db, &sql).await;
    }
    for _ in 0..2 {
        run(
            &db,
            "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) \
             VALUES (2, '2026-12-03 00:00:00.500', '2026-12-03 00:00:00.750', 8, 'auth', 1500000000, 1600000001, 4, \
                     [(4, 4), (20000, 29999)])",
        )
        .await;
        run(
            &db,
            &format!(
                "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) VALUES \
                 (1600000000, unhex('{id}'), 2, '2026-12-02 00:00:00.500', '2026-12-02 00:00:00.750', 'gone', 7), \
                 (1600000000, unhex('{id}'), 3, '2026-12-02 00:00:00.500', '2026-12-02 00:00:00.625', 'back', 9)"
            ),
        )
        .await;
    }
    assert_eq!(
        read(&db, "transition").await,
        [
            format!(
                "{id} 1600000000 wss://a.example gone 2026-12-02 00:00:00.500 2026-12-02 00:00:00.750 7"
            ),
            format!(
                "{id} 1600000000 wss://b.example back 2026-12-02 00:00:00.500 2026-12-02 00:00:00.625 9"
            ),
        ]
    );
    assert_eq!(
        read(&db, "retention").await,
        [
            // of the whole relay, so of no kind alone
            "wss://a.example auth 2026-12-03 00:00:00.500 2026-12-03 00:00:00.750 8 1500000000 1600000001 4 \\N \
             [(4,4),(20000,29999)]"
        ]
    );
    for (day, cause) in [(2, "unexplained"), (3, "retention")] {
        assert_eq!(
            fixture::rows(
                &db,
                &format!(
                    "SELECT concat(relay, ' ', presence, ' ', assumeNotNull(cause)) \
                     FROM bb.presence(relay = 'wss://a.example', id = '{id}', at = '2026-12-0{day} 00:00:01.000')"
                )
            )
            .await,
            [format!("wss://a.example absent {cause}")]
        );
    }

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

// Property: the views are exactly the base and lookup views of v0.3, the statistics and current-state views of v0.4,
// bb.relay_health_day, the question views and the summaries of v0.5, the views of the questions, and the statistics views of v0.8 and v0.10, each with a comment and a comment on every
// column, and each column a reader gets has the name and type that the view declares. Source of truth: the list of views
// of docs/spec/data.md#views, and the result columns that the engine gives the reader (DESCRIBE of a SELECT * through
// the view), against the column list of its CREATE text.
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
            "active_authors",
            "arrival_spread",
            "author_cohort",
            "author_counts",
            "author_day",
            "author_dist",
            "author_kind",
            "author_relay",
            "author_volume_month",
            "cited_day",
            "coverage",
            "coverage_month",
            "current",
            "current_follows",
            "current_profile",
            "current_relay_list",
            "delay_first",
            "delay_summary",
            "deletion",
            "deletion_compliance",
            "deletion_log",
            "derived_state",
            "event",
            "event_by_id",
            "events_of",
            "facet_day",
            "facet_month",
            "feed",
            "follow_span",
            "follows",
            "gone_month",
            "headline_log",
            "help",
            "holder_month",
            "id_checks",
            "kind_day",
            "kind_list",
            "mutes",
            "no_holder_left",
            "overlap",
            "presence",
            "presence_of",
            "rank",
            "rank_runs",
            "relay",
            "relay_census_day",
            "relay_check_latest",
            "relay_cover",
            "relay_day",
            "relay_declared",
            "relay_first",
            "relay_health_day",
            "relay_kind_month",
            "relay_lag",
            "relay_lag_summary",
            "relay_list",
            "relay_list_stats",
            "relay_reach",
            "relay_removal_month",
            "relay_span",
            "replication",
            "replication_month",
            "replication_summary",
            "restricted_served",
            "retention",
            "retention_horizon",
            "seen_day",
            "seen_on_no_other",
            "selective_absence",
            "selective_absence_author",
            "session",
            "sighting",
            "sightings_of",
            "spot_check",
            "tagged",
            "transition",
            "write_relay_span",
            "zap_month",
            "zap_signer_month",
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
