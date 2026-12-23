//! Text search (docs/spec/api.md#search) on the engines of compose.yaml.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;

use bigbrotr_query::search::analyzer::v1;
use bigbrotr_store::testkit::TempDb;
use common::run;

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
/// the time `n` after `common::T0`.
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
            common::T0,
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
    let ids = ch.query(&sql).bind(common::T0).bind(tokens);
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
            .bind(common::T0)
            .bind(&tokens)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(scan.is_empty(), tokens == ["x"], "{tokens:?}");
        assert_eq!(found(&db, &tokens).await, (true, scan), "{tokens:?}");
    }
}
