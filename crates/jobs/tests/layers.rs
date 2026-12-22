//! Rule 7 of docs/spec/code.md#dependency-rules inside this crate: analytics SQL lives in `crates/jobs/sql/`, never
//! inline in Rust. The rules between crates: `crates/bigbrotr/tests/layers.rs`.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used)]

use std::path::Path;

/// Each `GROUP BY` in the code of a `.rs` file under `dir`, as "path: the words before it". Rust has no such words
/// outside a string literal, so a query built from several literals is found too. A comment line is no code; a line
/// break, a continuation or an escaped one between the two words is a space.
fn inline_group_by(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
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
            let code: Vec<String> = text
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .map(|l| l.replace("\\n", " ").replace("\\t", " ").replace('\\', " "))
                .collect();
            let words: Vec<String> = code
                .iter()
                .flat_map(|l| l.split_whitespace())
                .map(str::to_lowercase)
                .collect();
            for (i, pair) in words.windows(2).enumerate() {
                let by = pair[1].trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
                if pair[0].ends_with("group") && by == "by" {
                    let before = words[i.saturating_sub(5)..i].join(" ");
                    found.push(format!("{}: {before}", path.display()));
                }
            }
        }
    }
    found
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
