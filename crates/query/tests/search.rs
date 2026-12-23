//! Text search (docs/spec/api.md#search) on the engines of compose.yaml.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use bigbrotr_core::doc::{CountBasis, EventsDoc, GroupBy, ProblemDoc};
use bigbrotr_query::search::analyzer::v1;
use bigbrotr_query::{Budget, Cursor, Query, ReadError};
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

/// The tokens that the index side gives to the column `content` of `from`, in the order of its column `n`.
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
        "SELECT n, unhex(t) AS content FROM (SELECT ['{}'] AS t) ARRAY JOIN t, arrayEnumerate(t) AS n",
        texts.join("', '")
    );
    let engine = indexed(&db, &from).await;
    assert_eq!(engine.len(), vectors.len());
    for (v, engine) in vectors.iter().zip(engine) {
        assert_eq!(v1::tokens(&v.text), v.tokens, "tokens of {:?}", v.text);
        assert_eq!(engine, v.tokens, "SQL of {:?}", v.text);
    }

    let broken = b"ab\xffcd \xe4\xb8 \xc3e";
    let from = format!("SELECT 1 AS n, unhex('{}') AS content", hex::encode(broken));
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
         AS content FROM numbers(0x110000 / 64) WHERE number NOT BETWEEN 0xD800 / 64 AND 0xDFFF / 64",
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

/// Inserts an event at `full` for each text of `texts`, an SQL array, with its index of the search: the event `n` is at
/// the time `n` after `T0`.
async fn events(db: &TempDb, texts: &str) {
    run(
        db,
        "ALTER TABLE events RESET SETTING exclude_materialize_skip_indexes_on_merge",
    )
    .await;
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
    let cond = "hasAllTokens(content, ?)";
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
        plan.iter().any(|l| l.trim() == "Name: content_text"),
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

/// The core over the events of `texts`, as `events` writes them, with the index ready.
async fn searching(texts: &str) -> (TempDb, Query) {
    let db = common::database().await;
    events(&db, texts).await;
    maintain_says(&db, r#"{"state": "ready", "progress": 100, "stop": null}"#).await;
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

/// A search, its answer by the number of each event and `phrase` of it, and the number of its terms.
type Case = (&'static str, &'static [(u64, bool)], u32);

/// The number that `events` gave to each item of a page.
fn numbers(page: &EventsDoc) -> Vec<u64> {
    let items = page.items.as_ref().unwrap();
    items.iter().map(|i| i.event.created_at - T0).collect()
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
// a URL is not; the answer has the whole match first, then the phrases, then the others, each with `match`, and `matching`
// counts the events that pass the phrases; a query with no token is refused. Source of truth: docs/spec/api.md#search, applied
// by hand to seven texts.
#[tokio::test]
async fn grammar() {
    let (_db, q) = searching(&array(&[
        "Nostr relays are fast",
        "fast relays for Nostr",
        "e-mail me",
        "mail e",
        "NOSTR!",
        "relays",
        "see https://nostr.example",
    ]))
    .await;
    let cases: &[Case] = &[
        ("nostr relays", &[(1, true), (2, false)], 2),
        ("nostr relays nostr", &[(2, false), (1, false)], 2),
        (r#""nostr relays""#, &[(1, true)], 2),
        (r#""relays nostr""#, &[], 2),
        (r#""fast relays" nostr"#, &[(2, false)], 3),
        (r#""fast relays"#, &[(2, true), (1, false)], 2),
        ("e-mail", &[(3, true)], 2),
        ("e mail", &[(3, true), (4, false)], 2),
        (
            "language:en nostr",
            &[(5, true), (7, true), (2, true), (1, true)],
            1,
        ),
        ("https://nostr.example", &[(7, true)], 3),
        ("nothing", &[], 1),
    ];
    for (text, matches, terms) in cases {
        let f = filter(&searches(text));
        let page = q.events(&f, None, ANSWER).await.unwrap();
        let found: Vec<u64> = matches.iter().map(|(n, _)| *n).collect();
        assert_eq!(numbers(&page), found, "{text}");
        assert_eq!(page.matching, Some(count(&found)), "{text}");
        assert_eq!(page.page.plan, "search");
        assert_eq!(page.page.next, None);
        for (item, (_, phrase)) in page.items.unwrap().iter().zip(*matches) {
            let matched = item.matched.unwrap();
            assert_eq!((matched.phrase, matched.terms), (*phrase, *terms), "{text}");
        }
        let counted = q.count(&f, None, ANSWER).await.unwrap();
        assert_eq!(counted.count, Some(count(&found)), "{text}");
    }
    for text in ["", "  ", "\"\"", "!!! —", "language:en"] {
        let refused = refusal(q.events(&filter(&searches(text)), None, ANSWER).await);
        assert_eq!(refused.status, 422, "{text}");
        assert_eq!(refused.kind, "/docs/problems#search-unavailable", "{text}");
        assert!(refused.detail.contains("gives no token"), "{refused:?}");
    }
}

// Property: a word of Chinese characters is found where they stand together, not where a sign or a space is between them,
// and an emoji with a skin tone or a variation selector by the emoji alone. Source of truth: docs/spec/api.md#search.
#[tokio::test]
async fn cjk_phrase() {
    let (_db, q) = searching(&array(&[
        "我爱比特币",
        "比特 币",
        "比特，币",
        "good 🤙🏽 vibes",
        "🤙\u{fe0f}",
        "👍",
    ]))
    .await;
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
        let page = q.events(&f, None, ANSWER).await.unwrap();
        assert_eq!(numbers(&page), found, "{text}");
        assert_eq!(page.matching, Some(count(found)), "{text}");
    }
}

// Property: among 10,000 candidates the best match is first though it is the oldest; the pages follow each other in the
// order of the ranking, with ties at one second by id, and each says how many match; an event whose content a later row
// took away is none, though its old row is still there. Source of truth: the ranking of docs/spec/api.md#search, computed
// here from the numbers of the fixture.
#[tokio::test]
async fn rank_full_candidates() {
    let (db, q) = searching("['nothing']").await;
    run(&db, "SYSTEM STOP MERGES events").await;
    // two events a second; the event 0 has a second of its own, the oldest
    let text = "multiIf(n = 0 OR n = 10000, 'alpha beta', n % 100 = 0, 'the alpha beta', 'beta and alpha')";
    let at = format!("{T0} + 100 + intDiv(n + 1, 2)");
    for (rows, level, content, lowered) in [
        ("numbers(10001)", "full", text, 0),
        ("numbers(10000, 1)", "lean", "''", 1),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins, lowered) \
                 SETTINGS exclude_materialize_skip_indexes_on_insert = '' \
                 SELECT 1, SHA256('a'), {at}, SHA256(concat('n', toString(n))), toFixedString('', 64), [], {content}, 10, \
                 '{level}', {}, {lowered} FROM (SELECT number AS n FROM {rows})",
                common::INS
            ),
        )
        .await;
    }
    let ids: Vec<(u64, String)> = db
        .clickhouse()
        .query(
            "SELECT number, lower(hex(SHA256(concat('n', toString(number))))) FROM numbers(10000)",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut ranked: Vec<(u8, std::cmp::Reverse<u64>, String)> = ids
        .into_iter()
        .map(|(n, id)| {
            let place = match n {
                0 => 0,
                n if n % 100 == 0 => 1,
                _ => 2,
            };
            (place, std::cmp::Reverse(n.div_ceil(2)), id)
        })
        .collect();
    ranked.sort();
    let ranked: Vec<&str> = ranked.iter().map(|r| r.2.as_str()).collect();

    let ten = filter(r#"{"search": "alpha beta", "limit": 10}"#);
    let page = q.events(&ten, None, ANSWER).await.unwrap();
    assert_eq!(page.items.as_ref().unwrap()[0].event.created_at, T0 + 100);
    let mut got = common::ids_of(&page);
    let mut next = page.page.next;
    let long = filter(r#"{"search": "alpha beta", "limit": 480}"#);
    while got.len() < 970 {
        let cursor = Cursor::parse(&next.unwrap()).unwrap();
        let page = q.events(&long, Some(&cursor), ANSWER).await.unwrap();
        assert_eq!((page.matching, page.read_to), (Some(10_000), None));
        got.extend(common::ids_of(&page));
        next = page.page.next;
    }
    assert_eq!(got, ranked[..970]);
}

// Property: where the marks of a page of a search do not fit its budget, the page ends after the first items whose marks
// do, and the pages together are the whole ranking, each item once with its marks. Source of truth: the same search under
// a budget that fits it.
#[tokio::test]
async fn search_marks_inside_the_budget() {
    let texts = "arrayMap(n -> if(n % 3 = 0, 'gm', 'gm all'), range(60))";
    let (db, q) = searching(texts).await;
    // a request for each second event among 800,000 others
    for sql in [
        "INSERT INTO deletion SELECT 'e', unhex(hex(id)), pubkey, '', created_at FROM events WHERE created_at % 2 = 0",
        "INSERT INTO deletion SELECT 'e', SHA256(toString(number)), SHA256('b'), '', 5 FROM numbers(800000)",
    ] {
        run(&db, sql).await;
    }
    run(&db, "OPTIMIZE TABLE deletion FINAL").await;
    let f = filter(r#"{"search": "gm", "limit": 60}"#);
    let whole = q.events(&f, None, ANSWER).await.unwrap();
    assert_eq!(whole.page.next, None);
    let whole = whole.items.unwrap();
    assert_eq!(whole.len(), 60);

    let small = Budget {
        max_rows_to_read: 100_000,
        ..ANSWER
    };
    let (mut got, mut after) = (Vec::new(), None);
    loop {
        let page = q.events(&f, after.as_ref(), small).await.unwrap();
        assert_eq!((page.matching, page.read_to), (Some(60), None));
        let items = page.items.unwrap();
        assert!((1..60).contains(&items.len()), "{}", items.len());
        got.extend(items);
        let Some(next) = page.page.next else { break };
        after = Some(Cursor::parse(&next).unwrap());
    }
    assert_eq!(got, whole);
}

// Property: every other field of the filter narrows a search, a relay and a coordinate too, and the ids that no event has
// are `not_found`; the count of a search has its groups. Source of truth: the rows written here.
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
    let a1 = common::A1;
    let (id1, id9) = ("01".repeat(32), "09".repeat(32));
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
        let page = q.events(&f, None, ANSWER).await.unwrap();
        assert_eq!(numbers(&page), found, "{fields}");
        let matching = if f.limit == 0 { 4 } else { count(&found) };
        assert_eq!(page.matching, Some(matching), "{fields}");
        let absent = (!f.ids.is_empty()).then(|| vec![id9.clone()]);
        let absent = absent.or((!f.coordinates.is_empty()).then(Vec::new));
        assert_eq!(page.not_found, absent, "{fields}");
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
        let counted = q.count(&f, Some(by), ANSWER).await.unwrap();
        let sum = items.as_array().unwrap().iter();
        let sum = sum.map(|i| i["count"].as_u64().unwrap()).sum();
        assert_eq!(counted.count, Some(sum), "{fields} {by:?}");
        assert_eq!(counted.basis, CountBasis::DistinctIds);
        assert_eq!(counted.plan, "search");
        let got = serde_json::to_value(counted.items).unwrap();
        assert_eq!(got, items, "{fields} {by:?}");
    }
    let refused = refusal(
        q.events(
            &filter(r#"{"search": "gm", "sort": "arrived_ms"}"#),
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

// Property: a search that must read more rows than the caller may rank is refused, with their number and the cap,
// before any ranking; another field that leaves fewer lets the search run; an operator may rank 25,000. Source of truth:
// docs/spec/api.md#search and `system.query_log`, as admin.
#[tokio::test]
async fn refusal_over_budget() {
    let (db, q) =
        searching("arrayMap(i -> if(i < 10001, 'common some', 'common'), range(25001))").await;
    let anonymous = Budget {
        max_candidates: 10_000,
        ..ANSWER
    };
    for (text, budget, candidates) in [("some", anonymous, 10_001), ("common", ANSWER, 25_001)] {
        let refused = refusal(q.events(&filter(&searches(text)), None, budget).await);
        assert_eq!(refused.status, 422);
        assert_eq!(refused.kind, "/docs/problems#query-too-broad");
        let estimate = refused.estimate.unwrap();
        assert_eq!(estimate.candidates, Some(candidates), "{text}");
        assert_eq!(estimate.plan, "search");
        let cap = refused.budget.unwrap().max_candidates;
        assert_eq!(cap, Some(budget.max_candidates));
        assert_eq!(refused.fix[0], "add a word to search");
    }
    let ran = statements(&db, 2).await;
    assert_eq!(ran.len(), 2, "{ran:?}");
    assert!(
        ran.iter().all(|sql| sql.starts_with("SELECT count() FROM")),
        "{ran:?}"
    );

    assert_eq!(
        q.count(&filter(r#"{"search": "some"}"#), None, ANSWER)
            .await
            .unwrap()
            .count,
        Some(10_001)
    );
    let f = format!(
        r#"{{"search": "common", "since": {}, "limit": 1}}"#,
        T0 + 15_002
    );
    let page = q.events(&filter(&f), None, anonymous).await.unwrap();
    assert_eq!(page.matching, Some(10_000));
    // the count of the other fields does not fit: what is known is the count of the words
    let few = Budget {
        max_rows_to_read: 1_000,
        ..anonymous
    };
    let refused = refusal(q.events(&filter(&f), None, few).await);
    assert_eq!(refused.estimate.unwrap().candidates, Some(25_001));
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
    let off = refusal(q.events(&f, None, ANSWER).await);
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
        r#"{"state": "building", "progress": 41, "stop": null}"#,
    )
    .await;
    let building = q.events(&f, None, ANSWER).await;
    assert_eq!(building.as_ref().err().map(ReadError::exit_code), Some(1));
    let building = refusal(building);
    assert_eq!(
        (building.status, building.kind.as_str()),
        (503, "/docs/problems#search-building")
    );
    assert_eq!(building.progress, Some(41));
    assert_eq!(building.retry_after_s, Some(60));
    assert_eq!(statements(&db, 0).await, Vec::<String>::new());

    maintain_says(&db, r#"{"state": "ready", "progress": 100, "stop": null}"#).await;
    assert_eq!(numbers(&q.events(&f, None, ANSWER).await.unwrap()), [1]);
}
