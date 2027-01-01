//! The slices of the reads newest first (docs/spec/api.md#read-paths, "Slices") on the engines of compose.yaml: the
//! pages under a budget that the whole range does not fit, and the rows that the engine read for them. Every expected
//! answer is a direct query over `events`; the rows come from `EXPLAIN ESTIMATE` and `system.query_log`, as admin.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_query::plan::Table;
use bigbrotr_query::{Budget, Cursor, Filter, Newest, Plan, Query, ReadError, RowCount};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::TempDb;
use common::{
    A1, ALL, ANSWER, INS, Read, Reads, T0, anonymous, arrive, bodies, budget, database, direct,
    estimated, filter, ids_of, merge, next_of, now, path_of, query, rebuild, rows, run, too_broad,
};

const A2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const A3: &str = "3333333333333333333333333333333333333333333333333333333333333333";
/// Every event of the record was live on the relay `wss://r1.example.com`.
async fn seen_on_one_relay(db: &TempDb) {
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')"
            .to_owned(),
        format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) SELECT created_at, id, 1, \
             'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind FROM events"
        ),
    ] {
        run(db, &sql).await;
    }
}

/// The newest second of the fixtures of 10 h.
const END: u64 = T0 + 35_999;

/// 50,000 events of one author, kind 1, with one tag, over 10 h, each on 3 relays; one part a table.
async fn fixture() -> TempDb {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{T0} + intDiv(number * 36000, 50000)");
    bodies(&db, "f", 50_000, ["1", &author, &at, "[['t', 'x']]"]).await;
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')",
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, arrayJoin([1, 2, 3]), 'live', 0, \
             fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind FROM events"
        ),
    )
    .await;
    rebuild(&db, &ALL).await;
    merge(
        &db,
        &[
            "events",
            "sightings",
            "id_index",
            "tags",
            "by_time",
            "by_author",
        ],
    )
    .await;
    db
}

// Property: under a budget that the whole range does not fit, the first three pages of each path that reads newest
// first are those of a direct query over `events`, at page sizes of 1, 5 and 500, and what a request reads stays inside
// its budget, both as the engine estimates its reads and as it counted their rows. Source of truth: a direct query
// over `events FINAL`, `EXPLAIN ESTIMATE` and `system.query_log`, as admin.
#[tokio::test]
async fn paths_equal_direct() {
    let db = fixture().await;
    let q = query(&db).await;
    let expected = direct(&db, "1").await;
    for (field, plan, rows_of_budget) in [
        (
            format!(r#""authors": ["{A1}"], "kinds": [1]"#),
            Plan::EventsKey,
            20_000,
        ),
        (format!(r#""authors": ["{A1}"]"#), Plan::ByAuthor, 20_000),
        (r##""#t": ["x"]"##.to_owned(), Plan::Tags, 20_000),
        (r#""kinds": [1]"#.to_owned(), Plan::ByTime, 20_000),
        (
            r#""relay": "wss://r1.example.com""#.to_owned(),
            Plan::RelaySightings,
            140_000,
        ),
    ] {
        for n in [1usize, 5, 500] {
            let f = filter(&format!(r#"{{{field}, "until": {END}, "limit": {n}}}"#));
            let mut got = Vec::new();
            let mut after: Option<Cursor> = None;
            for _ in 0..3 {
                let reads = Reads::from_now(&db).await;
                let page = q
                    .events(
                        &f,
                        Newest::OfAnyDate,
                        after.as_ref(),
                        budget(rows_of_budget),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{field}, limit {n}: {e:?}"));
                assert_eq!(page.page.plan, plan.as_str());
                after = next_of(&page);
                got.extend(ids_of(&page));
                let reads = reads.so_far(&db).await;
                let estimate = estimated(&db, &reads, &f).await;
                assert!(estimate <= rows_of_budget, "{field}: {estimate}: {reads:?}");
                assert!(rows(&reads) <= rows_of_budget, "{field}: {reads:?}");
            }
            assert_eq!(got, expected[..3 * n], "{field}, limit {n}");
        }
    }
}

// Property: the slices leave a quarter of the budget to the bodies, so the newest page of a kind of many authors passes
// where its whole range fits the budget and its bodies then would not; when the bodies do not fit what is left, the
// page has as many as do. Source of truth: a direct query over `events`, and the rows of docs/spec/api.md
// #read-paths: 98,000 in the range, 9,936 in its newest hour, and a granule of 256 for each body, about 22,000.
#[tokio::test]
async fn bodies_keep_their_share() {
    let db = database().await;
    let at = format!("{T0} + intDiv(number * 36000, 98000)");
    let author = "SHA256(toString(number % 20000))";
    bodies(&db, "s", 98_000, ["1", author, &at, "[]"]).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_time"]).await;
    let q = query(&db).await;
    let f = filter(&format!(r#"{{"kinds": [1], "until": {END}}}"#));
    let reads = Reads::from_now(&db).await;
    let page = q
        .events(&f, Newest::OfAnyDate, None, budget(100_000))
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "1").await[..100]);
    let bodies = rows(&reads.of(&db, "events").await);
    assert!(98_000 + bodies > 100_000, "{bodies}");
    // a budget for a part of the bodies: a shorter page, and the next one goes on after its last item
    let reads = Reads::from_now(&db).await;
    let short = q
        .events(&f, Newest::OfAnyDate, None, budget(25_000))
        .await
        .unwrap();
    assert!(rows(&reads.so_far(&db).await) <= 25_000);
    let ids = ids_of(&short);
    assert!((1..100).contains(&ids.len()), "{}", ids.len());
    let next = next_of(&short);
    let rest = q
        .events(&f, Newest::OfAnyDate, next.as_ref(), budget(100_000))
        .await
        .unwrap();
    let all = [ids, ids_of(&rest)].concat();
    assert_eq!(all, direct(&db, "1").await[..all.len()]);
}

// Property: the newest events of a record that ended a year ago come from slices of at most 2,000,000 rows, page after
// page, where the budget of the operator would let one statement sort the 3,000,000 rows of the whole past and hold each in
// memory. So for every kind and for two of them. Source of truth: a direct query over `events`, and the rows of
// docs/spec/api.md#read-paths ("The size"), as `system.query_log` counted them.
#[tokio::test]
async fn newest_of_a_record_that_ended() {
    let db = database().await;
    let last = now() - 365 * 86_400;
    let author = format!("unhex('{A1}')");
    let at = format!("{last} - number * 60");
    bodies(
        &db,
        "e",
        400,
        ["if(number % 2 = 0, 1, 7)", &author, &at, "[]"],
    )
    .await;
    rebuild(&db, &ALL).await;
    // the past of the feed alone, older than each event of the pages
    run(
        &db,
        &format!(
            "INSERT INTO by_time SELECT if(number % 2 = 0, 1, 7), {last} - 86400 - number * 30, \
             substring(SHA256(toString(number)), 1, 8), unhex('{}') FROM numbers(3000000)",
            &A1[..8]
        ),
    )
    .await;
    merge(&db, &["by_time"]).await;
    let q = query(&db).await;
    let expected = direct(&db, "1").await;
    for fields in ["", r#""kinds": [1, 7], "#] {
        let f = filter(&format!(r#"{{{fields}"limit": 100}}"#));
        let (mut got, mut after) = (Vec::new(), None);
        for _ in 0..3 {
            let reads = Reads::from_now(&db).await;
            let page = q
                .events(&f, Newest::OfAnyDate, after.as_ref(), ANSWER)
                .await;
            let page = page.unwrap();
            let read = rows(&reads.of(&db, "by_time").await);
            assert!((1..=2_000_000).contains(&read), "{fields}: {read}");
            got.extend(ids_of(&page));
            after = next_of(&page);
        }
        assert_eq!(got, expected[..300], "{fields}");
    }
}

// Property: a sorted read whose range has to be cut several times gives each event once, in order: 12 events of one author,
// 87 days apart among 5,000,000 rows of others, are one page, and the slices meet with no gap. Each reads at most 2,000,000
// rows more than its ends. Source of truth: a direct query over `events`, and `system.query_log`, as admin.
#[tokio::test]
async fn a_sorted_range_in_several_cuts() {
    let db = database().await;
    let end = now() - 86_400;
    let author = format!("unhex('{A1}')");
    let at = format!("{end} - number * 7500000");
    let row = ["if(number % 2 = 0, 1, 7)", &author, &at, "[]"];
    bodies(&db, "few", 12, row).await;
    rebuild(&db, &ALL).await;
    run(
        &db,
        &format!(
            "INSERT INTO by_time SELECT if(number % 2 = 0, 1, 7), {end} - number * 18, \
             substring(SHA256(toString(number)), 1, 8), unhex('{}') FROM numbers(5000000)",
            &A2[..8]
        ),
    )
    .await;
    merge(&db, &["by_time"]).await;
    let q = query(&db).await;
    let f = filter(&format!(r#"{{"authors": ["{A1}"], "kinds": [1, 7]}}"#));
    let path = path_of(&f, Table::ByTime);
    let reads = Reads::from_now(&db).await;
    let page = q.events_by(&f, Newest::OfAnyDate, None, path, ANSWER);
    let page = page.await.unwrap();
    assert_eq!(ids_of(&page), direct(&db, "1").await);
    assert!(page.page.next.is_none());
    let reads = reads.of(&db, "by_time").await;
    let cuts = reads.iter().filter(|read| read.rows > 100_000).count();
    assert!(cuts >= 3, "{reads:?}");
    let most = reads.iter().map(|read| read.rows).max().unwrap();
    assert!(most <= 2_010_000, "{most}");
}

// Property: a sorted read cuts no hour, for what is over the ends of a slice can be more ends: 2,500,000 rows of the hour
// before the last one are one read, with the 12 events of one author among them. Source of truth: a direct query over
// `events`, and `system.query_log`, as admin.
#[tokio::test]
async fn a_crowded_hour_is_one_slice() {
    let db = database().await;
    let until = now();
    let end = until - 3_700;
    let author = format!("unhex('{A1}')");
    let at = format!("{end} - number * 240");
    let row = ["if(number % 2 = 0, 1, 7)", &author, &at, "[]"];
    bodies(&db, "few", 12, row).await;
    rebuild(&db, &ALL).await;
    run(
        &db,
        &format!(
            "INSERT INTO by_time SELECT if(number % 2 = 0, 1, 7), {end} - number % 3000, \
             substring(SHA256(toString(number)), 1, 8), unhex('{}') FROM numbers(2500000)",
            &A2[..8]
        ),
    )
    .await;
    merge(&db, &["by_time"]).await;
    let q = query(&db).await;
    let f = format!(r#"{{"authors": ["{A1}"], "kinds": [1, 7], "until": {until}}}"#);
    let f = filter(&f);
    let path = path_of(&f, Table::ByTime);
    let reads = Reads::from_now(&db).await;
    let page = q.events_by(&f, Newest::OfAnyDate, None, path, ANSWER);
    assert_eq!(ids_of(&page.await.unwrap()), direct(&db, "1").await);
    let reads = reads.of(&db, "by_time").await;
    let large: Vec<u64> = reads
        .iter()
        .map(|r| r.rows)
        .filter(|n| *n > 100_000)
        .collect();
    assert!(large.len() == 1 && large[0] >= 2_500_000, "{reads:?}");
}

// Property: a relay with few events takes few statements for them, though its page asks for no month before it reaches it:
// 88 events, 33 days apart. Source of truth: a direct query over `events`, the slices of docs/spec/api.md#read-paths ("The
// next slice"): an hour, four of 16 times the length, the last of which ends the page's rows, and two down to the second 0,
// and `system.query_log`, as admin.
#[tokio::test]
async fn a_relay_with_few_events_takes_few_statements() {
    let db = database().await;
    let at = format!("{} - number * 2851200", now() - 60);
    bodies(&db, "few", 88, ["1", &format!("unhex('{A1}')"), &at, "[]"]).await;
    seen_on_one_relay(&db).await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let reads = Reads::from_now(&db).await;
    let f = filter(r#"{"relay": "wss://r1.example.com"}"#);
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(ids_of(&page), direct(&db, "1").await);
    let sent = reads.all_so_far(&db).await;
    let slices = sent.iter().filter(|r| r.sql.contains("sightings"));
    let estimates = slices.filter(|r| r.sql.starts_with("EXPLAIN"));
    assert!(estimates.count() <= 7, "{sent:?}");
}

// Property: a list of a relay with few events reads its tables about once, not once for each slice: the locator of 20
// authors, or of two tag values, on a record of 60 months, and the sightings of a relay with one author or two kinds on one
// of 40 days. It is one page of at most twice the rows of one read of them all, for a reader with no token too. Source of
// truth: the rows of the tables, written here, the count of the engine, and a direct query over `events`.
#[tokio::test]
async fn a_relay_with_few_events_reads_its_keys_once() {
    const N: u64 = 10_000;
    let author = "SHA256(toString(number % 20))";
    let tags = "[['t', if(number % 2 = 0, 'a', 'b')]]";
    for (days, is_long) in [(1_800, true), (40, false)] {
        let db = database().await;
        let at = format!("{} - number * {}", now() - 60, days * 86_400 / N);
        let row = ["if(number % 3 = 0, 7, 1)", author, &at, tags];
        bodies(&db, "q", N, row).await;
        seen_on_one_relay(&db).await;
        for sql in [
            "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
             (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test')",
            "INSERT INTO copy_changes SELECT * REPLACE (2 AS relay_url_id) FROM copy_changes \
             WHERE id IN (SELECT id FROM events ORDER BY created_at LIMIT 3 OFFSET 2000)",
        ] {
            run(&db, sql).await;
        }
        rebuild(&db, &ALL).await;
        merge(&db, &["by_author", "tags", "by_time", "copy_changes"]).await;
        let on_relay = "id IN (SELECT id FROM copy_changes WHERE relay_url_id = 2)";
        let who: Vec<String> = db
            .clickhouse()
            .query(&format!(
                "SELECT lower(hex(pubkey)) FROM events GROUP BY pubkey ORDER BY countIf({on_relay}) DESC, pubkey"
            ))
            .fetch_all()
            .await
            .unwrap();
        // each field with its condition, and the rows of its keys in the locator: granules of 1,024
        let fields = match is_long {
            true => [
                (
                    format!(r#""authors": ["{}"]"#, who.join(r#"", ""#)),
                    "1".to_owned(),
                    N,
                ),
                (r##""#t": ["a", "b"]"##.to_owned(), "1".to_owned(), N),
            ],
            false => [
                (
                    format!(r#""authors": ["{}"]"#, who[0]),
                    format!("pubkey = unhex('{}')", who[0]),
                    2 * 1_024,
                ),
                (r#""kinds": [1, 7]"#.to_owned(), "1".to_owned(), 0),
            ],
        };
        let (operator, visitor) = (query(&db).await, anonymous(&db).await);
        for (field, of, keys) in &fields {
            let f = filter(&format!(r#"{{"relay": "wss://r2.example.com", {field}}}"#));
            let what = format!("{days} days: {field}");
            let expected = direct(&db, &format!("{on_relay} AND {of}")).await;
            assert!(!expected.is_empty(), "{what}");
            for (q, reader) in [(&operator, "operator"), (&visitor, "visitor")] {
                let count = RowCount::new(u64::MAX);
                let page = count.over(q.events(&f, Newest::OfAnyDate, None, ANSWER));
                let page = page.await.unwrap();
                assert_eq!(ids_of(&page), expected, "{what}");
                assert!(page.page.next.is_none(), "{what}");
                let (n, most) = (count.rows(), 2 * (keys + N + 3));
                assert!(n <= most, "{reader}, {n} rows: {what}");
            }
        }
    }
}

// Property: a walk of a relay with an author of many events, of which the relay has 3 old ones, estimates no range of
// `sightings` that is longer than the one that it then reads: the locator of the author alone says that a longer range costs too
// much, and its estimate would open a file in each part of each month. Source of truth: the statements of the walk in
// `system.query_log`, as admin, and a direct query over `events`.
#[tokio::test]
async fn a_busy_author_on_a_quiet_relay_opens_no_month_in_vain() {
    const N: u64 = 40_000;
    let db = database().await;
    let at = format!("{} - number * {}", now() - 60, 1_800 * 86_400 / N);
    let author = format!("unhex('{A1}')");
    bodies(&db, "b", N, ["1", &author, &at, "[]"]).await;
    seen_on_one_relay(&db).await;
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test')",
        "INSERT INTO copy_changes SELECT * REPLACE (2 AS relay_url_id) FROM copy_changes \
         WHERE id IN (SELECT id FROM events ORDER BY created_at LIMIT 3 OFFSET 2000)",
    ] {
        run(&db, sql).await;
    }
    rebuild(&db, &ALL).await;
    merge(&db, &["by_author", "by_time", "copy_changes"]).await;
    let on_relay = "id IN (SELECT id FROM copy_changes WHERE relay_url_id = 2)";
    let expected = direct(&db, on_relay).await;
    assert_eq!(expected.len(), 3);
    let q = query(&db).await;
    let f = filter(&format!(
        r#"{{"relay": "wss://r2.example.com", "authors": ["{A1}"]}}"#
    ));
    let reads = Reads::from_now(&db).await;
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(ids_of(&page), expected);
    let sent = reads.all_so_far(&db).await;
    let ranges = sent.iter().filter(|r| r.sql.contains(".sightings"));
    let ranges: Vec<(bool, u64)> = ranges
        .filter_map(|r| {
            let from = r.sql.split("created_at >= ").nth(1)?;
            let from: String = from.chars().take_while(char::is_ascii_digit).collect();
            Some((r.sql.starts_with("EXPLAIN"), from.parse().unwrap()))
        })
        .collect();
    let reads = ranges.iter().filter(|(is_estimate, _)| !is_estimate);
    assert!(reads.count() > 1, "{ranges:?}");
    for (n, (_, from)) in ranges.iter().enumerate() {
        let next = ranges[n..].iter().find(|(is_estimate, _)| !is_estimate);
        assert!(next.is_none_or(|(_, read)| from >= read), "{n}: {ranges:?}");
    }
}

// Property: a relay with an author of few events reads the bodies of those that the relay had, and no other: 20 of 300.
// Of two ids with one second and the same first 8 bytes the list has the one that the relay had, and a reader with no token
// gets no event of a restricted kind. Source of truth: a direct query over `events` and `sightings`, and for the operator the
// rows of each answer in `system.query_log`, as admin.
#[tokio::test]
async fn an_author_of_few_events_is_asked_at_the_relay_first() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let at = format!("{} - number * 400000", now() - 60);
    bodies(&db, "few", 300, ["1", &author, &at, "[]"]).await;
    let others = format!("{} - number * 1200", now() - 60);
    let of_others = "SHA256(toString(number % 500))";
    bodies(&db, "others", 100_000, ["1", of_others, &others, "[]"]).await;
    bodies(&db, "hidden", 5, ["4", &author, &at, "[]"]).await;
    let second = now() - 5_000_000;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, {author}, {second}, unhex(concat(repeat('ab', 8), leftPad(toString(number), 48, '0'))), \
             unhex(repeat('00', 64)), [], 'x', 1, 'full', {INS} FROM numbers(2)"
        ),
    )
    .await;
    seen_on_one_relay(&db).await;
    // 19 of the few, one of the twins, the hidden ones, and half of the others
    let on_two = format!(
        "id IN (SELECT SHA256(concat('few', toString(number * 15))) FROM numbers(19)) \
         OR id = unhex(concat(repeat('ab', 8), repeat('0', 47), '1')) \
         OR id IN (SELECT id FROM events WHERE kind = 4 OR pubkey != {author} AND cityHash64(id) % 2 = 0)"
    );
    for sql in [
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test')"
            .to_owned(),
        format!(
            "INSERT INTO copy_changes SELECT * REPLACE (2 AS relay_url_id) FROM copy_changes WHERE {on_two}"
        ),
    ] {
        run(&db, &sql).await;
    }
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_author", "by_time", "copy_changes"]).await;
    let f = filter(&format!(
        r#"{{"relay": "wss://r2.example.com", "authors": ["{A1}"], "limit": 100}}"#
    ));
    // by rows the relay can be the cheaper way of a small record
    let path = path_of(&f, Table::ByAuthor);
    let on_relay =
        format!("id IN (SELECT id FROM copy_changes WHERE relay_url_id = 2) AND pubkey = {author}");
    let (all, open) = (
        direct(&db, &on_relay).await,
        direct(&db, &format!("{on_relay} AND kind != 4")).await,
    );
    assert_eq!((all.len(), open.len()), (25, 20));
    for (q, expected) in [(query(&db).await, all), (anonymous(&db).await, open)] {
        let reads = Reads::from_now(&db).await;
        let count = RowCount::new(ANSWER.max_rows_to_read);
        let page = count
            .over(q.events_by(&f, Newest::OfAnyDate, None, path.clone(), ANSWER))
            .await
            .unwrap();
        assert_eq!(page.page.plan, Plan::ByAuthor.as_str());
        assert_eq!(ids_of(&page), expected);
        let sent = reads.all_so_far(&db).await;
        // the statements of a reader with no token have no name in the log
        if sent.is_empty() {
            continue;
        }
        let bodies: u64 = sent
            .iter()
            .filter(|r| r.reads("events"))
            .map(|r| r.gives)
            .sum();
        // and the twin that the relay had not: only the body has its whole id
        assert_eq!(bodies, u64::try_from(expected.len() + 1).unwrap());
    }
    // a relay that had none of them: the walk goes on to its end
    let sql = "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
               (3, 'wss://r3.example.com', 'clearnet', 3, now64(3), 'test')";
    run(&db, sql).await;
    for n in [1, 100] {
        let f = filter(&format!(
            r#"{{"relay": "wss://r3.example.com", "authors": ["{A1}"], "limit": {n}}}"#
        ));
        let q = query(&db).await;
        let page = q.events_by(&f, Newest::OfAnyDate, None, path.clone(), ANSWER);
        let page = page.await.unwrap();
        assert!(ids_of(&page).is_empty() && page.page.next.is_none());
    }
}

// Property: a relay with an author gives the newest 2 events at every budget that holds their sightings and their bodies: the
// sightings are read first and never take the room of the bodies, also in a month with more parts than a read of a few keys
// is taken for (`PARTS`). Source of truth: a direct query over `events`; the budgets are around 3 granules of 2,048 rows
// in each of 20 parts of `sightings`.
#[tokio::test]
async fn the_sightings_of_a_page_leave_room_for_its_bodies() {
    let db = database().await;
    run(
        &db,
        &format!("SYSTEM STOP MERGES {}.copy_changes", db.name()),
    )
    .await;
    let author = format!("unhex('{A1}')");
    bodies(
        &db,
        "few",
        10,
        ["1", &author, &format!("{T0} - number * 36000"), "[]"],
    )
    .await;
    seen_on_one_relay(&db).await;
    for part in 0..19 {
        run(
            &db,
            &format!(
                "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
                 SELECT {T0} - number * 13, SHA256(concat('{part} ', toString(number))), 1, 'live', 0, now64(3), {INS}, 1 \
                 FROM numbers(28000)"
            ),
        )
        .await;
    }
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_author", "by_time"]).await;
    let expected = direct(&db, "1").await;
    let q = query(&db).await;
    let f = filter(&format!(
        r#"{{"relay": "wss://r1.example.com", "authors": ["{A1}"], "limit": 2}}"#
    ));
    for rows in (100_000..=160_000).step_by(2_000) {
        let page = q.events(&f, Newest::OfAnyDate, None, budget(rows)).await;
        let page = page.unwrap_or_else(|e| panic!("{rows} rows: {e:?}"));
        assert_eq!(page.page.plan, Plan::ByAuthor.as_str());
        assert_eq!(ids_of(&page), expected[..2], "{rows} rows");
    }
}

// Property: a second that a stranger fills with sightings costs a list of a relay no more than the granules of its own events:
// 5 events of an author in the second of 60,000 sightings of others come at a budget of the half of them, newest first and
// by arrival. A budget of less than one granule for each is refused, and never an empty page. Source of truth: a direct
// query over `events`, and the granule of 2,048 rows of the DDL of `sightings`.
#[tokio::test]
async fn a_second_full_of_sightings_is_read_by_id() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    bodies(&db, "few", 5, ["1", &author, &T0.to_string(), "[]"]).await;
    seen_on_one_relay(&db).await;
    let others = format!(
        "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
         SELECT {T0}, SHA256(concat('other ', toString(number))), 1, 'live', 0, now64(3), {INS}, 1 FROM numbers(60000)"
    );
    run(&db, &others).await;
    rebuild(&db, &ALL).await;
    arrive(&db, "1796100000000", "1").await;
    merge(&db, &["events", "by_author", "by_arrival", "copy_changes"]).await;
    let expected = direct(&db, "1").await;
    assert_eq!(expected.len(), 5);
    let q = query(&db).await;
    let fields = format!(r#""relay": "wss://r1.example.com", "authors": ["{A1}"], "limit": 5"#);
    let f = filter(&format!("{{{fields}}}"));
    let path = path_of(&f, Table::ByAuthor);
    let list = q.events_by(&f, Newest::OfAnyDate, None, path.clone(), budget(30_000));
    let list = list.await.unwrap();
    assert_eq!(list.page.plan, Plan::ByAuthor.as_str());
    assert_eq!(ids_of(&list), expected);
    let by_arrival = filter(&format!(r#"{{{fields}, "sort": "arrived_ms"}}"#));
    let page = q
        .events(&by_arrival, Newest::OfAnyDate, None, budget(30_000))
        .await;
    let (mut got, mut all) = (ids_of(&page.unwrap()), expected);
    got.sort();
    all.sort();
    assert_eq!(got, all);
    let little = q
        .events_by(&f, Newest::OfAnyDate, None, path, budget(2_000))
        .await;
    let refused = little.unwrap_err().problem();
    assert_eq!(refused.kind, "/docs/problems#query-too-broad");
}

// Property: the page of a relay, alone or with another field, reads and estimates no month of `sightings` and of `events`
// that it has not reached, and finds the places of its events
// among their neighbours in `by_time`: the newest 100 of 2,400 events of 24 months. The largest pages after each other
// have all of them, for a reader with no token too. Source of truth: the first second of
// the month before the newest event, `system.query_log`, as admin, with the granule of 1,024 rows of the DDL of `by_time`,
// and a direct query over `events`.
#[tokio::test]
async fn a_relay_opens_the_months_that_its_page_reaches() {
    let db = database().await;
    let end = now() - 60;
    // 100 events in the last hour, and 100 a month before them
    let at = format!(
        "if(number < 100, {end} - number * 30, {end} - intDiv(number, 100) * 2630000 - number)"
    );
    bodies(&db, "m", 2_400, ["1", &format!("unhex('{A1}')"), &at, "[]"]).await;
    seen_on_one_relay(&db).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["by_time", "events"]).await;
    let q = query(&db).await;
    let author = format!(r#", "authors": ["{A1}"]"#);
    for field in ["", r#", "kinds": [1]"#, r#", "kinds": [1, 7]"#, &author] {
        let reads = Reads::from_now(&db).await;
        let f = filter(&format!(
            r#"{{"relay": "wss://r1.example.com", "limit": 99{field}}}"#
        ));
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(ids_of(&page), direct(&db, "1").await[..99], "{field}");
        let sent = reads.all_so_far(&db).await;
        let of_months = |r: &&Read| {
            r.sql.contains("sightings")
                || r.sql.starts_with("EXPLAIN") && r.sql.contains("FROM events")
        };
        let of_months: Vec<&Read> = sent.iter().filter(of_months).collect();
        assert!(of_months.len() >= 2, "{field}: {sent:?}");
        for read in of_months {
            let from = read.sql.split("created_at >= ").nth(1).unwrap();
            let from: String = from.chars().take_while(char::is_ascii_digit).collect();
            assert!(
                from.parse::<u64>().unwrap() > end - 31 * 86_400,
                "{field}: {}",
                read.sql
            );
        }
        if field.is_empty() {
            let places = reads.of(&db, "by_time").await;
            assert!((1..=3 * 1_024).contains(&rows(&places)), "{places:?}");
        }
    }
    let f = filter(r#"{"relay": "wss://r1.example.com", "limit": 500}"#);
    for q in [q, anonymous(&db).await] {
        let (mut got, mut after) = (Vec::new(), None);
        loop {
            let page = q.events(&f, Newest::OfAnyDate, after.as_ref(), ANSWER);
            let page = page.await.unwrap();
            got.extend(ids_of(&page));
            after = next_of(&page);
            if after.is_none() {
                break;
            }
        }
        assert_eq!(got, direct(&db, "1").await);
    }
}

// Property: the number beside a list of a relay is right where the events are walked, as while a prune runs: 7,000 events of a
// relay with an author, and with a tag, are more keys than one statement takes. Source of truth: the rows written here.
#[tokio::test]
async fn many_events_of_a_relay_are_counted_by_a_walk() {
    let db = database().await;
    let at = format!("{} - number * 10", now() - 60);
    let author = format!("unhex('{A1}')");
    bodies(&db, "n", 7_000, ["1", &author, &at, "[['t', 'x']]"]).await;
    seen_on_one_relay(&db).await;
    run(
        &db,
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) VALUES \
         (1, now64(3), 'kind', '[9]', ['events'], 'running', 1, 0, now64(3))",
    )
    .await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    for field in [
        format!(r#""authors": ["{A1}"]"#),
        r##""#t": ["x"]"##.to_owned(),
    ] {
        let f = filter(&format!(r#"{{"relay": "wss://r1.example.com", {field}}}"#));
        let n = q.count_to(&f, 10_001, budget(10_000_000)).await;
        assert_eq!(n.unwrap(), Some(7_000), "{field}");
    }
}

// Property: a path whose key holds one value stops at its `LIMIT`: the newest page of a kind reads a few granules of
// `by_time`, whatever the kind holds, and a quiet author gets its page in one read of the locator, not one for each
// slice; a match that only the oldest event has takes statements that grow, not one for each two rows. Source of truth:
// `system.query_log`, as admin, and a direct query over `events`.
#[tokio::test]
async fn key_order_reads_little() {
    let db = fixture().await;
    let q = query(&db).await;
    let reads = Reads::from_now(&db).await;
    let page = q
        .events(
            &filter(r#"{"kinds": [1]}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "kind = 1").await[..100]);
    let reads = reads.of(&db, "by_time").await;
    assert!(rows(&reads) <= 5_000, "{reads:?}");

    // 20 events of another author, 57 days apart: three years
    let at = format!("{END} - number * 4924800");
    bodies(
        &db,
        "quiet",
        20,
        ["7", &format!("unhex('{A2}')"), &at, "[]"],
    )
    .await;
    rebuild(&db, &ALL).await;
    let reads = Reads::from_now(&db).await;
    let page = q
        .events(
            &filter(&format!(r#"{{"authors": ["{A2}"]}}"#)),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "kind = 7").await);
    let reads = reads.of(&db, "by_author").await;
    assert_eq!(reads.len(), 1, "{reads:?}");

    // the oldest of 3,000 events of a third author is the one match: statements of 2, 4, 8, ... 256, 500 rows
    let at = format!("{END} - number");
    let tags = "if(number = 2999, [['t', 'rare']], [])";
    let author = format!("unhex('{A3}')");
    bodies(&db, "rare", 3_000, ["3", &author, &at, tags]).await;
    rebuild(&db, &ALL).await;
    let reads = Reads::from_now(&db).await;
    let f = filter(&format!(
        r##"{{"authors": ["{A3}"], "#t": ["rare"], "limit": 1}}"##
    ));
    // the path of the author, which a table of tags with more rows leaves
    let path = path_of(&f, Table::ByAuthor);
    let page = q
        .events_by(&f, Newest::OfAnyDate, None, path, ANSWER)
        .await
        .unwrap();
    assert!(page.page.next.is_none());
    assert_eq!(
        ids_of(&page),
        direct(&db, &format!("kind = 3 AND created_at = {END} - 2999")).await
    );
    let reads = reads.of(&db, "by_author").await;
    assert_eq!(reads.len(), 13, "{reads:?}");
}

// Property: the page of a relay with 3 events, hours apart among those of the other relays, reads the granules that
// hold them and nothing else, in one statement, under a budget that the range of all the relays does not fit. Source of
// truth: `system.query_log`, as admin, with the granule of 2,048 rows of the DDL of `sightings` (150,003 rows in one
// part), and a direct query over `events`.
#[tokio::test]
async fn quiet_relay_reads_its_granules() {
    let db = fixture().await;
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (4, 'wss://quiet.example.com', 'clearnet', 2, now64(3), 'test')",
    )
    .await;
    let quiet = format!(
        "created_at IN ({T0}, {T0} + 18000, {END}) ORDER BY created_at, id LIMIT 1 BY created_at"
    );
    run(
        &db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
             SELECT created_at, id, 4, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), {INS}, kind \
             FROM events WHERE {quiet}"
        ),
    )
    .await;
    merge(&db, &["copy_changes"]).await;
    let q = query(&db).await;
    let expected = direct(
        &db,
        "id IN (SELECT id FROM copy_changes WHERE relay_url_id = 4)",
    )
    .await;
    assert_eq!(expected.len(), 3);
    let reads = Reads::from_now(&db).await;
    let f = filter(r#"{"relay": "wss://quiet.example.com"}"#);
    let page = q
        .events(&f, Newest::OfAnyDate, None, budget(100_000))
        .await
        .unwrap();
    assert_eq!(page.page.plan, Plan::RelaySightings.as_str());
    assert_eq!(ids_of(&page), expected);
    let reads = reads.of(&db, "sightings").await;
    assert_eq!(reads.len(), 1, "{reads:?}");
    // the last granule of a part has the rest of its rows too
    assert!(rows(&reads) < 4 * 2_048, "{reads:?}");
}

// Property: a read that the engine sorts takes its newest hour first, also when the whole range fits the budget: every
// row of a range can match, and the engine reads and sorts each. Source of truth: `system.query_log`, as admin (the
// hour is a tenth of the 50,000 rows), and a direct query over `events`.
#[tokio::test]
async fn sorted_read_starts_with_an_hour() {
    let db = fixture().await;
    let q = query(&db).await;
    let expected = direct(&db, "1").await;
    for field in [
        r#""kinds": [1, 7]"#.to_owned(),
        format!(r#""authors": ["{A1}"], "kinds": [1]"#),
        format!(r#""authors": ["{A1}", "{A2}"]"#),
        r##""#t": ["x", "y"], "kinds": [1]"##.to_owned(),
    ] {
        let f = filter(&format!(r#"{{{field}, "until": {END}}}"#));
        let reads = Reads::from_now(&db).await;
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(ids_of(&page), expected[..100], "{field}");
        let reads = reads.so_far(&db).await;
        assert!(rows(&reads) <= 20_000, "{field}: {reads:?}");
        if !field.contains("#t") {
            assert!(rows(&reads) <= 10_000, "{field}: {reads:?}");
        }
    }
}

// Property: an event dated after the request is first on its page, with no `until` and with an `until` a year ahead, for
// a read in key order and for a sorted one, inside a budget that only a slice fits; a second with more rows than the
// budget is refused with the estimate of that slice, also when it is the first one before it; and a range with `since`
// above `until` is refused, with no read of the record. Source of truth: the fixture, and docs/spec/api.md#read-paths
// ("The first slice", "A short page, and the refusal") and #time-values (`since` is not after `until`).
#[tokio::test]
async fn future_and_crowded_second() {
    let db = fixture().await;
    let author = format!("unhex('{A2}')");
    let hour_ahead = now() + 3_600;
    bodies(
        &db,
        "future",
        1,
        ["1", &author, &hour_ahead.to_string(), "[['t', 'x']]"],
    )
    .await;
    bodies(&db, "crowd", 5_000, ["3", &author, &END.to_string(), "[]"]).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["by_time", "tags"]).await;
    let q = query(&db).await;
    let expected = direct(&db, "kind = 1").await;
    for field in [r#""kinds": [1]"#, r#""kinds": [1, 7]"#, r##""#t": ["x"]"##] {
        for until in [None, Some(hour_ahead + 365 * 86_400)] {
            let until = until.map_or(String::new(), |u| format!(r#", "until": {u}"#));
            let f = filter(&format!(r#"{{{field}{until}, "limit": 1}}"#));
            let page = q
                .events(&f, Newest::OfAnyDate, None, budget(40_000))
                .await
                .unwrap();
            let next = next_of(&page);
            assert_eq!(ids_of(&page), expected[..1], "{field}{until}");
            // the walk goes on from a cursor that is after the request
            let page = q
                .events(&f, Newest::OfAnyDate, next.as_ref(), budget(40_000))
                .await
                .unwrap();
            assert_eq!(ids_of(&page), expected[1..2], "{field}{until}");
        }
    }

    let f = filter(&format!(r#"{{"kinds": [3], "until": {END}}}"#));
    let (estimate, fix) = too_broad(
        &q.events(&f, Newest::OfAnyDate, None, budget(1_000))
            .await
            .unwrap_err(),
    );
    // the 5,000 rows and the rest of the first granule at most
    assert!((5_000..=6_024).contains(&estimate.unwrap()), "{estimate:?}");
    assert_eq!(fix[0], "add authors", "{fix:?}");
    let page = q
        .events(&f, Newest::OfAnyDate, None, budget(20_000))
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "kind = 3").await[..100]);

    // One second is a range; one that ends before its start is no filter, so nothing can read the record for it.
    let range = |until: u64| format!(r#"{{"kinds": [3], "since": {END}, "until": {until}}}"#);
    let page = q
        .events(
            &filter(&range(END)),
            Newest::OfAnyDate,
            None,
            budget(20_000),
        )
        .await;
    let crowd = direct(&db, &format!("kind = 3 AND created_at = {END}")).await;
    assert_eq!(ids_of(&page.unwrap()), crowd[..100]);
    match Filter::parse(range(END - 1).as_bytes(), 0) {
        Err(ReadError::InvalidFilter { errors }) => {
            let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
            assert_eq!(fields, ["since"], "{errors:?}");
        }
        other => panic!("{other:?}"),
    }
}

/// The rows of the answers of `reads` together.
fn gives(reads: &[Read]) -> u64 {
    reads.iter().map(|r| r.gives).sum()
}

/// The ids of every page of `f` from the first, and the number of requests.
async fn walk(q: &Query, f: &Filter, budget: Budget) -> (Vec<String>, usize) {
    let mut got = Vec::new();
    let mut after: Option<Cursor> = None;
    for requests in 1.. {
        let page = q
            .events(f, Newest::OfAnyDate, after.as_ref(), budget)
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", f.canonical()));
        after = next_of(&page);
        got.extend(ids_of(&page));
        if after.is_none() {
            return (got, requests);
        }
        assert!(requests < 100, "no end: {}", f.canonical());
    }
    unreachable!()
}

// Property: a walk to the last page gives each event once, in order, while its slices end inside crowded seconds, are
// cut by the budget and reach back over years with no row: 300 events in the last second of the first hour, 300 in the
// second before it, and one event at each power of two of seconds before the end. The last page has no cursor. Source
// of truth: a direct query over `events`.
#[tokio::test]
async fn walk_to_the_end() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    let kind = "if(number % 3 = 0, 7, 1)";
    for (salt, n, at) in [
        ("in", 300, (END - 3_599).to_string()),
        ("out", 300, (END - 3_600).to_string()),
        ("back", 30, format!("{END} - bitShiftLeft(1, number)")),
        ("near", 5_000, format!("{END} - number * 5")),
    ] {
        bodies(&db, salt, n, [kind, &author, &at, "[['t', 'x']]"]).await;
    }
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_time", "by_author"]).await;
    let q = query(&db).await;
    // the budgets: under four times the rows of the path, so no request reads its range whole
    for (field, cond, max_rows) in [
        (r#""kinds": [1]"#.to_owned(), "kind = 1", 12_000),
        (r#""kinds": [1, 7]"#.to_owned(), "1", 20_000),
        (format!(r#""authors": ["{A1}"]"#), "1", 20_000),
        (
            format!(r#""authors": ["{A1}", "{A2}"], "kinds": [7]"#),
            "kind = 7",
            7_000,
        ),
    ] {
        let expected = direct(&db, cond).await;
        assert!(expected.len() * 4 > usize::try_from(max_rows).unwrap());
        for n in [250, 499] {
            let f = filter(&format!(r#"{{{field}, "until": {END}, "limit": {n}}}"#));
            let (got, requests) = walk(&q, &f, budget(max_rows)).await;
            assert_eq!(got, expected, "{field}, limit {n}");
            // more requests where the budget ends a page before it is full
            let full = expected.len().div_ceil(n);
            assert!(
                (full..=2 * full).contains(&requests),
                "{field}, limit {n}: {requests} of {full}"
            );
        }
    }
}

// Property: a walk reads the bodies of the rows that its page lacks and a few more, however many rows a statement of it
// gives, and of longer and longer parts of them only when rows fall out; a page whose rows fall out late is as full as
// any, and what the engine read for it stays inside the budget. Source of truth: docs/spec/api.md#read-paths ("More than
// one statement"), the numbers of the fixture added by hand, a direct query over `events`, and `system.query_log`.
#[tokio::test]
async fn a_page_reads_the_bodies_that_it_lacks() {
    let db = database().await;
    let author = format!("unhex('{A1}')");
    // an event each 10 s, and the tag on one of 100 of the oldest 5,000 alone
    let at = format!("{END} - number * 10");
    let tags = "if(number >= 5000 AND number % 100 = 7, [['t', 'late']], [['t', 'x']])";
    bodies(&db, "s", 10_000, ["1", &author, &at, tags]).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_time", "by_author"]).await;
    let q = query(&db).await;

    // the first slice ends 25 s before the newest event, so it has 3 of the 51 rows; the next statement gives 500
    let until = END + 3_575;
    let f = filter(&format!(
        r#"{{"kinds": [1, 7], "until": {until}, "limit": 50}}"#
    ));
    let reads = Reads::from_now(&db).await;
    let page = q
        .events(&f, Newest::OfAnyDate, None, budget(60_000))
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "1").await[..50]);
    let locators = reads.of(&db, "by_time").await;
    assert_eq!(gives(&locators), 3 + 500, "{locators:?}");
    let of_bodies = gives(&reads.of(&db, "events").await);
    assert!((51..=60).contains(&of_bodies), "{of_bodies}");

    // rows that fall out: 5,007 before the first event of the page
    let f = filter(&format!(
        r##"{{"authors": ["{A1}"], "#t": ["late"], "until": {END}, "limit": 20}}"##
    ));
    let reads = Reads::from_now(&db).await;
    let rows_of_budget = 2_000_000;
    let page = q
        .events_by(
            &f,
            Newest::OfAnyDate,
            None,
            path_of(&f, Table::ByAuthor),
            budget(rows_of_budget),
        )
        .await
        .unwrap();
    let late = direct(&db, "has(tags, ['t', 'late'])").await;
    assert_eq!(late.len(), 50);
    assert_eq!(ids_of(&page), late[..20]);
    let of_bodies = reads.of(&db, "events").await;
    // 21 events are among 7,008 rows: the parts double up to 500, so about 7 and then 14 of them
    assert!(of_bodies.len() <= 30, "{}", of_bodies.len());
    let all = reads.so_far(&db).await;
    assert!(rows(&all) <= rows_of_budget, "{all:?}");
}

// Property: a page of few events has its events where the merges of their month are so far behind that the engine refuses
// their bodies in one read: it is as long as the budget allows, newest first and by arrival, and the pages of a walk are
// the whole range. Source of truth: docs/spec/api.md#read-paths ("A few keys need no estimate"), and a direct query over
// `events` and `by_arrival`.
#[tokio::test]
async fn a_month_of_many_parts_has_its_pages() {
    let db = database().await;
    run(&db, "SYSTEM STOP MERGES events").await;
    // 2026-11-01 00:00:00 UTC; a body has a granule of its own in nearly each part
    let month = 1_793_491_200;
    for part in 0..45 {
        let author = format!("SHA256(toString(cityHash64(number, {part})))");
        let at = format!("{month} + cityHash64(number, {part}, 7) % 2500000");
        let salt = format!("{part}-");
        bodies(&db, &salt, 25_000, ["1", &author, &at, "[]"]).await;
    }
    rebuild(&db, &[Locator::ByTime]).await;
    let of_arrivals = "startsWith(id, unhex('0000'))";
    arrive(&db, &format!("{T0}000"), of_arrivals).await;
    let q = query(&db).await;
    // 11 bodies are about 400,000 rows, and 180,000 with 16 parts
    let small = budget(300_000);

    let (since, until) = (month + 1_249_950, month + 1_250_000);
    let f = filter(&format!(
        r#"{{"kinds": [1], "since": {since}, "until": {until}, "limit": 10}}"#
    ));
    let of_time = format!("created_at BETWEEN {since} AND {until}");
    let (got, _) = walk(&q, &f, small).await;
    let whole = direct(&db, &of_time).await;
    assert!(whole.len() > 10, "{}", whole.len());
    assert_eq!(got, whole);

    let f = filter(r#"{"sort": "arrived_ms", "limit": 10}"#);
    let page = q.events(&f, Newest::OfAnyDate, None, small).await.unwrap();
    let mut of_epoch = direct(&db, of_arrivals).await;
    of_epoch.sort();
    let got = ids_of(&page);
    assert!(!got.is_empty() && of_epoch.len() > 10);
    assert_eq!(got, of_epoch[..got.len()]);
}

// Property: the statements of a request are few whatever its range: at most seven slices reach back 8 years, a sparse
// key and an empty range take one or two reads, the last page too, and a condition that no event meets takes a read for
// each 500 rows of its key, after the 9 that grow to 500. The budget is one that a walk which reads rows again passes.
// Source of truth: docs/spec/api.md#read-paths ("The next slice", "More than one statement"), the numbers added by
// hand, and `system.query_log`, as admin.
#[tokio::test]
async fn statements_of_a_request() {
    let db = database().await;
    // kind 1: 10,000 events of one author over 8 years; kind 7: 20 of another one over 3 years
    for (salt, n, kind, author, step) in [
        ("long", 10_000, "1", A1, 25_229),
        ("sparse", 20, "7", A2, 4_924_800),
    ] {
        let author = format!("unhex('{author}')");
        let at = format!("{END} - number * {step}");
        bodies(&db, salt, n, [kind, &author, &at, "[]"]).await;
    }
    rebuild(&db, &ALL).await;
    merge(&db, &["by_time", "by_author"]).await;
    let q = query(&db).await;
    let oldest = END - 9_999 * 25_229;
    let none = r##""#t": ["none"], "limit": 1"##;
    // the filter, its answer, the rows of the budget, then the most reads of the locator and statements of any kind. A
    // read in key order: an estimate, the read, the estimate of the bodies, the bodies, and both for their marks. A
    // sorted one: the estimate of the rest too, and with no `until` two estimates for each slice before its first row,
    // at most six slices whatever the date is.
    for (json, cond, max_rows, locator, all) in [
        // a sparse key over a long range
        (r#"{"kinds": [7]}"#.to_owned(), "kind = 7", 40_000, 1, 6),
        (
            r#"{"kinds": [5, 7]}"#.to_owned(),
            "kind = 7",
            40_000,
            2,
            6 * 2 + 7,
        ),
        // no row: a kind between two others, two of them, and nothing before the oldest event
        (r#"{"kinds": [5]}"#.to_owned(), "0", 40_000, 1, 2),
        (r#"{"kinds": [5, 6]}"#.to_owned(), "0", 40_000, 1, 6 * 2 + 3),
        (
            format!(r#"{{"kinds": [1], "until": {}}}"#, oldest - 1),
            "0",
            40_000,
            1,
            2,
        ),
        // no match: in key order in slices, since the whole range is over a quarter of the budget, then sorted
        (
            format!(r#"{{"authors": ["{A1}"], "until": {END}, {none}}}"#),
            "0",
            40_000,
            7 + 9 + 20,
            10 + 3 * 36,
        ),
        (
            format!(r#"{{"authors": ["{A1}", "{A3}"], "until": {END}, {none}}}"#),
            "0",
            400_000,
            7 + 20,
            10 + 5 * 27,
        ),
    ] {
        let f = filter(&json);
        let reads = Reads::from_now(&db).await;
        let page = q
            .events(&f, Newest::OfAnyDate, None, budget(max_rows))
            .await
            .unwrap_or_else(|e| panic!("{json}: {e:?}"));
        assert!(page.page.next.is_none());
        assert_eq!(ids_of(&page), direct(&db, cond).await, "{json}");
        let statements = reads.statements(&db).await;
        let reads = reads.so_far(&db).await;
        let of_items = |r: &&Read| r.reads("events") || r.reads("deletion");
        let locators = reads.iter().filter(|r| !of_items(r)).count();
        assert!(locators <= locator, "{json}: {locators}: {reads:?}");
        assert!(statements <= all, "{json}: {statements}");
    }

    // the last page: 5 events after a cursor
    for json in [
        r#"{"kinds": [7], "limit": 15}"#,
        r#"{"kinds": [5, 7], "limit": 15}"#,
    ] {
        let f = filter(json);
        let first = q
            .events(&f, Newest::OfAnyDate, None, budget(40_000))
            .await
            .unwrap();
        let reads = Reads::from_now(&db).await;
        let last = q
            .events(
                &f,
                Newest::OfAnyDate,
                next_of(&first).as_ref(),
                budget(40_000),
            )
            .await
            .unwrap();
        assert!(last.page.next.is_none());
        assert_eq!(ids_of(&last), direct(&db, "kind = 7").await[15..], "{json}");
        let statements = reads.statements(&db).await;
        assert!(statements <= 7, "{json}: {statements}");
        let locators = reads.of(&db, "by_time").await.len();
        assert!(locators <= 1, "{json}: {locators}");
    }
}

// Property: for a user whose profile fixes the row limit, as `reader_public` has it, the newest page still comes where
// the whole range is over the limit, and a second that does not fit is refused with its estimate, on a locator and on
// the key of `events`. Source of truth: docs/spec/api.md#sql-limits, and a direct query over `events`.
#[tokio::test]
async fn row_limit_of_the_user() {
    let db = fixture().await;
    let author = format!("unhex('{A2}')");
    bodies(&db, "crowd", 30_000, ["3", &author, &END.to_string(), "[]"]).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["by_time"]).await;
    let q = query(&db).await;
    let reader = db.reader().await;
    run(
        &db,
        &format!("ALTER USER {reader} MODIFY SETTINGS max_rows_to_read = 20000 CONST"),
    )
    .await;
    let limited = budget(20_000);
    for field in [
        r#""kinds": [1]"#.to_owned(),
        r#""kinds": [1, 7]"#.to_owned(),
        format!(r#""authors": ["{A1}"], "kinds": [1]"#),
    ] {
        let f = filter(&format!(r#"{{{field}, "until": {END}}}"#));
        let page = q
            .events(&f, Newest::OfAnyDate, None, limited)
            .await
            .unwrap();
        assert_eq!(
            ids_of(&page),
            direct(&db, "kind = 1").await[..100],
            "{field}"
        );
    }
    let f = filter(&format!(r#"{{"kinds": [3], "until": {END}}}"#));
    let (estimate, _) = too_broad(
        &q.events(&f, Newest::OfAnyDate, None, limited)
            .await
            .unwrap_err(),
    );
    assert!(estimate.unwrap() >= 30_000, "{estimate:?}");
    let f = filter(&format!(
        r#"{{"authors": ["{A2}"], "kinds": [3], "until": {END}}}"#
    ));
    let (estimate, _) = too_broad(
        &q.events(&f, Newest::OfAnyDate, None, limited)
            .await
            .unwrap_err(),
    );
    assert!(estimate.unwrap() >= 30_000, "{estimate:?}");
}
