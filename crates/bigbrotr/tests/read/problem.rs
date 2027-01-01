//! A failure as a script reads it: the document of `--json` (docs/spec/api.md#errors).

use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::record;
use super::{bigbrotr, config, env, text};

/// The document and the stderr of `event <id> --json`, which exits 1 for an id that the index can hide.
async fn hidden(db: &TempDb) -> (Value, String) {
    let file = config(db, "wait", &["wss://listed.example.net"], None);
    let missing = record::hex_of(9, 9);
    let out = bigbrotr(&["--json", "event", &missing], &env(db, &file).await, "");
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    (serde_json::from_slice(&out.stdout).unwrap(), said)
}

/// Property (`problem::wait_is_in_the_body`): an id that the record can hold while its index is rebuilt exits 1 with
/// `index-incomplete`, and the document says how long to wait and how much of the table is there: 0 before the rebuild
/// starts, then the months done. An id whose body is being stored exits 1 too, with a short wait and no share. Source of
/// truth: docs/spec/api.md#errors, and the state, the position of the rebuild and the open epoch written here with SQL.
#[tokio::test]
async fn wait_is_in_the_body() {
    let db = record::database().await;
    let stored = record::hex_of(9, 9);
    record::pg(
        &db,
        "INSERT INTO open_epoch (epoch, writer) VALUES (1796860800000, 'live')",
    )
    .await;
    let arrival = format!(
        "INSERT INTO by_arrival (epoch, id8, created_at, kind, pk4) \
         VALUES (1796860800000, left(unhex('{stored}'), 8), 1, 1, 'abcd')"
    );
    db.clickhouse().query(&arrival).execute().await.unwrap();
    let (doc, said) = hidden(&db).await;
    assert_eq!(doc["type"], "/docs/problems#index-incomplete");
    assert_eq!(
        json!([doc.get("progress"), doc["retry_after_s"]]),
        json!([null, 5])
    );
    assert!(said.contains("being stored"), "{said}");
    record::pg(&db, "DELETE FROM open_epoch").await;

    record::pg(
        &db,
        "INSERT INTO derived (tbl, done_insert_day, state, since, updated) \
         VALUES ('id_index', 0, 'rebuilding', now(), now())",
    )
    .await;
    let waits = |doc: &Value| {
        assert_eq!(doc["type"], "/docs/problems#index-incomplete");
        assert_eq!(doc["retry_after_s"], 60);
        doc["progress"].clone()
    };
    let (doc, said) = hidden(&db).await;
    assert_eq!(waits(&doc), json!(0));
    assert!(said.contains("\nretry in 1 min\n"), "{said}");
    assert!(said.contains("the id index is being rebuilt"), "{said}");

    record::pg(
        &db,
        "INSERT INTO job (name, state, started, checkpoint) VALUES \
           ('rebuild:id_index', 'done', now(), '{\"progress\": 100}'), \
           ('rebuild:id_index', 'running', now(), '{\"progress\": 62}'), ('rebuild:id_index', 'queued', NULL, NULL)",
    )
    .await;
    let (doc, _) = hidden(&db).await;
    assert_eq!(waits(&doc), json!(62));
}

// Property: a refused field has its right form in its reason, and no way forward that only says so stands under it; the
// document keeps `fix`, as over HTTP. Source of truth: docs/spec/cli.md#rules, the range of a kind.
#[tokio::test]
async fn a_refused_field_says_its_form() {
    let db = record::database().await;
    let file = config(&db, "form", &["wss://listed.example.net"], None);
    let env = env(&db, &file).await;
    let out = bigbrotr(&["query", "--kinds", "70000"], &env, "");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        text(&out.stderr),
        "error: The filter is not valid\nkinds: 70000 is not a kind: a number from 0 to 65535\n"
    );
    let out = bigbrotr(&["--json", "query", "--kinds", "70000"], &env, "");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["fix"], json!(["correct kinds"]));
}
