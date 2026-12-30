//! Text search (docs/spec/api.md#search) on the engines of compose.yaml.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use bigbrotr_core::doc::{CountBasis, EventBody, EventsDoc, GroupBy, ProblemDoc};
use bigbrotr_core::{Kind, KindRuns};
use bigbrotr_query::live::{Arrived, Lane, Watch};
use bigbrotr_query::search::analyzer::v1;
use bigbrotr_query::{Budget, Filter, Newest, Party, Query, ReadError};
use bigbrotr_store::ops::text_index::{TextIndex, start_of};
use bigbrotr_store::pg::rows::marked_day::Locator;
use bigbrotr_store::testkit::TempDb;
use common::{ANSWER, T0, filter, run};
use serde_json::json;

/// A line of `data/analyzer-v1.jsonl`, written by hand from the Unicode data.
#[derive(serde::Deserialize)]
struct Vector {
    text: String,
    tokens: Vec<String>,
}

fn vectors() -> Vec<Vector> {
    include_str!("data/analyzer-v1.jsonl")
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

/// The tokens that the index side gives to the column `search_text` of `from`, in the order of its column `n`.
async fn indexed(db: &TempDb, from: &str) -> Vec<Vec<String>> {
    let sql = format!(
        "SELECT tokens({}, 'splitByNonAlpha') FROM ({from}) ORDER BY n",
        *v1::SQL
    );
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

// Property: each text of the vector file, and one that is no UTF-8, gives its committed tokens on the query side and in
// the engine. Source of truth: the vector file.
#[tokio::test]
async fn analyzer_v1_vectors() {
    let db = TempDb::unmigrated().await;
    let vectors = vectors();
    let texts: Vec<String> = vectors.iter().map(|v| hex::encode(&v.text)).collect();
    let from = format!(
        "SELECT n, unhex(t) AS search_text FROM (SELECT ['{}'] AS t) ARRAY JOIN t, arrayEnumerate(t) AS n",
        texts.join("', '")
    );
    let engine = indexed(&db, &from).await;
    assert_eq!(engine.len(), vectors.len());
    for (v, engine) in vectors.iter().zip(engine) {
        assert_eq!(v1::tokens(&v.text), v.tokens, "tokens of {:?}", v.text);
        assert_eq!(engine, v.tokens, "SQL of {:?}", v.text);
    }

    let broken = b"ab\xffcd \xe4\xb8 \xc3e";
    let from = format!(
        "SELECT 1 AS n, unhex('{}') AS search_text",
        hex::encode(broken)
    );
    let tokens = ["ab", "cd", "e"];
    assert_eq!(indexed(&db, &from).await, [tokens]);
    assert_eq!(v1::tokens(&String::from_utf8_lossy(broken)), tokens);
}

// Property: each character of Unicode, between two letters, gives the same tokens on both sides, so no character makes a
// query miss what the index holds. Red after an upgrade of the engine, it says that the Unicode of the engine changed:
// `KNOWN` and `TOO_NEW` of the analyzer follow, and the index needs a rebuild. Red after an upgrade of Rust or of
// `icu_normalizer`: `TOO_NEW` alone follows. Source of truth: the engine.
#[tokio::test]
async fn analyzer_v1_every_character() {
    let db = TempDb::unmigrated().await;
    let engine = indexed(
        &db,
        "SELECT number AS n, arrayStringConcat(arrayMap(c -> concat('a', \
         convertCharset(unhex(leftPad(hex(number * 64 + c), 8, '0')), 'UTF-32BE', 'UTF-8'), 'b'), range(64)), ' ') \
         AS search_text FROM numbers(0x110000 / 64) WHERE number NOT BETWEEN 0xD800 / 64 AND 0xDFFF / 64",
    )
    .await;
    let blocks = (0..0x0011_0000 / 64).filter_map(|n: u32| {
        (n * 64..(n + 1) * 64)
            .map(|c| char::from_u32(c).map(|c| format!("a{c}b")))
            .collect::<Option<Vec<_>>>()
    });
    let mut compared = 0;
    for (block, engine) in blocks.zip(&engine) {
        assert_eq!(&v1::tokens(&block.join(" ")), engine, "{:?}", block[0]);
        compared += 1;
    }
    assert_eq!(compared, (0x0011_0000 - 0x800) / 64);
    assert_eq!(engine.len(), compared);
}

/// Turns the text index on for `kinds`, as maintain does.
async fn index_of(db: &TempDb, kinds: &KindRuns) {
    let index = TextIndex::of(db.store()).await.unwrap();
    index.on(kinds).await.unwrap();
}

/// Inserts an event at `full` for each text of `texts`, an SQL array, with its index of the search: the event `n` is at
/// the time `n` after `T0`.
async fn events(db: &TempDb, texts: &str) {
    index_of(db, &KindRuns::all()).await;
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
             SELECT 1, SHA256('a'), {} + n, SHA256(toString(n)), toFixedString('', 64), [], t, length(t), 'full', {} \
             FROM (SELECT {texts} AS t) ARRAY JOIN t, arrayEnumerate(t) AS n",
            T0,
            common::INS,
        ),
    )
    .await;
}

/// The granules that the text index leaves for the events with all of `tokens`, and the numbers of those events.
async fn found(db: &TempDb, tokens: &[String]) -> (bool, Vec<u64>) {
    let ch = db.clickhouse();
    let cond = "hasAllTokens(search_text, ?)";
    let plan: Vec<String> = ch
        .query(&format!(
            "EXPLAIN indexes = 1 SELECT id FROM events FINAL WHERE {cond}"
        ))
        .bind(tokens)
        .fetch_all()
        .await
        .unwrap();
    let sql =
        format!("SELECT toUInt64(created_at - ?) AS n FROM events FINAL WHERE {cond} ORDER BY n");
    let ids = ch.query(&sql).bind(T0).bind(tokens);
    (
        plan.iter().any(|l| l.trim() == "Name: search_text"),
        ids.fetch_all().await.unwrap(),
    )
}

// Property: the index in the schema file has the preprocessor of the analyzer, and each text of the vector file, stored
// as the content of an event, is found through the index by each of its committed tokens and by no other token of the
// file. Source of truth: the vector file.
#[tokio::test]
async fn index_side_vectors() {
    let db = TempDb::new().await;
    let schema = include_str!("../../../migrations/clickhouse/0001_record.sql");
    assert!(schema.contains(v1::SQL.as_str()));

    let vectors = vectors();
    let texts: Vec<String> = vectors
        .iter()
        .map(|v| format!("unhex('{}')", hex::encode(&v.text)))
        .collect();
    events(&db, &format!("[{}]", texts.join(", "))).await;
    let all: BTreeSet<&String> = vectors.iter().flat_map(|v| &v.tokens).collect();
    for token in all {
        let holders: Vec<u64> = (1..)
            .zip(&vectors)
            .filter(|(_, v)| v.tokens.contains(token))
            .map(|(n, _)| n)
            .collect();
        let found = found(&db, std::slice::from_ref(token)).await;
        assert_eq!(found, (true, holders), "{token:?}");
    }
}

// Property: over 20,000 random texts of a small vocabulary, in several parts with a row that a later copy replaced, the
// events that the index gives for each word, and for two words, are those of a full scan. Source of truth: the scan
// with the analyzer in SQL over the rows without the index.
#[tokio::test]
async fn index_equals_scan() {
    let db = TempDb::new().await;
    let words = "['bitcoin', 'Lightning', 'ΟΔΟΣ', '比特币', 'ｶﾀｶﾅ', 'हिन्दी', '👍🏽', 'e-mail', '™️', '21', 'x²']";
    for part in 0..4 {
        let texts = format!(
            "arrayMap(i -> arrayStringConcat(arrayMap(j -> {words}[1 + cityHash64(i, j, {part}) % 11], \
             range(1 + cityHash64(i, {part}) % 4)), ', '), range(5000))"
        );
        events(&db, &texts).await;
    }
    let tokens = [
        &["bitcoin"][..],
        &["lightning"],
        &["οδοσ"],
        &["比"],
        &["特", "币"],
        &["カ"],
        &["हिन्दी"],
        &["👍"],
        &["mail"],
        &["tm"],
        &["21"],
        &["x2"],
        &["bitcoin", "21"],
        &["x"],
    ];
    for tokens in tokens {
        let tokens: Vec<String> = tokens.iter().map(|t| (*t).to_owned()).collect();
        let sql = format!(
            "SELECT toUInt64(created_at - ?) AS n FROM events FINAL \
             WHERE hasAll(tokens({}, 'splitByNonAlpha'), ?) ORDER BY n SETTINGS use_skip_indexes = 0",
            *v1::SQL
        );
        let scan: Vec<u64> = db
            .clickhouse()
            .query(&sql)
            .bind(T0)
            .bind(&tokens)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(scan.is_empty(), tokens == ["x"], "{tokens:?}");
        assert_eq!(found(&db, &tokens).await, (true, scan), "{tokens:?}");
    }
}

/// Writes what maintain says of the text index, or null.
async fn maintain_says(db: &TempDb, index: &str) {
    db.postgres()
        .batch_execute(&format!(
            "INSERT INTO role_status (role, at, state, since, fields) \
             VALUES ('maintain', now(), 'running', now(), '{{\"text_index\": {index}}}') \
             ON CONFLICT (role) DO UPDATE SET fields = excluded.fields"
        ))
        .await
        .unwrap();
}

/// What maintain says with the index of `kinds` ready.
fn ready(kinds: &KindRuns) -> String {
    json!({ "state": "ready", "progress": 100, "kinds": kinds, "stop": null }).to_string()
}

/// The core over the events of `texts`, as `events` writes them, with the index ready.
async fn searching(texts: &str) -> (TempDb, Query) {
    let db = common::database().await;
    events(&db, texts).await;
    maintain_says(&db, &ready(&KindRuns::all())).await;
    let q = common::query(&db).await;
    (db, q)
}

/// An SQL array of `texts`.
fn array(texts: &[&str]) -> String {
    let texts = texts.iter().map(|t| format!("unhex('{}')", hex::encode(t)));
    format!("[{}]", texts.collect::<Vec<_>>().join(", "))
}

fn searches(text: &str) -> String {
    serde_json::json!({ "search": text, "limit": 500 }).to_string()
}

/// The length of a list as a document gives it.
fn count<T>(list: &[T]) -> u64 {
    u64::try_from(list.len()).unwrap()
}

/// The number that `events` gave to each item of a page.
fn numbers(page: &EventsDoc) -> Vec<u64> {
    let items = page.items.as_ref().unwrap();
    items.iter().map(|i| i.event.created_at - T0).collect()
}

/// The events of `db` as a live tail takes them, all under one epoch.
async fn arrived(db: &TempDb, q: &Query) -> Vec<Arrived> {
    let start = q.arrivals_end(Lane::Live).await.unwrap();
    common::arrive(db, "1795000000000", "1").await;
    let page = q
        .arrived(Lane::Live, || None, start, 1 << 20, ANSWER)
        .await
        .unwrap();
    assert_eq!(page.at, q.arrivals_end(Lane::Live).await.unwrap());
    page.events
}

/// The numbers of the events of `tail` that a live search of `text` takes, newest first.
fn taken(tail: &[Arrived], text: &str) -> Vec<u64> {
    let watch = Watch::new(filter(&searches(text)), Party::default()).unwrap();
    let numbers = tail.iter().filter(|e| watch.takes(e)).map(|e| {
        let event: EventBody = serde_json::from_str(&e.json).unwrap();
        event.created_at - T0
    });
    let numbers: BTreeSet<u64> = numbers.collect();
    numbers.into_iter().rev().collect()
}

fn refusal<T: std::fmt::Debug>(answer: Result<T, ReadError>) -> ProblemDoc {
    answer.unwrap_err().problem()
}

/// The statements of the searches of the test, at least `n`, but for the estimates.
async fn statements(db: &TempDb, n: usize) -> Vec<String> {
    let sql = "SELECT query FROM system.query_log WHERE current_database = ? AND type != 'QueryStart' \
               AND log_comment = 'query search read' ORDER BY event_time_microseconds";
    db.query_log(sql, n).await
}

// Property: words are joined by AND; a quoted text, and a word of several tokens, is a phrase; a `key:value` is ignored and
// a URL is not; the answer has the newest event first, and the number of the page counts the events that pass the phrases;
// a query with no token is refused. Source of truth: docs/spec/api.md#search, applied by hand to seven texts.
#[tokio::test]
async fn grammar() {
    let (db, q) = searching(&array(&[
        "Nostr relays are fast",
        "fast relays for Nostr",
        "e-mail me",
        "mail e",
        "NOSTR!",
        "relays",
        "see https://nostr.example",
    ]))
    .await;
    let tail = arrived(&db, &q).await;
    for (text, found) in [
        ("nostr relays", &[2, 1][..]),
        ("nostr relays nostr", &[2, 1]),
        (r#""nostr relays""#, &[1]),
        (r#""relays nostr""#, &[]),
        (r#""fast relays" nostr"#, &[2]),
        (r#""fast relays"#, &[2, 1]),
        ("e-mail", &[3]),
        ("e mail", &[4, 3]),
        ("language:en nostr", &[7, 5, 2, 1]),
        ("https://nostr.example", &[7]),
        ("nothing", &[]),
    ] {
        let f = filter(&searches(text));
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(numbers(&page), found, "{text}");
        assert_eq!(page.matching_at_most, Some(count(found)), "{text}");
        assert_eq!(page.page.plan, "search");
        assert_eq!((page.page.next, page.read_to), (None, None));
        let counted = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(counted.count, Some(count(found)), "{text}");
        assert_eq!(taken(&tail, text), found, "{text}");
    }
    for text in ["", "  ", "\"\"", "!!! —", "language:en"] {
        let refused = refusal(
            q.events(&filter(&searches(text)), Newest::OfAnyDate, None, ANSWER)
                .await,
        );
        assert_eq!(refused.status, 422, "{text}");
        assert_eq!(refused.kind, "/docs/problems#search-unavailable", "{text}");
        assert!(refused.detail.contains("gives no token"), "{refused:?}");
    }
}

// Property: a word of Chinese characters is found where they stand together, not where a sign or a space is between them,
// and an emoji with a skin tone or a variation selector by the emoji alone. Source of truth: docs/spec/api.md#search.
#[tokio::test]
async fn cjk_phrase() {
    let (db, q) = searching(&array(&[
        "我爱比特币",
        "比特 币",
        "比特，币",
        "good 🤙🏽 vibes",
        "🤙\u{fe0f}",
        "👍",
    ]))
    .await;
    let tail = arrived(&db, &q).await;
    for (text, found) in [
        ("比特币", &[1][..]),
        ("爱比", &[1]),
        ("币", &[3, 2, 1]),
        (r#""比特 币""#, &[3, 2, 1]),
        ("特比", &[]),
        ("🤙", &[5, 4]),
        ("🤙🏽", &[5, 4]),
    ] {
        let f = filter(&searches(text));
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(numbers(&page), found, "{text}");
        assert_eq!(page.matching_at_most, Some(count(found)), "{text}");
        assert_eq!(taken(&tail, text), found, "{text}");
    }
}

/// 256,000 events of the eight months up to the second `last`, in 32 parts that no merge joins. `common` is in nine of ten,
/// `rare` in 16, `Big cat` in one of 40 and `cat, big` in as many others; about each second minute with one has more.
async fn archive(last: u64) -> (TempDb, Query) {
    let (db, q) = searching("['nothing']").await;
    run(&db, "SYSTEM STOP MERGES events").await;
    for part in 0..4 {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
                 SELECT if(n % 8 = 0, 7, 1), SHA256(toString(n % 500)), \
                 {last} - 60 * intDiv(n * 7919 % {}, 60), SHA256(toString(n)), toFixedString('', 64), [], \
                 concat('w', toString(n % 1000), if(n % 10 != 3, ' common', ''), if(n % 16000 = 5, ' rare', ''), \
                 if(n % 40 = 0, ' Big cat', ''), if(n % 40 = 20, ' cat, big', '')), 10, 'full', {} \
                 FROM (SELECT number * 4 + {part} AS n FROM numbers(64000))",
                243 * 86_400,
                common::INS,
            ),
        )
        .await;
    }
    common::rebuild(&db, &[Locator::ByTime]).await;
    (db, q)
}

/// The pages of `f` from the first one, up to `most`: each with its items.
async fn pages(q: &Query, f: &Filter, budget: Budget, most: usize) -> Vec<EventsDoc> {
    let mut pages: Vec<EventsDoc> = Vec::new();
    while pages.len() < most {
        let after = pages.last().map(common::next_of);
        let Some(after) = after.map_or(Some(None), |next| next.map(Some)) else {
            break;
        };
        pages.push(
            q.events(f, Newest::OfAnyDate, after.as_ref(), budget)
                .await
                .unwrap(),
        );
    }
    pages
}

// search::newest_first. Property: a search gives the events that hold the words, newest first and at one second by id,
// also with kinds, an author, dates and a phrase, over several pages, the last of them included. A reader without a
// token gets the same as the operator, with the upper bound of the matches: `reader_public` may send no setting. Source
// of truth: a scan of the contents with no analyzer and no index.
#[tokio::test]
async fn newest_first() {
    let (db, q) = archive(T0).await;
    let author: String = db
        .clickhouse()
        .query("SELECT lower(hex(SHA256('7')))")
        .fetch_one()
        .await
        .unwrap();
    let visitor = common::anonymous(&db).await;
    let (common, cat) = ("content LIKE '% common%'", "content LIKE '% Big cat%'");
    let (from, to) = (T0 - 100 * 86_400, T0 - 40 * 86_400);
    let cases = [
        (r#""search": "Common""#.to_owned(), common.to_owned()),
        (
            r#""search": "rare""#.to_owned(),
            "content LIKE '% rare%'".to_owned(),
        ),
        (r#""search": "\"big cat\"""#.to_owned(), cat.to_owned()),
        (
            r#""search": "cat big", "kinds": [1]"#.to_owned(),
            "content LIKE '% cat%' AND kind = 1".to_owned(),
        ),
        (
            format!(r#""search": "common", "authors": ["{author}"]"#),
            format!("{common} AND pubkey = unhex('{author}')"),
        ),
        (
            format!(r#""search": "common", "since": {from}, "until": {to}"#),
            format!("{common} AND created_at BETWEEN {from} AND {to}"),
        ),
    ];
    for (fields, cond) in cases {
        let scan = common::direct(&db, &cond).await;
        let f = filter(&format!("{{{fields}, \"limit\": 60}}"));
        let mut bounds = Vec::new();
        for q in [&q, &visitor] {
            let pages = pages(q, &f, ANSWER, 4).await;
            let got: Vec<String> = pages.iter().flat_map(common::ids_of).collect();
            assert_eq!(got, scan[..scan.len().min(240)], "{fields}");
            assert!(pages.iter().all(|p| p.page.plan == "search"), "{fields}");
            bounds.push(pages[0].matching_at_most);
            let ended = pages.last().unwrap().page.next.is_none();
            assert_eq!(ended, scan.len() <= 240, "{fields}");
        }
        assert_eq!(bounds[0], bounds[1], "{fields}");
        // no bound where its count costs more than the page: the dates
        let is_bound = |n: u64| n >= count(&scan);
        assert!(
            bounds[0].map_or(cond.contains("BETWEEN"), is_bound),
            "{fields}: {bounds:?}"
        );
    }
}

// search::reads_from_the_index. Property: a page of a word that few events hold reads a small part of the table, over
// many parts and months. Source of truth: the rows of `system.query_log`, and those of the table.
#[tokio::test]
async fn reads_from_the_index() {
    let (db, q) = archive(T0).await;
    let start = common::Reads::from_now(&db).await;
    let f = filter(r#"{"search": "rare", "limit": 3}"#);
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(common::ids_of(&page).len(), 3);
    let reads = start.so_far(&db).await;
    let rows = common::rows(&reads);
    assert!(rows * 5 < 256_000, "{rows} rows: {reads:?}");
}

// search::common_word_answers. Property: a word that most events hold gives a full page, also where the rows with it in
// one month are more than a request may read. Source of truth: a scan of the contents.
#[tokio::test]
async fn common_word_answers() {
    let (db, q) = archive(T0).await;
    let scan = common::direct(&db, "content LIKE '% common%'").await;
    for (limit, budget, plan) in [
        (100, ANSWER, "search"),
        (3, common::budget(30_000), "by_time"),
    ] {
        let f = filter(&format!(r#"{{"search": "common", "limit": {limit}}}"#));
        let pages = pages(&q, &f, budget, 2).await;
        let got: Vec<String> = pages.iter().flat_map(common::ids_of).collect();
        assert_eq!(got, scan[..2 * limit], "{plan}");
        assert_eq!(pages[0].page.plan, plan);
    }
}

// Property: each page of a walk begins after the one before it, also where a month was read to its first second and the
// month below it holds more rows with the word than a request may read. Source of truth: a scan of the contents.
#[tokio::test]
async fn walk_passes_the_start_of_a_month() {
    let (db, q) = archive(T0).await;
    let month = 1_796_083_200;
    let texts = "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SETTINGS exclude_materialize_skip_indexes_on_insert = ''";
    run(
        &db,
        &format!(
            "{texts} SELECT 1, SHA256('a'), {month} + number, SHA256(concat('first ', toString(number))), \
             toFixedString('', 64), [], 'gm common', 9, 'full', {} FROM numbers(2)",
            common::INS,
        ),
    )
    .await;
    common::rebuild(&db, &[Locator::ByTime]).await;
    let scan = common::direct(&db, "content LIKE '% common%'").await;
    let f = filter(r#"{"search": "common", "limit": 3}"#);
    let pages = pages(&q, &f, common::budget(30_000), 4).await;
    let next: Vec<_> = pages.iter().map(|p| p.page.next.clone()).collect();
    let got: Vec<String> = pages.iter().flat_map(common::ids_of).collect();
    assert_eq!(got, scan[..got.len()], "{next:?}");
    assert!(got.len() > 6, "{} events, {next:?}", got.len());
}

// Property: a count of a search that does not fit the budget is refused with a `since` that fits and holds events, on a
// record that ended years ago too; also where it asks for whole days of kinds: `kind_day` knows no word. Source of truth:
// docs/spec/api.md#counts and #errors, and a table with other numbers.
#[tokio::test]
async fn count_over_the_budget() {
    // the second one is 1 January 2021
    for last in [T0, 1_609_459_200] {
        let (db, q) = archive(last).await;
        run(
        &db,
        &format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT toDate(intDiv(created_at, 86400)), kind, {}, uniqExact(id), 0, 0 FROM events GROUP BY 1, 2",
            common::INS
        ),
    )
    .await;
        common::done(&db, "kind_day", common::INS, "ok").await;
        let small = common::budget(100_000);
        for (fields, kinds) in [("", ""), (r#", "kinds": [1]"#, " AND kind = 1")] {
            let f = filter(&format!(r#"{{"search": "common"{fields}}}"#));
            let refused = refusal(q.count(&f, None, small).await);
            assert_eq!(refused.kind, "/docs/problems#query-too-broad", "{fields}");
            let since = refused.fits.unwrap().unwrap().since;
            let f = filter(&format!(
                r#"{{"search": "common"{fields}, "since": {since}}}"#
            ));
            let cond = format!("content LIKE '% common%' AND created_at >= {since}{kinds}");
            let scan = common::direct(&db, &cond).await;
            assert!(!scan.is_empty(), "{fields} {since} {cond}");
            let counted = q.count(&f, None, small).await.unwrap();
            assert_eq!(counted.count, Some(count(&scan)), "{fields}");
        }
    }
}

// Property: a page of a search has at most 1 MiB of events, as every page, and the pages of a walk have each match once, the
// newest first; also where no event of the newest page of bodies is on the `relay` of the filter. Source of truth:
// docs/spec/api.md#pagination, and the 40 texts of 60 KB written here, of which the relay gave the 10 oldest.
#[tokio::test]
async fn page_ends_at_its_bytes() {
    let texts = "arrayMap(i -> concat('gm ', repeat('x', 60000)), range(40))";
    let (db, q) = searching(texts).await;
    let relay = "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
                 VALUES (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')";
    run(&db, relay).await;
    let sightings = format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64(created_at) * 1000), ins, kind \
         FROM events WHERE created_at <= {T0} + 10"
    );
    run(&db, &sightings).await;
    for (on_relay, n, least) in [("", 40, 3), (r#", "relay": "wss://r1.example.com""#, 10, 1)] {
        let f = filter(&format!(r#"{{"search": "gm"{on_relay}, "limit": 500}}"#));
        let pages = pages(&q, &f, ANSWER, 60).await;
        for page in &pages {
            assert_eq!(page.page.plan, "search");
            let bytes = serde_json::to_vec(&page.items).unwrap().len();
            assert!(bytes <= 1 << 20, "{bytes}");
        }
        let found: Vec<u64> = pages.iter().flat_map(numbers).collect();
        assert_eq!(found, (1..=n).rev().collect::<Vec<u64>>(), "{on_relay}");
        assert!(pages.len() >= least, "{}", pages.len());
    }
}

// Property: a page of a word that every event of a large month holds keeps a small part of its rows in memory, for the
// operator and for a reader without a token, who has 1 GB for a statement or less. An event that is stored twice is there
// once, also where the reads of the bodies cut the rows of the index between its two rows. Source of truth:
// `system.query_log`, and the ids written here.
#[tokio::test]
async fn common_word_in_little_memory() {
    let (db, q) = searching("['nothing']").await;
    run(&db, "SYSTEM STOP MERGES events").await;
    let visitor = common::anonymous(&db).await;
    // The profile is one for the whole server, and a test of another tree can write it: its blocks are those of the file.
    let file = include_str!("../../../migrations/clickhouse/0001_record.sql");
    let (_, profile) = file
        .split_once("ALTER SETTINGS PROFILE bb_public SETTINGS")
        .unwrap();
    let lines = profile
        .lines()
        .map(|l| l.split("--").next().unwrap().trim());
    let blocks: Vec<&str> = lines
        .take_while(|l| !l.ends_with(';'))
        .filter(|l| l.starts_with("max_block_size") || l.starts_with("max_bytes_before"))
        .collect();
    let blocks = blocks.join(" ");
    assert!(blocks.contains("max_block_size"), "{blocks}");
    let user = db.reader_public().await;
    let own = format!(
        "ALTER USER {user} SETTINGS PROFILE 'bb_public', {blocks} max_execution_time = 3600"
    );
    run(&db, &own).await;
    let n = 600_000;
    for (from, rows) in [(0, n), (n - 40, 40)] {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SETTINGS exclude_materialize_skip_indexes_on_insert = '', max_insert_threads = 1 \
                 SELECT 1, SHA256(toString(number % 100)), {T0} - 1000000 + number, SHA256(toString(number)), \
                 toFixedString('', 64), [], 'gm', 2, 'full', {} FROM numbers({from}, {rows})",
                common::INS
            ),
        )
        .await;
    }
    let f = filter(r#"{"search": "gm", "limit": 4}"#);
    let newest = format!(
        "content = 'gm' AND created_at >= {T0} - 1000000 + {}",
        n - 12
    );
    let newest = common::direct(&db, &newest).await;
    for q in [&q, &visitor] {
        let pages = pages(q, &f, ANSWER, 3).await;
        let got: Vec<String> = pages.iter().flat_map(common::ids_of).collect();
        assert_eq!(got, newest);
    }
    let sql = "SELECT user, memory_usage FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
               AND position(query, 'hasAllTokens') > 0 AND position(query, 'LIMIT 8192') > 0 \
               AND query_kind = 'Select' ORDER BY event_time_microseconds";
    let read = db.query_log::<(String, u64)>(sql, 6).await;
    assert_eq!(read.iter().filter(|(by, _)| *by == user).count(), 3);
    for (by, bytes) in read {
        assert!(bytes < 50 * n, "{by}: {bytes} bytes for {n} rows");
    }
}

// search::lowered_event. Property: an event that lost its content is in no answer and in no count though its old row is
// still there, and one that is stored twice is there once; the number of the page is an upper bound: it counts these
// rows. Source of truth: the rows written here.
#[tokio::test]
async fn lowered_event() {
    let (db, q) = searching(&array(&["gm one", "gm two", "gm three", "gm four"])).await;
    run(&db, "SYSTEM STOP MERGES events").await;
    for (n, content, level, lowered) in [(2, "''", "lean", 1), (3, "content", "full", 0)] {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins, lowered) \
                 SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
                 SELECT kind, pubkey, created_at, id, sig, tags, {content}, content_len, '{level}', ins, {lowered} \
                 FROM events WHERE created_at = {T0} + {n}"
            ),
        )
        .await;
    }
    for (text, found, rows) in [
        ("gm", &[4, 3, 1][..], 5),
        ("two", &[], 1),
        (r#""gm two""#, &[], 1),
        (r#""gm three""#, &[3], 2),
    ] {
        let f = filter(&searches(text));
        let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
        assert_eq!(numbers(&page), found, "{text}");
        assert_eq!(page.matching_at_most, Some(rows), "{text}");
        let counted = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(counted.count, Some(count(found)), "{text}");
    }
}

// search::short_page_says_how_far. Property: where the budget ends before the page is full, the page says how far it
// read: every match with a later `created_at` is on it or on one before it; the pages together are every match once.
// Source of truth: a scan of the contents.
#[tokio::test]
async fn short_page_says_how_far() {
    let (db, q) = archive(T0).await;
    let scan = common::direct(&db, "content LIKE '% rare%'").await;
    assert_eq!(scan.len(), 16);
    let f = filter(&searches("rare"));
    let pages = pages(&q, &f, common::budget(4_000), 40).await;
    let mut got = Vec::new();
    for page in &pages {
        got.extend(common::ids_of(page));
        let Some(read_to) = page.read_to else {
            continue;
        };
        let later = format!("content LIKE '% rare%' AND created_at > {read_to}");
        let later = common::direct(&db, &later).await;
        assert!(later.len() <= got.len(), "{read_to}");
        assert_eq!(got, scan[..got.len()], "{read_to}");
    }
    assert_eq!(got, scan);
    assert!(pages.len() > 1);
    let (last, short) = pages.split_last().unwrap();
    assert_eq!((last.read_to, &last.page.next), (None, &None));
    assert!(short.iter().all(|p| p.read_to.is_some()));
}

// Property: a page of a search that the month of the newest events fills estimates and reads no older month, but for the
// number of its matches, which comes after it. Source of truth: the 60 events of the month of `T0` and their copies of 19
// months before, and `system.query_log`, as admin.
#[tokio::test]
async fn a_search_opens_the_months_that_its_page_reaches() {
    let (db, q) = searching("arrayMap(n -> 'gm all', range(60))").await;
    run(
        &db,
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT kind, pubkey, created_at - 50000000, SHA256(id), sig, tags, content, content_len, level, ins FROM events",
    )
    .await;
    let reads = common::Reads::from_now(&db).await;
    let f = filter(&format!(
        r#"{{"search": "gm", "limit": 10, "until": {}}}"#,
        T0 + 59
    ));
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(numbers(&page), (50..60).rev().collect::<Vec<_>>());
    let sent = reads.all_so_far(&db).await;
    let of_words = |sql: &str| sql.contains("hasAllTokens") && !sql.contains("count()");
    let of_page: Vec<_> = sent.iter().filter(|r| of_words(&r.sql)).collect();
    assert!(of_page.len() >= 2, "{sent:?}");
    for read in of_page {
        let from = read.sql.split("created_at >= ").nth(1).unwrap();
        let from: String = from.chars().take_while(char::is_ascii_digit).collect();
        assert!(
            from.parse::<u64>().unwrap() > T0 - 31 * 86_400,
            "{}",
            read.sql
        );
    }
}

// Property: where the marks of a page of a search do not fit its budget, the page ends after the first items whose marks
// do, and the pages together are the whole search, each item once with its marks. Source of truth: the same search under
// a budget that fits it.
#[tokio::test]
async fn search_marks_inside_the_budget() {
    let (db, q) = searching("arrayMap(n -> 'gm all', range(60))").await;
    // a request for each second event among 800,000 others: a granule of 1,024 rows for each event
    for sql in [
        "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', unhex(hex(id)), pubkey, '', created_at FROM events WHERE created_at % 2 = 0",
        "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', SHA256(toString(number)), SHA256('b'), '', 5 FROM numbers(800000)",
    ] {
        run(&db, sql).await;
    }
    run(&db, "OPTIMIZE TABLE deletion FINAL").await;
    let f = filter(r#"{"search": "gm", "limit": 60}"#);
    let whole = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
    assert_eq!(whole.page.next, None);
    let whole = whole.items.unwrap();
    assert_eq!(whole.len(), 60);

    let mut got = Vec::new();
    for page in pages(&q, &f, common::budget(40_000), 60).await {
        assert_eq!(page.matching_at_most, Some(60));
        let items = page.items.unwrap();
        assert!((1..60).contains(&items.len()), "{}", items.len());
        got.extend(items);
    }
    assert_eq!(got, whole);
}

/// Whether the search with the index of `kinds` finds the events of the kinds `found`, and none of the others that hold
/// the same word, by the index and by their ids. Source of truth: a scan of the contents of these kinds.
async fn holds(kinds: KindRuns, found: &[u16]) {
    let db = common::database().await;
    index_of(&db, &kinds).await;
    let of = ["0", "1", "7", "1111", "6300", "30001", "30023", "30078"];
    let sql = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
         SELECT k, SHA256('a'), {T0} + n, SHA256(toString(k)), toFixedString('', 64), [['d', '']], concat('gm ', toString(k)), \
         5, 'full', {} FROM (SELECT [{}] AS ks) ARRAY JOIN ks AS k, arrayEnumerate(ks) AS n",
        common::INS,
        of.join(", ")
    );
    run(&db, &sql).await;
    common::rebuild(&db, &common::ALL).await;
    maintain_says(&db, &ready(&kinds)).await;
    let q = common::query(&db).await;
    let all = common::direct(&db, "content LIKE 'gm %'").await;
    let list: Vec<String> = found.iter().map(u16::to_string).collect();
    let cond = format!("content LIKE 'gm %' AND kind IN ({})", list.join(", "));
    let scan = common::direct(&db, &cond).await;
    assert_eq!((all.len(), scan.len()), (of.len(), found.len()));
    for fields in [
        json!({ "search": "gm" }),
        json!({ "search": "gm", "ids": all }),
    ] {
        let page = q
            .events(
                &filter(&fields.to_string()),
                Newest::OfAnyDate,
                None,
                ANSWER,
            )
            .await;
        assert_eq!(common::ids_of(&page.unwrap()), scan, "{fields}");
    }
    let f = filter(&searches("gm"));
    let counted = q.count(&f, None, ANSWER).await.unwrap();
    assert_eq!(counted.count, Some(count(found)));
}

// search::kinds_text. Property: with `kinds = "text"` a search finds the kinds that the kind registry marks as text.
#[tokio::test]
async fn kinds_text() {
    Box::pin(holds(KindRuns::readable(), &[0, 1, 1111, 30023])).await;
}

// search::kinds_all. Property: with `kinds = "all"` a search finds every kind.
#[tokio::test]
async fn kinds_all() {
    let every = [0, 1, 7, 1111, 6300, 30001, 30023, 30078];
    Box::pin(holds(KindRuns::all(), &every)).await;
}

// search::kinds_list. Property: with a list a search finds its kinds and those of its ranges, both ends included.
#[tokio::test]
async fn kinds_list() {
    let kinds = [7, 6300].into_iter().chain(30001..=30023).map(Kind);
    Box::pin(holds(kinds.collect(), &[7, 6300, 30001, 30023])).await;
}

// search::index_is_used. Property: the statement that a search sends is answered by the text index. Source of truth: the
// plan of the engine for the statement of `system.query_log`: the index leaves none of the granules of a word that no
// event holds.
#[tokio::test]
async fn index_is_used() {
    let (db, q) = searching(&array(&["gm", "gn"])).await;
    let f = filter(&searches("gm"));
    assert_eq!(
        numbers(&q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap()),
        [1]
    );
    let sent = statements(&db, 1).await;
    let sent = sent.iter().find(|sql| sql.contains("hasAllTokens"));
    let sent = sent.unwrap().replace("['gm']", "['nobody']");
    let plan: Vec<String> = db
        .clickhouse()
        .query_raw(&format!("EXPLAIN indexes = 1 {sent}"))
        .fetch_all()
        .await
        .unwrap();
    // a plan of more than one branch is drawn as a tree, with its lines before the text
    let index = plan
        .iter()
        .skip_while(|l| !l.ends_with(" Name: search_text"));
    let granules = index.into_iter().find(|l| l.contains("Granules: "));
    assert!(granules.unwrap().contains(" 0/"), "{plan:?}");
}

// search::kind_outside_is_refused. Property: a search whose filter names only kinds that the index does not hold is
// refused, and the answer names the kinds that it holds; with one of them beside the others it is answered. Source of
// truth: docs/spec/api.md#search.
#[tokio::test]
async fn kind_outside_is_refused() {
    let (db, q) = searching(&array(&["gm"])).await;
    let kinds: KindRuns = [0, 1, 30023].map(Kind).into_iter().collect();
    maintain_says(&db, &ready(&kinds)).await;
    let outside = filter(r#"{"search": "gm", "kinds": [7, 6300]}"#);
    let refused = refusal(q.events(&outside, Newest::OfAnyDate, None, ANSWER).await);
    assert_eq!(
        (refused.status, refused.kind.as_str()),
        (422, "/docs/problems#search-unavailable")
    );
    assert!(
        refused.detail.contains("it holds 0-1, 30023"),
        "{refused:?}"
    );
    assert_eq!(refusal(q.count(&outside, None, ANSWER).await), refused);
    let beside = filter(r#"{"search": "gm", "kinds": [1, 7]}"#);
    let page = q
        .events(&beside, Newest::OfAnyDate, None, ANSWER)
        .await
        .unwrap();
    assert_eq!(numbers(&page), [1]);
}

// Property: every other field of the filter narrows a search, a relay and a coordinate too, and the ids that no event has
// are `not_found`; the count of a search has its groups. So it is for a reader without a token too. Source of truth: the
// rows written here.
#[tokio::test]
async fn search_with_fields() {
    let (db, q) = searching("['nothing']").await;
    run(
        &db,
        "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) \
         VALUES (1, 'wss://r1.example.com', 'clearnet', 1, now64(3), 'test')",
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
             SELECT if(n = 3, 30023, 1), unhex(repeat(if(n = 2, '22', '11'), 32)), {T0} + n, unhex(repeat(leftPad(toString(n), 2, '0'), 32)), \
             toFixedString('', 64), if(n = 3, [['d', 'post']], [['t', if(n = 1, 'one', 'more')]]), 'gm nostr', 8, 'full', {} \
             FROM (SELECT number + 1 AS n FROM numbers(4))",
            common::INS
        ),
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'live', 0, fromUnixTimestamp64Milli(toInt64({T0}000)), ins, kind FROM events \
             WHERE id IN (unhex(repeat('02', 32)), unhex(repeat('03', 32)))"
        ),
    )
    .await;
    common::rebuild(&db, &common::ALL).await;
    let a1 = common::A1;
    let (id1, id9) = ("01".repeat(32), "09".repeat(32));
    let visitor = common::anonymous(&db).await;
    let cases = [
        (r#""limit": 10"#.to_owned(), vec![4, 3, 2, 1]),
        (r#""kinds": [1]"#.to_owned(), vec![4, 2, 1]),
        (format!(r#""authors": ["{a1}"]"#), vec![4, 3, 1]),
        (r##""#t": ["one"]"##.to_owned(), vec![1]),
        (
            format!(r#""since": {}, "until": {}"#, T0 + 2, T0 + 3),
            vec![3, 2],
        ),
        (r#""relay": "wss://r1.example.com""#.to_owned(), vec![3, 2]),
        (format!(r#""coordinates": ["30023:{a1}:post"]"#), vec![3]),
        (format!(r#""ids": ["{id1}", "{id9}"]"#), vec![1]),
        (r#""kinds": [7]"#.to_owned(), vec![]),
        (r#""limit": 0"#.to_owned(), vec![]),
    ];
    for (fields, found) in cases {
        let f = filter(&format!(r#"{{"search": "nostr", {fields}}}"#));
        for (q, is_visitor) in [(&q, false), (&visitor, true)] {
            let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap();
            assert_eq!(numbers(&page), found, "{fields}");
            // no row of `events` says these fields
            let is_of_others = !f.ids.is_empty() || !f.coordinates.is_empty() || f.relay.is_some();
            let matching = if f.limit == 0 { 4 } else { count(&found) };
            // a page of no event reads nothing, and the policy of a visitor reads the kind of each match
            let is_left_out = is_of_others || is_visitor && f.limit == 0;
            let matching = (!is_left_out).then_some(matching);
            assert_eq!(page.matching_at_most, matching, "{fields}");
            let absent = (!f.ids.is_empty()).then(|| vec![id9.clone()]);
            let absent = absent.or((!f.coordinates.is_empty()).then(Vec::new));
            assert_eq!(page.not_found, absent, "{fields}");
        }
    }
    for (fields, by, items) in [
        (
            "",
            GroupBy::Kind,
            json!([{"kind": 1, "count": 3}, {"kind": 30023, "count": 1}]),
        ),
        (
            r#", "relay": "wss://r1.example.com""#,
            GroupBy::Kind,
            json!([{"kind": 1, "count": 1}, {"kind": 30023, "count": 1}]),
        ),
        (
            r#", "kinds": [1]"#,
            GroupBy::Day,
            json!([{"start": "2026-11-30", "count": 3}]),
        ),
        (
            "",
            GroupBy::Month,
            json!([{"start": "2026-11-01", "count": 4}]),
        ),
        (r#", "kinds": [7]"#, GroupBy::Kind, json!([])),
    ] {
        let f = filter(&format!(r#"{{"search": "nostr"{fields}}}"#));
        for q in [&q, &visitor] {
            let counted = q.count(&f, Some(by), ANSWER).await.unwrap();
            let sum = items.as_array().unwrap().iter();
            let sum = sum.map(|i| i["count"].as_u64().unwrap()).sum();
            assert_eq!(counted.count, Some(sum), "{fields} {by:?}");
            assert_eq!(counted.basis, CountBasis::DistinctIds);
            assert_eq!(counted.plan, "search");
            let got = serde_json::to_value(counted.items).unwrap();
            assert_eq!(got, items, "{fields} {by:?}");
        }
    }
    let refused = refusal(
        q.events(
            &filter(r#"{"search": "gm", "sort": "arrived_ms"}"#),
            Newest::OfAnyDate,
            None,
            ANSWER,
        )
        .await,
    );
    assert_eq!(
        (refused.status, refused.errors[0].field.as_str()),
        (400, "search")
    );
}

// Property: while the index is built, the newest months first, a list reads the events from the first month built on, and
// says from when; a later page reads the months built by then. A list whose range begins later says nothing, for it read
// all of it. A list that ends before, and a count and the answer of a relay that begin before, are refused with the time
// from which they can ask. Source of truth: docs/spec/api.md#search ("Index states"), the row of maintain written here,
// and the numbers of the events.
#[tokio::test]
async fn a_search_reads_the_months_that_are_built() {
    let (db, q) = searching("['nostr a', 'nostr b', 'other', 'nostr d', 'nostr e']").await;
    let built = async |from: u64| {
        let index = json!({ "state": "building", "progress": 41, "from": T0 + from, "kinds": [[1, 1]], "stop": null });
        maintain_says(&db, &index.to_string()).await;
    };
    let of = |more: &str| filter(&format!(r#"{{"search": "nostr"{more}}}"#));
    let list = async |f: &Filter, after: Option<&bigbrotr_query::Cursor>| {
        q.events(f, Newest::OfAnyDate, after, ANSWER).await
    };
    built(4).await;
    let all = list(&of(""), None).await.unwrap();
    assert_eq!(numbers(&all), [5, 4]);
    assert_eq!(
        (all.searched_from, all.matching_at_most, all.page.next),
        (Some(T0 + 4), Some(2), None)
    );
    let inside = list(&of(&format!(r#", "since": {}"#, T0 + 4)), None)
        .await
        .unwrap();
    assert_eq!((numbers(&inside), inside.searched_from), (vec![5, 4], None));

    let one = of(r#", "limit": 1"#);
    let first = list(&one, None).await.unwrap();
    assert_eq!(numbers(&first), [5]);
    built(2).await;
    let mut found = Vec::new();
    let mut next = common::next_of(&first);
    while let Some(after) = next {
        let page = list(&one, Some(&after)).await.unwrap();
        assert_eq!(page.searched_from, Some(T0 + 2));
        found.extend(numbers(&page));
        next = common::next_of(&page);
    }
    assert_eq!(found, [4, 2]);

    let before = of(&format!(r#", "until": {}"#, T0 + 1));
    let refused = refusal(list(&before, None).await);
    assert_eq!((refused.status, refused.progress), (503, Some(41)));
    let since = format!("since={}", T0 + 2);
    assert!(refused.fix[0].contains(&since), "{:?}", refused.fix);
    assert_eq!(refusal(q.count(&of(""), None, ANSWER).await), refused);
    let party = Party::default();
    let served = q.served(&of(""), &party, None, 1 << 20, ANSWER).await;
    assert_eq!(refusal(served.map(|_| ())), refused);
    let inside = of(&format!(r#", "since": {}"#, T0 + 2));
    let counted = q.count(&inside, None, ANSWER).await.unwrap();
    assert_eq!(counted.count, Some(3));
}

/// The core over one event of each time of `at` with the word `nostr`, collected with the search off, and the index that is
/// on and has built no partition: the rows do not hold their words yet.
async fn unbuilt(at: &[u64]) -> (TempDb, Query) {
    let db = common::database().await;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 1, SHA256('a'), at, SHA256(toString(at)), toFixedString('', 64), [], 'nostr', 5, 'full', {} \
             FROM (SELECT arrayJoin({at:?}) AS at)",
            common::INS,
        ),
    )
    .await;
    common::rebuild(&db, &common::ALL).await;
    index_of(&db, &KindRuns::all()).await;
    let q = common::query(&db).await;
    (db, q)
}

/// Builds the newest partitions of `db` down to that of `at`, and says it as maintain does; gives the time of the build.
async fn build_to(db: &TempDb, at: u64) -> u64 {
    let index = TextIndex::of(db.store()).await.unwrap();
    let mut built = None;
    while built.is_none_or(|from| from > at) {
        let (left, _) = index.left(built).await.unwrap();
        index.build(&left[0].0).await.unwrap();
        built = Some(start_of(&left[0].0));
    }
    let says = json!({ "state": "building", "progress": 41, "from": built, "kinds": [[0, 65_535]], "stop": null });
    maintain_says(db, &says.to_string()).await;
    built.unwrap()
}

// Property: a list of ids tells of the months whose index is not built as every other list does: their rows do not hold
// their words yet, so it is refused before the first month is built, and then it says from when on it read. Source of
// truth: the texts written here, and docs/spec/api.md#search ("Index states").
#[tokio::test]
async fn ids_of_a_month_that_is_not_built() {
    let june = 1_812_000_000;
    let (db, q) = unbuilt(&[T0, june]).await;
    let says = json!({ "state": "building", "progress": 0, "from": null, "kinds": [[0, 65_535]], "stop": null });
    maintain_says(&db, &says.to_string()).await;
    let ids = common::direct(&db, "1").await;
    let f = filter(&json!({ "search": "nostr", "ids": ids }).to_string());
    let refused = refusal(q.events(&f, Newest::OfAnyDate, None, ANSWER).await);
    assert_eq!((refused.status, refused.progress), (503, Some(0)));

    let from = build_to(&db, june).await;
    let page = q.events(&f, Newest::OfAnyDate, None, ANSWER).await;
    let page = page.unwrap();
    assert_eq!(numbers(&page), [june - T0]);
    assert_eq!(page.searched_from, Some(from));
    assert_eq!(refusal(q.count(&f, None, ANSWER).await).status, 503);
}

// Property: from the time of a build on, every event is found, also those dated 2040 and later, whose partition has an
// id below that of each month; and at the end of the build the whole range is. Source of truth: the texts written here,
// and docs/spec/data.md#events (the partitions).
#[tokio::test]
async fn every_event_from_the_time_of_a_build_on_is_found() {
    let (june, year_2041) = (1_812_000_000, 2_240_000_000);
    let (db, q) = unbuilt(&[1_500_000_000, T0, june, year_2041]).await;
    let from = build_to(&db, june).await;
    assert!(T0 < from && from <= june, "{from}");
    let inside = filter(&json!({ "search": "nostr", "since": from }).to_string());
    let counted = q.count(&inside, None, ANSWER).await.unwrap();
    assert_eq!(counted.count, Some(2), "June 2027 and 2041");

    assert_eq!(build_to(&db, 0).await, 0);
    let all = filter(&searches("nostr"));
    let page = q.events(&all, Newest::OfAnyDate, None, ANSWER).await;
    let page = page.unwrap();
    assert_eq!((page.items.unwrap().len(), page.searched_from), (4, None));
    let counted = q.count(&all, None, ANSWER).await.unwrap();
    assert_eq!(counted.count, Some(4));
}

// Property: with search off, or before maintain said anything, a search is refused, and while the index is built it is told
// to wait with the share built, both with no read of an event; with the index ready it is answered. Source of truth:
// docs/spec/api.md#search, the row of maintain written here, and `system.query_log`, as admin.
#[tokio::test]
async fn states() {
    let (db, q) = searching("['nostr']").await;
    let f = filter(&searches("nostr"));
    db.postgres()
        .batch_execute("DELETE FROM role_status")
        .await
        .unwrap();
    let off = refusal(q.events(&f, Newest::OfAnyDate, None, ANSWER).await);
    assert_eq!(
        (off.status, off.kind.as_str()),
        (422, "/docs/problems#search-unavailable")
    );
    maintain_says(&db, "null").await;
    let refused = q.count(&f, None, ANSWER).await;
    assert_eq!(refused.as_ref().err().map(ReadError::exit_code), Some(2));
    assert_eq!(refusal(refused), off);

    maintain_says(
        &db,
        r#"{"state": "building", "progress": 41, "kinds": [[1, 1]], "stop": null}"#,
    )
    .await;
    let building = q.events(&f, Newest::OfAnyDate, None, ANSWER).await;
    assert_eq!(building.as_ref().err().map(ReadError::exit_code), Some(1));
    let building = refusal(building);
    assert_eq!(
        (building.status, building.kind.as_str()),
        (503, "/docs/problems#search-building")
    );
    assert_eq!(building.progress, Some(41));
    assert_eq!(building.retry_after_s, Some(60));
    assert_eq!(statements(&db, 0).await, Vec::<String>::new());

    maintain_says(&db, &ready(&KindRuns::all())).await;
    assert_eq!(
        numbers(&q.events(&f, Newest::OfAnyDate, None, ANSWER).await.unwrap()),
        [1]
    );
}
