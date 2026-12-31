//! The anonymous reader `reader_public`: its reads, and its budget, which the engine holds with no setting from the
//! client (docs/spec/api.md#sql-limits, docs/spec/api.md#budget).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_store::migrations::{CLICKHOUSE, STATISTICS, VIEWS, statements, view};
use bigbrotr_store::testkit::TempDb;
use regex::Regex;

use crate::fixture::{self, C1, E1};

/// The rows of the anonymous budget: `max_rows_to_read` of docs/spec/api.md#budget.
const BUDGET: u64 = 20_000_000;

/// The rows of `sql` as `user`, or the error. No setting goes with the statement.
async fn read(db: &TempDb, user: &str, sql: &str) -> Result<Vec<String>, String> {
    db.clickhouse_as(user)
        .query_raw(&fixture::views(db, sql))
        .fetch_all()
        .await
        .map_err(|e| e.to_string())
}

/// A read of about 30 ms of CPU, which answers 500000. A thread asks for a CPU slot again after 10 ms of CPU, so a
/// shorter read answers also when none is free.
const WORK: &str =
    "SELECT toString(count()) FROM numbers(500000) WHERE length(MD5(toString(number))) = 16";

/// The queries of `user` that run now.
async fn running(db: &TempDb, user: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.processes WHERE user = ?")
        .bind(user)
        .fetch_one()
        .await
        .unwrap()
}

/// The rows that `EXPLAIN ESTIMATE` of `sql` counts as `user`, or the error. No setting goes with the statement.
async fn estimate(db: &TempDb, user: &str, sql: &str) -> Result<u64, String> {
    let sql = format!("EXPLAIN ESTIMATE {}", fixture::views(db, sql));
    db.clickhouse_as(user)
        .query_raw(&sql)
        .fetch_all::<(String, String, u64, u64, u64)>()
        .await
        .map(|reads| reads.iter().map(|(_, _, _, rows, _)| rows).sum())
        .map_err(|e| e.to_string())
}

// Property: an anonymous read of a scan view, and of a view with parameters as the core sends it, gives the rows that
// `reader` gets, though both set a setting in their definition and `readonly = 1` refuses one in the query: `bb.event`
// with one kind and a one-day range, and `bb.sightings_of`, whose URLs come through the relay map. Source of truth: the
// answer of `reader`, and the id and the four copies of the event that the fixture writes on that day.
#[tokio::test]
async fn public_reads_scan_views() {
    let db = TempDb::new().await;
    fixture::write(&db).await;
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let day = C1 - C1 % 86_400;
    let of_one = |name: &str| view(name, &[("id", &format!("'{E1}'"))]);
    let event = format!(
        "SELECT formatRowNoNewline('TSV', *) FROM bb.event \
         WHERE kind = (SELECT any(kind) FROM {}) AND created_at >= {day} \
         AND created_at < {day} + 86400 ORDER BY id",
        of_one("event_found")
    );
    let sightings = format!(
        "SELECT formatRowNoNewline('TSV', *) AS r FROM {} ORDER BY r",
        of_one("bb.sightings_of")
    );
    let events = read(&db, &public, &event).await.unwrap();
    assert!(events.iter().any(|r| r.starts_with(E1)), "{events:?}");
    assert_eq!(events, read(&db, &reader, &event).await.unwrap());
    let copies = read(&db, &public, &sightings).await.unwrap();
    assert_eq!(copies.len(), 4, "{copies:?}");
    assert_eq!(copies, read(&db, &reader, &sightings).await.unwrap());
}

// Property: the engine holds the anonymous budget for a statement that carries no setting. A read of exactly 20 M rows
// answers, also two at once: the budget is of a query. One row more fails with TOO_MANY_ROWS, and so does its EXPLAIN
// ESTIMATE; the limit counts the rows of the whole statement, so two subqueries of 15 M rows each fail too. A query
// over 1 GB and one over 5 s fail with the error of the limit. Source of truth: the values of docs/spec/api.md#budget,
// the row counts of the table written here, and the error codes of the engine.
#[tokio::test]
async fn public_budget_is_of_the_engine() {
    let db = TempDb::new().await;
    for sql in [
        "CREATE TABLE wide (part UInt8, n UInt8) ENGINE = MergeTree PARTITION BY part ORDER BY tuple()".to_owned(),
        format!("INSERT INTO wide SELECT number = {BUDGET}, 1 FROM numbers({BUDGET} + 1)"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let public = db.reader_public().await;
    // a table of this test is closed to it, as any table that no answer reads
    let grant = format!("GRANT SELECT ON wide TO {public}");
    db.clickhouse().query(&grant).execute().await.unwrap();
    let at = "SELECT toString(sum(n)) FROM bigbrotr.wide WHERE part = 0";
    let over = "SELECT toString(sum(n)) FROM bigbrotr.wide";
    let (a, b) = tokio::join!(read(&db, &public, at), read(&db, &public, at));
    assert_eq!(
        [a, b],
        [Ok(vec![BUDGET.to_string()]), Ok(vec![BUDGET.to_string()])]
    );
    assert_eq!(estimate(&db, &public, at).await, Ok(BUDGET));
    let error = estimate(&db, &public, over).await;
    assert!(
        error.as_ref().is_err_and(|e| e.contains("TOO_MANY_ROWS")),
        "the estimate: {error:?}"
    );
    let halves = "SELECT toString((SELECT count() FROM numbers(15000000)) + (SELECT count() FROM numbers(15000001)))";
    for (sql, code) in [
        (over, "TOO_MANY_ROWS"),
        (halves, "TOO_MANY_ROWS"),
        // One allocation of 1.2 GB, which the engine refuses before it takes any.
        (
            "SELECT toString(length(range(materialize(toUInt64(150000000)))))",
            "MEMORY_LIMIT_EXCEEDED",
        ),
        // Over 20 s of CPU. Not a sleep: its thread would keep a CPU slot of the other tests for the whole 5 s.
        (
            "SELECT toString(count()) FROM numbers(20000000) WHERE length(SHA512(repeat(toString(number), 200))) = 64",
            "TIMEOUT_EXCEEDED",
        ),
    ] {
        let error = read(&db, &public, sql).await;
        assert!(
            error.as_ref().is_err_and(|e| e.contains(code)),
            "{sql}: {error:?}"
        );
    }
    assert_eq!(
        read(&db, &db.reader().await, over).await,
        Ok(vec![(BUDGET + 1).to_string()]),
        "the operator has no row limit"
    );
}

// Property: a client that does not read its answer stops no other read. While 7 of them each hold an answer of 20 MB
// (7 is every CPU slot of `reads_public` on up to 31 cores), an eighth anonymous read answers. Each held one keeps a
// query slot; those are 8, and none of the operator's: with the eighth held, the ninth fails with
// TOO_MANY_SIMULTANEOUS_QUERIES, and `reader` answers; with a slot free again, `reader_public` answers. Source of
// truth: the 8 of docs/spec/api.md#budget, docs/spec/api.md#public-slots, and system.processes read as the admin user.
#[tokio::test]
async fn public_fills_only_its_slots() {
    let db = TempDb::new().await;
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let hold = async || {
        let mut rows = db
            .clickhouse_as(&public)
            .query("SELECT repeat('x', 1000000) FROM numbers(20)")
            .fetch::<String>()
            .unwrap();
        assert!(rows.next().await.unwrap().is_some());
        rows
    };
    let mut held = Vec::new();
    for _ in 0..7 {
        held.push(hold().await);
    }
    assert_eq!(
        read(&db, &public, WORK).await,
        Ok(vec!["500000".to_owned()]),
        "the eighth, beside 7 clients that do not read"
    );
    // An answered query stays in the list of the server for a moment.
    while running(&db, &public).await > 7 {}
    held.push(hold().await);
    let ninth = read(&db, &public, "SELECT '1'").await;
    assert!(
        ninth
            .as_ref()
            .is_err_and(|e| e.contains("TOO_MANY_SIMULTANEOUS_QUERIES")),
        "{ninth:?}"
    );
    assert_eq!(
        read(&db, &reader, "SELECT '1'").await,
        Ok(vec!["1".to_owned()])
    );
    drop(held);
    while running(&db, &public).await == 8 {}
    assert_eq!(
        read(&db, &public, "SELECT '1'").await,
        Ok(vec!["1".to_owned()])
    );
}

// Property: an anonymous read that finds the memory of all anonymous reads used fails at once: it does not wait for
// memory, which would keep its CPU slot from the others. One read holds two sets of 134 MB and works on; a second asks
// for 200 MB in one allocation. Alone it answers; beside the first, where the user has 400 MB, it fails with
// MEMORY_LIMIT_EXCEEDED after no wait, the first still runs, and a small read answers. The user has no limit of time or
// rows, so only the memory decides. Source of truth: docs/spec/api.md#public-slots, and the counter of the engine for
// the wait in system.query_log (5 s with the default of ClickHouse).
#[tokio::test]
async fn public_memory_makes_no_read_wait() {
    let db = TempDb::new().await;
    let public = db.reader_public().await;
    db.clickhouse()
        .query(&format!(
            "ALTER USER {public} SETTINGS PROFILE 'bb_public', max_execution_time = 0, max_rows_to_read = 0, \
             max_memory_usage = 400000000, max_memory_usage_for_user = 400000000"
        ))
        .execute()
        .await
        .unwrap();
    let large = "SELECT toString(length(range(materialize(toUInt64(25000000)))))";
    assert_eq!(
        read(&db, &public, large).await,
        Ok(vec!["25000000".to_owned()]),
        "alone"
    );
    let ch = db.clickhouse_as(&public);
    let first = tokio::spawn(async move {
        ch.query(
            "SELECT count() FROM numbers(1000000000000) \
             WHERE cityHash64(number) IN (SELECT number FROM numbers(4000000)) \
             OR sipHash64(number) IN (SELECT number + 5000000000 FROM numbers(4000000))",
        )
        .execute()
        .await
    });
    // The rows of the two sets, and one more: the sets are built.
    let sets_built = async || -> bool {
        db.clickhouse()
            .query("SELECT toUInt8(max(read_rows) > 8000000) FROM system.processes WHERE user = ?")
            .bind(&public)
            .fetch_one::<u8>()
            .await
            .unwrap()
            == 1
    };
    while !sets_built().await {
        assert!(!first.is_finished(), "the first read ended");
    }
    let second = read(&db, &public, large).await;
    let small = read(&db, &public, WORK).await;
    let runs = !first.is_finished();
    db.clickhouse()
        .query("KILL QUERY WHERE user = ? SYNC")
        .bind(&public)
        .execute()
        .await
        .unwrap();
    let first = first.await.unwrap();
    assert!(
        second
            .as_ref()
            .is_err_and(|e| e.contains("MEMORY_LIMIT_EXCEEDED")),
        "{second:?}"
    );
    assert_eq!(small, Ok(vec!["500000".to_owned()]));
    assert!(runs, "the first read ended: {first:?}");
    let waited: Vec<u64> = db
        .query_log(
            &format!(
                "SELECT ProfileEvents['MemoryOvercommitWaitTimeMicroseconds'] FROM system.query_log \
                 WHERE current_database = ? AND user = '{public}' AND type = 'ExceptionWhileProcessing' \
                 AND exception_code = 241"
            ),
            1,
        )
        .await;
    assert_eq!(waited, [0], "microseconds");
}

// Property: long statements of the operator stop no anonymous read: beside 4 scans of `reader`, which together want 16
// CPU slots of the workload `reads` (all of them on up to 32 cores), an anonymous read answers. Source of truth:
// docs/spec/api.md#public-slots.
#[tokio::test]
async fn operator_scans_stop_no_public_read() {
    let db = TempDb::new().await;
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let scans: Vec<_> = (0..4)
        .map(|_| {
            let ch = db.clickhouse_as(&reader);
            tokio::spawn(async move {
                ch.query(
                    "SELECT count() FROM numbers_mt(1000000000000) WHERE cityHash64(number) = 1",
                )
                .with_setting("cancel_http_readonly_queries_on_client_close", "1")
                .execute()
                .await
            })
        })
        .collect();
    while running(&db, &reader).await < 4 {
        assert!(scans.iter().all(|s| !s.is_finished()), "a scan ended");
    }
    let answer = read(&db, &public, WORK).await;
    db.clickhouse()
        .query("KILL QUERY WHERE user = ? SYNC")
        .bind(&reader)
        .execute()
        .await
        .unwrap();
    for scan in scans {
        assert!(scan.await.unwrap().is_err(), "killed");
    }
    assert_eq!(answer, Ok(vec!["500000".to_owned()]));
}

// Property: the schema file gives `reader_public` the profile, the workload, the login, the grants and the row policies of the
// specification, word for word but for the password and the CPU share, which `migrate` writes. Source of truth: the
// SQL block of docs/spec/api.md#sql-limits.
#[test]
fn public_reader_is_the_one_of_the_spec() {
    // A statement is one line, with no comment and no space that the engine does not need.
    let plain = |sql: &str| -> String {
        let code: Vec<&str> = sql
            .lines()
            .map(|l| l.split_once("--").map_or(l, |(code, _)| code))
            .flat_map(str::split_whitespace)
            .collect();
        code.join(" ")
    };
    let public = |sql: &str| -> Vec<String> {
        statements(sql)
            .into_iter()
            .map(plain)
            .filter(|s| {
                ["bb_public", "reader_public", "reads_public"]
                    .iter()
                    .any(|n| s.contains(n))
            })
            .map(|s| {
                s.replace("BY {password:String}", "BY '…'")
                    .replace("{quarter_threads:UInt64}", "7")
                    .replace("{restricted_kinds}", "4, 78, 1059, 30078")
            })
            // the list of the grants is in the file alone
            .map(|s| match s.split_once(", ") {
                Some((first, _)) if first == "GRANT SELECT ON bigbrotr.events" => {
                    format!("{first}, … TO reader_public")
                }
                _ => s,
            })
            .collect()
    };
    let api = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/api.md");
    let api = std::fs::read_to_string(api).unwrap();
    let block = api
        .split_once("<a id=\"sql-limits\"></a>")
        .and_then(|(_, rest)| rest.split_once("```sql\n"))
        .and_then(|(_, rest)| rest.split_once("```"))
        .map(|(block, _)| block)
        .unwrap();
    let file = public(&VIEWS);
    assert_eq!(file.len(), 9, "{file:#?}");
    assert_eq!(file, public(block));
}

/// What the core reads for the operator or for collect alone, each with its use: no grant of the anonymous reader.
const OF_THE_OPERATOR: [(&str, &str); 2] = [
    (
        "rank_edges",
        "the graph of the estimates, which serve reads as `reader`",
    ),
    (
        "samples",
        "the deleted events that a relay serves by id, for the spot checks of collect",
    ),
];

/// The code of the Rust files under `at`, with no comment and no unit test, and the statements that they take from files.
fn code_under(at: &Path) -> String {
    if at.is_dir() {
        let files = std::fs::read_dir(at).unwrap();
        return files.map(|f| code_under(&f.unwrap().path())).collect();
    }
    if at.extension().is_none_or(|e| e != "rs") || at.ends_with("tests.rs") {
        return String::new();
    }
    let text = std::fs::read_to_string(at).unwrap();
    let code = text.split("#[cfg(test)]").next().unwrap();
    let lines = code.lines().filter(|l| !l.trim_start().starts_with("//"));
    let mut code: String = lines.flat_map(|l| [l, "\n"]).collect();
    let file = Regex::new(r#"include_str!\("([^"]+\.sql)"\)"#).unwrap();
    let files: Vec<_> = file.captures_iter(&code).map(|c| c[1].to_owned()).collect();
    for file in files {
        let sql = std::fs::read_to_string(at.parent().unwrap().join(file)).unwrap();
        let lines = sql.lines().map(|l| l.split("--").next().unwrap());
        code.extend(lines.flat_map(|l| [l, "\n"]));
    }
    code
}

// Property: a statement of the query core has no setting in its text but by `Query::settings`, which leaves it out for the
// user whose profile takes none (`readonly = 1`): the engine would refuse the statement of a visitor, and an answer can
// hide that. The limits of a request go beside the text (`Query::statement`). Source of truth: the text of the core, and
// docs/spec/api.md#sql-limits.
#[test]
fn a_statement_of_the_core_has_no_setting() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let core = ["../query/src", "src/lookup", "src/lookup.rs"];
    let core = core.map(|at| code_under(&root.join(at))).concat();
    let set = Regex::new(r"\bSETTINGS\s+\\?\s*\w+\s*=").unwrap();
    let constant = Regex::new(r#"const (\w+): &str = "SETTINGS [^"]*";"#).unwrap();
    let names: Vec<_> = constant
        .captures_iter(&core)
        .map(|c| c[1].to_owned())
        .collect();
    assert!(!names.is_empty());
    let inline = |line: &str| {
        names
            .iter()
            .any(|name| line.contains(&format!("{{{name}}}")))
    };
    let bare = constant.replace_all(&core, "");
    // the name can stand in the line after `SETTINGS`
    let of_text = set.find_iter(&bare).map(|found| found.as_str());
    let bare: Vec<&str> = of_text
        .chain(bare.lines().filter(|line| inline(line)))
        .collect();
    assert!(bare.is_empty(), "a setting of its own: {bare:?}");
}

// Property: the anonymous reader has a grant on each table and view that a statement of the query core reads, and on each
// that such a view reads, and on nothing else: a table that a public read needs is red without its grant, and a grant that
// no public read needs is red too. The core has the name of a table in a statement or as a constant that goes into one,
// or it calls a function `Store::<name>` with the client of its request, as the relay document does for `rounds`.
// Source of truth: the text of the core (`crates/query/src`, `store::lookup`, `store::coverage`) with its files of SQL
// and those functions, the views of the schema file, and `OF_THE_OPERATOR`.
#[test]
fn the_grants_are_what_an_answer_reads() {
    let statements = [CLICKHOUSE[0].sql, STATISTICS.as_str(), VIEWS.as_str()]
        .map(statements)
        .concat();
    let made =
        Regex::new(r"(?m)^CREATE (?:TABLE IF NOT EXISTS|OR REPLACE VIEW) (bb\.)?(\w+)").unwrap();
    let name = |c: &regex::Captures<'_>| {
        let place = c.get(1).map_or("", |place| place.as_str());
        format!("{}{}", if place == "bb." { "bb." } else { "" }, &c[2])
    };
    let of_file: BTreeMap<String, &str> = statements
        .iter()
        .filter_map(|s| made.captures(s).map(|c| (name(&c), *s)))
        .collect();
    let read = Regex::new(r"\b(?:FROM|JOIN|IN)\s+\\?\s*\(?(bigbrotr\.|bb\.)?(\w+)").unwrap();
    let constant = Regex::new(r#"(")(\w+)""#).unwrap();
    // a view with parameters goes into a statement as its text: the engine reads what stands behind it, and not the view
    let sent = Regex::new(r#"\bview\(\s*"(bb\.)?(\w+)""#).unwrap();
    let named = |text: &str, by: &Regex| -> BTreeSet<String> {
        let names = by.captures_iter(text).map(|c| name(&c));
        names.filter(|n| of_file.contains_key(n)).collect()
    };

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let core = [
        "../query/src",
        "src/lookup",
        "src/lookup.rs",
        "src/coverage",
        "src/coverage.rs",
    ];
    let mut core = core.map(|at| code_under(&root.join(at))).concat();
    let store = code_under(&root.join("src"));
    let called = Regex::new(r"\bStore::(\w+)\(").unwrap();
    let called: BTreeSet<_> = called
        .captures_iter(&core)
        .map(|c| c[1].to_owned())
        .collect();
    for name in called {
        let of = store.split_once(&format!(" fn {name}(")).map(|(_, of)| of);
        let body = of.and_then(|of| of.split_once("\n    }\n"));
        core += body
            .unwrap_or_else(|| panic!("no function Store::{name}"))
            .0;
    }
    let texts = named(&core, &sent);
    assert!(texts.contains("bb.sightings_of"), "{texts:?}");
    let core = sent.replace_all(&core, "");
    let mut needed = named(&core, &read);
    needed.append(&mut named(&core, &constant));
    for (table, why) in OF_THE_OPERATOR {
        assert!(needed.remove(table), "no statement reads {table}: {why}");
    }
    let mut todo: Vec<String> = needed.iter().chain(&texts).cloned().collect();
    while let Some(of) = todo.pop() {
        if of_file[&of].contains(" VIEW ") {
            let behind = named(of_file[&of], &read);
            todo.extend(behind.into_iter().filter(|n| needed.insert(n.clone())));
        }
    }

    let grant = statements
        .iter()
        .find(|s| s.contains("GRANT SELECT") && s.ends_with("TO reader_public"));
    let on = Regex::new(r"SELECT ON (bigbrotr\.|bb\.)(\w+)").unwrap();
    let granted: BTreeSet<String> = on.captures_iter(grant.unwrap()).map(|c| name(&c)).collect();
    let lacks: Vec<_> = needed.difference(&granted).collect();
    assert!(
        lacks.is_empty(),
        "an answer reads them, with no grant: {lacks:?}"
    );
    let idle: Vec<_> = granted.difference(&needed).collect();
    assert!(
        idle.is_empty(),
        "granted, and no answer reads them: {idle:?}"
    );
}

/// The columns whose bytes are no id and no key: hashes of documents, certificates and settings, signatures, a country.
/// Any other `FixedString` counts as a name.
const NO_NAME: [&str; 13] = [
    "cert",
    "config_hash",
    "country",
    "doc",
    "doc_norm",
    "doc_norm_ref",
    "doc_norm_relay",
    "fingerprint",
    "name",
    "seeds_hash",
    "sha256",
    "sig",
    "spki",
];

/// The tables with an id or a key and no kind that the anonymous reader reads whole, each with the reason that no row of
/// it tells that a person has an event of a restricted kind.
const OPEN: [(&str, &str); 13] = [
    (
        "author_counts",
        "counts of kinds 1, 7 and 1984, and a first time without the restricted kinds",
    ),
    (
        "check_day",
        "the ids of the probe events of this installation, as in checks",
    ),
    ("checks", "the id of a probe event of this installation"),
    (
        "cited_day",
        "the ids that events of the kinds 1, 6, 7, 16, 1111 and 9735 name",
    ),
    ("deletion", "the targets that a public kind 5 or 62 names"),
    (
        "prune_log",
        "the ids and the keys that the operator removed, of any kind, and how many rows: an answer gives none of the three",
    ),
    ("rank", "the ranking over kind 3"),
    (
        "rank_runs",
        "the seeds of the ranking and the key of its service",
    ),
    (
        "sessions",
        "ids that a relay did not serve, of any kind: no kind, key or tag is beside them, and an answer gives none",
    ),
    (
        "transitions",
        "no gone row is written for a restricted kind (docs/spec/collect.md#audit)",
    ),
    ("write_relay_span", "kind 10002"),
    (
        "zap_month",
        "the keys and the ids that receipts, events of kind 9735, name",
    ),
    (
        "zap_signer_month",
        "the keys that signed events of kind 9735",
    ),
];

// Property: the index of `tags` and `by_author` has the time: a slice of 2% of the time of a person with 100,000 of the
// 1,100,000 rows takes a few granules, for the anonymous reader and for `reader`, though most granules start with another
// person. The anonymous reader takes the same of a person with 100,000 rows of a restricted kind beside them as of one
// with none. Source of truth: the rows written here, `index_granularity` of the two tables, and `EXPLAIN ESTIMATE`.
#[tokio::test]
async fn a_slice_of_a_person_is_a_slice() {
    let db = TempDb::new().await;
    for sql in [
        "INSERT INTO tags (name, value, created_at, kind, pk4, id4) \
         SELECT 'p', lower(hex(MD5(toString(number % 200000)))), number, 1, 'abcd', reinterpretAsFixedString(toUInt32(number)) \
         FROM numbers(1000000)",
        "INSERT INTO by_author (pk8, created_at, kind, id8) \
         SELECT left(MD5(toString(number % 200000)), 8), number, 1, reinterpretAsFixedString(number) FROM numbers(1000000)",
        "INSERT INTO tags (name, value, created_at, kind, pk4, id4) \
         SELECT 'p', ['one', 'two', 'two'][1 + number % 3], number, [1, 1, 1059][1 + number % 3], 'abcd', \
                reinterpretAsFixedString(toUInt32(number)) FROM numbers(300000)",
        "INSERT INTO by_author (pk8, created_at, kind, id8) \
         SELECT ['one', 'two', 'two'][1 + number % 3], number, [1, 1, 1059][1 + number % 3], reinterpretAsFixedString(number) \
         FROM numbers(300000)",
        "OPTIMIZE TABLE tags FINAL",
        "OPTIMIZE TABLE by_author FINAL",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let key = |who: &str| format!("toFixedString('{who}', 8)");
    for (table, granule) in [("tags", 8_192), ("by_author", 1_024)] {
        let whole = |who: &str| match table {
            "tags" => format!(
                "SELECT uniqExact(created_at) FROM bigbrotr.tags WHERE name = 'p' AND value = '{who}'"
            ),
            _ => format!(
                "SELECT uniqExact(created_at) FROM bigbrotr.by_author WHERE pk8 = {}",
                key(who)
            ),
        };
        let slice = |who: &str| format!("{} AND created_at BETWEEN 100000 AND 106000", whole(who));
        let rows = async |user: &str, sql: String| estimate(&db, user, &sql).await.unwrap();
        for who in ["one", "two"] {
            // 2,000 rows of a kind: the granules that hold them, and one at each end
            let most = (2_000 / granule + 3) * granule;
            assert!(rows(&public, slice(who)).await <= most, "{table} {who}");
            assert!(rows(&reader, slice(who)).await <= 2 * most, "{table} {who}");
        }
        let (one, two) = (
            rows(&public, whole("one")).await,
            rows(&public, whole("two")).await,
        );
        assert!(one.abs_diff(two) <= granule, "{table}: {one} and {two}");
        let all = rows(&reader, whole("two")).await;
        assert!(all > two + 90_000, "{table}: {all} and {two}");
    }
}

// Property: of the tables that the anonymous reader may read, one whose key starts with an id or a person and that holds a
// kind is cut by `restricted`, so that a read by one of them does not count hidden rows: a table that gets the grant is red
// until it is. Source of truth: docs/spec/data.md#restricted-partition, and the grants and the keys that the engine lists.
#[tokio::test]
async fn a_key_of_an_id_or_a_person_is_cut() {
    let db = TempDb::new().await;
    let public = db.reader_public().await;
    let by_first = |is_cut: &str| {
        format!(
            "SELECT t.name FROM system.tables AS t INNER JOIN system.columns AS c ON c.database = t.database AND c.table = t.name \
             WHERE t.database = currentDatabase() AND c.name = splitByString(', ', t.sorting_key)[1] \
               AND c.type LIKE 'FixedString(%' AND (t.partition_key = 'restricted') = {is_cut} \
               AND t.name IN (SELECT table FROM system.columns WHERE database = currentDatabase() AND name IN ('kind', 'restricted')) \
               AND t.name IN (SELECT table FROM system.grants WHERE user_name = '{public}' AND database = currentDatabase()) \
             ORDER BY t.name"
        )
    };
    let read = async |sql: String| -> Vec<String> {
        db.clickhouse().query(&sql).fetch_all().await.unwrap()
    };
    assert_eq!(read(by_first("false")).await, [""; 0]);
    let cut = [
        "author_kind",
        "author_relay",
        "by_author",
        "id_index",
        "tags",
    ];
    assert_eq!(read(by_first("true")).await, cut);
}

// Property: the rows of the restricted kinds move no granule of `id_index` and of `author_kind` for the anonymous reader. Its
// estimate for an id, and for a key, is the same with 40,000 of them as with none: for each one that starts a granule of
// the open rows, the last one, one beside each, one below and one above them all, and some of the hidden ones. So neither
// the ids of a list nor its last granule tell that hidden rows lie there. `reader` counts them. Source of truth: the same
// open rows before and after, `EXPLAIN ESTIMATE`, and docs/spec/api.md#restricted-cost.
#[tokio::test]
async fn hidden_rows_move_no_granule() {
    let db = TempDb::new().await;
    let (reader, public) = (db.reader().await, db.reader_public().await);
    for (table, column, granule, open) in [
        ("id_index", "id8", 256_u32, 5_000_u32),
        ("author_kind", "pubkey", 8_192, 20_000),
    ] {
        // a key is the hash of a number, cut or doubled to the width of the column
        let fill = |from: u32, n: u32, kind: &str| {
            let hash = "reinterpretAsFixedString(sipHash64(number))";
            let row = match table {
                "id_index" => {
                    format!("(id8, created_at, kind, pk4) SELECT {hash}, number, {kind}, 'abcd'")
                }
                _ => format!(
                    "(pubkey, kind, n) SELECT concat({hash}, {hash}, {hash}, {hash}), {kind}, 1"
                ),
            };
            format!("INSERT INTO {table} {row} FROM numbers({from}, {n})")
        };
        let run = async |sql: String| db.clickhouse().query(&sql).execute().await.unwrap();
        let merge = format!("OPTIMIZE TABLE {table} FINAL");
        run(fill(0, open, "1")).await;
        run(merge.clone()).await;
        let sql = format!("SELECT lower(hex({column})) FROM {table} ORDER BY {column}");
        let rows: Vec<String> = db.clickhouse().query(&sql).fetch_all().await.unwrap();
        let starts = rows.iter().step_by(granule.try_into().unwrap());
        let mut keys: Vec<String> = starts.chain(rows.last()).cloned().collect();
        let beside = |key: &String| {
            let head = u64::from_str_radix(&key[..16], 16).unwrap();
            [head - 1, head + 1].map(|head| format!("{head:016x}{}", &key[16..]))
        };
        keys.extend(keys.iter().flat_map(beside).collect::<Vec<_>>());
        keys.extend(["00", "ff"].map(|byte| byte.repeat(rows[0].len() / 2)));
        let hidden = format!(
            "SELECT lower(hex(reinterpretAsFixedString(sipHash64(number)))) FROM numbers({open}, 20)"
        );
        let hidden: Vec<String> = db.clickhouse().query(&hidden).fetch_all().await.unwrap();
        keys.extend(hidden.iter().map(|head| head.repeat(rows[0].len() / 16)));
        let of_keys = async |user: &str| {
            let mut all = Vec::new();
            for key in &keys {
                let sql =
                    format!("SELECT kind FROM bigbrotr.{table} WHERE {column} IN (unhex('{key}'))");
                all.push(estimate(&db, user, &sql).await.unwrap());
            }
            all
        };
        let before = of_keys(&public).await;
        assert!(before.contains(&u64::from(granule)), "{table}: {before:?}");
        let last = before[rows.len().div_ceil(granule.try_into().unwrap())];
        assert!(
            last > 0 && last < 2 * u64::from(granule),
            "{table}: {before:?}"
        );
        run(fill(open, 40_000, "[4, 78, 1059, 30078][1 + number % 4]")).await;
        run(merge).await;
        assert_eq!(of_keys(&public).await, before, "{table}");
        assert_ne!(of_keys(&reader).await, before, "{table}");
    }
}

// Property: of the tables that the anonymous reader may read, it gets no row of a restricted kind from one that holds a
// kind beside an id, a key or a tag, and every row of the other kinds; `reader` gets them all. One with an id or a key and
// no kind gives it only the rows that are marked as open, or stands in `OPEN` with its reason: a table that gets the grant
// is red until it does. The engine refuses it every other table: the working tables of the jobs, and what a removal keeps.
// Source of truth: the columns that the engine lists, one row of each kind written here, and
// docs/spec/security.md#public-mode.
#[tokio::test]
async fn policy_on_each_table() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let columns: Vec<(String, String, String)> = ch
        .query(
            "SELECT c.table, c.name, c.type FROM system.columns AS c INNER JOIN system.tables AS t \
             ON t.database = c.database AND t.name = c.table \
             WHERE c.database = currentDatabase() AND t.engine LIKE '%MergeTree' ORDER BY c.table, c.position",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut tables: BTreeMap<String, (bool, bool, bool)> = BTreeMap::new();
    for (table, name, kind) in columns {
        let has = tables.entry(table).or_default();
        has.0 |= name == "kind" && kind.contains("UInt16");
        // The column `row` of `prune_stats` is the text of a row of another table, with the keys in it, and `arg` of
        // `prune_log` that of a removal by an id or a key.
        has.1 |= kind.contains("FixedString(") && !NO_NAME.contains(&name.as_str())
            || ["arg", "row"].contains(&name.as_str()) && kind.contains("String");
        has.2 |= name == "restricted";
    }
    let (reader, public) = (db.reader().await, db.reader_public().await);
    let restricted = RESTRICTED.map(|k| k.0.to_string()).join(", ");
    let (mut hidden, mut open, mut refused) = (0, Vec::new(), Vec::new());
    for (table, (has_kind, has_name, has_mark)) in tables {
        if !has_name {
            continue;
        }
        let first = format!("SELECT toString(count()) FROM `{table}`");
        match read(&db, &public, &first).await {
            Ok(_) => {}
            Err(e) if e.contains("ACCESS_DENIED") => {
                refused.push(table);
                continue;
            }
            Err(e) => panic!("{table}: {e}"),
        }
        let of = |user: String, sql: String| {
            let (db, table) = (&db, &table);
            async move {
                let rows = read(db, &user, &sql).await;
                rows.unwrap_or_else(|e| panic!("{table}: {e}"))
            }
        };
        let (column, values, want) = if has_kind {
            (
                "kind",
                format!("SELECT arrayJoin([1, 30023, {restricted}])"),
                vec!["1", "30023"],
            )
        } else if has_mark {
            (
                "restricted",
                "SELECT arrayJoin([0, 1])".to_owned(),
                vec!["0"],
            )
        } else {
            open.push(table);
            continue;
        };
        // the key of a table can be the same for all these rows, and an insert keeps one row of a key
        let insert =
            format!("INSERT INTO `{table}` (`{column}`) SETTINGS optimize_on_insert = 0 {values}");
        ch.query(&insert)
            .execute()
            .await
            .unwrap_or_else(|e| panic!("{insert}: {e}"));
        let sql = format!(
            "SELECT DISTINCT toString(`{column}`) FROM `{table}` ORDER BY toUInt16(`{column}`)"
        );
        assert_eq!(of(public.clone(), sql.clone()).await, want, "{table}");
        let all = of(reader.clone(), sql).await;
        assert!(all.len() > want.len(), "{table}: {all:?}");
        hidden += 1;
    }
    assert_eq!(hidden, 12);
    assert_eq!(open, OPEN.map(|(table, _)| table));
    for table in [
        "author_day",
        "day_bodies",
        "month_events",
        "prune_keys",
        "prune_stats",
    ] {
        assert!(refused.iter().any(|t| t == table), "{table}: {refused:?}");
    }
}
