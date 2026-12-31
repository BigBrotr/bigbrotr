//! Rule 7 of docs/spec/code.md#dependency-rules inside this crate: analytics SQL lives in `crates/jobs/sql/`, never
//! inline in Rust, and no code here has a ClickHouse client of its own; and the text of the files there that a slice
//! fills. The rules between crates: `crates/bigbrotr/tests/layers.rs`.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

/// Each `.rs` file under `dir` with its lines, without the comment lines.
fn code(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
                continue;
            }
            if path.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let lines = text.lines();
            let code: Vec<&str> = lines
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect();
            files.push((path, code.join("\n")));
        }
    }
    files
}

/// Each `GROUP BY` in the code of a `.rs` file under `dir`, as "path: the words before it". Rust has no such words
/// outside a string literal, so a query built from several literals is found too. A line break, a continuation or an
/// escaped one between the two words is a space.
fn inline_group_by(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for (path, code) in code(dir) {
        let code = code.replace("\\n", " ").replace("\\t", " ");
        let code = code.replace('\\', " ").to_lowercase();
        let words: Vec<&str> = code.split_whitespace().collect();
        for (i, pair) in words.windows(2).enumerate() {
            let by = pair[1].trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
            if pair[0].ends_with("group") && by == "by" {
                let before = words[i.saturating_sub(5)..i].join(" ");
                found.push(format!("{}: {before}", path.display()));
            }
        }
    }
    found
}

/// The `.rs` files under `dir` that reach ClickHouse past the door: the client of a store (`Store::clickhouse`), or the
/// type `clickhouse::Client` by its path, by a `use` or under another name of the crate.
fn past_the_door(dir: &Path) -> Vec<PathBuf> {
    let reaches = |code: &str| {
        let code: String = code.split_whitespace().collect();
        let of_crate = code.split("clickhouse::").skip(1).any(|path| {
            let end = path.find(';').unwrap_or(path.len());
            path.starts_with("Client") || path.starts_with('{') && path[..end].contains("Client")
        });
        of_crate || code.contains(".clickhouse()") || code.contains("useclickhouseas")
    };
    let files = code(dir).into_iter();
    files
        .filter(|(_, code)| reaches(code))
        .map(|(path, _)| path)
        .collect()
}

// Property: no code of the crate has a ClickHouse client, so each statement goes through `Store::job_query` or
// `Store::job_insert` and runs under the limits of a job (docs/spec/flow.md#jobs-limits). The scan finds each planted
// way to a client, and passes a file that names other types of the driver and a client of PostgreSQL. The product code
// (`src/`) only: a test reads the engine as its own source of truth.
#[test]
fn jobs_only_through_the_door() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert_eq!(past_the_door(&src), Vec::<PathBuf>::new());

    let root = std::env::temp_dir().join(format!("jobs-door-{}", std::process::id()));
    std::fs::create_dir_all(root.join("io")).unwrap();
    let clean = "// clickhouse::Client\nuse clickhouse::{Row, RowRead};\nuse tokio_postgres::{Client, Row as Pg};\n";
    std::fs::write(root.join("io/clean.rs"), clean).unwrap();
    let passes = past_the_door(&root).len();
    let mut finds = Vec::new();
    for planted in [
        "async fn f(s: &Store) { s.clickhouse().query(\"SELECT 1\").execute().await; }\n",
        "async fn f(s: &Store) {\n    s\n        .clickhouse()\n        .query(\"SELECT 1\");\n}\n",
        "fn f() { clickhouse::Client::default(); }\n",
        "use clickhouse::{\n    Client,\n    Row,\n};\n",
        "use clickhouse as ch;\n",
    ] {
        std::fs::write(root.join("io/planted.rs"), planted).unwrap();
        finds.push(past_the_door(&root).len());
    }
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(passes, 0);
    assert_eq!(finds, [1; 5]);
}

// Property: no Rust file of the crate groups rows in an SQL string of its own, and the scan finds the planted literal
// `"SELECT kind, count() FROM t GROUP BY kind"`, the same query over two lines, in lower case and in two literals,
// while a file that names the words only in a comment and in an identifier passes. The product code (`src/`) only: a
// test computes its expected rows with SQL of its own, the independent source of truth of docs/spec/code.md#tests.
// Source of truth: rule 7 of docs/spec/code.md#dependency-rules, and the files planted here.
#[test]
fn no_inline_group_by_in_jobs() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    assert!(src.join("lib.rs").exists());
    assert_eq!(inline_group_by(&src), Vec::<String>::new());

    let root = std::env::temp_dir().join(format!("jobs-layers-{}", std::process::id()));
    std::fs::create_dir_all(root.join("stats")).unwrap();
    let clean = root.join("stats/clean.rs");
    std::fs::write(
        &clean,
        "/// The file does the GROUP BY of the day.\nfn group_by(by: &str) -> &str { \"SELECT kind FROM t\" }\n",
    )
    .unwrap();
    let passes = inline_group_by(&root);
    let mut finds = Vec::new();
    for planted in [
        "const Q: &str = \"SELECT kind, count() FROM t GROUP BY kind\";\n",
        "const Q: &str = \"SELECT kind, count() FROM t GROUP \\\n    BY kind\";\n",
        "const Q: &str = r#\"select kind, count()\nfrom t\ngroup by kind\"#;\n",
        "fn q() -> String { [\"SELECT kind, count() FROM t\", \"GROUP BY\", \"kind\"].join(\" \") }\n",
    ] {
        std::fs::write(root.join("stats/planted.rs"), planted).unwrap();
        finds.push(inline_group_by(&root).len());
    }
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(passes, Vec::<String>::new());
    assert_eq!(finds, [1, 1, 1, 1]);
}

/// The ranges of windows, which have no ids: those that begin in the slice, those that meet it, `ok_windows` and the views
/// of the horizons; and the requests to vanish after a slice, which count as one at its end.
const WINDOWS: [&str; 7] = [
    "t_from BETWEEN {a:UInt64} AND {b:UInt64}",
    "t_from <= {b:UInt64}",
    "ok_windows(a = {a:UInt64}, b = {b:UInt64}",
    "horizon_kinds(a = {a:UInt64}, b = {b:UInt64}",
    "horizon_ranges(a = {a:UInt64}, b = {b:UInt64}",
    "horizon_steps(a = {a:UInt64}, b = {b:UInt64}",
    "least(until_ca, {b:UInt64})",
];

/// The set of the hours of a slice, which needs no ids: it writes no row, and the hour of a cut second is the same in each
/// part. Only as `HOURS_READ`, beside a range with ids: read in any other way its rows would be written once for each part.
const HOURS: &str = "hours AS ( \
    SELECT intDiv(created_at, 3600) AS hour FROM day_bodies WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} \
    UNION ALL \
    SELECT intDiv(created_at, 3600) FROM sightings \
    WHERE {pairs:Bool} AND ins BETWEEN {d1:UInt16} AND {d2:UInt16} AND created_at BETWEEN {a:UInt64} AND {b:UInt64})";
const HOURS_READ: &str = "AND intDiv(created_at, 3600) IN (SELECT hour FROM hours)";
/// The files that say where the rows of a range lie, for its slices.
const NO_FILL: [&str; 2] = ["count_rows.sql", "middle_second.sql"];

/// The `.sql` files of `dir` in which a range of `created_at` stands with no range of ids: a cut second would write the
/// rows of the whole second in each part. `{a}` and `{b}` are the ends of a slice; a file that reads a whole month in each
/// part of its keys names it `{first}` to `{last}`. The files of `NO_FILL` fill nothing.
fn ranges_without_ids(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !name.ends_with(".sql") || NO_FILL.contains(&name.as_str()) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let reads = text.replace(HOURS_READ, "").matches("FROM hours").count();
        if reads == 0 {
            text = text.replace(HOURS, "");
        }
        let ends = |end: &str| text.matches(end).count();
        let windows: usize = WINDOWS.into_iter().map(ends).sum();
        if ends("{b:UInt64}") > ends("{j:String}") + windows {
            found.push(name);
        }
    }
    found.sort();
    found
}

// Property: each range of `created_at` that a file of `crates/jobs/sql/` reads names a range of ids too. The scan finds a
// planted file with no ids, and one with the ids on one of its two reads; it passes a file with both ranges, a file with
// no slice, and the files of `NO_FILL`. It passes a file cut by its keys that reads a whole month, and finds one that is cut in
// time too: keys take the place of the ids in no slice. A range of windows needs no ids, in each of its three forms, nor
// does the set of the hours of a slice, and neither hides a range of `created_at` beside it; that set read for its rows is
// found. Source of truth: docs/spec/statistics.md#slice-cut, and the files planted here. That the parts of a second hold
// its rows once is `parts_of_a_second_make_it_whole`.
#[test]
fn sliced_files_name_the_ids() {
    let sql = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
    assert!(sql.join("day_pairs.sql").exists());
    assert_eq!(ranges_without_ids(&sql), Vec::<String>::new());

    let root = std::env::temp_dir().join(format!("jobs-ids-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let time = "created_at BETWEEN {a:UInt64} AND {b:UInt64}";
    let ids = "id BETWEEN unhex({i:String}) AND unhex({j:String})";
    let month = "created_at BETWEEN {first:UInt64} AND {last:UInt64}";
    let keys = "id BETWEEN unhex({p:String}) AND unhex({q:String})";
    for (name, text) in [
        (
            "both.sql",
            format!("SELECT 1 FROM t WHERE {time} AND {ids}"),
        ),
        ("count_rows.sql", format!("SELECT 1 FROM t WHERE {time}")),
        ("no_slice.sql", "SELECT 1 FROM t".to_owned()),
        ("none.sql", format!("SELECT 1 FROM t WHERE {time}")),
        (
            "keys.sql",
            format!("SELECT 1 FROM t WHERE {month} AND {keys}"),
        ),
        (
            "keys_of_a_slice.sql",
            format!("SELECT 1 FROM t WHERE {time} AND {keys}"),
        ),
        (
            "one_of_two.sql",
            format!(
                "SELECT 1 FROM t WHERE {time} AND {ids} AND id IN (SELECT id FROM u WHERE {time})"
            ),
        ),
    ] {
        std::fs::write(root.join(name), text).unwrap();
    }
    let window = [
        "SELECT 1 FROM retention WHERE t_from <= {b:UInt64} AND t_min > {a:UInt64}",
        "SELECT 1 FROM sessions WHERE t_from BETWEEN {a:UInt64}\n  AND {b:UInt64}",
        "SELECT 1 FROM ok_windows(a = {a:UInt64}, b = {b:UInt64}, d = {d:UInt16})",
    ];
    for (n, window) in window.iter().enumerate() {
        std::fs::write(root.join(format!("window_{n}.sql")), window).unwrap();
        let beside = format!("{window} AND 1 IN (SELECT 1 FROM t WHERE {time})");
        std::fs::write(root.join(format!("beside_{n}.sql")), beside).unwrap();
    }
    let set = format!("WITH {HOURS} SELECT 1 FROM t WHERE {time} AND {ids} {HOURS_READ}");
    for (name, text) in [
        ("hours.sql", set.clone()),
        (
            "hours_beside.sql",
            format!("{set} AND 1 IN (SELECT 1 FROM t WHERE {time})"),
        ),
        (
            "hours_no_ids.sql",
            format!("WITH {HOURS} SELECT 1 FROM t WHERE {time} {HOURS_READ}"),
        ),
        (
            "hours_rows.sql",
            format!("{set} UNION ALL SELECT hour FROM hours"),
        ),
    ] {
        std::fs::write(root.join(name), text).unwrap();
    }
    let found = ranges_without_ids(&root);
    std::fs::remove_dir_all(&root).unwrap();
    let expected = [
        "beside_0.sql",
        "beside_1.sql",
        "beside_2.sql",
        "hours_beside.sql",
        "hours_no_ids.sql",
        "hours_rows.sql",
        "keys_of_a_slice.sql",
        "none.sql",
        "one_of_two.sql",
    ];
    assert_eq!(found, expected);
}

/// The file of `crates/jobs/sql/` that names a kind of one-time keys, and what it reads of it, which is no author: NIP-59
/// sets the created_at of a gift wrap in the past.
const NAMED: (&str, &str) = ("delay_first.sql", "kind != 1059");

// Property: a rule about authors names no kind: the kinds that one-time keys sign (`one_time_key` of `config/kinds.tsv`)
// stand as a number in no file of `crates/jobs/sql/`, but in the one that reads something else of a gift wrap. Source of
// truth: docs/spec/statistics.md#author-kind, and the number in a file planted here.
#[test]
fn no_rule_about_authors_names_a_kind() {
    let kinds = bigbrotr_core::kinds::ONE_TIME_KEY.map(|k| k.0.to_string());
    let named = |text: &str| {
        let code = text.lines().filter(|l| !l.trim_start().starts_with("--"));
        let code = code.collect::<Vec<_>>().join("\n");
        let mut words = code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        words.any(|word| kinds.iter().any(|k| k == word))
    };
    assert!(named("WHERE readded = 0 AND kind != 445"));
    assert!(!named("-- not 1059\nWHERE kind NOT IN one_time_kinds"));
    let mut found = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("sql")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let mut text = std::fs::read_to_string(&path).unwrap();
        let (file, read) = NAMED;
        if file == name {
            assert!(text.contains(read), "{name}: {read}");
            text = text.replace(read, "");
        }
        if named(&text) {
            found.push(name);
        }
    }
    assert_eq!(found, Vec::<String>::new());
}
