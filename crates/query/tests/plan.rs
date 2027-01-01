//! The read paths of the query core on the engines of compose.yaml (docs/spec/api.md#read-paths, #budget). The
//! record is written as SQL rows by the admin user of a test database, its locators by the rebuild of maintain, and
//! every expected answer is a direct query over `events` written here, never a read of the core.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bigbrotr_core::doc::EventsDoc;
use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::{Digest, EventId, Kind, PubKey, Sha256};
use bigbrotr_query::{Budget, Cursor, Filter, Newest, Query, ReadError, plan};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::{self, TempDb};
use common::fixture::{A2, A3, A4, Ev, TWIN1, fixture, id_of, insert_events, tag};
use common::whole::Whole as _;
use common::{
    A1, ALL, ANSWER, INS, Reads, T0, bodies, budget, by, counted, database, direct, done, filter,
    ids_of, next_of, now, query, query_on, rebuild, rows, run, too_broad, with_limit,
};
use futures_util::future::join_all;
use serde_json::json;

/// The author of the 1,000 addresses of `limits_run`.
const A5: &str = "5555555555555555555555555555555555555555555555555555555555555555";
/// An id that no body has.
const MISSING: &str = "eeeeeeeeeeeeeeee00000000000000000000000000000000000000000000000e";

/// Every page of `f` from the first, and the plans of the pages, each once.
async fn walk(q: &Query, f: &Filter) -> (Vec<String>, Vec<String>) {
    let mut ids = Vec::new();
    let mut after: Option<Cursor> = None;
    let mut plans = Vec::new();
    let mut replayed = false;
    loop {
        let page = q
            .events(f, Newest::OfAnyDate, after.as_ref(), ANSWER)
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", f.canonical()));
        let of_page = ids_of(&page);
        after = next_of(&page);
        plans.push(page.page.plan);
        assert!(of_page.len() <= usize::from(f.limit));
        // a page with a next is full inside the budget
        let is_full = of_page.len() == usize::from(f.limit);
        assert!(after.is_none() || is_full, "{}", f.canonical());
        ids.extend(of_page);
        if after.is_none() {
            break;
        }
        if !replayed {
            // the same cursor twice gives the same page: the server keeps no state that a replay changes
            let once = q
                .events(f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                .await
                .unwrap();
            let mut twice = q
                .events(f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                .await
                .unwrap();
            twice.page.cost = once.page.cost;
            assert_eq!(once, twice);
            replayed = true;
        }
        assert!(plans.len() < 200, "no end: {}", f.canonical());
    }
    plans.sort();
    plans.dedup();
    (ids, plans)
}

// Property: for one filter per row of docs/spec/api.md#read-paths that this build reads, the pages of the core, walked
// with their cursors at a page size of 1, 4 and 500, give the ids of a direct query over `events` with the same filter,
// in the same order, with no repeat, and the count of the core is their number; a filter of two rows (`ids` with
// `coordinates`) gives the events that both fields take. The fixture holds the cases that a locator holds and the
// filter does not: a pubkey or id prefix of two bodies, a tag with no value, a two-letter tag, a duplicate body, a
// lean body raised to full, a meta body that keeps only its `d` tag, an alias of a relay. Source of truth: a direct query over
// `events FINAL`, written here from NIP-01 and the relay map of the fixture.
#[tokio::test]
async fn paths_equal_direct() {
    let db = fixture().await;
    let q = query(&db).await;
    let has_tag = |name: &str, values: &str| {
        format!("arrayExists(t -> length(t) >= 2 AND t[1] = '{name}' AND t[2] IN ({values}), tags)")
    };
    let cases: Vec<(String, String)> = vec![
        (
            format!(
                r#"{{"ids": ["{}", "{}", "{}", "{TWIN1}", "{MISSING}"], "kinds": [1, 7]}}"#,
                id_of(3),
                id_of(10),
                id_of(17)
            ),
            format!(
                "id IN (unhex('{}'), unhex('{}'), unhex('{}'), unhex('{TWIN1}')) AND kind IN (1, 7)",
                id_of(3),
                id_of(10),
                id_of(17)
            ),
        ),
        (
            format!(
                r#"{{"authors": ["{A1}", "{A2}"], "kinds": [1, 7], "since": {}, "until": {}}}"#,
                T0 + 3,
                T0 + 15
            ),
            format!(
                "({} OR {}) AND kind IN (1, 7) AND created_at BETWEEN {} AND {}",
                by(A1),
                by(A2),
                T0 + 3,
                T0 + 15
            ),
        ),
        (
            format!(r##"{{"authors": ["{A1}"], "#t": ["nostr"]}}"##),
            format!("{} AND {}", by(A1), has_tag("t", "'nostr'")),
        ),
        (
            format!(r#"{{"authors": ["{A4}", "{A3}"]}}"#),
            format!("({} OR {})", by(A4), by(A3)),
        ),
        (
            format!(
                r##"{{"#t": ["nostr", "bitcoin"], "kinds": [1], "until": {}}}"##,
                T0 + 18
            ),
            format!(
                "{} AND kind = 1 AND created_at <= {}",
                has_tag("t", "'nostr', 'bitcoin'"),
                T0 + 18
            ),
        ),
        (
            format!(
                r##"{{"#e": ["{}", "{}", "{}"], "#t": ["nostr"]}}"##,
                id_of(1),
                id_of(7),
                id_of(13)
            ),
            format!(
                "{} AND {}",
                has_tag(
                    "e",
                    &format!("'{}', '{}', '{}'", id_of(1), id_of(7), id_of(13))
                ),
                has_tag("t", "'nostr'")
            ),
        ),
        (r##"{"#T": ["Up"]}"##.to_owned(), has_tag("T", "'Up'")),
        // two tags whose names differ only in case: two conditions
        (
            r##"{"#t": ["nostr"], "#T": ["Up"]}"##.to_owned(),
            format!("{} AND {}", has_tag("t", "'nostr'"), has_tag("T", "'Up'")),
        ),
        (
            r#"{"kinds": [1, 7]}"#.to_owned(),
            "kind IN (1, 7)".to_owned(),
        ),
        (
            format!(r#"{{"kinds": [30023, 0], "since": {}}}"#, T0 + 5),
            format!("kind IN (30023, 0) AND created_at >= {}", T0 + 5),
        ),
        (
            r#"{"kinds": [1], "until": 1500000000}"#.to_owned(),
            "kind = 1 AND created_at <= 1500000000".to_owned(),
        ),
        (
            format!(r#"{{"since": {}, "until": {}}}"#, T0 + 3, T0 + 15),
            format!("created_at BETWEEN {} AND {}", T0 + 3, T0 + 15),
        ),
        ("{}".to_owned(), "1".to_owned()),
        (
            r#"{"relay": "wss://r1.example.com"}"#.to_owned(),
            "id IN (SELECT id FROM copy_changes WHERE relay_url_id IN (1, 3))".to_owned(),
        ),
        (
            format!(
                r#"{{"relay": "wss://R2.example.com:443", "since": {}, "until": {}}}"#,
                T0 + 2,
                T0 + 12
            ),
            format!(
                "id IN (SELECT id FROM copy_changes WHERE relay_url_id = 2) AND created_at BETWEEN {} AND {}",
                T0 + 2,
                T0 + 12
            ),
        ),
        (
            r#"{"kinds": [1], "relay": "wss://r1-alias.example.com"}"#.to_owned(),
            "kind = 1 AND id IN (SELECT id FROM copy_changes WHERE relay_url_id IN (1, 3))"
                .to_owned(),
        ),
        (
            format!(r#"{{"authors": ["{A2}"], "relay": "wss://r2.example.com"}}"#),
            format!(
                "{} AND id IN (SELECT id FROM copy_changes WHERE relay_url_id = 2)",
                by(A2)
            ),
        ),
    ];
    for (json, cond) in &cases {
        let expected = direct(&db, cond).await;
        assert!(!expected.is_empty(), "{json}: the fixture holds no answer");
        // the plans that the table gives the filter
        let of_filter = filter(json);
        let plans: Vec<&str> = match plan::fixed(&of_filter) {
            Some(plan) => vec![plan.as_str()],
            None => plan::paths(&of_filter)
                .iter()
                .map(|path| path.main.plan().as_str())
                .collect(),
        };
        // pages of 1 on a few cases only: each page is a few statements, and the host of the gate is shared
        let sizes: &[u16] = if json.starts_with(r#"{"ids"#) || json == r#"{"kinds": [1, 7]}"# {
            &[1, 5, 500]
        } else {
            &[5, 500]
        };
        for &n in sizes {
            let (ids, got) = walk(&q, &filter(&with_limit(json, n))).await;
            assert!(
                got.iter().all(|p| plans.contains(&p.as_str())),
                "{json}: {got:?}"
            );
            assert_eq!(ids, expected, "{json}, limit {n}");
        }
        let count = q.count(&of_filter, None, ANSWER).await.unwrap();
        assert_eq!(
            count.count,
            counted(&db, cond, None, count.basis).await,
            "{json}"
        );
        assert!(
            plans.contains(&count.plan.as_str()),
            "{json}: {}",
            count.plan
        );
    }

    // `coordinates`: the current version of each coordinate, highest created_at, then lowest id (NIP-01)
    // A1 d0 has a meta version, which keeps its `d` tag; A2 has no version with the `d` value
    let coordinates = [
        (0, A1, None),
        (0, A2, None),
        (30023, A4, Some("d1")),
        (30023, A3, Some("d0")),
        (30023, A1, Some("d0")),
        (30023, A2, Some("nothing")),
    ];
    let mut expected: Vec<(u64, String)> = Vec::new();
    for (kind, pubkey, d) in coordinates {
        let d = d
            .map(|d| format!(" AND arrayFirst(t -> t[1] = 'd', tags)[2] = '{d}'"))
            .unwrap_or_default();
        let rows: Vec<(u64, String)> = db
            .clickhouse()
            .query(&format!(
                "SELECT created_at, lower(hex(id)) FROM events FINAL WHERE kind = {kind} AND pubkey = unhex('{pubkey}'){d} \
                 ORDER BY created_at DESC, id LIMIT 1"
            ))
            .fetch_all()
            .await
            .unwrap();
        expected.extend(rows);
    }
    expected.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let expected: Vec<String> = expected.into_iter().map(|(_, id)| id).collect();
    assert_eq!(expected.len(), 5);
    let list: Vec<String> = coordinates
        .iter()
        .map(|(k, p, d)| format!("\"{k}:{p}:{}\"", d.unwrap_or("")))
        .collect();
    for n in [1, 2, 500] {
        let f = filter(&format!(
            r#"{{"coordinates": [{}], "limit": {n}}}"#,
            list.join(", ")
        ));
        let (ids, plan) = walk(&q, &f).await;
        assert_eq!(plan, ["address"]);
        assert_eq!(ids, expected, "limit {n}");
    }

    // `ids` with `coordinates`: the path of `ids`, and both fields hold: of the ids, only a current version of an asked
    // coordinate. Body 28 is an older version of 30023:A1:d0 and body 0 a kind 1 note of A1; bodies 48 and 43 are the
    // current versions of 30023:A1:d0 and 30023:A4:d1.
    let one = vec![format!("\"30023:{A1}:d0\"")];
    for (asked, coordinates, n) in [
        (vec![id_of(28)], &one, 0),
        (vec![id_of(0)], &one, 0),
        (
            vec![
                id_of(48),
                id_of(43),
                id_of(28),
                id_of(0),
                MISSING.to_owned(),
            ],
            &list,
            2,
        ),
    ] {
        let both: Vec<String> = expected
            .iter()
            .filter(|id| asked.contains(*id))
            .cloned()
            .collect();
        assert_eq!(both.len(), n, "{asked:?}");
        let json = format!(
            r#"{{"ids": ["{}"], "coordinates": [{}]}}"#,
            asked.join("\", \""),
            coordinates.join(", ")
        );
        for limit in [1, 500] {
            let (ids, plan) = walk(&q, &filter(&with_limit(&json, limit))).await;
            assert_eq!(plan, ["id_index"], "{json}");
            assert_eq!(ids, both, "{json}, limit {limit}");
        }
        let count = q.count(&filter(&json), None, ANSWER).await.unwrap();
        assert_eq!(
            (count.count, count.plan.as_str()),
            (Some(u64::try_from(n).unwrap()), "id_index"),
            "{json}"
        );
    }
}

/// 100,000 events of the 30 days up to the end of the last whole month, and its last second: 500 authors, the first with a
/// tenth of the events; kind 1 for most, 30023 for 100; the tag `t` is `many` on a third and `few` on 40, `p` is `many` on
/// another third; relay 1 has every event, relay 2 one of 100.
async fn mixed() -> (TempDb, u64) {
    let db = database().await;
    let month: u64 = db
        .clickhouse()
        .query("SELECT toUInt64(toUnixTimestamp(toDateTime(toStartOfMonth(toDateTime(?, 'UTC')), 'UTC')))")
        .bind(now())
        .fetch_one()
        .await
        .unwrap();
    let end = month - 1;
    let at = format!("{} + intDiv(number * 2592, 100)", end - 30 * 86_400);
    let row = [
        "multiIf(number % 1000 = 7, 30023, number % 5 = 0, 7, 1)",
        "if(number % 10 = 0, unhex(repeat('11', 32)), SHA256(toString(number % 499)))",
        &at,
        "arrayConcat(if(number % 3 = 0, [['t', 'many']], []), if(number % 2500 = 9, [['t', 'few']], []), \
         if(number % 3 = 1, [['p', 'many']], []))",
    ];
    bodies(&db, "mixed", 100_000, row).await;
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test'), \
         (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test')"
            .to_owned(),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, arrayJoin(if(cityHash64(id) % 100 = 0, [1, 2], [1])), 'live', 0, \
             fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind FROM events"
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db, &ALL).await;
    (db, end)
}

/// One page of `cheapest_path`: its place among the pages, its ids, and the rows that the engine read for it. A page that
/// is not whole stopped at the limit of its path.
#[derive(Debug)]
struct Page {
    at: usize,
    ids: Vec<String>,
    is_whole: bool,
    rows: u64,
}

// Property: for filters of one to four fields the core takes a path whose page reads at most twice the rows of the best
// path of the filter, a rare field after a popular one, two popular fields and a quiet relay among them, and the page is
// the same. Source of truth: `system.query_log` of the engine for the rows of each path, by the reader that read it. A
// path stops at 300,000 rows: what it read is then less than its page costs, so it hides no better path. Each filter ends with a whole
// month: a partition of a month that has just begun holds so few rows that a page of it costs less than the count before
// the first slice (docs/spec/api.md#read-paths).
#[tokio::test]
async fn cheapest_path() {
    let (db, end) = mixed().await;
    let few = r##""#t": ["few"]"##;
    let many = r##""#t": ["many"]"##;
    let cited = r##""#p": ["many"]"##;
    let author = format!(r#""authors": ["{A1}"]"#);
    let authors: Vec<String> = db
        .clickhouse()
        .query("SELECT DISTINCT lower(hex(pubkey)) AS a FROM events ORDER BY a LIMIT 200")
        .fetch_all()
        .await
        .unwrap();
    let authors = format!(r#""authors": ["{}"]"#, authors.join(r#"", ""#));
    let quiet = r#""relay": "wss://r2.example.com""#;
    let loud = r#""relay": "wss://r1.example.com""#;
    let (one, rare) = (r#""kinds": [1]"#, r#""kinds": [30023]"#);
    let time = &format!(r#""since": {}"#, end - 20 * 86_400);
    let (mut asks, mut asked) = (Vec::new(), Vec::new());
    for fields in [
        &[one][..],
        &[&author],
        &[few],
        &[quiet],
        &[&author, one],
        &[&authors, one],
        &[one, few],
        &[rare, many],
        &[many, cited],
        &[few, cited],
        &[one, quiet],
        &[&author, quiet],
        &[&authors, one, few],
        &[&authors, rare, many],
        &[one, many, loud],
        &[few, quiet, time],
        &[&author, one, many, quiet],
        &[&authors, one, few, loud],
        &[&author, rare, cited, time],
    ] {
        let f = filter(&format!(
            r#"{{{}, "until": {end}, "limit": 20}}"#,
            fields.join(", ")
        ));
        let first = asks.len();
        asks.extend(
            plan::paths(&f)
                .into_iter()
                .map(|path| (f.clone(), Some(path))),
        );
        asks.push((f, None));
        let fields: String = fields.join(", ").chars().take(80).collect();
        asked.push((fields, first..asks.len()));
    }

    // The pages do not wait for each other. The log tells the reads of one reader apart by their time, so each lane has a
    // reader of its own.
    let next = AtomicUsize::new(0);
    let lane = async |n: usize| {
        let reader = db.reader_beside(n).await;
        // the engine remembers the granules with no match, so the same read a second time counts fewer rows
        run(
            &db,
            &format!("ALTER USER {reader} MODIFY SETTINGS use_query_condition_cache = 0"),
        )
        .await;
        let q = query_on(&db, db.store_as(&reader).await).await;
        let (mut starts, mut pages) = (Vec::new(), Vec::new());
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some((f, path)) = asks.get(at) else { break };
            starts.push(Reads::from_now(&db).await);
            let budget = Budget {
                max_rows_to_read: path.as_ref().map_or(ANSWER.max_rows_to_read, |_| 300_000),
                ..ANSWER
            };
            let page = q
                .events_by(f, Newest::OfAnyDate, None, path.clone(), budget)
                .await
                .unwrap();
            let ids = ids_of(&page);
            pages.push(Page {
                at,
                is_whole: ids.len() == 20 || page.read_to.is_none(),
                ids,
                rows: 0,
            });
        }
        if let Some(first) = starts.first() {
            let reads = first.of_each_by(&db, &reader, &starts).await;
            for (page, reads) in pages.iter_mut().zip(&reads) {
                page.rows = rows(reads);
            }
        }
        pages
    };
    let pages = join_all((0..4).map(lane)).await;
    let mut pages: Vec<Page> = pages.into_iter().flatten().collect();
    pages.sort_by_key(|page| page.at);

    let mut table = Vec::new();
    let mut is_cheap = true;
    for (fields, of) in asked {
        let (chosen, by_path) = pages[of.clone()].split_last().unwrap();
        for page in by_path {
            assert!(chosen.ids.starts_with(&page.ids), "{fields}: {pages:?}");
            assert!(
                !page.is_whole || page.ids == chosen.ids,
                "{fields}: {pages:?}"
            );
        }
        let names = asks[of].iter().filter_map(|(_, path)| path.as_ref());
        let paths: Vec<(String, u64)> = names
            .map(ToString::to_string)
            .zip(by_path.iter().map(|page| page.rows))
            .collect();
        let best = paths.iter().map(|(_, rows)| *rows).min().unwrap();
        assert!(
            best > 0,
            "the log names no read of a path: {paths:?}: {fields}"
        );
        is_cheap &= chosen.rows <= 2 * best;
        table.push(format!("{} of {best}: {paths:?}: {fields}", chosen.rows));
    }
    assert!(is_cheap, "{table:#?}");
}

// Property: the filter `coordinates` finds an addressable event stored at `meta` by its address, as one stored at `full`:
// the newest version of each asked `d`, never one of another `d` of the same author and kind, and the version with a
// `["d"]` of no value for an empty `d`; an older version of the address is not in the answer, also when `ids` names it.
// Source of truth: docs/spec/data.md#levels and #current-state, read by hand against the rows below.
#[tokio::test]
async fn addresses_at_meta() {
    let db = database().await;
    let of = |i: usize, level: &'static str, d: &[&str]| Ev {
        id: id_of(i),
        pubkey: A1,
        kind: 30023,
        // on the insert day of the row, as it has no sighting: no version is from the future (data.md#current-state)
        created_at: u64::try_from(INS).unwrap() * 86_400 + u64::try_from(i).unwrap(),
        level,
        tags: vec![tag(&["e", &id_of(9)]), tag(d)],
    };
    let rows = [
        of(1, "full", &["d", "x"]),
        of(2, "meta", &["d", "x"]),
        of(3, "meta", &["d", "x"]),
        of(4, "meta", &["d", "y"]),
        of(5, "meta", &["d"]),
    ];
    run(&db, &insert_events(&rows)).await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    for (asked, want) in [
        (&["x"][..], &[3][..]),
        (&["y"], &[4]),
        (&[""], &[5]),
        (&["z"], &[]),
        (&["x", "y", "", "z"], &[5, 4, 3]),
    ] {
        let list: Vec<String> = asked
            .iter()
            .map(|d| format!("\"30023:{A1}:{d}\""))
            .collect();
        let json = format!(r#"{{"coordinates": [{}]}}"#, list.join(", "));
        let (ids, plan) = walk(&q, &filter(&json)).await;
        let want: Vec<String> = want.iter().map(|i| id_of(*i)).collect();
        assert_eq!((ids, plan), (want, vec!["address".to_owned()]), "{json}");
    }
    let json = format!(
        r#"{{"ids": ["{}", "{}"], "coordinates": ["30023:{A1}:x"]}}"#,
        id_of(2),
        id_of(3)
    );
    assert_eq!(walk(&q, &filter(&json)).await.0, [id_of(3)]);
}

// Property: the current versions of a few addresses cost their own versions, whatever else their author wrote: a page of
// them, by either order, and their count stay inside a budget that the 300,000 other addresses of the key pass five times
// over; so for a `d` that is longer than a statement takes whole. Source of truth: docs/spec/data.md#current-state ("the
// other addresses of the author cost nothing") and the two versions of each address written here.
#[tokio::test]
async fn an_address_among_many() {
    let db = database().await;
    let author = format!("unhex('{A5}')");
    let at = |plus: &str| format!("{INS} * 86400 + number % 9000 + {plus}");
    let others = "[['d', lower(hex(SHA256(toString(number))))]]";
    bodies(&db, "o", 300_000, ["30382", &author, &at("0"), others]).await;
    let long = "k".repeat(200);
    let asked = format!("[['d', concat('{long}', toString(number))]]");
    for (salt, plus) in [("a", "1"), ("b", "2")] {
        bodies(&db, salt, 10, ["30382", &author, &at(plus), &asked]).await;
    }
    rebuild(&db, &ALL).await;
    for table in ["events", "tags"] {
        run(&db, &format!("OPTIMIZE TABLE {table} FINAL")).await;
    }
    let q = query(&db).await;
    let newest: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT lower(hex(argMax(id, created_at))) AS newest FROM events WHERE startsWith(tags[1][2], 'kkk') \
             GROUP BY tags[1][2] ORDER BY max(created_at) DESC",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(newest.len(), 10);
    let list: Vec<String> = (0..10)
        .map(|n| format!("\"30382:{A5}:{long}{n}\""))
        .collect();
    let f = filter(&format!(
        r#"{{"coordinates": [{}], "limit": 500}}"#,
        list.join(", ")
    ));
    let page = q.events(&f, Newest::OfAnyDate, None, budget(60_000)).await;
    assert_eq!(ids_of(&page.unwrap()), newest);
    let count = q.count(&f, None, budget(60_000)).await.unwrap();
    assert_eq!(count.count, Some(10));
}

// Property: every door gives one current version of a coordinate: the filter `coordinates`, the address, and the profile of
// the author. The newest version here is dated two days ahead, has no sighting, and its body is stored on its insert day and
// again two days later: it arrived on the first of them, so it does not compete, and the older version is the current one.
// Source of truth: docs/spec/data.md#current-state (the future rule) and the three rows written here.
#[tokio::test]
async fn every_door_has_one_current_version() {
    let db = database().await;
    run(&db, "SYSTEM STOP MERGES events").await;
    let day = u64::try_from(INS).unwrap() * 86_400;
    for (n, created_at, insert_day) in [
        (1, day, INS),
        (2, day + 2 * 86_400 + 100, INS),
        (2, day + 2 * 86_400 + 100, INS + 2),
    ] {
        let id = id_of(n);
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES \
                 (0, unhex('{A1}'), {created_at}, unhex('{id}'), unhex(repeat('00', 64)), [], '{{}}', 2, 'full', {insert_day})"
            ),
        )
        .await;
    }
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let f = filter(&format!(r#"{{"coordinates": ["0:{A1}:"]}}"#));
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    let pubkey = PubKey(hex::decode(A1).unwrap().try_into().unwrap());
    let address = Input::Address(Coordinate {
        kind: Kind(0),
        pubkey,
        d: String::new(),
    });
    let event = q.event(&address, None, ANSWER).await.unwrap();
    let author = q.author(&pubkey, ANSWER).await.unwrap();
    let profile = author.profile.unwrap();
    assert_eq!(
        [ids_of(&page), vec![event.event.id], vec![profile.id]],
        [[id_of(1)], [id_of(1)], [id_of(1)]]
    );
    assert_eq!(event.versions.map(NonZeroU64::get), Some(2));
    assert_eq!(profile.versions.get(), 2);
}

// Property: an address whose newest version was removed by its id has the one before it, and one whose only version was
// removed is `not_found`, as an address that never had one, although the table `current` names the removed ones until its next
// rebuild. Source of truth: the bodies written here, and docs/spec/data.md#stays-removed (a removed event leaves no answer).
#[tokio::test]
async fn a_removed_version_is_not_the_current_one() {
    let db = database().await;
    let day = u64::try_from(INS).unwrap() * 86_400;
    bodies(
        &db,
        "kept",
        1,
        ["0", &format!("unhex('{A1}')"), &day.to_string(), "[]"],
    )
    .await;
    for author in [A1, A2] {
        run(
            &db,
            &format!(
                "INSERT INTO current SELECT 0, unhex('{author}'), '', ({day} + 5, bitNot(SHA256('removed {author}'))), 2"
            ),
        )
        .await;
    }
    done(&db, "current", INS, "ok").await;
    rebuild(&db, &ALL).await;
    let addresses = [A1, A2, A3].map(|author| format!("0:{author}:"));
    let f = filter(&json!({ "coordinates": addresses }).to_string());
    let q = query(&db).await;
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    let kept = hex::encode(Sha256::digest("kept0"));
    assert_eq!(ids_of(&page), [kept]);
    assert_eq!(page.not_found.as_deref(), Some(&addresses[1..]));
}

// Property: each page item has the fields of its level, `as_of_ms` and `plan` are on every page, and the boundary
// cases of a page answer without an error: `limit` 0, no match, an unknown relay (404), the shapes that this build
// does not read (`422` or `400` naming the field, before any read), a cursor of another filter (`400`), and a cursor
// taken with another page size (the rest of the walk). Source of truth: docs/spec/api.md#conventions (storage level),
// #pagination, #arrival and #read-paths, and a direct query over `events`.
#[tokio::test]
async fn pages_and_refusals() {
    let db = fixture().await;
    let q = query(&db).await;

    let page = q
        .events(
            &filter(&format!(
                r#"{{"ids": ["{}", "{}", "{}"]}}"#,
                id_of(6),
                id_of(8),
                id_of(9)
            )),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap();
    assert_eq!(page.page.as_of_ms, 0);
    let by_id = |hex: String| {
        page.items
            .iter()
            .flatten()
            .find(|e| e.event.id == hex)
            .cloned()
            .unwrap()
    };
    // the lean body was raised to full in a later part
    assert!(by_id(id_of(6)).event.content.is_some());
    let meta = by_id(id_of(8));
    assert_eq!(
        (meta.event.content, meta.event.tags, meta.event.sig),
        (None, None, None)
    );
    let full = by_id(id_of(9));
    assert_eq!(full.event.content.as_deref(), Some("text"));
    assert_eq!(full.event.sig, Some(id_of(9).repeat(2)));

    let empty = q
        .events(
            &filter(r#"{"kinds": [1], "limit": 0}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap();
    let is_empty = |page: &EventsDoc| page.items == Some(vec![]) && page.page.next.is_none();
    assert!(is_empty(&empty));
    let none = q
        .events(
            &filter(r#"{"kinds": [9999]}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap();
    assert!(is_empty(&none));
    let none = q
        .events(
            &filter(r#"{"since": 5, "until": 9}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap();
    assert!(is_empty(&none));
    assert_eq!(none.page.plan, "by_time");

    let refused = |r: Result<_, ReadError>| match r {
        Err(e) => {
            let p = e.problem();
            (p.status, p.kind)
        }
        Ok(page) => panic!("answered: {page:?}"),
    };
    assert_eq!(
        refused(
            q.events(
                &filter(r#"{"relay": "wss://unknown.example.com"}"#),
                Newest::OfAnyDate,
                None,
                ANSWER
            )
            .await
        ),
        (404, "/docs/problems#not-found".to_owned())
    );
    for (json, status, kind) in [(
        r#"{"kinds": [1], "sort": "arrived_ms", "limit": 0}"#,
        400,
        "invalid-filter",
    )] {
        assert_eq!(
            refused(
                q.events(&filter(json), Newest::OfAnyDate, None, ANSWER)
                    .await
            ),
            (status, format!("/docs/problems#{kind}")),
            "{json}"
        );
    }
    // a cursor of another filter, on the engine path too
    let a = filter(r#"{"kinds": [1], "limit": 2}"#);
    let next = next_of(&q.events(&a, Newest::OfAnyDate, None, ANSWER).await.unwrap()).unwrap();
    assert!(matches!(
        q.events(
            &filter(r#"{"kinds": [7], "limit": 2}"#),
            Newest::OfAnyDate,
            Some(&next),
            ANSWER
        )
        .await,
        Err(ReadError::CursorFilterMismatch)
    ));
    // the same filter with another page size takes the cursor (docs/spec/api.md#arrival: limit=2, then limit=500)
    let rest = q
        .events(
            &filter(r#"{"kinds": [1], "limit": 500}"#),
            Newest::OfAnyDate,
            Some(&next),
            ANSWER,
        )
        .await
        .unwrap();
    let all = direct(&db, "kind = 1").await;
    assert_eq!(ids_of(&rest), all[2..]);
}

// Property: a filter with every list at its limit (1,000 values each, 64-character tag values) and `limit` 500 runs
// on each path it takes, inside the statement limits of the engine and the rows of the operator budget, and gives the
// ids of the direct query; 1,000 addresses give the current version of each, and with 1,000 ids those of the ids;
// every statement of the address reads carries the limits of the budget. Source of truth:
// docs/spec/security.md#input-limits, a direct query over `events`, the versions of the fixture under
// docs/spec/data.md#current-state (the newest version of each `d` that is no more than a day after its first
// sighting), and `system.query_log` of the engine, read as admin.
#[tokio::test]
async fn limits_run() {
    let db = fixture().await;
    let q = query(&db).await;
    let ids: Vec<String> = (0..1_000).map(id_of).collect();
    let authors: Vec<String> = [A1.to_owned(), A2.to_owned()]
        .into_iter()
        .chain((0..998).map(|i| format!("{i:064x}")))
        .collect();
    let kinds: Vec<String> = (0..1_000).map(|k| k.to_string()).collect();
    let quoted = |v: &[String]| {
        v.iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let unhexed = |v: &[String]| {
        v.iter()
            .map(|s| format!("unhex('{s}')"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let cases = [
        (
            format!(
                r##"{{"ids": [{}], "authors": [{}], "kinds": [{}], "#e": [{}], "limit": 500}}"##,
                quoted(&ids),
                quoted(&authors),
                kinds.join(", "),
                quoted(&ids)
            ),
            format!(
                "id IN ({0}) AND pubkey IN ({1}) AND kind < 1000 AND \
                 arrayExists(t -> length(t) >= 2 AND t[1] = 'e' AND t[2] IN ({2}), tags)",
                unhexed(&ids),
                unhexed(&authors),
                ids.iter()
                    .map(|s| format!("'{s}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        (
            format!(
                r#"{{"authors": [{}], "kinds": [{}], "limit": 500}}"#,
                quoted(&authors),
                kinds.join(", ")
            ),
            format!("pubkey IN ({}) AND kind < 1000", unhexed(&authors)),
        ),
        (
            format!(r##"{{"#e": [{}], "limit": 500}}"##, quoted(&ids)),
            format!(
                "arrayExists(t -> length(t) >= 2 AND t[1] = 'e' AND t[2] IN ({}), tags)",
                ids.iter()
                    .map(|s| format!("'{s}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
    ];
    for (json, cond) in &cases {
        let f = filter(json);
        let expected = direct(&db, cond).await;
        assert!(!expected.is_empty());
        let page = q
            .events(&f, Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(ids_of(&page), expected, "{}", page.page.plan);
    }

    // 1,000 addresses of one author, each with an older version, the first 10 with a version from the future: the
    // current version of each, read under the budget, walked in two pages, with a tag of the filter too
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 30023, unhex('{A5}'), {T0} + created, SHA256(concat(toString(created), 'v')), \
             unhex(repeat('00', 64)), [['d', concat('d', toString(number % 1000))], ['t', 'x']], 'x', 1, 'full', {INS} \
             FROM (SELECT number, multiIf(number < 1000, 1000 + number, number < 2000, number - 1000, \
             400000 + number) AS created FROM numbers(2010))"
        ),
    )
    .await;
    // seen half a second after it was made, but the versions from the future at T0
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(if(created_at > {T0} + 300000, \
             {T0} * 1000, created_at * 1000 + 500))), {INS}, kind FROM events WHERE pubkey = unhex('{A5}')"
        ),
    )
    .await;
    let expected = direct(
        &db,
        &format!(
            "pubkey = unhex('{A5}') AND created_at BETWEEN {} AND {}",
            T0 + 1000,
            T0 + 1999
        ),
    )
    .await;
    assert_eq!(expected.len(), 1_000);
    let list: Vec<String> = (0..1_000).map(|i| format!("\"30023:{A5}:d{i}\"")).collect();

    // 1,000 ids with the 1,000 addresses: 500 current versions and 500 older ones by id give the 500 current ones
    rebuild(&db, &[Locator::IdIndex, Locator::Tags]).await;
    let asked: Vec<String> = db
        .clickhouse()
        .query(&format!(
            "SELECT lower(hex(id)) FROM events WHERE pubkey = unhex('{A5}') AND created_at BETWEEN {} AND {}",
            T0 + 500,
            T0 + 1499
        ))
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(asked.len(), 1_000);
    let both = direct(
        &db,
        &format!(
            "pubkey = unhex('{A5}') AND created_at BETWEEN {} AND {}",
            T0 + 1000,
            T0 + 1499
        ),
    )
    .await;
    assert_eq!(both.len(), 500);
    let f = filter(&format!(
        r#"{{"ids": [{}], "coordinates": [{}], "limit": 500}}"#,
        quoted(&asked),
        list.join(", ")
    ));
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(page.page.plan, "id_index");
    assert!(page.page.next.is_none());
    assert_eq!(ids_of(&page), both);
    assert_eq!(q.count(&f, None, ANSWER).await.unwrap().count, Some(500));

    for extra in ["", r##", "#t": ["x"]"##] {
        let f = filter(&format!(
            r#"{{"coordinates": [{}], "limit": 500{extra}}}"#,
            list.join(", ")
        ));
        let (ids, plan) = walk(&q, &f).await;
        assert_eq!(plan, ["address"]);
        assert_eq!(ids, expected, "{extra}");
        let count = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(count.count, Some(1_000));
    }

    // The address reads ran under the budget, on the path of `coordinates` and on the path of `ids` with `coordinates`:
    // each statement has the time left of the budget as its time limit (over the 600 s that the profile of the reader sets
    // by itself), and a row limit, that of the budget or what the versions may take of it. Their number does not follow the
    // number of coordinates: the versions of 1,000 addresses are read 200 at a time, and once more for the 10 whose newest
    // one is from the future, each time with their arrivals, so 12 reads for each of 12 requests (for each of the two
    // filters page 1 and page 2 in `walk`, twice, and the count; and the page and the count of the ids). A page has 2 reads
    // of its bodies and 2 of the marks of its 500 items, a count 2 of the bodies. These need no estimate: one granule of
    // 8,192 rows and three of 1,024 for each item are 5.6 M rows in one part and 90 M in 16, which the row limit of the
    // budget holds.
    let reader = db.reader().await;
    let of_address = "startsWith(log_comment, 'query address ')";
    let of_ids = "startsWith(log_comment, 'query id_index ')";
    let of_versions = "(query LIKE '%PARTITION BY kind, pubkey, address%' OR query LIKE '%min(first_seen)%') \
                       AND query NOT LIKE '%query_log%'";
    for (cond, n, is_all) in [
        (of_address, 8 * 4 + 2 * 2, true),
        (of_ids, 2, false),
        (of_versions, 12 * 12, true),
    ] {
        let log: Vec<(String, String, String)> = db
            .query_log(
                &format!(
                    "SELECT log_comment, Settings['max_execution_time'], Settings['max_rows_to_read'] \
                     FROM system.query_log WHERE current_database = ? AND user = '{reader}' \
                     AND type = 'QueryFinish' AND {cond}"
                ),
                n,
            )
            .await;
        if is_all {
            assert_eq!(log.len(), n, "{cond}");
        }
        for (step, seconds, max_rows) in &log {
            let seconds: u64 = seconds.parse().unwrap_or(0);
            assert!((601..=3_600).contains(&seconds), "{step}: {seconds} s");
            assert!(!step.ends_with(" estimate"), "{step}");
            let max_rows: u64 = max_rows.parse().unwrap_or(0);
            let of_budget = ANSWER.max_rows_to_read;
            assert!(
                (1..=of_budget).contains(&max_rows),
                "{step}: {max_rows} rows"
            );
            assert!(
                step.is_empty() || max_rows == of_budget,
                "{step}: {max_rows}"
            );
        }
    }

    // A budget that holds the marks of one part but not of 16: each of their 2 reads has an estimate first, beside the 2 of
    // the bodies.
    let f = filter(&format!(
        r#"{{"coordinates": [{}], "limit": 500}}"#,
        list.join(", ")
    ));
    let sent = Reads::from_now(&db).await;
    let page = q.events(&f, Newest::OfAnyDate, None, budget(60_000_000));
    assert_eq!(ids_of(&page.await.unwrap()), expected[..500]);
    let sent = sent.all_so_far(&db).await;
    let estimates = sent.iter().filter(|r| r.sql.starts_with("EXPLAIN"));
    let estimates = estimates.count();
    assert_eq!((sent.len() - estimates, estimates), (2 + 2, 2), "{sent:?}");
}

/// `n` bodies of kind 1 by A1, one a second from T0, and their locators.
async fn many(db: &TempDb, n: u64) {
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, unhex('{A1}'), {T0} + number, SHA256(toString(number)), unhex(repeat('00', 64)), [], 'x', 1, \
             'full', {INS} FROM numbers({n})"
        ),
    )
    .await;
    rebuild(db, &ALL).await;
}

// Property: a filter whose estimate is over the budget gets `422 query-too-broad` with the budget, the estimate and
// what makes it pass, a narrower window but for an address, whose versions are read at every `created_at`; and
// ClickHouse ran no read for it: the query log of the reader holds the `EXPLAIN ESTIMATE` of the path, for a count also the
// look for one row of the range that fits, and nothing else, while the same filter inside the budget shows its reads
// there. The read of the versions of an address has no estimate, on the path of `coordinates` and on the path of `ids` with
// `coordinates`: the engine refuses it by its row limit, before its first row. The statements of the
// page inside the operator budget carry its limits. Source of truth: `system.query_log` of the engine, read as admin,
// and docs/spec/api.md#budget.
#[tokio::test]
async fn budget_refuses_before_running() {
    let db = TempDb::new().await;
    // 5,000 versions of the address 30023:A2:a, and a kind 1 note of A2 alone in the partition of the oldest events
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 30023, unhex('{A2}'), {T0} + number, SHA256(concat(toString(number), 'v')), \
             unhex(repeat('00', 64)), [['d', 'a']], 'x', 1, 'full', {INS} FROM numbers(5000)"
        ),
    )
    .await;
    let note = Ev {
        id: id_of(1),
        pubkey: A2,
        kind: 1,
        created_at: 1_000_000,
        level: "full",
        tags: Vec::new(),
    };
    run(&db, &insert_events(&[note])).await;
    // the last granule of `events` has 226 of them
    many(&db, 5_090).await;
    let q = query(&db).await;
    let reader = db.reader().await;
    let small = Budget {
        max_rows_to_read: 300,
        ..ANSWER
    };
    // `at_least`: under it the read would fit
    let refused = |err: &ReadError, json: &str, plan: &str, at_least: u64| {
        let p = err.problem();
        assert_eq!(
            (p.status, p.kind.as_str()),
            (422, "/docs/problems#query-too-broad"),
            "{json}"
        );
        let budget = p.budget.unwrap();
        assert_eq!(
            (budget.max_rows_to_read, budget.max_time_ms),
            (300, 3_600_000)
        );
        let estimate = p.estimate.unwrap();
        assert_eq!(estimate.plan, plan);
        assert!(estimate.rows >= at_least, "{json}: {}", estimate.rows);
        let narrow = p.fix.iter().any(|f| f == "narrow since/until");
        assert!(narrow, "{json}: {:?}", p.fix);
        assert_eq!(err.exit_code(), 2);
    };
    // the engine counts the versions of an address by itself: the refusal has no estimate
    let of_versions = |err: &ReadError, json: &str| {
        let (rows, fix) = too_broad(err);
        assert_eq!((rows, err.exit_code()), (None, 2), "{json}");
        assert_eq!(fix, ["use SQL for scans"], "{json}");
        let why = "to tell which version of each address is current takes more rows than this request has left";
        assert!(err.to_string().starts_with(why), "{json}: {err}");
    };
    // a page is refused at a slice of one second, a granule at least, over the three quarters that slices may take
    let until = T0 + 5_089;
    for (json, plan, at_least) in [
        (
            format!(r#"{{"kinds": [1], "until": {until}}}"#),
            "by_time",
            226,
        ),
        (
            format!(r#"{{"authors": ["{A1}"], "kinds": [1], "until": {until}}}"#),
            "events_key",
            226,
        ),
    ] {
        let err = q
            .events(&filter(&json), Newest::OfAnyDate, None, small)
            .await
            .unwrap_err();
        refused(&err, &json, plan, at_least);
        let counted = q.count(&filter(&json), None, small).await.unwrap_err();
        assert_eq!(counted.problem().status, 422);
    }
    for json in [
        format!(r#"{{"coordinates": ["30023:{A2}:a"]}}"#),
        // one second, and still every version
        format!(r#"{{"coordinates": ["30023:{A2}:a"], "since": {until}, "until": {until}}}"#),
    ] {
        let f = filter(&json);
        let page = q.events(&f, Newest::OfAnyDate, None, small).await;
        of_versions(&page.unwrap_err(), &json);
        of_versions(&q.count(&f, None, small).await.unwrap_err(), &json);
    }
    // `ids` with `coordinates`: the `id_index` rows of the note and its body are inside the budget, the versions of the
    // address are not
    let json = format!(
        r#"{{"ids": ["{}"], "coordinates": ["30023:{A2}:a"]}}"#,
        id_of(1)
    );
    let err = q
        .events(&filter(&json), Newest::OfAnyDate, None, small)
        .await
        .unwrap_err();
    of_versions(&err, &json);
    // a request with no time left is refused before its first statement: the log below holds none of these
    let late = Budget {
        max_time: Duration::ZERO,
        ..Budget::OPERATOR
    };
    for json in [
        "{}".to_owned(),
        r#"{"kinds": [1]}"#.to_owned(),
        format!(r#"{{"authors": ["{A1}"], "kinds": [1]}}"#),
        format!(r#"{{"ids": ["{}"]}}"#, id_of(1)),
    ] {
        let f = filter(&json);
        for err in [
            q.events(&f, Newest::OfAnyDate, None, late)
                .await
                .unwrap_err(),
            q.count(&f, None, late).await.unwrap_err(),
        ] {
            too_broad(&err);
            assert!(
                err.to_string().starts_with("the time of the request ended"),
                "{err}"
            );
        }
    }
    // the operator budget reads the same filter, and its reads are in the log
    let page = q
        .events(
            &filter(r#"{"kinds": [1]}"#),
            Newest::OfAnyDate,
            None,
            Budget::OPERATOR,
        )
        .await
        .unwrap();
    assert_eq!(ids_of(&page).len(), 100);

    let log: Vec<(String, String, u64, String, String)> = db
        .query_log(
            &format!(
                "SELECT log_comment, toString(query_kind), ProfileEvents['SelectedRows'], \
                 Settings['max_execution_time'], Settings['max_rows_to_read'] FROM system.query_log \
                 WHERE current_database = ? AND user = '{reader}' AND type = 'QueryFinish' \
                 AND startsWith(log_comment, 'query ') ORDER BY event_time_microseconds"
            ),
            129,
        )
        .await;
    let comments: Vec<&str> = log.iter().map(|r| r.0.as_str()).collect();
    // each refusal (a page, then a count, of each filter) ran estimates, and one of them a read of one row. A page: the
    // whole range, then the hour and its 12 halves down to one second. An author with a kind has three paths, each
    // estimated every time, and `events` in key order first, for the hour and four halves. A count: the whole range, 1970 to
    // `until`, by each path, then by the best one, with its halves for the `since` that fits: 31 down to one second of
    // `by_time`, whose granule never does, and 23 to the last granule of `events`, of 226 rows, and the look for an event in
    // it. The page of `ids` with `coordinates` read the `id_index` rows and the body of its id, and ended at the versions,
    // which the engine refused as it did for the pages of the address (below); then the page inside the budget: the estimate of the range of `by_time`, its batch,
    // then the bodies and their marks. A read by a few keys has no estimate
    let mut expected = vec!["query by_time estimate"; 1 + 13];
    expected.extend(["query by_time estimate"; 1 + 31]);
    let paths = [
        "query events_key estimate",
        "query by_author estimate",
        "query by_time estimate",
    ];
    expected.extend(paths);
    expected.extend([paths[0]; 5]);
    expected.extend(paths.repeat(13));
    expected.extend(paths);
    expected.extend([paths[0]; 1 + 23]);
    expected.push("query events_key read");
    expected.extend([
        "query id_index estimate",
        "query id_index read",
        "query id_index estimate",
        "query id_index read",
        "query by_time estimate",
        "query by_time read",
        "query by_time read",
        "query by_time read",
    ]);
    assert_eq!(comments, expected, "{log:?}");
    let page = &log[log.len() - 4..];
    // `SelectedRows`: the rows that a statement read. An estimate reads the row of its own answer and none of a table
    // (its bytes are no measure: the planner reads the statistics of the columns for it)
    for (comment, kind, rows, ..) in log.iter().filter(|r| r.0.ends_with(" estimate")) {
        assert_eq!(kind, "Explain", "{comment}");
        assert!(*rows <= 1, "{comment}: {rows}");
    }
    assert!(page[1].2 > 100 && page[2].2 > 100, "{log:?}");
    // the page of the operator: each statement has the time left of its 10 s, each read its row limit
    for (comment, _, _, seconds, rows) in page {
        let seconds: u64 = seconds.parse().unwrap_or(0);
        assert!((1..=10).contains(&seconds), "{comment}: {seconds} s");
        if comment.ends_with(" read") {
            assert_eq!(*rows, Budget::OPERATOR.max_rows_to_read.to_string());
        }
    }
    let failed: Vec<String> = db
        .query_log(
            &format!(
                "SELECT concat(toString(type), ' ', toString(exception_code)) FROM system.query_log \
                 WHERE current_database = ? AND user = '{reader}' \
                 AND type != 'QueryStart' AND type != 'QueryFinish'"
            ),
            5 * 3,
        )
        .await;
    // the versions of an address: a page and a count of each of its two filters, and the page of the ids. The engine
    // counted the rows (TOO_MANY_ROWS) and read none: for the two estimates, by `tags` and by the author, and for the read
    assert_eq!(failed, ["ExceptionBeforeStart 158"; 5 * 3]);
}

// Property: a miss while `id_index` waits for its whole rebuild is `503 index-incomplete`, for one event and for a page of
// ids, and so is a list on `tags` then; after the rebuild the same miss is `404`, and an event that the locator lacked is
// found. Source of truth: docs/spec/api.md#read-paths ("never 404") and the states written here.
#[tokio::test]
async fn incomplete_not_absent() {
    let db = database().await;
    let first = Ev {
        id: id_of(1),
        pubkey: A1,
        kind: 1,
        created_at: T0,
        level: "full",
        tags: vec![tag(&["t", "nostr"])],
    };
    run(&db, &insert_events(&[first])).await;
    rebuild(&db, &ALL).await;
    // a body that no locator has
    let skipped = Ev {
        id: id_of(2),
        pubkey: A2,
        kind: 7,
        created_at: T0 + 1,
        level: "full",
        tags: vec![tag(&["t", "nostr"])],
    };
    run(&db, &insert_events(&[skipped])).await;
    for l in [Locator::IdIndex, Locator::Tags] {
        testkit::is_whole(db.postgres(), l, false).await;
    }
    let q = query(&db).await;
    let id = |hex: &str| Input::Hex(EventId(hex::decode(hex).unwrap().try_into().unwrap()));

    for hex in [id_of(2), MISSING.to_owned()] {
        let err = q.event(&id(&hex), None, ANSWER).await.unwrap_err();
        assert!(
            matches!(&err, ReadError::IndexIncomplete(l) if l.locator == Locator::IdIndex),
            "{err:?}"
        );
        let p = err.problem();
        assert_eq!(
            (p.status, p.kind.as_str()),
            (503, "/docs/problems#index-incomplete")
        );
        assert_eq!((p.progress, p.retry_after_s), (Some(0), Some(60)));
    }
    let ids = filter(&format!(r#"{{"ids": ["{}", "{MISSING}"]}}"#, id_of(2)));
    assert!(matches!(
        q.events(&ids, Newest::OfAnyDate, None, ANSWER).await,
        Err(ReadError::IndexIncomplete(l)) if l.locator == Locator::IdIndex
    ));
    // a found id is no miss: the page answers all the same
    let found = filter(&format!(r#"{{"ids": ["{}"]}}"#, id_of(1)));
    let page = q
        .events(&found, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(ids_of(&page), [id_of(1)]);
    let tagged = filter(r##"{"#t": ["nostr"]}"##);
    let err = q
        .events(&tagged, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ReadError::IndexIncomplete(l) if l.locator == Locator::Tags),
        "{err:?}"
    );

    testkit::locate(db.store(), &ALL, "1").await;
    for l in [Locator::IdIndex, Locator::Tags] {
        testkit::is_whole(db.postgres(), l, true).await;
    }
    assert_eq!(
        q.event(&id(&id_of(2)), None, ANSWER)
            .await
            .unwrap()
            .event
            .id,
        id_of(2)
    );
    let err = q.event(&id(MISSING), None, ANSWER).await.unwrap_err();
    assert_eq!((err.problem().status, err.exit_code()), (404, 4));
    let page = q
        .events(&ids, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(ids_of(&page), [id_of(2)]);
    let page = q
        .events(&tagged, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(ids_of(&page).len(), 2);
}
