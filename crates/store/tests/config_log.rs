//! `config_log`: the row of each collect start (docs/spec/data.md#small-record).
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::url::Network;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::config_log::{Asked, ConfigStart, policy};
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

// Property: a cut reads the last start before the end of its insert day: one in the last ms of the day counts, one in
// the first ms of the next day does not, and before the first start there is none. The kinds that history does not ask
// for are those at `skip` and every ephemeral kind, also one that the file keeps from live. Levels that no build
// writes give no answer. Restricted: the user `reader`, for whom a document is made, reads it. Source of truth: the
// starts as written here, docs/spec/statistics.md#coverage, docs/spec/collect.md#levels.
#[tokio::test]
async fn a_cut_reads_the_start_before_it() {
    const CUT: u16 = 20_796;
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let reader = db.store_as(&db.reader().await).await;
    assert_eq!(reader.asked_at(CUT).await.unwrap(), None);
    let end = i64::from(CUT + 1) * 86_400_000;
    let start = |at_ms: i64, since: u64, levels: serde_json::Value| ConfigStart {
        at_ms,
        config_hash: [0; 32],
        provenance: Provenance::All,
        levels,
        since,
        networks: vec![Network::Clearnet],
    };
    let keeps_live = serde_json::json!({ "default": "full", "7": "skip", "20001": "full" });
    for row in [
        start(end, u64::MAX, serde_json::json!({ "default": "full" })),
        start(end - 1, 1_700_000_000, keeps_live),
        start(end - 2, 0, serde_json::json!({ "default": "full" })),
        start(
            end + 86_400_000,
            0,
            serde_json::json!({ "default": "most" }),
        ),
    ] {
        collect.log_config(&row).await.unwrap();
    }
    let asked = |since, skipped: &[(u16, u16)]| {
        Some(Asked {
            since,
            skipped: skipped.to_vec(),
        })
    };
    let ephemeral = (20_000, 29_999);
    assert_eq!(reader.asked_at(CUT - 1).await.unwrap(), None);
    let first = asked(1_700_000_000, &[(7, 7), ephemeral]);
    assert_eq!(reader.asked_at(CUT).await.unwrap(), first);
    let second = asked(u64::MAX, &[ephemeral]);
    assert_eq!(reader.asked_at(CUT + 1).await.unwrap(), second);
    assert_eq!(reader.asked_at(CUT + 2).await.unwrap(), None);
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
