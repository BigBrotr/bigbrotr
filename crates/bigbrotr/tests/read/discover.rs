//! `bigbrotr relay discover` (docs/spec/cli.md#census, docs/spec/census.md#sources) as a process.

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::record::{DAY, now_ms, pg};
use super::{bigbrotr, config, env, problem, text};

/// The rows of `candidate` and `job`, whole.
async fn rows(db: &TempDb) -> (i64, String) {
    let row = db
        .postgres()
        .query_one(
            "SELECT (SELECT count(*) FROM candidate), concat( \
               (SELECT string_agg(c::text, ';' ORDER BY url) FROM candidate AS c), '|', \
               (SELECT string_agg(j::text, ';' ORDER BY id) FROM job AS j))",
            &[],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

/// An event with the id 32 × `byte` that arrived today; `tags` is a SQL expression.
async fn event(db: &TempDb, byte: u8, kind: u16, tags: &str, content: &str) {
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT {kind}, unhex(repeat('ee', 32)), 1600000000, unhex(repeat('{byte:02x}', 32)), \
               unhex(repeat('00', 64)), {tags}, ?, length(?), 'full', {}",
            now_ms() / DAY
        ))
        .bind(content)
        .bind(content)
        .execute()
        .await
        .unwrap();
}

// Property: `relay discover --dry-run --since 24h` prints each source with its events and URLs, the rejections by reason,
// the event over its cap, the host over its cap with the URLs dropped, the URLs known already and the new candidates per
// network, exits 0, and leaves every row of `candidate` and `job` as it was; `--json` holds the same counts. The same
// pass without `--dry-run` writes these candidates and no position; while another pass writes, it exits 1 with the
// problem `busy` and `--dry-run` still answers. An import that a person stopped, its row `running` and its lock free,
// changes none of it. Source of truth: docs/spec/census.md#sources and #url-rules; the fixture counted by hand, and the
// rows read here.
#[tokio::test]
async fn discover() {
    let db = TempDb::new().await;
    pg(
        &db,
        "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
         VALUES ('wss://known.example.com', 'clearnet', now(), 'operator', now(), 'waiting'); \
         INSERT INTO job (name, state) VALUES ('discover:event', 'done'), ('import:1', 'running')",
    )
    .await;
    // Five URLs: one known, one on I2P, three refused.
    let tags = "[['r', 'wss://known.example.com'], ['r', concat('ws://', repeat('a', 52), '.b32.i2p')], \
        ['r', 'https://site.example.com'], ['r', 'wss://user:pw@h.example.com'], ['r', 'mailto:x']]";
    event(&db, 1, 10_002, tags, "").await;
    // 101 URLs of which 100 count, 60 of them paths of one host.
    let tags = "arrayMap(i -> ['r', if(i < 60, concat('wss://many.example.net/p', toString(i)), \
        concat('wss://h', toString(i), '.example.org'))], range(101))";
    event(&db, 2, 10_002, tags, "").await;
    let map = r#"{"wss://contact.example.com":{"read":true}}"#;
    event(&db, 3, 3, "[]", map).await;
    event(
        &db,
        4,
        30_166,
        "[['d', 'wss://monitored.example.com/']]",
        "",
    )
    .await;
    event(&db, 5, 1, "[['e', 'aa', 'wss://hint.example.com']]", "hi").await;
    let file = config(&db, "discover", &["wss://listed.example.net"], None);
    let env = env(&db, &file).await;
    let before = rows(&db).await;

    let dry = ["relay", "discover", "--dry-run", "--since", "24h"];
    let out = bigbrotr(&dry, &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    assert!(
        shown.starts_with("answer\t94 new relay URLs in the events that arrived ")
            && shown.contains(" UTC. Nothing was written: dry run.\n"),
        "{shown}"
    );
    let lines: Vec<String> = shown
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    // The links are read in the tags of every kind but 10002 and 30166: the kind 3 and the kind 1.
    // 108 different URLs, 3 refused: 105 = 1 known + 10 over the cap of their host + 94 new.
    assert_eq!(
        lines,
        [
            "source events read urls found distinct",
            "nip65 (10002) 2 105 105",
            "kind 3 content 1 1 1",
            "nip66 (30166) 1 1 1",
            "links in tags 2 1 1",
            "after URL rules v1 105",
            "rejected 3",
            "bad scheme 2 · userinfo 1",
            "capped per event 1 event (kept the first 100 URLs)",
            "capped per host 1 host, 10 URLs dropped",
            "many.example.net 10",
            "already known 1",
            "new candidates 94",
            "clearnet 93 · tor 0 · i2p 1 · loki 0",
        ],
        "{shown}"
    );
    assert_eq!(rows(&db).await, before);

    let as_json = [&["--json"][..], &dry].concat();
    let out = bigbrotr(&as_json, &env, "");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["format"], "bigbrotr.relay.discover/1");
    assert_eq!(
        json!([
            doc["written"],
            doc["accepted"],
            doc["capped_events"],
            doc["capped_urls"],
            doc["known"]
        ]),
        json!([false, 105, 1, 10, 1])
    );
    assert_eq!(
        doc["rejected"],
        json!([{"reason": "bad-scheme", "urls": 2}, {"reason": "userinfo", "urls": 1}])
    );

    let store = db.store_as("census").await;
    let other = store.discovery().await.unwrap().unwrap();
    let write = ["--json", "relay", "discover", "--since", "24h"];
    let out = bigbrotr(&write, &env, "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(problem(&out), "/docs/problems#busy");
    assert_eq!(bigbrotr(&dry, &env, "").status.code(), Some(0));
    assert_eq!(rows(&db).await, before);
    other.close().await.unwrap();

    let out = bigbrotr(&write, &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["written"], true);
    let (candidates, after) = rows(&db).await;
    assert_eq!(candidates, 1 + 94);
    let jobs = |rows: &str| rows.split_once('|').unwrap().1.to_owned();
    assert_eq!(jobs(&after), jobs(&before.1));
}
