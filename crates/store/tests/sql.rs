//! `bigbrotr sql` (docs/spec/cli.md#sql): one statement as `reader`, on the engines of compose.yaml, parsed as the
//! binary parses it (`StoreCmd` flattened into its tree) and run through `StoreCmd::run`. In a test database the views
//! of `bb` are `<db>.bb_<name>` (docs/spec/code.md#isolation), so the statements name `bb_event`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use bigbrotr_store::sql::{self, SqlDoc};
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

/// `bigbrotr sql <args>` as the binary parses it, run with the secret files of `secrets`.
async fn sql(db: &TempDb, secrets: &Path, args: &[&str]) -> Result<SqlDoc, Error> {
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
        Ok(Report::Sql(doc)) => Ok(doc),
        Ok(other) => panic!("{other:?}"),
        Err(e) => Err(e),
    }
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

    let who = sql(&db, &secrets, &["SELECT currentUser() AS u"])
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&who).unwrap()["items"],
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

    let set = sql(&db, &secrets, &["SET max_execution_time = 3600"])
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(&set).unwrap()["items"], json!([]));
    let raised = sql(
        &db,
        &secrets,
        &["SELECT getSetting('max_execution_time') AS t SETTINGS max_execution_time = 3600"],
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(&raised).unwrap()["items"],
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
// control byte and non-ASCII comes back as written; a NULL is JSON null; a `?` in a literal is no parameter; a number
// wider than 64 bits and a decimal keep every digit; a FORMAT clause is refused, never read as rows. Source of truth:
// the fixture values written here (the id is 32 times its byte), docs/spec/cli.md#sql and #json-contract, the batch row
// written here.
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
             VALUES (1, 'collect', to_timestamp(1797000000.123), 20000, 3, 5)",
        )
        .await
        .unwrap();
    let doc = sql(
        &db,
        &secrets,
        &["SELECT kind, id, content, '?' AS q FROM bb_event ORDER BY id"],
    )
    .await
    .unwrap();
    let text = serde_json::to_string(&doc).unwrap();
    let want = json!({
        "format": "bigbrotr.sql/1",
        "ok": true,
        "items": [
            { "kind": 1, "id": "01".repeat(32), "content": hostile, "q": "?" },
            { "kind": 7, "id": "02".repeat(32), "content": null, "q": "?" },
            { "kind": 1, "id": "03".repeat(32), "content": "plain", "q": "?" },
        ],
        "next": null,
    });
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), want);
    assert!(
        text.starts_with(r#"{"format":"bigbrotr.sql/1","ok":true,"items":[{"kind":1,"id":"#),
        "{text}"
    );
    let objects: Vec<Value> = doc
        .items
        .objects()
        .map(|o| serde_json::from_str(&serde_json::to_string(&o).unwrap()).unwrap())
        .collect();
    assert_eq!(Value::Array(objects), want["items"]);
    let c = &doc.connection;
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
    assert_eq!(doc.summary.result_rows, Some(3));
    assert!(doc.items.columns[0].is_number() && !doc.items.columns[1].is_number());

    // Every digit of a wide number: the largest UInt64 and UInt128, a negative Int256, a Decimal(38, 9), a NULL
    // UInt64 and an array of UInt64.
    let wide = sql(
        &db,
        &secrets,
        &["SELECT toUInt64(18446744073709551615) AS a, toUInt128('340282366920938463463374607431768211455') AS b, \
           toInt256('-57896044618658097711785492504343953926634992332820282019728792003956564819968') AS c, \
           toDecimal128('12345678901234567890.123456789', 9) AS d, CAST(NULL AS Nullable(UInt64)) AS e, \
           toInt64(-9223372036854775808) AS f, [toUInt64(1)] AS g, 0.1 AS h"],
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_string(&wide.items).unwrap(),
        "[{\"a\":18446744073709551615,\"b\":\"340282366920938463463374607431768211455\",\
         \"c\":\"-57896044618658097711785492504343953926634992332820282019728792003956564819968\",\
         \"d\":\"12345678901234567890.123456789\",\"e\":null,\"f\":-9223372036854775808,\"g\":[\"1\"],\"h\":0.1}]"
    );

    let refused = sql(&db, &secrets, &["SELECT 1 AS x FORMAT CSV"])
        .await
        .unwrap_err();
    let (exit, text) = exit_and_text(&refused);
    assert_eq!(exit, 2, "{text}");
    assert!(text.contains("FORMAT"), "{text}");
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
// Enum8 whose names Parquet keeps as an ENUM byte array, which reads as String. Race: the file appears whole: a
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

    let doc = sql(&db, &secrets, &[statement, "--out", path.to_str().unwrap()])
        .await
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"PAR1") && bytes.ends_with(b"PAR1"));
    let out = doc.out.as_ref().unwrap();
    assert_eq!(
        (out.rows, out.bytes),
        (10_000, u64::try_from(bytes.len()).unwrap())
    );
    assert_eq!(serde_json::to_value(&doc).unwrap()["items"], json!([]));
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
            let t = if n == "level" { "String".to_owned() } else { t };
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

    // An answer that is not Parquet (a FORMAT clause, a SET with no result set) is refused and leaves no file.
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

// Property: a value that starts with `=`, `+`, `-`, `@`, a tab or a carriage return comes out of `--out x.csv` with
// a leading `'`, so a spreadsheet never runs it; the cells keep their columns (quotes, commas and line ends quoted as
// RFC 4180 says) and NULL is `\N`, as ClickHouse writes it. Source of truth: docs/spec/security.md#output, RFC 4180,
// and the CSV of ClickHouse for NULL.
#[tokio::test]
async fn csv_cells_are_not_formulas() {
    let db = TempDb::new().await;
    let secrets = reader_secrets(&db);
    let dir = folder();
    let path = dir.join("x.CSV");
    let doc = sql(
        &db,
        &secrets,
        &[
            "SELECT '=HYPERLINK(\"x\")' AS a, '+1' AS b, -5 AS c, '@cmd' AS d, '\tx' AS e, '\rx' AS f, 'a,b' AS g, \
             'plain' AS h, CAST(NULL AS Nullable(String)) AS i, 'two\nlines' AS j",
            "--out",
            path.to_str().unwrap(),
        ],
    )
    .await
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        text,
        "a,b,c,d,e,f,g,h,i,j\r\n\"'=HYPERLINK(\"\"x\"\")\",'+1,'-5,'@cmd,'\tx,\"'\rx\",\"a,b\",plain,\\N,\"two\nlines\"\r\n"
    );
    let out = doc.out.unwrap();
    assert_eq!(
        (out.rows, out.bytes),
        (1, u64::try_from(text.len()).unwrap())
    );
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
