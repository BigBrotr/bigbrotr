//! `config_log`: the row of each collect start (docs/spec/data.md#small-record).
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::doc::Provenance;
use bigbrotr_store::config_log::ConfigStart;
use bigbrotr_store::testkit::TempDb;

/// The rows of `config_log` by SQL, in the order of time: time ms, hash in hex, provenance word, levels text, since.
async fn rows(db: &TempDb) -> Vec<(i64, String, String, String, u64)> {
    db.clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(at), lower(hex(config_hash)), toString(provenance), levels, since \
             FROM config_log ORDER BY at",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: each call as the ClickHouse user `collect` writes one `config_log` row with the given time, hash,
// provenance, levels and `since`, the largest number too, read back by SQL: two starts give two rows, `all` then `off`. Race: a second start with the
// same time and hash (two starts in one ms) is a row of its own, never merged away. Hostile: levels whose strings hold
// quotes, a backslash, control bytes, a NUL and non-ASCII come back byte for byte as JSON text. Restricted: the user
// `reader` has no INSERT, and its call fails with nothing written.
// Source of truth: the values the test passed, written out here (the hash as hex, the levels as the JSON text that
// serde_json gives), and docs/spec/data.md#small-record (one row per collect start; the `Enum8` words `all`, `off`).
#[tokio::test]
async fn config_log_rows_as_collect() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let first = ConfigStart {
        at_ms: 1_765_000_000_123,
        config_hash: [0xab; 32],
        provenance: Provenance::All,
        levels: serde_json::json!({ "default": "full", "1": "full", "4": "skip" }),
        since: 0,
    };
    let mut hash = [0_u8; 32];
    hash[0] = 1;
    hash[31] = 0xff;
    let second = ConfigStart {
        at_ms: 1_765_000_600_000,
        config_hash: hash,
        provenance: Provenance::Off,
        levels: serde_json::json!({ "default": "meta", "o'k\\\"\u{0}\u{1b}ñ": "lean" }),
        since: u64::MAX,
    };
    collect.log_config(&first).await.unwrap();
    collect.log_config(&second).await.unwrap();
    collect.log_config(&second).await.unwrap();

    let reader = db.store_as(&db.reader().await).await;
    let refused = reader.log_config(&first).await.unwrap_err();
    assert!(refused.to_string().contains("ACCESS_DENIED"), "{refused}");

    let hex = |h: &[u8; 32]| h.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let want = |s: &ConfigStart, word: &str| {
        (
            s.at_ms,
            hex(&s.config_hash),
            word.to_owned(),
            s.levels.to_string(),
            s.since,
        )
    };
    let got = rows(&db).await;
    assert_eq!(
        got,
        [
            want(&first, "all"),
            want(&second, "off"),
            want(&second, "off")
        ]
    );
    assert_eq!(
        got[1].3,
        r#"{"default":"meta","o'k\\\"\u0000\u001bñ":"lean"}"#
    );
    let back: serde_json::Value = serde_json::from_str(&got[1].3).unwrap();
    assert_eq!(back, second.levels);
}
