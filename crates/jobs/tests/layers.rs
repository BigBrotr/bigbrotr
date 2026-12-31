//! No code of this crate has a ClickHouse client of its own, so that every statement of a job runs under its limits.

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
// `Store::job_insert` and runs under the limits of a job. The scan finds each planted way to a client, and
// passes a file that names other types of the driver and a client of PostgreSQL.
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
