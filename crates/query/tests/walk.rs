//! The walk of the event list on the engines of compose.yaml (docs/spec/api.md#read-paths, #budget, #pagination): each
//! path to the events of one filter, and the pages of a rare match. Every expected answer is a direct query over
//! `events`, never a read of the core.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::time::Duration;

use bigbrotr_core::doc::{GroupBy, ProblemType, Stored};
use bigbrotr_query::{Budget, Filter, Newest, Path, Query, RelayFilter, plan};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::testkit::TempDb;
use common::fixture::{self, A2, A3, A4, TWIN1, TWIN2, fixture, insert_events};
use common::{
    A1, ALL, ANSWER, INS, Reads, T0, anonymous, arrive, bodies, budget, by, counted, database,
    direct, filter, ids_of, merge, next_of, query, query_on, rebuild, rows, run, with_limit,
};

/// A row of numbers that looks random and is the same at each run (the multiplier of L'Ecuyer, 1999).
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(1_181_783_497_276_652_981)
            .wrapping_add(1);
        usize::try_from(self.0 >> 33).unwrap() % n
    }

    /// A few of `all`, each at most once, at least one.
    fn some<'a>(&mut self, all: &[&'a str]) -> Vec<&'a str> {
        let start = self.below(all.len());
        let n = 1 + self.below(all.len());
        (0..n).map(|i| all[(start + i) % all.len()]).collect()
    }
}

/// A filter of 1 to 5 fields over the values of the fixture, and the same filter as a condition of SQL, written from
/// NIP-01, with the addresses of its relay.
fn any_filter(numbers: &mut Numbers) -> (String, String, Option<&'static str>) {
    let (mut json, mut sql) = (Vec::new(), vec!["1".to_owned()]);
    let quoted = |values: &[&str], quote: &str| {
        let of = values.iter().map(|v| format!("{quote}{v}{quote}"));
        of.collect::<Vec<_>>().join(", ")
    };
    if numbers.below(2) == 0 {
        let authors = numbers.some(&[A1, A2, A3, A4]);
        json.push(format!(r#""authors": [{}]"#, quoted(&authors, "\"")));
        let any: Vec<String> = authors.iter().map(|a| by(a)).collect();
        sql.push(format!("({})", any.join(" OR ")));
    }
    if numbers.below(2) == 0 {
        let kinds = numbers.some(&["1", "7", "0", "30023", "9999"]);
        json.push(format!(r#""kinds": [{}]"#, quoted(&kinds, "")));
        sql.push(format!("kind IN ({})", quoted(&kinds, "")));
    }
    for (letter, values) in [
        ("t", &["nostr", "bitcoin", "none", ""][..]),
        ("T", &["Up", "nostr"]),
        ("d", &["d0", "d1"]),
    ] {
        if numbers.below(3) == 0 {
            let values = numbers.some(values);
            json.push(format!(r##""#{letter}": [{}]"##, quoted(&values, "\"")));
            sql.push(format!(
                "arrayExists(t -> length(t) >= 2 AND t[1] = '{letter}' AND t[2] IN ({}), tags)",
                quoted(&values, "'")
            ));
        }
    }
    let mut relay = None;
    if numbers.below(3) == 0 {
        let (url, ids) = [
            ("wss://r1.example.com", "1, 3"),
            ("wss://r2.example.com", "2"),
        ][numbers.below(2)];
        json.push(format!(r#""relay": "{url}""#));
        relay = Some(ids);
    }
    if numbers.below(3) == 0 {
        let since = T0 + u64::try_from(numbers.below(12)).unwrap();
        json.push(format!(r#""since": {since}"#));
        sql.push(format!("created_at >= {since}"));
    }
    if numbers.below(3) == 0 {
        let until = T0 + u64::try_from(numbers.below(25)).unwrap();
        json.push(format!(r#""until": {until}"#));
        sql.push(format!("created_at <= {until}"));
    }
    (json.join(", "), sql.join(" AND "), relay)
}

/// The ids of every page of `f` by `path`.
async fn walked(q: &Query, f: &Filter, path: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    let mut after = None;
    loop {
        let page = q
            .events_by(
                f,
                Newest::OfAnyDate,
                after.as_ref(),
                Some(path.clone()),
                ANSWER,
            )
            .await
            .unwrap_or_else(|e| panic!("{path}, {}: {e:?}", f.canonical()));
        ids.extend(ids_of(&page));
        after = next_of(&page);
        if after.is_none() {
            return ids;
        }
        assert!(ids.len() < 1_000, "{path}: no end");
    }
}

// Property: each path that a filter allows gives the same events in the same order, page by page, and the same count:
// those of the direct query. The filters have 1 to 5 random fields over a record with every form of a row: two authors
// and two ids with one prefix, a body stored twice, one raised from `lean`, one at `meta`, tags with no value and with a
// longer name, an alias of a relay, `created_at` at both ends of the partitions. Source of truth: a direct query over
// `events FINAL` for each filter, written from NIP-01.
#[tokio::test]
async fn same_events_by_every_path() {
    let db = fixture().await;
    let q = query(&db).await;
    let mut numbers = Numbers(20_785);
    let mut found = 0;
    let mut several = 0;
    for _ in 0..60 {
        let (json, sql, relay) = any_filter(&mut numbers);
        let seen = relay.map(|r| {
            format!(" AND id IN (SELECT id FROM copy_changes WHERE relay_url_id IN ({r}))")
        });
        let expected = direct(&db, &format!("{sql}{}", seen.unwrap_or_default())).await;
        let limit = [3, 500][numbers.below(2)];
        let comma = if json.is_empty() { "" } else { ", " };
        let f = filter(&format!(r#"{{{json}{comma}"limit": {limit}}}"#));
        let paths = plan::paths(&f);
        several += usize::from(paths.len() > 1 && !expected.is_empty());
        found += usize::from(!expected.is_empty());
        for path in paths {
            let ids = walked(&q, &f, &path).await;
            assert_eq!(ids, expected, "{path}, {json}");
            let count = q.number_by(&f, None, Some(path.clone()), ANSWER).await;
            let count = count.unwrap();
            assert_eq!(
                count.count,
                counted(&db, &sql, relay, count.basis).await,
                "{path}, {json}"
            );
        }
    }
    assert!(
        found >= 30 && several >= 15,
        "{found} filters found events, {several} on more paths"
    );
}

// Property: a filter that meets a match only among its oldest events reaches it through pages that each stay inside the
// budget: a page whose budget ends has a `next` and `read_to`, also with no item; the pages together have each event
// once, in order, and none is lost; `next` is null on the last page alone, and `read_to` with it. The same for a full
// page, where `read_to` is the time of its last item. The count is refused, and its `fits` is null: a later `since` that
// keeps a match is refused too. Source of truth: a direct query over `events`, and `system.query_log` of the engine for
// the rows of each page.
#[tokio::test]
async fn short_page_goes_on() {
    let db = database().await;
    // 40,000 events, one a second: `t` on each even one, `p` on each odd one, and both on 7 of the 100 oldest
    let tags = "if(number < 100 AND number % 16 = 3, [['t', 'x'], ['p', 'y']], \
                if(number % 2 = 0, [['t', 'x']], [['p', 'y']]))";
    let row = [
        "1",
        "SHA256(toString(number % 50))",
        "1796000000 + number",
        tags,
    ];
    bodies(&db, "a", 40_000, row).await;
    rebuild(&db, &ALL).await;
    let q = query(&db).await;
    let both = "arrayExists(t -> t[1] = 't', tags) AND arrayExists(t -> t[1] = 'p', tags)";
    let expected = direct(&db, both).await;
    assert_eq!(expected.len(), 7);

    let f = filter(r##"{"#t": ["x"], "#p": ["y"], "limit": 5}"##);
    let small = budget(40_000);
    let mut starts = Vec::new();
    let (mut ids, mut after, mut empty) = (Vec::new(), None, 0);
    let mut read_to = u64::MAX;
    loop {
        starts.push(Reads::from_now(&db).await);
        let page = q
            .events(&f, Newest::OfAnyDate, after.as_ref(), small)
            .await
            .unwrap();
        let of_page = ids_of(&page);
        after = next_of(&page);
        empty += usize::from(of_page.is_empty());
        let is_short = of_page.len() < 5;
        ids.extend(of_page);
        assert_eq!(page.read_to.is_none(), after.is_none());
        // an empty page that its budget ended says what to change, as the refusal does
        let is_cut = page.items.as_ref().unwrap().is_empty() && after.is_some();
        assert_eq!(page.fix.is_some(), is_cut);
        if let Some(fix) = &page.fix {
            assert_eq!(
                fix,
                &[
                    "add authors",
                    "add kinds",
                    "narrow since/until",
                    "use SQL for scans"
                ]
            );
        }
        let Some(at) = page.read_to else { break };
        assert!(at <= read_to, "{at} after {read_to}");
        read_to = at;
        // every event above it is on a page so far
        let above = direct(&db, &format!("{both} AND created_at > {at}")).await;
        assert!(ids.starts_with(&above), "above {at}: {above:?}, {ids:?}");
        if !is_short {
            let last = page.items.unwrap().pop().unwrap();
            assert_eq!(at, last.event.created_at);
        }
        assert!(ids.len() <= expected.len());
    }
    for reads in starts[0].of_each(&db, &starts).await {
        let read = rows(&reads);
        assert!(
            read <= small.max_rows_to_read,
            "a page read {read} rows: {reads:?}"
        );
    }
    assert_eq!(ids, expected);
    assert!(empty >= 1, "no page ended early");

    let refused = q.count(&f, None, small).await.unwrap_err().problem();
    assert_eq!(refused.kind, "/docs/problems#query-too-broad");
    assert_eq!(refused.fits.unwrap(), None);
    // from the newest match on, the count is as large as over everything
    let newest = "SELECT max(created_at) FROM events WHERE ";
    let newest: u64 = db
        .clickhouse()
        .query(&format!("{newest}{both}"))
        .fetch_one()
        .await
        .unwrap();
    assert!(newest < 1_796_000_100, "{newest}");
    let since = filter(&format!(
        r##"{{"#t": ["x"], "#p": ["y"], "since": {newest}}}"##
    ));
    let refused = q.count(&since, None, small).await.unwrap_err().problem();
    assert_eq!(refused.kind, "/docs/problems#query-too-broad");
}

// Property: a page has at most 1 MiB of events, as JSON, or one event alone, however large. The pages of a walk
// together have each event of the filter once, in order: by every path, for a list of ids and of coordinates, and by
// arrival; an asked id that a page has no room for is not `not_found`. Without a condition on another table a page ends
// only where the next event has no room. Source of truth: docs/spec/api.md#pagination, a direct query over `events`, and
// the bytes of the items as this test writes them.
#[tokio::test]
async fn page_ends_at_its_bytes() {
    const MOST: usize = 1 << 20;
    let db = database().await;
    // 30 to 90 KB of text; or a text that is six times longer in JSON; or a long tag; and one event above the limit
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT if(number % 4 = 0, 30023, 1), unhex('{A1}'), {T0} + intDiv(number * 7 % 60, 2), \
             SHA256(toString(number)), unhex(repeat('00', 64)), \
             [['d', toString(number)], ['t', 'x'], arrayResize(['long'], if(number % 7 = 3, 40000, 1), '\"')], \
             multiIf(number = 20, repeat('xx', 750000), number % 6 = 1, repeat('\\x01', 30000), \
             repeat('x', 1000 * (30 + number))) AS text, length(text), 'full', {INS} FROM numbers(60)"
        ),
    )
    .await;
    run(
        &db,
        "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES \
         (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test'), \
         (2, 'wss://r2.example.com', 'clearnet', 2, now64(3), 'test')",
    )
    .await;
    // each event on one of the two, when it was made: no version is from the future (data.md#current-state)
    run(
        &db,
        "INSERT INTO copy_changes (created_at, id, relay_url_id, method, import_id, noticed_at, insert_day, kind) \
         SELECT created_at, id, 1 + cityHash64(id) % 2, 'live', 0, \
         fromUnixTimestamp64Milli(toInt64(created_at) * 1000), insert_day, kind FROM events",
    )
    .await;
    rebuild(&db, &ALL).await;
    let epoch = "1796100000000 + 2000 * (cityHash64(id) % 5)";
    arrive(&db, epoch, "1").await;
    let q = query(&db).await;

    let all = direct(&db, "1").await;
    let unknown = "0".repeat(64);
    let names: Vec<String> = (0..60)
        .step_by(4)
        .map(|n| format!("\"30023:{A1}:{n}\""))
        .collect();
    let ids = format!(r#""ids": ["{unknown}", "{}"]"#, all.join("\", \""));
    let seen = "id IN (SELECT id FROM copy_changes WHERE relay_url_id = 1)";
    let by_arrival: Vec<String> = db
        .clickhouse()
        .query(&format!(
            "SELECT lower(hex(id)) FROM events ORDER BY {epoch}, id"
        ))
        .fetch_all()
        .await
        .unwrap();
    let requests = [
        (r#""kinds": [1, 30023]"#.to_owned(), "1"),
        (r##""#t": ["x"]"##.to_owned(), "1"),
        (format!(r#""authors": ["{A1}"], "kinds": [1]"#), "kind = 1"),
        (
            r##""#t": ["x"], "relay": "wss://r1.example.com""##.to_owned(),
            seen,
        ),
        (ids, "1"),
        (
            format!(r#""coordinates": [{}]"#, names.join(", ")),
            "kind = 30023",
        ),
        (r#""sort": "arrived_ms""#.to_owned(), ""),
    ];
    for (json, cond) in requests {
        let f = filter(&format!(r#"{{{json}, "limit": 500}}"#));
        let is_sorted = cond.is_empty();
        let expected = if is_sorted {
            by_arrival.clone()
        } else {
            direct(&db, cond).await
        };
        let paths = if !f.ids.is_empty() || !f.coordinates.is_empty() || is_sorted {
            vec![None]
        } else {
            plan::paths(&f).into_iter().map(Some).collect()
        };
        for path in paths {
            let (mut found, mut after, mut before) = (Vec::new(), None, None);
            loop {
                let page = q
                    .events_by(&f, Newest::OfAnyDate, after.as_ref(), path.clone(), ANSWER)
                    .await;
                let page = page.unwrap();
                let items = page.items.as_ref().unwrap();
                let bytes = serde_json::to_vec(items).unwrap().len();
                assert!(
                    bytes <= MOST || items.len() == 1,
                    "{path:?}: {bytes} bytes in {} events",
                    items.len()
                );
                if let (Some(before), Some(next)) = (before, items.first())
                    && f.relay.is_none()
                {
                    let next = serde_json::to_vec(next).unwrap().len();
                    // the limit counts 512 bytes beside the content and the tags of an item
                    assert!(
                        before + next + 512 * 60 > MOST,
                        "{path:?}: {before} + {next}"
                    );
                }
                if !f.ids.is_empty() {
                    assert_eq!(page.not_found, Some(vec![unknown.clone()]));
                }
                before = Some(bytes);
                found.extend(ids_of(&page));
                after = next_of(&page);
                if after.is_none() || (is_sorted && items.is_empty()) {
                    break;
                }
                assert!(found.len() <= expected.len(), "{path:?}: no end");
            }
            assert_eq!(found, expected, "{path:?}, {json}");
        }
    }
}

// Property: a caller without a token, whose user takes no setting, gets the events, the versions and the counts of the
// operator, on each path, by arrival, by id and by address, also while the engine still holds older versions of the
// bodies; a relay with a secret path is one that the registry does not hold, for a page and for a count. Source of
// truth: a direct query over `events FINAL`, and docs/spec/api.md#access.
#[tokio::test]
async fn same_without_a_token() {
    let db = fixture().await;
    arrive(&db, "1796100000000 + created_at % 7 * 2000", "1").await;
    run(&db, &format!("SYSTEM STOP MERGES {}.events", db.name())).await;
    let mut older = fixture::bodies();
    older.retain(|e| e.level == "full");
    for e in &mut older {
        e.level = "lean";
    }
    run(&db, &insert_events(&older)).await;
    let secret = "wss://r5.example.com/0123456789abcdef0123456789abcdef";
    run(
        &db,
        &format!(
            "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) \
             VALUES (5, '{secret}', 'clearnet', 5, now64(3), 'test')"
        ),
    )
    .await;
    let versions: u64 = db
        .clickhouse()
        .query("SELECT toUInt64(count() - uniqExact(id)) FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert!(versions >= 60, "{versions} older versions");

    let (operator, visitor) = (query(&db).await, anonymous(&db).await);
    let t = |name: &str, value: &str| {
        format!("arrayExists(t -> length(t) >= 2 AND t[1] = '{name}' AND t[2] = '{value}', tags)")
    };
    let mut tables = Vec::new();
    for (json, sql, relay) in [
        ("{}".to_owned(), "1".to_owned(), None),
        (r#"{"kinds": [1]}"#.to_owned(), "kind = 1".to_owned(), None),
        (
            format!(r#"{{"authors": ["{A2}"], "kinds": [1, 7]}}"#),
            format!("{} AND kind IN (1, 7)", by(A2)),
            None,
        ),
        (
            r##"{"#t": ["nostr"], "#d": ["d0"]}"##.to_owned(),
            format!("{} AND {}", t("t", "nostr"), t("d", "d0")),
            None,
        ),
        (
            r##"{"#t": ["nostr"], "relay": "wss://r1.example.com"}"##.to_owned(),
            t("t", "nostr"),
            Some("1, 3"),
        ),
    ] {
        let seen = relay.map(|r| {
            format!(" AND id IN (SELECT id FROM copy_changes WHERE relay_url_id IN ({r}))")
        });
        let expected = direct(&db, &format!("{sql}{}", seen.unwrap_or_default())).await;
        assert!(!expected.is_empty(), "{json}");
        let f = filter(&with_limit(&json, 20));
        for path in plan::paths(&f) {
            tables.push(path.main.plan());
            assert_eq!(
                walked(&visitor, &f, &path).await,
                expected,
                "{path}, {json}"
            );
            let page = visitor
                .events_by(&f, Newest::OfAnyDate, None, Some(path.clone()), ANSWER)
                .await;
            let same = operator
                .events_by(&f, Newest::OfAnyDate, None, Some(path.clone()), ANSWER)
                .await;
            assert_eq!(page.unwrap().items, same.unwrap().items, "{path}, {json}");
            let count = visitor.number_by(&f, Some(GroupBy::Month), Some(path.clone()), ANSWER);
            let count = count.await.unwrap();
            let expected = counted(&db, &sql, relay, count.basis).await;
            assert_eq!(count.count, expected, "{path}, {json}");
        }
    }
    tables.sort_by_key(|plan| plan.as_str());
    tables.dedup();
    assert!(tables.len() >= 5, "{tables:?}");

    let all = direct(&db, "1").await;
    for (json, n) in [
        (format!(r#"{{"ids": ["{TWIN1}", "{TWIN2}", "{A1}"]}}"#), 2),
        (
            format!(r#"{{"coordinates": ["30023:{A4}:d1", "30023:{A1}:d9"]}}"#),
            1,
        ),
        (
            r#"{"sort": "arrived_ms", "limit": 500}"#.to_owned(),
            all.len(),
        ),
        (
            r##"{"sort": "arrived_ms", "#t": ["bitcoin"], "relay": "wss://r1.example.com"}"##
                .to_owned(),
            0,
        ),
    ] {
        let f = filter(&json);
        let page = visitor
            .events(&f, Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap();
        let same = operator
            .events(&f, Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap();
        assert_eq!(page.items, same.items, "{json}");
        assert_eq!(page.not_found, same.not_found, "{json}");
        let items = page.items.unwrap();
        assert!(
            items.len() == n || n == 0 && !items.is_empty(),
            "{json}: {}",
            items.len()
        );
        // the full body, not the lean one that came after it
        let twin = items.iter().find(|i| i.event.id == TWIN1);
        assert!(twin.is_none_or(|i| i.level == Stored::Full), "{json}");
    }

    let f = filter(&format!(r#"{{"relay": "{secret}"}}"#));
    assert_eq!(
        operator.count(&f, None, ANSWER).await.unwrap().count,
        Some(0)
    );
    let unknown = filter(r#"{"relay": "wss://nowhere.example.com"}"#);
    for f in [&f, &unknown] {
        let page = visitor
            .events(f, Newest::OfAnyDate, None, ANSWER)
            .await
            .unwrap_err();
        let count = visitor
            .count(f, Some(GroupBy::Kind), ANSWER)
            .await
            .unwrap_err();
        assert_eq!(page.problem().status, 404);
        assert_eq!(page.problem(), count.problem());
    }
    let arrival = filter(&format!(r#"{{"relay": "{secret}", "sort": "arrived_ms"}}"#));
    let page = visitor
        .events(&arrival, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap_err();
    assert_eq!(page.problem().status, 404);
}

// Property: the newest page of a caller without a token reads its rows and no whole kind, as that of the operator.
// Source of truth: `system.query_log` of the engine for the rows, and a direct query over `events` for the page.
#[tokio::test]
async fn newest_page_without_a_token() {
    let db = database().await;
    let row = [
        "1",
        "SHA256(toString(number % 50))",
        "1796000000 + number",
        "[]",
    ];
    bodies(&db, "a", 300_000, row).await;
    rebuild(&db, &ALL).await;
    merge(&db, &["events", "by_time"]).await;
    let visitor = anonymous(&db).await;
    let f = filter(r#"{"kinds": [1], "limit": 10}"#);
    let page = visitor
        .events(&f, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(ids_of(&page), direct(&db, "kind = 1").await[..10]);
    let user = db.reader_public().await;
    let reads: Vec<(String, u64)> = db
        .query_log(
            &format!(
                "SELECT query, read_rows FROM system.query_log WHERE current_database = ? AND user = '{user}' \
                 AND type = 'QueryFinish' AND query LIKE '%by_time%' AND query NOT LIKE '%EXPLAIN%'"
            ),
            1,
        )
        .await;
    assert!(!reads.is_empty());
    let read: u64 = reads.iter().map(|(_, rows)| rows).sum();
    assert!(read <= 40_000, "{read} rows: {reads:?}");
}

// Property: a read that ClickHouse refuses, because it runs as many statements of the user as it takes, to the end of the
// time of its request is `busy`, which a caller asks again, and never too broad, which tells him to ask for less: for the
// operator and for a caller without a token, for a page of events, a count and a list of relays. Source of truth:
// docs/spec/api.md#public-slots; the user of each core has one place, and a statement of the test holds it.
#[tokio::test]
async fn a_refused_read_is_busy() {
    let db = TempDb::new().await;
    let short = Budget {
        max_time: Duration::from_secs(2),
        ..ANSWER
    };
    let f = filter(r#"{"kinds": [1], "limit": 10}"#);
    let metrics = StoreMetrics::default();
    let core = async |user: &str| {
        let time = format!("ALTER USER {user} MODIFY SETTINGS max_execution_time = 3600");
        run(&db, &time).await;
        let store = db.store_as(user).await.with_metrics(&metrics);
        query_on(&db, store).await
    };
    let (operator, visitor) = (db.reader().await, db.reader_public().await);
    let of_visitor = core(&visitor).await.anonymous();
    for (q, user) in [(core(&operator).await, operator), (of_visitor, visitor)] {
        let sql = format!(
            "ALTER USER {user} MODIFY SETTINGS max_concurrent_queries_for_user = 1, max_block_size = 1"
        );
        run(&db, &sql).await;
        let beside = db.clickhouse_as(&user);
        // ClickHouse counts a statement for a moment after its answer, so the last one of `q` can refuse this one.
        let held = tokio::spawn(async move {
            loop {
                let long = beside.query("SELECT sleepEachRow(1) FROM numbers(3000)");
                let ended = long.fetch_all::<u8>().await.unwrap_err().to_string();
                assert!(ended.contains("TOO_MANY_SIMULTANEOUS_QUERIES"), "{ended}");
            }
        });
        let runs = format!(
            "SELECT count() FROM system.processes WHERE user = '{user}' AND query LIKE 'SELECT sleepEachRow%'"
        );
        while db
            .clickhouse()
            .query(&runs)
            .fetch_one::<u64>()
            .await
            .unwrap()
            == 0
        {
            assert!(!held.is_finished(), "{user}");
        }

        let read = async |what: &str| match what {
            "events" => {
                let page = q.events(&f, Newest::OfAnyDate, None, short).await;
                page.map(drop)
            }
            "count" => q.count(&f, None, short).await.map(drop),
            _ => {
                let relays = q.relays(&RelayFilter::default(), 10, None, short).await;
                relays.map(drop)
            }
        };
        for what in ["events", "count", "relays"] {
            let problem = loop {
                let before = metrics.refusals.total();
                let problem = read(what).await.unwrap_err().problem();
                // On a full host this process can stand still for the whole time of a request. No refusal reached that one,
                // so it is asked again.
                if metrics.refusals.total() > before {
                    break problem;
                }
            };
            assert!(problem.is(ProblemType::Busy), "{user}, {what}: {problem:?}");
        }
        held.abort();
    }
}
