//! `config_log`: the row of each collect start (docs/spec/data.md#small-record).
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::url::Network;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::config_log::{ConfigStart, policy};
use bigbrotr_store::coverage::CoverageAt;
use bigbrotr_store::testkit::TempDb;

/// The rows of `config_log` by SQL, in the order of time: time ms, hash in hex, provenance word, levels text, since,
/// networks.
async fn rows(db: &TempDb) -> Vec<(i64, String, String, String, u64, String)> {
    db.clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(at), lower(hex(config_hash)), toString(provenance), levels, since, \
             arrayStringConcat(networks, ' ') FROM config_log ORDER BY at",
        )
        .fetch_all()
        .await
        .unwrap()
}

// Property: each call as the ClickHouse user `collect` writes one `config_log` row with the given time, hash,
// provenance, levels, networks and `since`, the largest number too, read back by SQL: two starts give two rows, `all`
// then `off`. Race: a second start with the same time and hash (two starts in one ms) is a row of its own, never merged
// away. Hostile: levels whose strings hold quotes, a backslash, control bytes, a NUL and non-ASCII come back byte for
// byte as JSON text. Restricted: the user `reader` has no INSERT, and its call fails with nothing written.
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
        networks: vec![Network::Tor, Network::Clearnet],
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
        networks: vec![Network::Clearnet],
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
            s.networks
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(" "),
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

// Property: the coverage of a time rests on the last start at or before its instant: one in the same ms counts, one a ms
// later does not, and before the first start there is none. The kinds that history does not ask for are those at `skip`
// and every ephemeral kind, also one that the file keeps from live. Levels that no build writes give no answer.
// Restricted: the user `reader`, for whom a document is made, reads it. Source of truth: the starts as written here.
#[tokio::test]
async fn the_coverage_rests_on_the_last_start() {
    const AT: u64 = 1_796_860_800_000;
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let reader = db.store_as(&db.reader().await).await;
    // the first second that history asks for at `at_ms`, for each of these kinds
    let asked = async |at_ms: u64| {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_millis(at_ms);
        let at = CoverageAt::read(&reader, (0, u64::MAX), None, now, usize::MAX);
        let at = at.await.unwrap().unwrap();
        [&[][..], &[1], &[7], &[20_001]].map(|kinds| {
            let covered = at.covered((0, u64::MAX), kinds, None);
            covered.map(|covered| covered.since)
        })
    };
    assert_eq!(asked(AT).await, [None; 4]);
    let start = |at_ms: u64, since: u64, levels: serde_json::Value| ConfigStart {
        at_ms: i64::try_from(at_ms).unwrap(),
        config_hash: [0; 32],
        provenance: Provenance::All,
        levels,
        since,
        networks: vec![Network::Clearnet],
    };
    let keeps_live = serde_json::json!({ "default": "full", "7": "skip", "20001": "full" });
    for row in [
        start(AT + 1, u64::MAX, serde_json::json!({ "default": "full" })),
        start(AT, 1_700_000_000, keeps_live),
        start(AT - 1, 5, serde_json::json!({ "default": "full" })),
        start(AT + 2, 0, serde_json::json!({ "default": "most" })),
    ] {
        collect.log_config(&row).await.unwrap();
    }
    assert_eq!(asked(AT - 2).await, [None; 4]);
    assert_eq!(asked(AT - 1).await, [Some(5), Some(5), Some(5), None]);
    let since = Some(1_700_000_000);
    assert_eq!(asked(AT).await, [since, since, None, None]);
    // it asks for nothing of the past
    assert_eq!(asked(AT + 1).await, [None; 4]);
    assert_eq!(asked(AT + 2).await, [None; 4]);
}

// Property: `policy` gives each kind the level of the rule that names it, for each form of a left side, and nothing for
// a text with an unknown level or left side, with no `default`, or that is no object of texts. Source of truth: the
// levels written here, docs/spec/config.md#kinds.
#[test]
fn levels_read_back() {
    let read = policy(
        r#"{"30000-30099":"meta","4":"full","addressable":"skip","default":"lean","encrypted":"meta","replaceable":"full"}"#,
    )
    .unwrap();
    for (kind, level) in [
        (4, Level::Full),
        (1059, Level::Meta),
        (30_099, Level::Meta),
        (30_100, Level::Skip),
        (10_002, Level::Full),
        (1, Level::Lean),
    ] {
        assert_eq!(read.level(Kind(kind)), level, "{kind}");
    }
    for bad in [
        r#"{"default":"most"}"#,
        r#"{"default":"full","some":"full"}"#,
        r#"{"default":"full","9-x":"full"}"#,
        r#"{"7":"full"}"#,
        r#"{"default":7}"#,
        "[]",
        "",
    ] {
        assert!(policy(bad).is_none(), "{bad}");
    }
}
