//! `bigbrotr sql` (docs/spec/cli.md#sql): one statement as `reader`, on the engines of compose.yaml, parsed as the
//! binary parses it (`StoreCmd` flattened into its tree) and run through `StoreCmd::run`. In a test database the views
//! of `bb` are `<db>.bb_<name>` (docs/spec/code.md#isolation), so the statements name `bb_event`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bigbrotr_store::sql::{self, Body, Estimate, Rows, SqlAnswer, Written, in_order, is_over};
use bigbrotr_store::testkit::{TempDb, fresh_name};
use bigbrotr_store::{Error, Report, StoreCmd};
use clap::Parser;
use serde_json::{Value, json};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: StoreCmd,
}

/// A new empty folder of this test under the target folder, never /tmp.
fn folder() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A folder of secret files with `ch_reader` = `text`, mode `mode`.
fn secret_folder(text: &str, mode: u32) -> PathBuf {
    let dir = folder();
    let file = dir.join("ch_reader");
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    dir
}

/// The secret folder of the reader of the test engines: a migration gives `reader` the password of the engine URL.
fn reader_secrets(db: &TempDb) -> PathBuf {
    secret_folder(&format!("{}\n", db.clickhouse_password()), 0o600)
}

/// The user `canon_loader` of docs/spec/security.md#secrets, which the dictionary `canon` logs in as: an installation has it
/// from the generated `deploy/clickhouse/users.d`, and the shared test engine has no such file. The plan of a statement on
/// `bb_sighting` loads the dictionary, also where the relay map is empty, as in these tests.
async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

/// `bigbrotr sql <args>` as the binary parses it, run with the secret files of `secrets`.
async fn sql(db: &TempDb, secrets: &Path, args: &[&str]) -> Result<SqlAnswer, Error> {
    let mut cmd = Cli::try_parse_from(
        ["bigbrotr", "sql"]
            .iter()
            .copied()
            .chain(args.iter().copied()),
    )
    .unwrap()
    .cmd;
    let StoreCmd::Sql(args) = &mut cmd else {
        panic!("not sql: {cmd:?}");
    };
    args.secrets = secrets.to_owned();
    match cmd.run(db.store()).await {
        Ok(Report::Sql(answer)) => Ok(answer),
        Ok(other) => panic!("{other:?}"),
        Err(e) => Err(e),
    }
}

fn rows_of(answer: SqlAnswer) -> Rows {
    match answer.body {
        Body::Rows(rows) => *rows,
        other => panic!("{other:?}"),
    }
}

fn written(answer: SqlAnswer) -> Written {
    match answer.body {
        Body::Written(w) => w,
        other => panic!("{other:?}"),
    }
}

/// What `sql --dry-run <statement>` gives.
async fn dry_run(db: &TempDb, secrets: &Path, statement: &str) -> Estimate {
    match sql(db, secrets, &["--dry-run", statement])
        .await
        .unwrap()
        .body
    {
        Body::Estimate(e) => e,
        other => panic!("{other:?}"),
    }
}

/// `n` events of 5 kinds and 7 authors, one every 200 s from 2027-01-01, and a sighting of each, written as admin: more
/// granules than one, in more months than one when `n` is over 13,000.
async fn scanned(db: &TempDb, n: u64) {
    for insert in [
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT number % 5, unhex(repeat(hex(toUInt8(number % 7)), 32)), 1798761600 + number * 200, \
                SHA256(toString(number)), unhex(repeat('ab', 64)), [], '', 13, 'full', 20819 FROM numbers(?)",
        "INSERT INTO sightings (created_at, id, relay, method, src, kind, first_seen, ins) \
         SELECT 1798761600 + number * 200, SHA256(toString(number)), 1, 'live', 0, number % 5, \
                fromUnixTimestamp64Milli(toInt64(1798761600000 + number * 200000)), 20819 FROM numbers(?)",
    ] {
        db.clickhouse()
            .query(insert)
            .bind(n)
            .execute()
            .await
            .unwrap();
    }
}

/// The `--json` text of the rows, as `Rows::document` hands it on.
async fn document(rows: &mut Rows) -> String {
    let mut text = String::new();
    rows.document(|part| {
        text.push_str(part);
        Ok(())
    })
    .await
    .unwrap()
    .unwrap();
    text
}

/// The items of the `--json` document of `sql <args>`.
async fn items(db: &TempDb, secrets: &Path, args: &[&str]) -> Value {
    let text = document(&mut rows_of(sql(db, secrets, args).await.unwrap())).await;
    serde_json::from_str::<Value>(&text).unwrap()["items"].take()
}

/// The `bb_event` rows of the fixture events of `rows`: each `(id byte, kind, created_at, level, content)`, written
/// as admin into `events`. The id and the key are 32 times their byte, so the hex of each is known here.
async fn events(db: &TempDb, rows: &[(u8, u16, u64, &str, &str)]) {
    for (b, kind, created_at, level, content) in rows {
        db.clickhouse()
            .query(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 VALUES (?, unhex(repeat(?, 32)), ?, unhex(repeat(?, 32)), unhex(repeat('ab', 64)), [['t', 'x']], ?, \
                 length(?), ?, 20000)",
            )
            .bind(*kind)
            .bind(format!("{b:02x}"))
            .bind(*created_at)
            .bind(format!("{b:02x}"))
            .bind(*content)
            .bind(*content)
            .bind(*level)
            .execute()
            .await
            .unwrap();
    }
}

fn exit_and_text(e: &Error) -> (u8, String) {
    let fix = match e {
        Error::SqlFailed { fix, .. } | Error::SqlRefused { fix, .. } => fix.clone(),
        _ => String::new(),
    };
    (e.exit_code(), format!("{e} · {fix}"))
}

// Property: a statement over a limit of `bb_reader` and a write each fail with the ClickHouse error as the engine gave
// it (the write: no INSERT grant), exit 1, and write nothing; `SET max_execution_time = 3600` is accepted, and a
// statement may raise the time to 3600 s; a timeout carries the hint. Restricted: the statement runs as `reader`, never
// as the user of the URL (admin here), so it cannot read `system.users`; a `ch_reader` file that breaks the file rules,
// or holds another password, exits 2 and runs nothing. Source of truth: docs/spec/cli.md#sql ("fails with the
// ClickHouse error and exit 1"), the profile of docs/spec/api.md#sql-limits (max_memory_usage 4000000000 CONST,
// max_execution_time MAX 3600, readonly = 2, the grants SELECT only, the hint text), the error names of ClickHouse
// (SETTING_CONSTRAINT_VIOLATION, TIMEOUT_EXCEEDED, ACCESS_DENIED, AUTHENTICATION_FAILED) and the file rules of
// docs/spec/security.md#secrets.
#[tokio::test]
async fn reader_limits_hold() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);

    assert_eq!(
        items(&db, &secrets, &["SELECT currentUser() AS u"]).await,
        json!([{ "u": "reader" }])
    );

    let memory = sql(
        &db,
        &secrets,
        &["SELECT 1 SETTINGS max_memory_usage = 8000000000"],
    )
    .await
    .unwrap_err();
    let (exit, text) = exit_and_text(&memory);
    assert_eq!(exit, 1, "{text}");
    assert!(
        text.contains("(SETTING_CONSTRAINT_VIOLATION)") && text.contains("max_memory_usage"),
        "{text}"
    );

    let before: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    let insert = sql(
        &db,
        &secrets,
        &["INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
           VALUES (1, '', 1, '', '', [], '', 0, 'full', 1)"],
    )
    .await
    .unwrap_err();
    let (exit, text) = exit_and_text(&insert);
    assert_eq!(exit, 1, "{text}");
    assert!(
        text.contains("(ACCESS_DENIED)") && text.contains("grant INSERT"),
        "{text}"
    );
    let after: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((before, after), (0, 0));

    assert_eq!(
        items(&db, &secrets, &["SET max_execution_time = 3600"]).await,
        json!([])
    );
    assert_eq!(
        items(
            &db,
            &secrets,
            &["SELECT getSetting('max_execution_time') AS t SETTINGS max_execution_time = 3600"]
        )
        .await,
        json!([{ "t": 3600 }])
    );
    // MAX 3600: one second more is refused by the profile.
    let over = sql(
        &db,
        &secrets,
        &["SELECT 1 SETTINGS max_execution_time = 3601"],
    )
    .await
    .unwrap_err();
    assert_eq!(exit_and_text(&over).0, 1);

    let slow = sql(
        &db,
        &secrets,
        &["SELECT count() FROM numbers(1000000000000) SETTINGS max_execution_time = 1"],
    )
    .await
    .unwrap_err();
    let (exit, text) = exit_and_text(&slow);
    assert_eq!(exit, 1, "{text}");
    assert!(text.contains("(TIMEOUT_EXCEEDED)"), "{text}");
    assert!(
        text.ends_with(&format!(" · {}", sql::TIMEOUT_HINT)),
        "{text}"
    );

    let users = sql(&db, &secrets, &["SELECT name FROM system.users"])
        .await
        .unwrap_err();
    let (exit, text) = exit_and_text(&users);
    assert_eq!(exit, 1, "{text}");
    assert!(text.contains("(ACCESS_DENIED)"), "{text}");

    // The secret file: the rules of the loader, then a password that ClickHouse refuses. No byte of the file is in
    // the text.
    let marker = "s3cret-marker-1769";
    for (dir, rule) in [
        (secret_folder(&format!("{marker}\n"), 0o644), "mode 0644"),
        (folder(), "missing"),
        (secret_folder("a\nb\n", 0o600), "more than one line"),
        (
            secret_folder(&format!("{marker}\n"), 0o600),
            "(AUTHENTICATION_FAILED)",
        ),
    ] {
        let refused = sql(&db, &dir, &["SELECT 1"]).await.unwrap_err();
        let (exit, text) = exit_and_text(&refused);
        assert_eq!(exit, 2, "{text}");
        assert!(text.contains(rule), "{rule}: {text}");
        assert!(!text.contains(marker), "{text}");
    }
}

// Property: `--json` of a 3-row statement is the document {"format":"bigbrotr.sql/1","ok":true,"items":[3 objects],
// "next":null} and nothing more, each object with the columns as keys in the order of the statement; the objects of
// JSONL are the same 3. `reader` reads the oracle ids from `bb.event`, as hex. The line above the table names the user,
// the address of the URL, the profile and W of collect. Hostile: a content with a quote, a backslash, a line end, a
// control byte and non-ASCII comes back as written, in ASCII JSON; a NULL is JSON null; a `?` in a literal is no
// parameter; a FORMAT clause is refused, never read as rows. Source of truth: the fixture values written here (the id
// is 32 times its byte), docs/spec/cli.md#sql and #json-contract, the batch row written here.
#[tokio::test]
async fn document_form() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let hostile = "say \"hi\"\\\n\u{7}é?";
    events(
        &db,
        &[
            (0x01, 1, 1_797_000_000, "full", hostile),
            (0x02, 7, 1_797_000_001, "lean", "dropped"),
            (0x03, 1, 1_797_000_002, "full", "plain"),
        ],
    )
    .await;
    db.postgres()
        .batch_execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
             VALUES (1, 'live', to_timestamp(1797000000.123), 20000, 3, 5)",
        )
        .await
        .unwrap();
    let statement = "SELECT kind, id, content, '?' AS q FROM bb_event ORDER BY id";
    let answer = sql(&db, &secrets, &[statement]).await.unwrap();
    let c = &answer.connection;
    let address = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
    let address = address
        .rsplit_once('@')
        .map_or(address.as_str(), |(_, a)| a);
    assert_eq!(
        (c.user, c.address.as_str(), c.profile, c.data_as_of_ms),
        (
            "reader",
            address.trim_end_matches('/'),
            "bb_reader",
            Some(1_797_000_000_123)
        )
    );
    let mut rows = rows_of(answer);
    assert_eq!(rows.summary().result_rows, Some(3));
    assert!(rows.columns()[0].is_number() && !rows.columns()[1].is_number());
    let text = document(&mut rows).await;
    let item = |kind: u16, b: &str, content: &str| {
        format!(
            "{{\"kind\":{kind},\"id\":\"{}\",\"content\":{content},\"q\":\"?\"}}",
            b.repeat(32)
        )
    };
    let objects = [
        item(1, "01", r#""say \"hi\"\\\n\u0007\u00e9?""#),
        item(7, "02", "null"),
        item(1, "03", r#""plain""#),
    ];
    assert_eq!(
        text,
        format!(
            "{{\"format\":\"bigbrotr.sql/1\",\"ok\":true,\"items\":[{}],\"next\":null}}\n",
            objects.join(",")
        )
    );
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["items"][0]["content"],
        hostile
    );
    let mut lines = String::new();
    rows_of(sql(&db, &secrets, &[statement]).await.unwrap())
        .json_lines(|part| {
            lines.push_str(part);
            Ok(())
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lines, format!("{}\n", objects.join("\n")));

    let refused = sql(&db, &secrets, &["SELECT 1 AS x FORMAT CSV"])
        .await
        .unwrap_err();
    let (exit, text) = exit_and_text(&refused);
    assert_eq!(exit, 2, "{text}");
    assert!(text.contains("FORMAT"), "{text}");
}

/// The committed schema of `bigbrotr.sql/1`, settled at v0.3.
fn committed_schema() -> Value {
    let path = format!("{}/schemas/sql-1.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The object schema that `node` of `root` stands for: through a `$ref` and the branches of an `anyOf`.
fn object_schema<'a>(root: &'a Value, node: &'a Value) -> Option<&'a Value> {
    if let Some(r) = node.get("$ref").and_then(Value::as_str) {
        return object_schema(root, root.pointer(r.trim_start_matches('#'))?);
    }
    if node.get("properties").is_some() {
        return Some(node);
    }
    node.get("anyOf")?
        .as_array()?
        .iter()
        .find_map(|n| object_schema(root, n))
}

/// The keys of the object `value` that break the object schema `node`: a key that is not one of its `properties`, a
/// key of its `required` that is missing; an object under a key, or in the array under it, is held to the schema of
/// that key.
fn key_errors(root: &Value, node: &Value, value: &Value, at: &str) -> Vec<String> {
    let object = value.as_object().unwrap();
    let mut errors: Vec<String> = node["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|key| !object.contains_key(*key))
        .map(|key| format!("{at}{key}: required and missing"))
        .collect();
    for (key, v) in object {
        match node["properties"].get(key) {
            None => errors.push(format!("{at}{key}: not in the schema")),
            Some(sub) => {
                let of_each = sub.get("items").unwrap_or(sub);
                let objects = v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice);
                for object in objects.iter().filter(|o| o.is_object()) {
                    if let Some(inner) = object_schema(root, of_each) {
                        errors.extend(key_errors(root, inner, object, &format!("{at}{key}.")));
                    }
                }
            }
        }
    }
    errors
}

/// The keys of the `--json` text `text` that break the committed schema `schema`, and whether `format` and `ok` are not
/// its first two keys (docs/spec/cli.md#json-contract).
fn document_errors(schema: &Value, text: &str) -> Vec<String> {
    let mut errors = key_errors(schema, schema, &serde_json::from_str(text).unwrap(), "");
    if !text.starts_with("{\"format\":\"bigbrotr.sql/1\",\"ok\":") {
        errors.push("format and ok are not the first two keys".into());
    }
    errors
}

// Property: the committed schema of `bigbrotr.sql/1` requires the four keys of every document, each with its JSON
// type: `format` (its one value `bigbrotr.sql/1`), `ok`, `items` (an array of objects) and `next` (`null`). Source of
// truth: the keys listed here by hand from docs/spec/cli.md#sql (`{"format", "ok", "items", "next": null}`) and from
// the held-out tests/acceptance/v0.3-install.sh (`.format == "bigbrotr.sql/1"`, `.items[0]` an object); the schema is
// the committed file crates/store/schemas/sql-1.json.
#[test]
fn schema_holds_the_read_keys() {
    let schema = committed_schema();
    let keys = bigbrotr_core::doc::keys(&schema);
    let read = [
        ("format", "string"),
        ("ok", "boolean"),
        ("items", "array"),
        ("items[]", "object"),
        ("next", "null|string"),
    ];
    for (key, types) in read {
        assert_eq!(keys.get(key).map(String::as_str), Some(types), "{key}");
    }
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(required, ["format", "ok", "items", "next"]);
    let format = schema["properties"]["format"]["$ref"].as_str().unwrap();
    assert_eq!(
        schema.pointer(format.trim_start_matches('#')).unwrap()["enum"],
        json!(["bigbrotr.sql/1"])
    );
}

// Property: the `--json` documents of a 3-row statement, of a statement with no row, of `--out x.parquet` and of
// `--dry-run` each have only keys of the `properties` of the committed schema and every key of its `required`, `format`
// first and then `ok`, and the objects under them the keys of their own schemas; together they use every property.
// Hostile: a planted key, a missing `next`, an `out` without `bytes`, a table of an `estimate` without `marks` and `ok`
// before `format` are each found, so the check is not empty. Restricted: the statements run as `reader`. Source of
// truth: crates/store/schemas/sql-1.json (committed) and docs/spec/cli.md#json-contract ("format" first and then "ok");
// the documents of `--out` and of `--dry-run` are the ones that the CLI prints, `SqlDoc::written` and
// `SqlDoc::estimated`.
#[tokio::test]
async fn document_keys_are_the_schema() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let schema = committed_schema();
    let three = "SELECT number AS n, toString(number) AS s FROM numbers(3)";
    let none = "SELECT number AS n FROM numbers(3) WHERE n > 5";
    let path = folder().join("x.parquet");
    let mut documents = Vec::new();
    for statement in [three, none] {
        documents.push(
            document(&mut rows_of(
                sql(&db, &secrets, &[statement]).await.unwrap(),
            ))
            .await,
        );
    }
    let file = written(
        sql(&db, &secrets, &[three, "--out", path.to_str().unwrap()])
            .await
            .unwrap(),
    );
    assert_eq!(file.rows, 3);
    documents.push(serde_json::to_string(&sql::SqlDoc::written(file)).unwrap());
    scanned(&db, 100).await;
    let estimate = dry_run(&db, &secrets, "SELECT count() FROM bb_event").await;
    assert_eq!(estimate.tables.len(), 1);
    documents.push(serde_json::to_string(&sql::SqlDoc::estimated(estimate)).unwrap());

    let mut used = BTreeSet::new();
    for (text, rows) in documents.iter().zip([3, 0, 0, 0]) {
        assert_eq!(
            document_errors(&schema, text),
            Vec::<String>::new(),
            "{text}"
        );
        let value: Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["items"].as_array().unwrap().len(), rows, "{text}");
        used.extend(value.as_object().unwrap().keys().cloned());
    }
    let properties: BTreeSet<String> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(used, properties);

    let planted = [
        (
            r#"{"format":"bigbrotr.sql/1","ok":true,"items":[],"next":null,"planted":1}"#,
            "planted: not in the schema",
        ),
        (
            r#"{"format":"bigbrotr.sql/1","ok":true,"items":[]}"#,
            "next: required and missing",
        ),
        (
            r#"{"format":"bigbrotr.sql/1","ok":true,"items":[],"next":null,"out":{"path":"x","rows":1}}"#,
            "out.bytes: required and missing",
        ),
        (
            r#"{"format":"bigbrotr.sql/1","ok":true,"items":[],"next":null,"estimate":{"tables":[{"table":"x","parts":1,"rows":1}],"parts":1,"rows":1,"marks":1,"subquery_rows":0,"slow":false,"limits":{"max_time_ms":1,"max_memory_bytes":1,"max_result_bytes":1}}}"#,
            "estimate.tables.marks: required and missing",
        ),
        (
            r#"{"ok":true,"format":"bigbrotr.sql/1","items":[],"next":null}"#,
            "format and ok are not the first two keys",
        ),
    ];
    for (text, error) in planted {
        assert_eq!(document_errors(&schema, text), [error], "{text}");
    }
}

// Property: a value keeps every digit and every byte: integers of any width and decimals are JSON numbers as
// ClickHouse wrote them, at the top and inside an Array, a Map or a Tuple; a FixedString (the binary ids of the raw
// tables) is the hex of its bytes, at any depth; any other string that is not UTF-8 is `\x` and the hex of its bytes,
// never a refusal. Hostile: bytes 0x00, 0xff and ESC in a String. Source of truth: the values written in the
// statement, the fixture id (32 times 0x01) read from the raw table `events`, and docs/spec/cli.md#sql.
#[tokio::test]
async fn values_keep_digits_and_bytes() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    events(&db, &[(0x01, 1, 1_797_000_000, "full", "x")]).await;
    let mut wide = rows_of(
        sql(
            &db,
            &secrets,
            &["SELECT toUInt64(18446744073709551615) AS a, \
               toUInt128('340282366920938463463374607431768211455') AS b, \
               toInt256('-57896044618658097711785492504343953926634992332820282019728792003956564819968') AS c, \
               toDecimal128('12345678901234567890.123456789', 9) AS d, CAST(NULL AS Nullable(UInt64)) AS e, \
               toInt64(-9223372036854775808) AS f, [toUInt64(18446744073709551615)] AS g, \
               map('k', toUInt128('340282366920938463463374607431768211455')) AS m, tuple(toInt64(-3)) AS t, \
               0.1 AS h"],
        )
        .await
        .unwrap(),
    );
    // The text itself: a JSON reader with f64 numbers would already have lost the digits.
    assert_eq!(
        document(&mut wide).await,
        "{\"format\":\"bigbrotr.sql/1\",\"ok\":true,\"items\":[{\"a\":18446744073709551615,\
         \"b\":340282366920938463463374607431768211455,\
         \"c\":-57896044618658097711785492504343953926634992332820282019728792003956564819968,\
         \"d\":12345678901234567890.123456789,\"e\":null,\"f\":-9223372036854775808,\
         \"g\":[18446744073709551615],\"m\":{\"k\":340282366920938463463374607431768211455},\"t\":[-3],\
         \"h\":0.1}],\"next\":null}\n"
    );
    let mut rows = rows_of(
        sql(
            &db,
            &secrets,
            &[
                "SELECT unhex('00ff1b41') AS b, toFixedString(unhex('0b0b'), 2) AS f, \
               [toFixedString('ab', 2)] AS af, id, pubkey FROM events",
            ],
        )
        .await
        .unwrap(),
    );
    let text = document(&mut rows).await;
    assert_eq!(
        text,
        format!(
            "{{\"format\":\"bigbrotr.sql/1\",\"ok\":true,\"items\":[{{\"b\":\"\\\\x00ff1b41\",\"f\":\"0b0b\",\
             \"af\":[\"6162\"],\"id\":\"{0}\",\"pubkey\":\"{0}\"}}],\"next\":null}}\n",
            "01".repeat(32)
        )
    );
}

// Property: the rows come as the answer comes, and `json_lines` hands them on in parts of about `PART_BYTES`, so the
// memory of `sql` does not grow with the rows: after the first row of 1,000,000 less than half the answer has left
// the connection, every part is under `PART_BYTES` and one line, and every row is there once, in order. Source of
// truth: the rows of `numbers(1000000)`, each `[n]` and a line end in the answer.
#[tokio::test]
async fn rows_stream_in_parts() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let mut rows = rows_of(
        sql(&db, &secrets, &["SELECT number AS n FROM numbers(1000000)"])
            .await
            .unwrap(),
    );
    let answer: u64 = (0..1_000_000u64)
        .map(|n| u64::try_from(n.to_string().len()).unwrap() + 3)
        .sum();
    assert_eq!(
        rows.next().await.unwrap(),
        Some(vec![sql::Cell::Number("0".into())])
    );
    assert!(
        rows.received_bytes() < answer / 2,
        "{} of {answer}",
        rows.received_bytes()
    );
    let (mut next, mut parts, mut largest) = (1u64, 0, 0);
    rows.json_lines(|part| {
        parts += 1;
        largest = largest.max(part.len());
        for line in part.lines() {
            assert_eq!(line, format!("{{\"n\":{next}}}"));
            next += 1;
        }
        Ok(())
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(next, 1_000_000);
    assert!(
        parts > 1 && largest < sql::PART_BYTES + 64,
        "{parts} parts, the largest {largest}"
    );
}

// Property: `sql` sends ClickHouse the two settings of docs/spec/api.md#budget, neither a limit, and no setting of
// the JSON form. `cancel_http_readonly_queries_on_client_close` is a setting of the query, in `system.query_log`;
// `wait_end_of_query` is a parameter of the HTTP handler, so its effect is the check: a statement that fails after
// 900,000 rows (about 10 MB of answer) gives its error before any row, as docs/spec/api.md#overflow asks, never rows
// and then an error. Source of truth: the settings of the query in `system.query_log`, read as admin, `throwIf`, and
// docs/spec/api.md#budget.
#[tokio::test]
async fn two_settings_and_the_error_first() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let marker = fresh_name();
    items(&db, &secrets, &[&format!("SELECT 1 AS x /* {marker} */")]).await;
    let settings: Vec<(String, String)> = db
        .query_log(
            &format!(
                "SELECT name, value FROM (SELECT Settings FROM system.query_log WHERE current_database = ? \
                 AND type = 'QueryFinish' AND user = 'reader' AND position(query, '{marker}') > 0) \
                 ARRAY JOIN mapKeys(Settings) AS name, mapValues(Settings) AS value WHERE name IN ('wait_end_of_query', \
                 'cancel_http_readonly_queries_on_client_close') OR name LIKE 'output_format%' ORDER BY name"
            ),
            1,
        )
        .await;
    assert_eq!(
        settings,
        [(
            "cancel_http_readonly_queries_on_client_close".to_owned(),
            "1".to_owned()
        )]
    );
    let late = sql(
        &db,
        &secrets,
        &["SELECT number, throwIf(number = 900000) FROM numbers(1000000) SETTINGS max_block_size = 1000"],
    )
    .await
    .unwrap_err();
    let (exit, text) = exit_and_text(&late);
    assert_eq!(exit, 1, "{text}");
    assert!(
        text.contains("(FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)"),
        "{text}"
    );
}

// Property: `max_result_bytes` does not bound the answer file of `wait_end_of_query`, as docs/spec/api.md#budget
// says: a `LowCardinality` column counts about one index byte for each row in the result bytes, and the answer holds
// the whole string for each row. 20,000 rows that each choose one of 256 strings of 1,008 bytes are a result of
// under 1 MB, an answer of over 20 MB and a file of over 50 times the result bytes on the ClickHouse disk. Source of
// truth: the strings of the statement (20,000 times 1,008 bytes), and the counters of ClickHouse for the query in
// `system.query_log`, read as admin: `result_bytes`, which the limit counts, and
// `ExternalProcessingCompressedBytesTotal`, the bytes of the file.
#[tokio::test]
async fn answer_file_is_not_bounded_by_result_bytes() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let marker = fresh_name();
    let statement = format!(
        "WITH (SELECT groupArray(randomPrintableASCII(1008)) FROM numbers(256)) AS a \
         SELECT toLowCardinality(a[number % 256 + 1]) AS s FROM numbers(20000) /* {marker} */"
    );
    let mut rows = rows_of(sql(&db, &secrets, &[&statement]).await.unwrap());
    let mut n = 0u64;
    while let Some(cells) = rows.next().await.unwrap() {
        assert_eq!(cells.len(), 1);
        n += 1;
    }
    assert_eq!(n, 20_000);
    let strings = 20_000 * 1_008;
    assert!(rows.received_bytes() > strings, "{}", rows.received_bytes());

    let counted: Vec<(u64, u64)> = db
        .query_log(
            &format!(
                "SELECT result_bytes, ProfileEvents['ExternalProcessingCompressedBytesTotal'] FROM system.query_log \
                 WHERE current_database = ? AND type = 'QueryFinish' AND user = 'reader' \
                 AND startsWith(query, 'WITH ') AND position(query, '{marker}') > 0"
            ),
            1,
        )
        .await;
    let [(result_bytes, file_bytes)] = counted[..] else {
        panic!("{counted:?}")
    };
    assert!(
        result_bytes < 1_000_000 && file_bytes > 50 * result_bytes,
        "result {result_bytes}, file {file_bytes}"
    );
}

/// The columns of a statement as ClickHouse types them, read as admin.
async fn describe(db: &TempDb, statement: &str) -> Vec<(String, String)> {
    let text = db
        .clickhouse()
        .query_raw(&format!("DESCRIBE ({statement})"))
        .fetch_bytes("TSVRaw")
        .unwrap()
        .collect()
        .await
        .unwrap();
    String::from_utf8(text.to_vec())
        .unwrap()
        .lines()
        .map(|l| {
            let mut f = l.split('\t');
            (f.next().unwrap().to_owned(), f.next().unwrap().to_owned())
        })
        .collect()
}

// Property: `--out x.parquet` of 10,000 `bb.event` rows is ClickHouse's own Parquet: read back by ClickHouse as admin
// from the file bytes (`input` with `FORMAT Parquet`, the structure of the view), it gives the same rows with the
// types of the view; the schema of the file, as ClickHouse reads it, has the type of each column, but `level`, an
// Enum8 whose names Parquet keeps as an ENUM byte array, which reads as String, and `insert_day`, a Date, which
// Parquet keeps as its one DATE of 32 bits, which reads as Date32. Race: the file appears whole: a
// statement that fails leaves the file that was there and no new file beside it, one that passes replaces it.
// Hostile: a missing folder, a FORMAT clause and a statement with no result set are refused (exit 2), with no file.
// Source of truth: the view read by admin, `DESCRIBE` of the statement, and the Parquet magic `PAR1` (the Parquet
// format specification).
#[tokio::test]
async fn parquet_out_equals_rows() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT number % 50, unhex(hex(SHA256(toString(number % 97)))), 1797000000 + number, \
             unhex(hex(SHA256(toString(number)))), unhex(repeat('cd', 64)), [['e', toString(number)], ['p']], \
             if(number % 3 = 0, '', concat('c', toString(number))), number % 1000, \
             CAST(multiIf(number % 3 = 0, 'meta', number % 3 = 1, 'lean', 'full') AS Enum8('meta' = 10, 'lean' = 20, \
             'full' = 30)), 20000 FROM numbers(10000)",
        )
        .execute()
        .await
        .unwrap();
    let statement = "SELECT * FROM bb_event ORDER BY id";
    let dir = folder();
    let path = dir.join("x.parquet");
    std::fs::write(&path, b"the file of an earlier run").unwrap();

    let failed = sql(
        &db,
        &secrets,
        &[
            "SELECT throwIf(number = 5000) FROM numbers(10000)",
            "--out",
            path.to_str().unwrap(),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(exit_and_text(&failed).0, 1);
    assert_eq!(std::fs::read(&path).unwrap(), b"the file of an earlier run");
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "a new file is left beside it"
    );

    let out = written(
        sql(&db, &secrets, &[statement, "--out", path.to_str().unwrap()])
            .await
            .unwrap(),
    );
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"PAR1") && bytes.ends_with(b"PAR1"));
    assert_eq!(
        (out.rows, out.bytes),
        (10_000, u64::try_from(bytes.len()).unwrap())
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

    let columns = describe(&db, statement).await;
    let structure: Vec<String> = columns.iter().map(|(n, t)| format!("{n} {t}")).collect();
    let structure = structure.join(", ");
    db.clickhouse()
        .query_raw(&format!("CREATE TABLE back ({structure}) ENGINE = Memory"))
        .execute()
        .await
        .unwrap();
    let mut insert = db.clickhouse().insert_formatted_with(format!(
        "INSERT INTO back SELECT * FROM input('{}') FORMAT Parquet",
        structure.replace('\'', "\\'")
    ));
    insert.send(bytes.clone().into()).await.unwrap();
    insert.end().await.unwrap();
    let differ: u64 = db
        .clickhouse()
        .query_raw(&format!(
            "SELECT count() FROM ((SELECT * FROM back EXCEPT ALL {statement}) UNION ALL \
             (SELECT * FROM ({statement}) EXCEPT ALL SELECT * FROM back))"
        ))
        .fetch_one()
        .await
        .unwrap();
    let back: u64 = db
        .clickhouse()
        .query("SELECT count() FROM back")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((back, differ), (10_000, 0));

    // The schema of the file itself, as ClickHouse infers it from the bytes, given as one escaped literal.
    let escaped: String = bytes.iter().map(|b| format!("\\x{b:02x}")).collect();
    let inferred = db
        .clickhouse()
        .clone()
        .with_setting("max_query_size", "1000000000")
        .query_raw(&format!("DESCRIBE format(Parquet, '{escaped}')"))
        .fetch_bytes("TSVRaw")
        .unwrap()
        .collect()
        .await
        .unwrap();
    let inferred: Vec<(String, String)> = String::from_utf8(inferred.to_vec())
        .unwrap()
        .lines()
        .map(|l| {
            let mut f = l.split('\t');
            (f.next().unwrap().to_owned(), f.next().unwrap().to_owned())
        })
        .collect();
    let want: Vec<(String, String)> = columns
        .into_iter()
        .map(|(n, t)| {
            let t = match n.as_str() {
                "level" => "String".to_owned(),
                "insert_day" => "Date32".to_owned(),
                _ => t,
            };
            (n, t)
        })
        .collect();
    assert_eq!(inferred, want);

    let missing = dir.join("no-such-folder").join("x.parquet");
    let refused = sql(
        &db,
        &secrets,
        &[statement, "--out", missing.to_str().unwrap()],
    )
    .await
    .unwrap_err();
    assert_eq!(exit_and_text(&refused).0, 2);
    assert!(!missing.exists());

    // A FORMAT clause and a SET, which has no result set, are refused and leave no file.
    for other in ["SELECT 1 AS x FORMAT CSV", "SET max_execution_time = 10"] {
        let other_path = dir.join("other.parquet");
        let refused = sql(
            &db,
            &secrets,
            &[other, "--out", other_path.to_str().unwrap()],
        )
        .await
        .unwrap_err();
        assert_eq!(exit_and_text(&refused).0, 2, "{other}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{other}");
    }
}

// Property: a text that starts with `=`, `+`, `-`, `@`, a tab or a carriage return comes out of `--out x.csv` with a
// leading `'`, so a spreadsheet never runs it; a number keeps its sign; every text cell and every column name is in
// quotes, its quotes doubled (RFC 4180), so the cells keep their columns; NULL is a bare `\N`, as ClickHouse writes
// it, and the text `\N` is not NULL; a FixedString is its hex, as in JSON. ClickHouse reads the file back as these
// values. Hostile: a SET has no rows to write and leaves no file. Source of truth: docs/spec/security.md#output, RFC
// 4180, the values written in the statement, and the CSV reader of ClickHouse 26.8 (`format(CSVWithNames, …)` over
// the file text, as admin).
#[tokio::test]
async fn csv_cells_are_not_formulas() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let dir = folder();
    let path = dir.join("x.CSV");
    let out = written(
        sql(
            &db,
            &secrets,
            &[
                "SELECT '=HYPERLINK(\"x\")' AS a, '+1' AS b, -5 AS c, '@cmd' AS d, '\tx' AS e, '\rx' AS f, 'a,b' AS g, \
                 'plain' AS h, CAST(NULL AS Nullable(String)) AS i, 'two\nlines' AS j, '\\\\N' AS k, '-5' AS l, \
                 toFixedString('ab', 2) AS m",
                "--out",
                path.to_str().unwrap(),
            ],
        )
        .await
        .unwrap(),
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        "\"a\",\"b\",\"c\",\"d\",\"e\",\"f\",\"g\",\"h\",\"i\",\"j\",\"k\",\"l\",\"m\"\r\n\
         \"'=HYPERLINK(\"\"x\"\")\",\"'+1\",-5,\"'@cmd\",\"'\tx\",\"'\rx\",\"a,b\",\"plain\",\\N,\"two\nlines\",\
         \"\\N\",\"'-5\",\"6162\"\r\n"
    );
    assert_eq!(
        (out.rows, out.bytes),
        (1, u64::try_from(text.len()).unwrap())
    );
    let back: Vec<(String, i64, Option<String>, Option<String>)> = db
        .clickhouse()
        .query(
            "SELECT toJSONString([a, b, d, e, f, g, h, j, l, m]), c, i, k FROM format(CSVWithNames, 'a String, \
             b String, c Int64, d String, e String, f String, g String, h String, i Nullable(String), j String, \
             k Nullable(String), l String, m String', ?)",
        )
        .bind(&text)
        .fetch_all()
        .await
        .unwrap();
    let [(texts, c, i, k)] = &back[..] else {
        panic!("{back:?}");
    };
    assert_eq!(
        serde_json::from_str::<Value>(texts).unwrap(),
        json!([
            "'=HYPERLINK(\"x\")",
            "'+1",
            "'@cmd",
            "'\tx",
            "'\rx",
            "a,b",
            "plain",
            "two\nlines",
            "'-5",
            "6162"
        ])
    );
    assert_eq!((*c, i, k), (-5, &None, &Some("\\N".to_owned())));

    let set = dir.join("set.csv");
    let refused = sql(
        &db,
        &secrets,
        &[
            "SET max_execution_time = 10",
            "--out",
            set.to_str().unwrap(),
        ],
    )
    .await
    .unwrap_err();
    let (exit, text) = exit_and_text(&refused);
    assert_eq!(exit, 2, "{text}");
    assert!(text.contains("no result set"), "{text}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

/// `text` as a string literal of ClickHouse SQL.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}

// Property: every cell of `--out x.csv` reads back as the value of the statement, by the CSV reader of ClickHouse: a
// text as exactly its text, NULL as NULL, a number as its number, a list as its JSON. Hostile: the texts that a bare
// CSV cell does not keep: the empty text (a bare empty cell reads as NULL), spaces and a tab at the ends (cut from a
// bare cell), the texts `\N`, `NULL` and `null`, quotes, a comma, line ends inside and at the end, non-ASCII, and
// texts that read as a number or a boolean. Source of truth: the list `texts` here, from which the statement is
// written, and ClickHouse 26.8 reading the file text (`format(CSVWithNames, …)`, as admin).
#[tokio::test]
async fn csv_reads_back_as_written() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let texts = [
        Some(""),
        Some(" "),
        Some("  x  "),
        Some("x\t"),
        None,
        Some("\\N"),
        Some("NULL"),
        Some("null"),
        Some("\""),
        Some("\"\""),
        Some("a,b"),
        Some("line\r\nend"),
        Some("\n"),
        Some("x\r"),
        Some("\u{e9}\u{1f600}"),
        Some("'quoted'"),
        Some("a=b"),
        Some(" =1"),
        Some("0"),
        Some("true"),
        Some("\\"),
    ];
    let tuples: Vec<String> = texts
        .iter()
        .enumerate()
        .map(|(n, t)| format!("({n}, {})", t.map_or_else(|| "NULL".to_owned(), literal)))
        .collect();
    let path = folder().join("x.csv");
    let out = written(
        sql(
            &db,
            &secrets,
            &[
                &format!(
                    "SELECT t.1 AS n, t.2 AS s, [t.2] AS a, if(isNull(t.2), NULL, -toInt64(t.1)) AS i \
                     FROM (SELECT arrayJoin([{}]) AS t) ORDER BY n",
                    tuples.join(", ")
                ),
                "--out",
                path.to_str().unwrap(),
            ],
        )
        .await
        .unwrap(),
    );
    assert_eq!(out.rows, u64::try_from(texts.len()).unwrap());
    let back: Vec<(u8, Option<String>, String, Option<i64>)> = db
        .clickhouse()
        .query(
            "SELECT n, s, a, i FROM format(CSVWithNames, 'n UInt8, s Nullable(String), a String, \
             i Nullable(Int64)', ?) ORDER BY n",
        )
        .bind(std::fs::read_to_string(&path).unwrap())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(back.len(), texts.len());
    for ((n, s, a, i), want) in back.iter().zip(texts) {
        let at = usize::from(*n);
        assert_eq!(texts[at], want, "row {n} is out of order");
        assert_eq!(s.as_deref(), want, "row {n}");
        assert_eq!(
            serde_json::from_str::<Value>(a).unwrap(),
            json!([want]),
            "row {n}"
        );
        assert_eq!(*i, want.map(|_| -i64::from(*n)), "row {n}");
    }
}

// Property: a statement that names its own FORMAT is refused with exit 2 and is never run, whatever the format (the
// JSONCompact family reads as rows of the form `sql` asks for; the form `sql` asks for itself is refused too), with
// and without `--out`, and however the clause is written: lower case, between comments, on a line of its own after
// a `--` comment, after a no-break space, quoted, after a subquery, before or after SETTINGS, before a `;`, on a
// UNION, a WITH, an EXPLAIN, a SHOW and a DESCRIBE. The word FORMAT anywhere else refuses nothing: in a literal (also
// after a line end, also a heredoc), in a comment, as a name, an alias or a function. A FORMAT inside a subquery, two
// statements and a misspelled keyword fail with the syntax error of ClickHouse itself (exit 1), and the format of
// the data of an INSERT is no clause of an answer: the write fails as every write of `reader` does. A statement near
// `max_query_size`, all of it escapes, still gets its check, and so does a literal whose escapes are bytes that are
// not UTF-8 (`'\xff'`, a raw id by its bytes): the check reads bytes. Restricted: `reader` makes the check, under its
// profile.
// Source of truth: docs/spec/cli.md#sql; the values written in the statements; `system.query_log`, read as admin,
// for what ClickHouse ran; the format names of ClickHouse 26.8 (`system.formats`).
#[tokio::test]
async fn format_clause_is_refused() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let dir = folder();
    // In front of every statement: what ClickHouse ran is found in its log by this.
    let marker = format!("/* {} */ ", fresh_name());
    let refused = |e: &Error, statement: &str| {
        let (exit, text) = exit_and_text(e);
        assert_eq!(exit, 2, "{statement}: {text}");
        assert!(
            text.contains("chooses the form of its own answer (FORMAT)")
                && text.contains("leave FORMAT out"),
            "{statement}: {text}"
        );
    };

    let formats = [
        "JSONCompactEachRow",
        "JSONCompactStringsEachRow",
        "JSONCompactEachRowWithNames",
        "JSONCompactStringsEachRowWithNames",
        "JSONCompactEachRowWithNamesAndTypes",
        "JSONCompactStringsEachRowWithNamesAndTypes",
        "JSONCompact",
        "JSONCompactStrings",
        "JSONCompactColumns",
        "JSONEachRow",
        "JSONStringsEachRow",
        "JSONLines",
        "NDJSON",
        "JSON",
        "JSONStrings",
        "JSONColumns",
        "JSONObjectEachRow",
        "CSV",
        "CSVWithNames",
        "CSVWithNamesAndTypes",
        "TSV",
        "TabSeparated",
        "TSVRaw",
        "TSVWithNamesAndTypes",
        "Values",
        "Vertical",
        "Pretty",
        "PrettyCompact",
        "Markdown",
        "XML",
        "SQLInsert",
        "RowBinary",
        "RowBinaryWithNamesAndTypes",
        "Native",
        "Parquet",
        "Arrow",
        "ORC",
        "MsgPack",
        "RawBLOB",
        "LineAsString",
        "Null",
    ];
    let known: Vec<String> = db
        .clickhouse()
        .query("SELECT name FROM system.formats WHERE is_output")
        .fetch_all()
        .await
        .unwrap();
    for format in formats {
        assert!(known.iter().any(|k| k == format), "{format} is no format");
        let statement =
            format!("{marker}SELECT toString(number) AS s FROM numbers(4) FORMAT {format}");
        refused(
            &sql(&db, &secrets, &[&statement]).await.unwrap_err(),
            &statement,
        );
        for file in ["x.csv", "x.parquet"] {
            let path = dir.join(file);
            let e = sql(
                &db,
                &secrets,
                &[&statement, "--out", path.to_str().unwrap()],
            )
            .await
            .unwrap_err();
            refused(&e, &statement);
        }
    }
    for hidden in [
        "select toString(number) as s from numbers(4) format jsoncompacteachrow",
        "SELECT 1 AS x /* a */ FORMAT /* b */ JSONCompactEachRow -- c",
        "SELECT 1 AS x\n\tFoRmAt\n\tJSONCompactEachRow",
        "SELECT 1 AS x -- no clause on this line\nFORMAT JSONCompactEachRow",
        "SELECT 1 AS x\u{a0}FORMAT\u{a0}JSONCompactEachRow",
        "SELECT 1 AS x FORMAT `JSONCompactEachRow`",
        "SELECT * FROM (SELECT 1 AS x) FORMAT JSONCompactEachRow",
        "SELECT 1 AS x FORMAT JSONCompactEachRow SETTINGS max_threads = 1",
        "SELECT 1 AS x SETTINGS max_threads = 1 FORMAT JSONCompactEachRow",
        "SELECT 1 AS x FORMAT JSONCompactEachRow;",
        "SELECT 1 AS x UNION ALL SELECT 2 FORMAT JSONCompactEachRow",
        "WITH 1 AS x SELECT x FORMAT JSONCompactEachRow",
        "SELECT 'FORMAT' AS format FROM (SELECT 1) AS format FORMAT JSONCompactEachRow",
        "EXPLAIN SELECT 1 FORMAT TSV",
        "SHOW TABLES FORMAT JSONCompactEachRow",
        "DESCRIBE TABLE events FORMAT JSONCompactEachRow",
        "SELECT '\\xff' AS b FORMAT JSONCompactEachRow",
    ] {
        let statement = format!("{marker}{hidden}");
        refused(
            &sql(&db, &secrets, &[&statement]).await.unwrap_err(),
            &statement,
        );
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "a file is left"
    );

    let escapes = 100_000;
    let long = format!("SELECT length('{}') AS n", "\\\\".repeat(escapes));
    let allowed = [
        (
            "SELECT 'a FORMAT CSV' AS s",
            json!([{ "s": "a FORMAT CSV" }]),
        ),
        (
            "SELECT 'a\nFORMAT CSV' AS s",
            json!([{ "s": "a\nFORMAT CSV" }]),
        ),
        (
            "SELECT $h$a\nFORMAT CSV$h$ AS s",
            json!([{ "s": "a\nFORMAT CSV" }]),
        ),
        ("SELECT 1 AS x /* FORMAT CSV */", json!([{ "x": 1 }])),
        ("SELECT 1 AS x /*\nFORMAT CSV\n*/", json!([{ "x": 1 }])),
        ("SELECT 1 AS x -- FORMAT CSV", json!([{ "x": 1 }])),
        ("SELECT 1 AS format", json!([{ "format": 1 }])),
        ("SELECT 1 AS `FORMAT`", json!([{ "FORMAT": 1 }])),
        (
            "SELECT 1 AS \"a\nFORMAT CSV\"",
            json!([{ "a\nFORMAT CSV": 1 }]),
        ),
        (
            "SELECT format('{} FORMAT CSV', 'x') AS s",
            json!([{ "s": "x FORMAT CSV" }]),
        ),
        (
            "SELECT format FROM (SELECT 1 AS format) AS format ORDER BY format",
            json!([{ "format": 1 }]),
        ),
        (
            "SELECT 1 AS x SETTINGS log_comment = 'a\nFORMAT CSV'",
            json!([{ "x": 1 }]),
        ),
        (long.as_str(), json!([{ "n": escapes }])),
        ("SELECT '\\xff' AS b", json!([{ "b": "\\xff" }])),
        ("SELECT 'caf\\xc3\\xa9' AS s", json!([{ "s": "caf\u{e9}" }])),
        (
            "SELECT count() AS n FROM events WHERE id = '\\xab\\xcd'",
            json!([{ "n": 0 }]),
        ),
    ];
    for (statement, want) in &allowed {
        let statement = format!("{marker}{statement}");
        assert_eq!(
            items(&db, &secrets, &[&statement]).await,
            *want,
            "{}",
            &statement[..statement.len().min(200)]
        );
    }

    for (broken, error) in [
        ("SELECT * FROM (SELECT 1 AS x FORMAT CSV)", "Syntax error"),
        ("SELECT 1 AS x FORMAT CSV;\nSELECT 2", "Multi-statements"),
        ("SELEC 1 FORMAT CSV", "Syntax error"),
        ("", "Empty query"),
    ] {
        let e = sql(&db, &secrets, &[&format!("{marker}{broken}")])
            .await
            .unwrap_err();
        let (exit, text) = exit_and_text(&e);
        assert_eq!(exit, 1, "{broken}: {text}");
        assert!(
            text.contains(error) && text.contains("(SYNTAX_ERROR)"),
            "{broken}: {text}"
        );
        assert!(!text.contains("formatQuery"), "{broken}: {text}");
    }

    let insert = format!("{marker}INSERT INTO events FORMAT JSONCompactEachRow");
    let e = sql(&db, &secrets, &[&insert]).await.unwrap_err();
    let (exit, text) = exit_and_text(&e);
    assert_eq!(exit, 1, "{text}");
    assert!(text.contains("(ACCESS_DENIED)"), "{text}");

    // What ClickHouse ran of all these as reader, beside the checks: the allowed statements, each once, and no
    // refused one. The log cuts a long statement, so each is known by its first 50,000 bytes.
    let head = |statement: &str| statement[..statement.len().min(50_000)].to_owned();
    let ran: Vec<String> = db
        .query_log(
            &format!(
                "SELECT query FROM system.query_log WHERE current_database = ? AND user = 'reader' \
                 AND type = 'QueryFinish' AND startsWith(query, '{marker}')"
            ),
            allowed.len(),
        )
        .await;
    let mut ran: Vec<String> = ran.iter().map(|q| head(q)).collect();
    ran.sort();
    let mut want: Vec<String> = allowed
        .iter()
        .map(|(statement, _)| head(&format!("{marker}{statement}")))
        .collect();
    want.sort();
    assert_eq!(ran, want);
}

// Property: a statement that sets, in a SETTINGS clause, a setting which chooses the form of its answer is refused
// with exit 2 and is never run: `default_format`, `format` and `output_format` (the format; the last two win over a
// FORMAT clause) and `framing_output_format` (packets around the answer), with and without `--out`, and however the
// clause is written: lower case, on several lines, between comments, with a quoted name, after other settings, after
// a literal with an escaped quote, an escaped backslash or bytes that are not UTF-8, after a quoted name with a quote
// in it, beside a FORMAT clause, on a subquery, a UNION, a WITH, an EXPLAIN, a SHOW and a DESCRIBE. The same words
// anywhere else refuse nothing: in the value of another setting, in a literal, as a column, at the end of a longer
// setting name, and in a `SET`, which holds for no later request. No other setting is a way in: for every String
// setting of the engine, set to the name of a format and to the name of a framing, `sql` gives the 4 rows of the
// statement, the error of ClickHouse in its own words (exit 1), or this refusal, and it refuses exactly these four.
// Restricted: `reader` makes the check, under its profile. Source of truth: docs/spec/cli.md#sql; the values written
// in the statements; the settings of ClickHouse 26.8 (`system.settings`, read as admin); `system.query_log`, read as
// admin, for what ClickHouse ran.
#[tokio::test]
async fn form_setting_is_refused() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let dir = folder();
    // In front of every statement: what ClickHouse ran is found in its log by this.
    let marker = format!("/* {} */ ", fresh_name());
    let refused = |e: &Error, setting: &str, statement: &str| {
        let (exit, text) = exit_and_text(e);
        assert_eq!(exit, 2, "{statement}: {text}");
        assert!(
            text.contains(&format!("chooses the form of its own answer ({setting})"))
                && text.contains(&format!("leave {setting} out")),
            "{statement}: {text}"
        );
    };
    let four = "SELECT toString(number) AS s FROM numbers(4)";
    let four_rows = json!([{ "s": "0" }, { "s": "1" }, { "s": "2" }, { "s": "3" }]);

    for (setting, values) in [
        (
            "default_format",
            &[
                "JSONCompactEachRow",
                "JSONCompactStringsEachRowWithNames",
                "JSONCompactEachRowWithNamesAndTypes",
                "CSV",
                "Parquet",
            ][..],
        ),
        ("format", &["JSONCompactEachRow", "CSV", "Parquet"]),
        ("output_format", &["JSONCompactEachRow", "CSV", "Parquet"]),
        (
            "framing_output_format",
            &[
                "JSONEachPacketString",
                "JSONEachPacketBase64",
                "EventStream",
            ],
        ),
    ] {
        for value in values {
            let statement = format!("{marker}{four} SETTINGS {setting} = '{value}'");
            refused(
                &sql(&db, &secrets, &[&statement]).await.unwrap_err(),
                setting,
                &statement,
            );
            for file in ["x.csv", "x.parquet"] {
                let path = dir.join(file);
                let e = sql(
                    &db,
                    &secrets,
                    &[&statement, "--out", path.to_str().unwrap()],
                )
                .await
                .unwrap_err();
                refused(&e, setting, &statement);
            }
        }
    }
    for (setting, hidden) in [
        (
            "output_format",
            "select 1 as x settings max_block_size = 5, output_format='CSV'",
        ),
        ("format", "SELECT 1 AS x SETTINGS\n\tformat\n=\n'CSV'"),
        (
            "format",
            "SELECT 1 AS x SETTINGS /* a */ format /* b */ = 'CSV' -- c",
        ),
        (
            "default_format",
            "SELECT 1 AS x SETTINGS `default_format` = 'CSV'",
        ),
        (
            "default_format",
            "SELECT 1 AS x SETTINGS \"default_format\" = 'CSV'",
        ),
        (
            "format",
            "SELECT 1 AS x SETTINGS log_comment = 'it''s', format = 'CSV'",
        ),
        (
            "format",
            "SELECT 1 AS x SETTINGS log_comment = 'it\\'s', format = 'CSV'",
        ),
        (
            "format",
            "SELECT 1 AS x SETTINGS log_comment = 'a\\\\', format = 'CSV'",
        ),
        (
            "format",
            "SELECT 1 AS x SETTINGS log_comment = '\\xff', format = 'CSV'",
        ),
        (
            "format",
            "SELECT 1 AS x SETTINGS `SQL_a'b` = 1, format = 'CSV'",
        ),
        (
            "output_format",
            "SELECT 1 AS x SETTINGS max_execution_time = DEFAULT, output_format = 'CSV'",
        ),
        (
            "output_format",
            "SELECT 1 AS x SETTINGS output_format = 'CSV' FORMAT JSONCompactEachRowWithNamesAndTypes",
        ),
        (
            "FORMAT",
            "SELECT 1 AS x FORMAT JSONCompactEachRowWithNamesAndTypes SETTINGS output_format = 'CSV'",
        ),
        ("format", "SELECT 1 AS x SETTINGS format = DEFAULT"),
        (
            "output_format",
            "SELECT * FROM (SELECT 1 AS x) SETTINGS output_format = 'CSV'",
        ),
        (
            "output_format",
            "SELECT * FROM (SELECT 1 AS x SETTINGS output_format = 'CSV')",
        ),
        (
            "output_format",
            "SELECT 1 AS x UNION ALL SELECT 2 SETTINGS output_format = 'CSV'",
        ),
        (
            "output_format",
            "SELECT 1 AS x SETTINGS output_format = 'CSV' UNION ALL SELECT 2",
        ),
        (
            "output_format",
            "WITH 1 AS x SELECT x SETTINGS output_format = 'CSV'",
        ),
        (
            "output_format",
            "EXPLAIN SELECT 1 SETTINGS output_format = 'CSV'",
        ),
        (
            "output_format",
            "SHOW TABLES SETTINGS output_format = 'CSV'",
        ),
        (
            "output_format",
            "DESCRIBE TABLE events SETTINGS output_format = 'CSV'",
        ),
    ] {
        let statement = format!("{marker}{hidden}");
        refused(
            &sql(&db, &secrets, &[&statement]).await.unwrap_err(),
            setting,
            &statement,
        );
    }
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "a file is left"
    );

    let allowed = [
        (
            "SELECT 1 AS x SETTINGS log_comment = 'a, format = b'",
            json!([{ "x": 1 }]),
        ),
        (
            "SELECT 1 AS x SETTINGS log_comment = 'it\\'s, default_format = \\'CSV\\''",
            json!([{ "x": 1 }]),
        ),
        (
            "SELECT 1 AS x SETTINGS log_comment = 'a\nSETTINGS output_format = b'",
            json!([{ "x": 1 }]),
        ),
        (
            "SELECT 'a\nSETTINGS output_format = 1' AS s",
            json!([{ "s": "a\nSETTINGS output_format = 1" }]),
        ),
        (
            "SELECT 1 AS x /* SETTINGS format = 'CSV' */",
            json!([{ "x": 1 }]),
        ),
        (
            "SELECT format = 1 AS e FROM (SELECT 1 AS format)",
            json!([{ "e": 1 }]),
        ),
        (
            "SELECT 1 AS x SETTINGS date_time_output_format = 'iso', input_format = 'CSV'",
            json!([{ "x": 1 }]),
        ),
        ("SET format = 'CSV'", json!([])),
    ];
    let mut want = Vec::new();
    for (statement, rows) in &allowed {
        let statement = format!("{marker}{statement}");
        assert_eq!(
            items(&db, &secrets, &[&statement]).await,
            *rows,
            "{statement}"
        );
        want.push(statement);
    }

    let settings: Vec<String> = db
        .clickhouse()
        .query("SELECT name FROM system.settings WHERE type = 'String' ORDER BY name")
        .fetch_all()
        .await
        .unwrap();
    assert!(settings.len() > 50, "{settings:?}");
    let mut ways_in = Vec::new();
    for setting in &settings {
        for value in ["JSONCompactEachRow", "JSONEachPacketString"] {
            let statement = format!("{marker}{four} SETTINGS {setting} = '{value}'");
            match sql(&db, &secrets, &[&statement]).await {
                Ok(answer) => {
                    let mut text = String::new();
                    rows_of(answer)
                        .document(|part| {
                            text.push_str(part);
                            Ok(())
                        })
                        .await
                        .unwrap_or_else(|e| panic!("{statement}: {}", exit_and_text(&e).1))
                        .unwrap();
                    assert_eq!(
                        serde_json::from_str::<Value>(&text).unwrap()["items"],
                        four_rows,
                        "{statement}"
                    );
                    want.push(statement);
                }
                Err(e) if e.exit_code() == 2 => {
                    refused(&e, setting, &statement);
                    if !ways_in.contains(setting) {
                        ways_in.push(setting.clone());
                    }
                }
                Err(e) => {
                    let (exit, text) = exit_and_text(&e);
                    assert_eq!(exit, 1, "{statement}: {text}");
                    assert!(text.contains("DB::Exception"), "{statement}: {text}");
                }
            }
        }
    }
    assert_eq!(
        ways_in,
        [
            "default_format",
            "format",
            "framing_output_format",
            "output_format"
        ]
    );

    // What ClickHouse ran of all these as reader, beside the checks: the statements that gave their rows, each
    // once, and no refused one.
    let mut ran: Vec<String> = db
        .query_log(
            &format!(
                "SELECT query FROM system.query_log WHERE current_database = ? AND user = 'reader' \
                 AND type = 'QueryFinish' AND startsWith(query, '{marker}')"
            ),
            want.len(),
        )
        .await;
    ran.sort();
    want.sort();
    assert_eq!(ran, want);
}

// Property: without a statement, `sql` opens the first `clickhouse` program of PATH that is a regular file and may be
// executed, as `client --host <host> --user reader --database <db>`, with the password in its environment and in no
// argument; with no such program it refuses (exit 2) and names the command to run in the ClickHouse container, which
// asks for the password. Hostile: a file `clickhouse` that may not be executed and a folder `clickhouse` come first
// on PATH and are passed over; an empty PATH finds nothing. Source of truth: the folders written here, a fake client
// that prints the arguments and the variable it got, and the client of ClickHouse 26.8, which reads
// CLICKHOUSE_PASSWORD (checked on the dev engine: `docker exec -e CLICKHOUSE_PASSWORD=… clickhouse client --user …`).
#[test]
fn client_opens_as_reader() {
    let marker = "pw-marker-677";
    let (plain, folder_named, program, later) = (folder(), folder(), folder(), folder());
    std::fs::write(plain.join("clickhouse"), "#!/bin/sh\nexit 9\n").unwrap();
    std::fs::create_dir(folder_named.join("clickhouse")).unwrap();
    for dir in [&program, &later] {
        let fake = dir.join("clickhouse");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho \"$@\"\necho \"pw=$CLICKHOUSE_PASSWORD\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::join_paths([&plain, &folder_named, &program, &later]).unwrap();
    let mut command = sql::client("clickhouse", Some("bigbrotr"), marker, Some(&path)).unwrap();
    assert_eq!(Path::new(command.get_program()), program.join("clickhouse"));
    assert!(command.get_args().all(|a| a.to_str() != Some(marker)));
    let out = command.output().unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("client --host clickhouse --user reader --database bigbrotr\npw={marker}\n")
    );

    let empty = std::env::join_paths([&plain, &folder_named]).unwrap();
    for path in [Some(empty.as_os_str()), Some("".as_ref()), None] {
        let refused = sql::client("clickhouse", Some("bigbrotr"), marker, path).unwrap_err();
        let (exit, text) = exit_and_text(&refused);
        assert_eq!(exit, 2, "{text}");
        assert!(
            text.ends_with(
                " · docker compose exec clickhouse clickhouse client --user reader --database bigbrotr --ask-password"
            ),
            "{text}"
        );
        assert!(!text.contains(marker));
    }
}

/// The output of `wait`, or a panic that says `what` did not happen: a hang guard only, never a measure.
async fn within<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(600), wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in 600 s"))
}

/// The statements of `ctrl_c_leaves_no_file` with `marker` that the server runs now, as the admin user reads
/// `system.processes`. The text starts as the statement: the check of its form, which holds the statement as a
/// literal, runs before the handler of Ctrl-C is ready.
async fn running(db: &TempDb, marker: &str) -> u64 {
    db.clickhouse()
        .query(
            "SELECT count() FROM system.processes WHERE user = 'reader' \
             AND startsWith(query, 'SELECT number FROM numbers(600)') AND position(query, ?) > 0",
        )
        .bind(marker)
        .fetch_one()
        .await
        .unwrap()
}

// Property: Ctrl-C while `--out` waits for its statement exits 130 and says what it wrote: nothing. The new file goes,
// the file that was at the target stays as it was, no other file is left in the folder, and the closed connection
// ends the statement on the server. The race: the signal comes while the statement runs, after the handler is ready.
// Source of truth: docs/spec/cli.md#exit-codes (130, "the command says what it already wrote") and #sql ("a statement
// that fails leaves no file and the file that was there"); the folder and the bytes that the test wrote first, and
// `system.processes` read as admin.
#[tokio::test]
async fn ctrl_c_leaves_no_file() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    for name in ["x.csv", "x.parquet"] {
        let marker = fresh_name();
        // 60 s of rows in blocks of 1 s: the server runs it until the test stops it.
        let statement = format!(
            "SELECT number FROM numbers(600) WHERE sleepEachRow(0.1) = 0 /* {marker} */ \
             SETTINGS max_block_size = 10"
        );
        let dir = folder();
        let target = dir.join(name);
        std::fs::write(&target, b"the file of an earlier run").unwrap();
        let out = target.to_str().unwrap();
        let args = [statement.as_str(), "--out", out];
        let mut run = std::pin::pin!(sql(&db, &secrets, &args));
        within("the statement runs", async {
            loop {
                tokio::select! {
                    ended = &mut run => panic!("{name}: ended before Ctrl-C: {ended:?}"),
                    n = running(&db, &marker) => if n == 1 { break },
                }
            }
        })
        .await;
        let kill = std::process::Command::new("kill")
            .args(["-INT", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(kill.success());
        let e = within("the run ends", run).await.unwrap_err();
        let (exit, text) = (e.exit_code(), e.to_string());
        assert_eq!(exit, 130, "{name}: {text}");
        assert_eq!(
            text,
            format!(
                "Ctrl-C stopped sql before its rows were written: nothing was written to {out}, and a file that was \
                 there is as it was"
            )
        );
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|f| f.unwrap().file_name())
            .collect();
        assert_eq!(left, [name], "{name}");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"the file of an earlier run"
        );
        within("the server ends the statement", async {
            while running(&db, &marker).await != 0 {}
        })
        .await;
    }
}

/// A statement of `reader` in `system.query_log`: its text, its kind, and the rows that it read from tables.
type Logged = (String, String, u64);

/// The statements of `reader` on `db`, once there are `n`.
async fn logged(db: &TempDb, n: usize) -> Vec<Logged> {
    db.query_log(
        "SELECT query, query_kind, ProfileEvents['RowsReadByMainReader'] + ProfileEvents['RowsReadByPrewhereReaders'] \
         FROM system.query_log WHERE current_database = ? AND user = 'reader' AND type = 'QueryFinish' \
         ORDER BY query_start_time_microseconds",
        n,
    )
    .await
}

// Property: the estimate of a scan of the events, with and without a kind and a range, has the rows, the parts and the
// marks of the engine's own `EXPLAIN ESTIMATE`, and no statement of `reader` read a row of a table for it; the subquery
// of a statement is read, twice for a scan, and `subquery_rows` is the rows of these reads, while the statement itself
// did not run. Restricted: the estimate has the rights of `reader`. Source of truth: `EXPLAIN ESTIMATE` run here as
// admin, the 20,000 events written here, and `system.query_log`.
#[tokio::test]
async fn dry_run_reads_no_row() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    scanned(&db, 20_000).await;
    let whole = "SELECT count() FROM bb_event";
    let narrow = "SELECT count() FROM bb_event WHERE kind = 1 AND created_at BETWEEN 1798761600 AND 1799000000";
    let mut estimates = Vec::new();
    for statement in [whole, narrow] {
        let got = dry_run(&db, &secrets, statement).await;
        let want: Vec<(String, String, u64, u64, u64)> = db
            .clickhouse()
            .query(&format!("EXPLAIN ESTIMATE {statement}"))
            .fetch_all()
            .await
            .unwrap();
        let sum = |of: fn(&(String, String, u64, u64, u64)) -> u64| want.iter().map(of).sum();
        assert_eq!(
            (got.parts, got.rows, got.marks),
            (sum(|t| t.2), sum(|t| t.3), sum(|t| t.4)),
            "{statement}"
        );
        assert_eq!(got.subquery_rows, 0, "{statement}");
        let tables: Vec<&str> = got.tables.iter().map(|t| t.table.as_str()).collect();
        assert_eq!(tables, [format!("{}.events", db.name())], "{statement}");
        estimates.push(got.rows);
    }
    assert_eq!(estimates[0], 20_000);
    assert!((1..20_000).contains(&estimates[1]), "{estimates:?}");
    // the parser, the estimate, the plan and the limits, for each of the two
    let log = logged(&db, 8).await;
    assert_eq!(log.len(), 8, "{log:?}");
    assert!(log.iter().all(|(_, _, rows)| *rows == 0), "{log:?}");

    let nested =
        "SELECT count() FROM bb_event WHERE kind = (SELECT toUInt16(max(content_len)) FROM events)";
    let got = dry_run(&db, &secrets, nested).await;
    let log = logged(&db, 12).await.split_off(8);
    let read: Vec<&Logged> = log.iter().filter(|(_, _, rows)| *rows > 0).collect();
    assert_eq!(
        got.subquery_rows,
        read.iter().map(|(_, _, rows)| rows).sum::<u64>()
    );
    assert_eq!(got.subquery_rows, 40_000);
    assert!(
        read.iter()
            .all(|(sql, kind, _)| kind == "Explain" && sql.starts_with("EXPLAIN ")),
        "{read:?}"
    );
    // no event has kind 13: the estimate used the value of the subquery
    assert_eq!(got.rows, 0);
}

// Property: a read of the events or of the sightings that neither a kind nor a `created_at` range narrows is `slow`,
// through its scan view, as a raw table with only an author, beside a narrow read, or with a literal that is not UTF-8;
// the same read with both is not, nor one with a kind, a lookup view of a stored or of an unknown id, a small table, an
// empty scan table or no table.
// Source of truth: docs/spec/api.md#sql-views ("slow without a kind and a `created_at` range"), and the rows that
// were written here.
#[tokio::test]
async fn dry_run_marks_a_scan() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let secrets = reader_secrets(&db);
    assert_eq!(
        dry_run(&db, &secrets, "SELECT count() FROM bb_event")
            .await
            .tables,
        []
    );
    scanned(&db, 20_000).await;
    db.clickhouse()
        .query("INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events")
        .execute()
        .await
        .unwrap();
    let range = "created_at BETWEEN 1798761600 AND 1799000000";
    let id = "5feceb66ffc86f38d952786c6d696c79c2dbc239dd4e91b46729d73a27fb57e9"; // SHA-256 of "0"
    for (slow, statement) in [
        (true, "SELECT count() FROM bb_event".to_owned()),
        (
            false,
            format!("SELECT count() FROM bb_event WHERE kind = 1 AND {range}"),
        ),
        (
            false,
            "SELECT count() FROM bb_event WHERE kind = 1".to_owned(),
        ),
        (
            true,
            "SELECT kind, count() FROM bb_sighting GROUP BY kind".to_owned(),
        ),
        (
            false,
            format!("SELECT count() FROM bb_sighting WHERE kind = 1 AND {range}"),
        ),
        (
            true,
            "SELECT count() FROM events WHERE pubkey = unhex(repeat('01', 32)) -- raw".to_owned(),
        ),
        (
            true,
            "SELECT count() FROM bb_event WHERE content = '\\xff'".to_owned(),
        ),
        (
            true,
            format!(
                "WITH a AS (SELECT id FROM bb_event WHERE kind = 1 AND {range}) \
                 SELECT count() FROM bb_event AS b INNER JOIN a ON a.id = b.id;"
            ),
        ),
        (
            true,
            format!(
                "(SELECT id FROM bb_event WHERE kind = 1 AND {range}) UNION ALL (SELECT id FROM bb_event)"
            ),
        ),
        (false, format!("SELECT id FROM bb_event_by_id(id = '{id}')")),
        (
            false,
            format!("SELECT id FROM bb_event_by_id(id = '{}')", "ab".repeat(32)),
        ),
        (false, "SELECT count() FROM bb_relay".to_owned()),
        (false, "SELECT number FROM numbers(3)".to_owned()),
    ] {
        let got = dry_run(&db, &secrets, &statement).await;
        assert_eq!(got.slow, slow, "{statement}: {got:?}");
    }
    let one = format!("SELECT id FROM bb_event_by_id(id = '{id}')");
    let got = dry_run(&db, &secrets, &one).await;
    // one granule of `events` at most
    assert!((1..=8_192).contains(&got.rows), "{got:?}");
    assert!(got.subquery_rows > 0, "{got:?}");
}

/// The rows of a month of sightings, and the bytes over which the engine writes their groups to the disk.
const ROWS: u64 = 90_000;
const GROUPS: u64 = 3_000_000;

// Property: a question for a month of `bb.sighting` whose groups do not fit writes none of them to the disk, and has
// the answer that it has without the settings, which writes them. A question for one day of the month has no need of
// them, a heavy subquery has it, and a statement that is none is not said to be over. Source of truth: the rows written
// here, and `ExternalAggregationWritePart` of `system.query_log`.
#[tokio::test]
async fn a_month_of_sightings_spills_nothing() {
    let db = TempDb::new().await;
    let run = async |sql: &str| db.clickhouse().query_raw(sql).execute().await.unwrap();
    canon_loader(&db).await;
    run("INSERT INTO relays (id, url, network, host) \
         SELECT number, concat('wss://r', toString(number), '.example'), 'clearnet', number FROM numbers(1, 50)")
    .await;
    for part in 0..3 {
        run(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT 1793491200 + cityHash64(n) % 2592000, SHA256(toString(n)), 1 + number % 50, 'live', 0, \
                    fromUnixTimestamp64Milli(toInt64(1793491200000 + number)), 20773, 1 \
             FROM (SELECT number, intDiv(number, 3) + {part} AS n FROM numbers({}))",
            ROWS / 3
        ))
        .await;
    }
    let from = format!("{}.bb_sighting", db.name());
    let month = format!("SELECT relay, count() AS n FROM {from} GROUP BY relay ORDER BY relay");
    let day = "created_at BETWEEN 1793491200 AND 1793491200 + 86399";
    let one_day = format!("SELECT count() FROM {from} WHERE {day}");
    let subquery = format!("SELECT (SELECT uniqExact(relay) FROM {from})");
    // as the user of `bigbrotr sql`, whose profile allows the two settings of the question
    let reader = db.store_as(&db.reader().await).await;
    let most = ROWS / 4;
    for (statement, over) in [
        (month.as_str(), true),
        (&one_day, false),
        (&subquery, true),
        ("SELECT count() FROM relays", false),
        ("SELECT nothing FROM nowhere", false),
        ("SET max_threads = 1", false),
    ] {
        assert_eq!(
            is_over(reader.clickhouse(), statement, most).await,
            over,
            "{statement}"
        );
    }

    let capped = (db.store().clickhouse().clone())
        .with_setting("max_threads", "4")
        // the engine writes only groups that it has split in two levels, by default from 100,000 of a thread on
        .with_setting("group_by_two_level_threshold", "1000")
        // it looks at its memory after each block
        .with_setting("max_block_size", "8192")
        .with_setting("max_bytes_before_external_group_by", GROUPS.to_string());
    let mut found: Vec<(Vec<(String, u64)>, u64)> = Vec::new();
    for (name, reader) in [("memory", capped.clone()), ("order", in_order(capped))] {
        let id = format!("{}_{name}", db.name());
        let rows = reader.query(&month).with_setting("query_id", id.clone());
        let rows = rows.fetch_all().await.unwrap();
        let written = format!(
            "SELECT ProfileEvents['ExternalAggregationWritePart'] FROM system.query_log \
             WHERE query_id = concat(?, '_{name}') AND type = 'QueryFinish'"
        );
        let log: Vec<u64> = db.query_log(&written, 1).await;
        found.push((rows, log[0]));
    }
    let [(plain, plain_wrote), (ordered, ordered_wrote)] = &found[..] else {
        panic!("two reads");
    };
    assert_eq!(plain, ordered);
    assert_eq!(plain.len(), 50);
    assert!(
        *plain_wrote > 0 && *ordered_wrote == 0,
        "{plain_wrote} {ordered_wrote}"
    );
}
