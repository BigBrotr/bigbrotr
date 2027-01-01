//! The words of a text, as a question and as the index of the engine have them.

#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_query::search::analyzer::v1;
use bigbrotr_store::testkit::TempDb;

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
