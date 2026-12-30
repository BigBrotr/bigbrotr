//! The format `bigbrotr.export/1` and its golden folders (docs/spec/data.md#export): `golden/parquet`, the whole record
//! of `fixture`, and `golden/jsonl`, one month of it.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use bigbrotr_jobs::io::export::ExportCmd;
use bigbrotr_jobs::io::folder::{Form, TABLES};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::fixture::{
    self, Dir, EVENT_LINE, command, duckdb, export, files, has_duckdb, rows, sorted, sums_hold,
};
use crate::schema;

const FORMS: [&str; 2] = ["parquet", "jsonl"];

fn golden(form: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/io/golden")
        .join(form)
}

fn manifest(folder: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(folder.join("MANIFEST.json")).unwrap()).unwrap()
}

// Property: the golden manifests are valid against the committed schema and name every file of their folder with its
// size and checksum, and a manifest with a key of the earlier form is not valid. Source of truth: `sha256sum` and the
// file system for the files; docs/spec/api.md#names for the earlier keys.
#[test]
fn golden_manifest_validates() {
    let schema = schema::manifest();
    for form in FORMS {
        let folder = golden(form);
        let manifest = manifest(&folder);
        assert_eq!(
            schema::errors(&schema, &schema, &manifest, ""),
            Vec::<String>::new()
        );
        sums_hold(&folder);
        let sums = std::fs::read_to_string(folder.join("SHA256SUMS")).unwrap();
        let listed: Vec<String> = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                format!(
                    "{}  {}",
                    f["sha256"].as_str().unwrap(),
                    f["path"].as_str().unwrap()
                )
            })
            .collect();
        assert_eq!(sums.lines().collect::<Vec<_>>(), listed);
        let mut there = files(&folder);
        there.retain(|f| !["MANIFEST.json", "MANIFEST.sig", "SHA256SUMS"].contains(&f.as_str()));
        let paths: Vec<&str> = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect();
        assert_eq!(paths, there);
        for file in manifest["files"].as_array().unwrap() {
            let path = folder.join(file["path"].as_str().unwrap());
            assert_eq!(file["bytes"], json!(std::fs::metadata(path).unwrap().len()));
        }
        // each key of the earlier manifest: beside the new one, and in its place
        for (at, old, new) in [
            ("/cut", "ins_max", "as_of"),
            ("", "created", "created_ms"),
            ("", "schema_version", "schema"),
            ("/files/0", "blake3", "sha256"),
        ] {
            let mut beside = manifest.clone();
            beside.pointer_mut(at).unwrap()[old] = json!("x");
            assert!(
                !schema::errors(&schema, &schema, &beside, "").is_empty(),
                "{old}"
            );
            let mut in_place = manifest.clone();
            let place = in_place.pointer_mut(at).unwrap().as_object_mut().unwrap();
            let value = place.remove(new).unwrap();
            place.insert(old.to_owned(), value);
            assert!(
                !schema::errors(&schema, &schema, &in_place, "").is_empty(),
                "{old} for {new}"
            );
        }
        // the bytes compare only between two exports of one engine version
        let mut unnamed = manifest.clone();
        unnamed["software"]
            .as_object_mut()
            .unwrap()
            .remove("clickhouse")
            .unwrap();
        assert!(!schema::errors(&schema, &schema, &unnamed, "").is_empty());
    }
}

/// The views of `bb` with the names and the types of their columns, as DuckDB names a type, from the reference
/// `migrations/clickhouse/SCHEMA.md`.
fn reference() -> BTreeMap<String, Vec<String>> {
    let duck = |ty: &str| {
        let ty = ty.replace('\\', "");
        let inner = ty
            .strip_prefix("Nullable(")
            .map_or(ty.as_str(), |t| &t[..t.len() - 1]);
        let name = match inner {
            "UInt64" => "UBIGINT",
            "UInt32" => "UINTEGER",
            "UInt16" => "USMALLINT",
            "Int64" => "BIGINT",
            "Float64" => "DOUBLE",
            "Bool" => "BOOLEAN",
            "Date" => "DATE",
            "DateTime64(3)" => "TIMESTAMP WITH TIME ZONE",
            "Array(String)" => "VARCHAR[]",
            "Array(Array(String))" => "VARCHAR[][]",
            "Map(String, UInt32)" => "MAP(VARCHAR, UINTEGER)",
            "Array(Tuple(first UInt16, last UInt16))" => {
                "STRUCT(first USMALLINT, last USMALLINT)[]"
            }
            text if text == "String" || text.starts_with("Enum8(") => "VARCHAR",
            other => other,
        };
        name.to_owned()
    };
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations/clickhouse/SCHEMA.md"),
    )
    .unwrap();
    text.split("\n## bb.")
        .skip(1)
        .map(|section| {
            let columns = section
                .lines()
                .filter(|l| l.starts_with("| ") && !l.starts_with("| Column |"))
                .map(|l| {
                    let mut cells = l[2..].split(" | ");
                    let name = cells.next().unwrap().replace('\\', "");
                    format!("{name} {}", duck(cells.next().unwrap()))
                });
            (
                section.lines().next().unwrap().to_owned(),
                columns.collect(),
            )
        })
        .collect()
}

/// The views that docs/spec/data.md#views says are in no folder.
fn not_in_a_folder() -> BTreeSet<String> {
    let spec = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/data.md"),
    )
    .unwrap();
    let rule = spec
        .lines()
        .find(|l| l.starts_with("- **Not in a folder.**"))
        .unwrap();
    rule.split('`')
        .filter_map(|w| Some(w.strip_prefix("bb.")?.to_owned()))
        .collect()
}

// Property: `views.sql` of a Parquet folder and the ClickHouse schema name the same views, but for those that the
// specification says a folder cannot give; each has the names, the order and the types of the columns of the reference,
// a lookup view as a macro. Those of a JSONL folder, which has no insert day, are among them. Source of truth:
// migrations/clickhouse/SCHEMA.md, which its own test compares with the views of a migrated database, and the rule "Not
// in a folder" of docs/spec/data.md#views.
#[test]
fn folder_has_the_views_of_the_schema() {
    if !has_duckdb() {
        return;
    }
    let reference = reference();
    for form in FORMS {
        let folder = golden(form);
        let views: BTreeSet<String> = duckdb(
            &folder,
            "SELECT view_name FROM duckdb_views() WHERE schema_name = 'bb' \
             UNION SELECT function_name FROM duckdb_functions() WHERE schema_name = 'bb'",
        )
        .into_iter()
        .collect();
        if form == "parquet" {
            let mut named = views.clone();
            named.extend(not_in_a_folder());
            assert_eq!(named.len(), views.len() + not_in_a_folder().len());
            assert_eq!(named, reference.keys().cloned().collect());
        }
        for view in &views {
            let args = match view.as_str() {
                "event_by_id" | "sightings_of" => "('x')",
                "events_of" => "('x', [])",
                "feed" => "(1)",
                "tagged" => "('t', 'x')",
                "relay_day" | "relay_kind_month" => "('')",
                _ => "",
            };
            let columns = duckdb(
                &folder,
                &format!(
                    "SELECT concat(column_name, ' ', column_type) FROM (DESCRIBE SELECT * FROM bb.{view}{args})"
                ),
            );
            let columns: Vec<String> = columns.iter().map(|c| c.replace('"', "")).collect();
            assert_eq!(columns, reference[view], "{form} {view}");
        }
    }
}

/// The columns of a record table that its file has under another name, `(table, column, its name in the file)`, or not at
/// all, with an empty name.
const ELSEWHERE: [(&str, &str, &str); 26] = [
    ("relays", "id", "relay_id"),
    // a number of the instance: the URL holds the host
    ("relays", "host", ""),
    // the URL is in the form of the rules of today
    ("relays", "norm_version", ""),
    // never published
    ("relays", "secret_path", ""),
    ("sessions", "relay", "relay_id"),
    ("transitions", "at", "observed_at"),
    ("transitions", "state", "change"),
    // the cut of the folder, and an instant beside it
    ("sessions", "ins", ""),
    ("transitions", "ins", ""),
    ("retention", "ins", ""),
    ("retention", "at", "observed_at"),
    ("retention", "n", "gone_events"),
    ("retention", "skipped", "kinds_skipped"),
    // computed from it
    ("retention", "kind", "kinds_skipped"),
    ("samples", "ins", "insert_day"),
    ("checks", "at", "checked_at"),
    ("events", "content_len", "received_bytes"),
    ("events", "ins", "insert_day"),
    // which row of an id wins the merge: a file has the winner
    ("events", "ver", ""),
    // no reader needs it: the level and the marks are in the file
    ("events", "lowered", ""),
    ("events", "search_text", ""),
    // computed from the filter, which is in the file
    ("sessions", "asked_from", "filter"),
    ("sessions", "asked_to", "filter"),
    ("sightings", "src", "import_id"),
    ("sightings", "ins", "insert_day"),
    // the base method and the access are two columns of the file
    ("sightings", "method", "access"),
];

// Property: each column of a record table that a folder holds is in its file, under its own name or the one of the list
// `ELSEWHERE`, or that list says that it is left out; so a new column of such a table is not left out in silence. The
// file of the requests, which are rows of `events`, has the columns of the file of events. Source of truth: the columns
// of a migrated database.
#[tokio::test]
async fn no_column_is_left_out_in_silence() {
    let db = TempDb::new().await;
    let mut listed = ELSEWHERE.to_vec();
    let columns_of = |name: &str| {
        let table = TABLES.iter().find(|t| t.name == name).unwrap();
        let columns = table.parquet.iter().map(|c| (c.name, c.kind));
        columns.collect::<Vec<_>>()
    };
    assert_eq!(columns_of("requests"), columns_of("events"));
    for table in TABLES.iter().filter(|t| t.name != "requests") {
        let columns: Vec<String> = db
            .clickhouse()
            .query("SELECT name FROM system.columns WHERE database = currentDatabase() AND table = ? ORDER BY position")
            .bind(table.name)
            .fetch_all()
            .await
            .unwrap();
        assert!(!columns.is_empty(), "{}", table.name);
        let in_file = |name: &str| table.parquet.iter().any(|c| c.name == name);
        for column in columns {
            let Some(n) = listed
                .iter()
                .position(|(t, c, _)| *t == table.name && *c == column)
            else {
                assert!(in_file(&column), "{}.{column} is in no file", table.name);
                continue;
            };
            let (_, _, name) = listed.swap_remove(n);
            assert!(name.is_empty() || in_file(name), "{}.{column}", table.name);
        }
    }
    assert_eq!(listed, [], "no column of the record");
}

// Property: DuckDB with `views.sql` reads every file of a golden folder; each table has the rows that the manifest
// says; `sig` is 128 hex characters in the files, zeros at `meta`, where the view gives NULL. Source of truth: DuckDB.
#[test]
fn duckdb_reads_golden() {
    if !has_duckdb() {
        return;
    }
    for form in FORMS {
        let folder = golden(form);
        let manifest = manifest(&folder);
        for (table, says) in manifest["tables"].as_object().unwrap() {
            let mut rows = 0;
            let mut n = 0;
            for file in manifest["files"].as_array().unwrap() {
                let path = file["path"].as_str().unwrap();
                if !path.starts_with(&format!("{table}/")) {
                    continue;
                }
                let read = if path.ends_with(".parquet") {
                    "read_parquet"
                } else {
                    "read_json"
                };
                let count: u64 = duckdb(&folder, &format!("SELECT count(*) FROM {read}('{path}')"))
                    [0]
                .parse()
                .unwrap();
                assert_eq!(file["rows"], json!(count), "{path}");
                rows += count;
                n += 1;
            }
            assert_eq!(
                (&says["rows"], &says["files"]),
                (&json!(rows), &json!(n)),
                "{table}"
            );
        }
        // every view reads; one row per event id, per relay URL, per session, per change, per horizon and per spot check
        for (view, table) in [
            ("bb.event", "events"),
            ("bb.relay", "relays"),
            ("bb.session", "sessions"),
            ("bb.transition", "transitions"),
            ("bb.retention", "retention"),
            ("bb.spot_check", "samples"),
        ] {
            let count = &duckdb(&folder, &format!("SELECT count(*) FROM {view}"))[0];
            assert_eq!(
                *count,
                manifest["tables"][table]["rows"].to_string(),
                "{form} {view}"
            );
        }
    }
    let folder = golden("parquet");
    let sigs = duckdb(
        &folder,
        "SELECT level, count(*), count(*) FILTER (regexp_full_match(sig, '[0-9a-f]{128}')), \
         count(*) FILTER (sig = repeat('0', 128)) FROM read_parquet('events/**/*.parquet') GROUP BY level ORDER BY level",
    );
    let level = |level: &str| {
        fixture::events()
            .iter()
            .filter(|e| e.ins <= fixture::CUT && e.level == level)
            .count()
    };
    assert_eq!(
        sigs,
        ["full", "lean", "meta"].map(|l| format!(
            "{l},{n},{n},{}",
            if l == "meta" { level(l) } else { 0 },
            n = level(l)
        ))
    );
    assert_eq!(
        duckdb(
            &folder,
            "SELECT level, count(sig) FROM bb.event GROUP BY level ORDER BY level"
        ),
        [
            format!("full,{}", level("full")),
            format!("lean,{}", level("lean")),
            "meta,0".to_owned()
        ]
    );
    // only a NIP-77 session has the set of the relay
    assert_eq!(
        duckdb(
            &folder,
            "SELECT id, method, remote_ids FROM bb.session ORDER BY id"
        ),
        ["1,live,NULL", "2,req,NULL", "3,req,NULL", "4,neg,4"]
    );
    // the checks of the relay a.example are its own two and the one of its host; the live bucket is no check of it
    assert_eq!(
        duckdb(
            &folder,
            "SELECT relay, type, status, reason, ms, health FROM bb.relay_check_latest ORDER BY ALL"
        ),
        [
            "wss://a.example,dns,ok,NULL,NULL,up".to_owned(),
            "wss://a.example,nip11,ok,NULL,NULL,up".to_owned(),
            "wss://a.example,open,ok,NULL,40,up".to_owned(),
            format!("{},nip11,fail,timeout,NULL,NULL", fixture::SECRET),
            format!("{},open,fail,timeout,NULL,NULL", fixture::SECRET),
        ]
    );
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let from = entry.unwrap().path();
        let to = to.join(from.file_name().unwrap());
        if from.is_dir() {
            copy(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

// Property: an `ssl` check, whose key has the port of the handshake, is a check of the relays of that port alone, and one
// with no port of the relays with no public certificate: two `wss` relays of a host on two ports, one with a port in its
// path, an IPv6 literal with a port and two with none, whose last group is no port, a `ws` relay and two overlay relays
// have one `ssl` row each. Source of truth: docs/spec/census.md#checks ("Not
// applicable"), on copies of the rows of the golden folder.
#[test]
fn an_ssl_check_is_of_its_port() {
    if !has_duckdb() {
        return;
    }
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ssl-{}", std::process::id()));
    copy(&golden("parquet"), &folder);
    let relays = "(VALUES ('wss://p.example:8443', 'p', 'clearnet'), ('wss://p.example', 'p', 'clearnet'), \
                  ('ws://p.example', 'p', 'clearnet'), ('wss://[2001:db8::1]:444', 'v6', 'clearnet'), \
                  ('wss://x.onion', 'x', 'tor'), ('wss://[2a01:4f8::1]', 'v6-a', 'clearnet'), \
                  ('wss://[2606:4700::1111]/x', 'v6-b', 'clearnet'), ('wss://x.onion:444', 'x', 'tor'), \
                  ('wss://p.example/a:8443', 'p', 'clearnet')) AS n (address, name, net)";
    let ssl = "(VALUES ('p', 443, 'ok'), ('p', 8443, 'fail'), ('p', NULL, 'skip'), ('v6', 444, 'ok'), ('x', NULL, 'skip'), \
               ('v6-a', 443, 'ok'), ('v6-b', 443, 'fail')) \
               AS n (name, tls, result)";
    for (file, rows) in [
        (
            "relays/part-0001.parquet",
            format!(
                "SELECT r.* REPLACE (address AS url, address AS relay, net AS network) \
                 FROM (SELECT * FROM read_parquet('relays/*.parquet') LIMIT 1) AS r, {relays}"
            ),
        ),
        (
            "checks/part-0001.parquet",
            format!(
                "SELECT c.* REPLACE (address AS url, address AS relay, name AS host) \
                 FROM (SELECT * FROM read_parquet('checks/*.parquet') WHERE type = 'open' LIMIT 1) AS c, {relays}"
            ),
        ),
        (
            "checks/part-0002.parquet",
            format!(
                "SELECT c.* REPLACE ('ssl' AS type, name AS host, tls AS port, result AS status) \
                 FROM (SELECT * FROM read_parquet('checks/*.parquet') WHERE type = 'dns' LIMIT 1) AS c, {ssl}"
            ),
        ),
    ] {
        duckdb(
            &folder,
            &format!("COPY ({rows}) TO '{file}' (FORMAT parquet)"),
        );
    }
    assert_eq!(
        duckdb(
            &folder,
            "SELECT relay, status FROM bb.relay_check_latest WHERE type = 'ssl' ORDER BY ALL"
        ),
        [
            "ws://p.example,skip",
            "wss://[2001:db8::1]:444,ok",
            "wss://[2606:4700::1111]/x,fail",
            "wss://[2a01:4f8::1],ok",
            "wss://p.example,ok",
            "wss://p.example/a:8443,ok",
            "wss://p.example:8443,fail",
            "wss://x.onion,skip",
            "wss://x.onion:444,skip",
        ]
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

// Property: a `nip11` and an `ssl` check that the installation held back are not the latest ones, as on the instance: the
// check before each stays, while an `open` held back is one. Source of truth: docs/spec/data.md#census-derived
// (`relay_latest`), on copies of the rows of the golden folder.
#[test]
fn a_check_held_back_is_not_the_latest() {
    if !has_duckdb() {
        return;
    }
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("held-{}", std::process::id()));
    copy(&golden("parquet"), &folder);
    let ssl = "SELECT c.* REPLACE ('ssl' AS type, 443 AS port) FROM read_parquet('checks/part-0000.parquet') AS c WHERE type = 'dns'";
    let held = format!(
        "SELECT * REPLACE (checked_at + INTERVAL 1 HOUR AS checked_at, 'skip' AS status, 'monitor' AS reason) \
         FROM (SELECT * FROM read_parquet('checks/part-0000.parquet') WHERE type IN ('open', 'nip11') UNION ALL {ssl})"
    );
    let rows = format!("{ssl} UNION ALL {held}");
    let file = "checks/part-0001.parquet";
    duckdb(
        &folder,
        &format!("COPY ({rows}) TO '{file}' (FORMAT parquet)"),
    );
    assert_eq!(
        duckdb(
            &folder,
            "SELECT type, status FROM bb.relay_check_latest WHERE relay = 'wss://a.example' ORDER BY ALL"
        ),
        ["dns,ok", "nip11,ok", "open,skip", "ssl,ok"]
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

// Property: SCHEMA.md of a folder names each column of its files with the type that DuckDB reads. Source of truth:
// DuckDB, `DESCRIBE` over each file.
#[test]
fn dictionary_is_the_files() {
    if !has_duckdb() {
        return;
    }
    for form in FORMS {
        let folder = golden(form);
        let text = std::fs::read_to_string(folder.join("SCHEMA.md")).unwrap();
        let stated = manifest(&folder);
        // The lines of a file with no row have no keys.
        let is_empty = |path: &String| {
            let files = stated["files"].as_array().unwrap();
            let file = files.iter().find(|f| f["path"] == **path);
            path.ends_with(".jsonl.zst") && file.is_some_and(|f| f["rows"] == 0)
        };
        for section in text.split("\n## ").skip(1) {
            let table = section.lines().next().unwrap();
            let says: Vec<String> = section
                .lines()
                .filter(|l| l.starts_with("| `"))
                .map(|l| {
                    let mut cells = l.split(" | ");
                    let name = cells.next().unwrap().trim_matches(['|', ' ', '`']);
                    format!("{name},{}", cells.next().unwrap())
                })
                .collect();
            for path in files(&folder)
                .iter()
                .filter(|f| f.starts_with(&format!("{table}/")) && !is_empty(f))
            {
                let columns = if path.ends_with(".parquet") {
                    let of = format!(
                        "SELECT column_name, column_type FROM (DESCRIBE FROM read_parquet('{path}', hive_partitioning = false))"
                    );
                    duckdb(&folder, &of)
                } else {
                    // a line has keys and no types
                    let of = format!(
                        "SELECT unnest(json_keys(json)) FROM (FROM read_ndjson_objects('{path}') LIMIT 1)"
                    );
                    duckdb(&folder, &of)
                        .iter()
                        .map(|key| format!("{key},"))
                        .collect()
                };
                assert_eq!(columns.len(), says.len(), "{path}");
                for (column, says) in columns.iter().zip(&says) {
                    let column = column.replace('"', "");
                    let same = if path.ends_with(".parquet") {
                        *says == column
                    } else {
                        says.starts_with(&column)
                    };
                    assert!(same, "{path}: {column}, not {says}");
                }
            }
        }
    }
}

// Property: each column of the golden files of `events` and `sightings` reads back in ClickHouse with its type, and
// its digest equals the one of the record that they were written from. Source of truth: the raw tables, read by the
// SQL of this test, and for the marks the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_types() {
    let db = fixture::record().await;
    let ch = db.clickhouse();
    for sql in [
        "CREATE TABLE back_events (id String, pubkey String, kind UInt16, created_at UInt64, \
         tags Array(Array(String)), content Nullable(String), sig String, level String, received_bytes UInt32, \
         insert_day Date, deletion_requested Bool, expired Bool, vanish_requested Bool) ENGINE = Memory",
        "CREATE TABLE back_sightings (id String, created_at UInt64, kind UInt16, url String, relay String, \
         method String, access String, import_id Nullable(UInt16), first_seen DateTime64(3, 'UTC'), insert_day Date) \
         ENGINE = Memory",
        "CREATE TABLE marks (id String, deletion_requested Bool, expired Bool, vanish_requested Bool) ENGINE = Memory",
    ] {
        fixture::exec(&db, sql).await;
    }
    let marks: Vec<String> = fixture::events()
        .iter()
        .map(|e| {
            format!(
                "('{}', {}, {}, {})",
                e.id(),
                e.deletion_requested,
                e.expired,
                e.vanish_requested
            )
        })
        .collect();
    fixture::exec(
        &db,
        &format!("INSERT INTO marks VALUES {}", marks.join(", ")),
    )
    .await;
    let folder = golden("parquet");
    for table in ["events", "sightings"] {
        for path in files(&folder)
            .iter()
            .filter(|f| f.starts_with(&format!("{table}/")))
        {
            let mut insert =
                ch.insert_formatted_with(format!("INSERT INTO back_{table} FORMAT Parquet"));
            insert
                .send(std::fs::read(folder.join(path)).unwrap().into())
                .await
                .unwrap();
            insert.end().await.unwrap();
        }
    }
    let record_events = format!(
        "SELECT lower(hex(e.id)) AS id, lower(hex(e.pubkey)) AS pubkey, e.kind AS kind, e.created_at AS created_at, \
         e.tags AS tags, if(e.level = 'full', e.content, NULL) AS content, lower(hex(e.sig)) AS sig, \
         toString(e.level) AS level, e.content_len AS received_bytes, toDate(e.ins) AS insert_day, \
         m.deletion_requested AS deletion_requested, m.expired AS expired, m.vanish_requested AS vanish_requested \
         FROM events AS e FINAL INNER JOIN marks AS m ON m.id = lower(hex(e.id)) WHERE e.ins <= {}",
        fixture::CUT
    );
    let record_sightings = format!(
        "SELECT lower(hex(s.id)) AS id, s.created_at AS created_at, toUInt16(s.kind) AS kind, r.url AS url, \
         if(r.url = 'ws://a.example', 'wss://a.example', r.url) AS relay, \
         splitByChar('_', toString(s.method))[1] AS method, if(s.method >= 'live_auth', 'auth', 'anon') AS access, \
         if(s.src = 0, NULL, s.src) AS import_id, CAST(s.first_seen AS DateTime64(3, 'UTC')) AS first_seen, \
         toDate(s.ins) AS insert_day \
         FROM sightings AS s FINAL INNER JOIN relays AS r ON r.id = s.relay WHERE s.ins <= {}",
        fixture::CUT
    );
    for (table, record) in [("events", record_events), ("sightings", record_sightings)] {
        let columns: Vec<(String, String)> = ch
            .query("SELECT name, type FROM system.columns WHERE database = currentDatabase() AND table = ? ORDER BY position")
            .bind(format!("back_{table}"))
            .fetch_all()
            .await
            .unwrap();
        for (column, kind) in columns {
            let digest = |from: &str| {
                format!(
                    "SELECT count(), sum(cityHash64(id, ifNull(toString({column}), 'NULL'), isNull({column}))), \
                     any(toTypeName({column})), countIf(NOT isValidUTF8(ifNull(toString({column}), ''))) FROM {from}"
                )
            };
            let back: (u64, u64, String, u64) = ch
                .query(&digest(&format!("back_{table}")))
                .fetch_one()
                .await
                .unwrap();
            let written: (u64, u64, String, u64) = ch
                .query(&digest(&format!("({record})")))
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(back, written, "{table}.{column}");
            assert_eq!((back.2, back.3), (kind, 0), "{table}.{column}");
            assert!(back.0 > 0);
        }
    }
}

/// The month of the golden JSONL folder.
fn november(out: &Path) -> ExportCmd {
    ExportCmd {
        format: Form::Jsonl,
        since: Some("2026-11".to_owned()),
        until: Some("2026-11".to_owned()),
        ..command(out)
    }
}

/// The two files of a folder that list the others.
const LISTS: [&str; 2] = ["MANIFEST.json", "SHA256SUMS"];

/// Where a Parquet file names the ClickHouse `version` that wrote it, the last text of its footer.
fn writer(file: &[u8], version: &str) -> Range<usize> {
    let (release, _) = version.rsplit_once('.').unwrap();
    let name = format!("ClickHouse version {release} (build ");
    let at = file.windows(name.len()).rposition(|w| w == name.as_bytes());
    let at = at.unwrap_or_else(|| panic!("no {name:?} in the file"));
    let end = file[at..].iter().position(|b| *b == b')').unwrap();
    at..at + end + 1
}

/// A Parquet file without the name of its writer: the text goes, and the two lengths that count it: its own, the byte
/// before it, and the one of the footer, the four bytes before the last four.
fn without_writer(file: &[u8], version: &str) -> Vec<u8> {
    let Range { start, end } = writer(file, version);
    let named = u8::try_from(end - start).unwrap();
    let mut out = [&file[..start], &file[end..]].concat();
    out[start - 1] = out[start - 1].wrapping_sub(named);
    let at = out.len() - 8;
    let length: &mut [u8; 4] = (&mut out[at..at + 4]).try_into().unwrap();
    *length = u32::from_le_bytes(*length)
        .wrapping_sub(named.into())
        .to_le_bytes();
    out
}

/// The README of a folder with `to` for the ClickHouse `version`, which its line on the software names.
fn with_version(readme: &[u8], version: &str, to: &str) -> Vec<u8> {
    let text = std::str::from_utf8(readme).unwrap();
    let line = |version: &str| format!(", ClickHouse {version}\n");
    assert_eq!(text.matches(&line(version)).count(), 1, "{text}");
    text.replace(&line(version), &line(to)).into_bytes()
}

/// The manifest and the sums of a folder, `lists`, with the size and the checksum of `new` for those of the file `old`.
fn listed(lists: [String; 2], path: &str, old: &[u8], new: &[u8]) -> [String; 2] {
    let sum = |bytes: &[u8]| hex::encode(Sha256::digest(bytes));
    let size = |n: usize| format!("\"path\": \"{path}\",\n      \"bytes\": {n},");
    lists.map(|list| {
        list.replace(&size(old.len()), &size(new.len()))
            .replace(&sum(old), &sum(new))
    })
}

/// The files of a folder without what names the engine that wrote them: `software.clickhouse`, the line of the README
/// on the software, the writer in each Parquet file, the sizes and checksums of these files, which become those of the
/// files without it, and the signature of all that.
fn without_engine(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let engine = manifest(folder)["software"]["clickhouse"].clone();
    let version = engine.as_str().unwrap();
    let mut lists = LISTS.map(|name| std::fs::read_to_string(folder.join(name)).unwrap());
    lists[0] = lists[0].replacen(&format!("\"clickhouse\": {engine}"), "\"clickhouse\"", 1);
    let mut out = BTreeMap::new();
    for path in files(folder) {
        if path == "MANIFEST.sig" {
            continue;
        }
        let file = std::fs::read(folder.join(&path)).unwrap();
        let bare = if path.ends_with(".parquet") {
            without_writer(&file, version)
        } else if path == "README.md" {
            with_version(&file, version, "")
        } else {
            file.clone()
        };
        lists = listed(lists, &path, &file, &bare);
        out.insert(path, bare);
    }
    for (name, list) in LISTS.iter().zip(lists) {
        out.insert((*name).to_owned(), list.into_bytes());
    }
    out
}

// Property: an export of the record of `fixture` writes the golden folders again, byte for byte but for what names the
// engine: another patch release of ClickHouse than the one that wrote them runs this test too, and the format promises
// equal bytes for one version (docs/spec/data.md#export, "Equal bytes"). So a change of the format, of a value, of the
// order of the rows, or of the way the engine encodes them, is seen here. Source of truth: the committed folders,
// which the other tests of this file read. After a change that is meant: copy the folder that this test names over
// `tests/io/golden`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_is_written_again() {
    let db = fixture::record().await;
    let dir = Dir::new(&db);
    export(&db, command(&dir.join("parquet"))).await.unwrap();
    export(&db, november(&dir.join("jsonl"))).await.unwrap();
    let mut other = Vec::new();
    for form in FORMS {
        sums_hold(&dir.join(form));
        let [new, old] = [dir.join(form), golden(form)].map(|f| without_engine(&f));
        let names: BTreeSet<&String> = new.keys().chain(old.keys()).collect();
        let differs = names.into_iter().filter(|f| new.get(*f) != old.get(*f));
        other.extend(differs.map(|f| format!("{form}/{f}")));
    }
    assert!(
        other.is_empty(),
        "other files in {}: {other:?}",
        dir.join("").display()
    );
}

// Property: a golden folder is signed as every folder of an installation with a key: `MANIFEST.sig` signs its
// `MANIFEST.json` by the key that its `source.npub` names. Source of truth: BIP-340 by its text (`fixture::sig_holds`).
#[test]
fn golden_is_signed() {
    for form in FORMS {
        let npub = manifest(&golden(form))["source"]["npub"].clone();
        assert_eq!(npub, fixture::NPUB);
        assert!(fixture::sig_holds(&golden(form), fixture::NPUB), "{form}");
    }
}

// Property: `without_writer` makes the files of two versions of ClickHouse equal, also when the text of one is longer,
// and hides nothing else: a change of any other byte stays a change. Source of truth: the footer of a golden file, and
// the same file with the text that ClickHouse 26.8.100 would write.
#[test]
fn only_the_writer_is_left_out() {
    let folder = golden("parquet");
    let software = &manifest(&folder)["software"]["clickhouse"];
    let version = software.as_str().unwrap();
    let file = std::fs::read(folder.join("samples/part-0000.parquet")).unwrap();
    let bare = without_writer(&file, version);
    let name = writer(&file, version);

    let later = format!("ClickHouse version 26.8.100 (build {})", "7b".repeat(20));
    let longer = u8::try_from(later.len() - name.len()).unwrap();
    assert!(longer > 0);
    let mut other = [&file[..name.start], later.as_bytes(), &file[name.end..]].concat();
    other[name.start - 1] += longer;
    let at = other.len() - 8;
    other[at] = other[at].checked_add(longer).unwrap();
    assert_eq!(without_writer(&other, "26.8.100.7"), bare);

    for at in (0..file.len()).filter(|at| !name.contains(at)) {
        let mut changed = file.clone();
        changed[at] ^= 1;
        assert_ne!(without_writer(&changed, version), bare, "byte {at}");
    }
}

// Property: `without_engine` makes the folders of two patch releases of ClickHouse equal. Source of truth: a golden folder
// with another release in each place that names the one that wrote it: the manifest, the README and the Parquet files.
#[test]
fn another_release_writes_the_same_folder() {
    let old = golden("parquet");
    let new =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("release-{}", std::process::id()));
    copy(&old, &new);
    let version = manifest(&old)["software"]["clickhouse"]
        .as_str()
        .unwrap()
        .to_owned();
    // the release has as many characters as the one of the golden folder, and the whole version has not
    let (release, _) = version.rsplit_once('.').unwrap();
    let other = release.replace(|c: char| c.is_ascii_digit(), "9");
    let later = format!("{other}.100");
    let mut lists = LISTS.map(|name| std::fs::read_to_string(old.join(name)).unwrap());
    lists[0] = lists[0].replacen(&format!("\"{version}\""), &format!("\"{later}\""), 1);
    for path in files(&old) {
        let file = std::fs::read(old.join(&path)).unwrap();
        let written = if path.ends_with(".parquet") {
            let at = writer(&file, &version);
            let name = std::str::from_utf8(&file[at.clone()])
                .unwrap()
                .replace(release, &other);
            [&file[..at.start], name.as_bytes(), &file[at.end..]].concat()
        } else if path == "README.md" {
            with_version(&file, &version, &later)
        } else {
            continue;
        };
        assert_ne!(written, file, "{path}");
        lists = listed(lists, &path, &file, &written);
        std::fs::write(new.join(&path), written).unwrap();
    }
    for (name, list) in LISTS.iter().zip(lists) {
        std::fs::write(new.join(name), list).unwrap();
    }
    sums_hold(&new);
    let [new_files, old_files] = [&new, &old].map(|folder| without_engine(folder));
    let names: BTreeSet<&String> = new_files.keys().chain(old_files.keys()).collect();
    let differs: Vec<_> = (names.into_iter())
        .filter(|name| new_files.get(*name) != old_files.get(*name))
        .collect();
    assert!(differs.is_empty(), "{differs:?}");
    std::fs::remove_dir_all(&new).unwrap();
}

// Property: `bb.relay` of a golden folder gives each URL the software and the version of the document of its latest
// `nip11` check up to the cut: not those of a check after it, and NULL for a URL whose latest check got no document or
// that no check asked. Source of truth: the checks and the documents of `fixture`, written by hand.
#[test]
fn relays_state_their_software() {
    if !has_duckdb() {
        return;
    }
    for form in FORMS {
        let stated = duckdb(
            &golden(form),
            "SELECT concat_ws(' ', relay_id, software, version) FROM bb.relay \
             WHERE relay_id IN (1, 3) OR software IS NOT NULL OR version IS NOT NULL ORDER BY relay_id",
        );
        assert_eq!(stated, ["1 https://a.example/relay 1.0", "3"], "{form}");
    }
}

// Property: `bb.event` of a golden folder gives each event of the record up to the cut with every value and mark, and
// `bb.sighting` one row per event, canonical relay, method, access and import run with the first time. Source of
// truth: the fixture, whose values and marks are written by hand.
#[test]
fn golden_is_the_record() {
    if !has_duckdb() {
        return;
    }
    let folder = golden("parquet");
    let events = fixture::events();
    let mut lines: Vec<String> = events
        .iter()
        .filter(|e| e.ins <= fixture::CUT)
        .map(fixture::Stored::line)
        .collect();
    lines.sort();
    assert_eq!(
        rows(&folder, &format!("SELECT {EVENT_LINE} FROM bb.event")),
        lines
    );

    let mut seen: BTreeMap<String, i64> = BTreeMap::new();
    for (n, event) in events
        .iter()
        .enumerate()
        .filter(|(_, e)| e.ins <= fixture::CUT)
    {
        for s in fixture::sightings(n, event) {
            let (method, access) = fixture::access(s.method);
            let import = if s.src == 0 {
                "-".to_owned()
            } else {
                s.src.to_string()
            };
            let key = format!(
                "{}|{}|{}|{}|{method}|{access}|{import}|{}",
                event.id(),
                event.event.created_at,
                event.event.kind.0,
                fixture::urls(s.relay).1,
                fixture::day(s.ins)
            );
            seen.entry(key)
                .and_modify(|at| *at = (*at).min(s.at))
                .or_insert(s.at);
        }
    }
    let seen: Vec<String> = seen
        .into_iter()
        .map(|(key, at)| format!("{key}|{at}"))
        .collect();
    let line = "concat_ws('|', id, created_at, kind, relay, method, access, \
                coalesce(CAST(import_id AS VARCHAR), '-'), insert_day, epoch_ms(first_seen))";
    assert_eq!(
        rows(&folder, &format!("SELECT {line} FROM bb.sighting")),
        sorted(seen)
    );
}
