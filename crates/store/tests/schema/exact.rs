//! The machine check of docs/spec/data.md#exact-counts: no code outside the `bb.*` views and the job SQL counts a
//! record table with a plain `count()`, `sum()` or `uniq()`, because unmerged rows count again (3x after two replays,
//! measured).

use std::path::{Path, PathBuf};

/// The record tables whose rows repeat until a merge, each with the key that makes a row unique.
const KEYS: [(&str, &[&str]); 4] = [
    ("events", &["kind", "pubkey", "created_at", "id"]),
    ("sightings", &["created_at", "id", "relay", "method", "src"]),
    ("transitions", &["created_at", "id", "relay", "at"]),
    ("sessions", &["relay", "method", "id"]),
];

/// The aggregates that count a repeated row again.
const PLAIN: [&str; 6] = ["count", "countif", "sum", "sumif", "uniq", "uniqif"];

/// Every source file under `<root>/crates/*/src`: `.rs` and `.sql`. Job SQL is under `crates/jobs/sql`, outside it.
fn sources(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo: Vec<PathBuf> = std::fs::read_dir(root.join("crates"))
        .map(|d| d.map(|e| e.unwrap().path().join("src")).collect())
        .unwrap_or_default();
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries {
            let path = e.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else if path.extension().is_some_and(|x| x == "rs" || x == "sql") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// The part of a file that is product code: a Rust file up to its test module, which counts raw rows on purpose
/// (a test shows the repeated rows that a plain count sees); a file of tests (`tests.rs`) is none.
fn product_code(path: &Path, text: &str) -> String {
    if path.extension().is_some_and(|x| x == "rs") {
        if path.file_name().is_some_and(|f| f == "tests.rs") {
            return String::new();
        }
        if let Some(at) = text.find("#[cfg(test)]") {
            return text[..at].to_owned();
        }
    }
    text.to_owned()
}

/// Whether `word` occurs in `text` (lower case) with no identifier character next to it.
fn has_word(text: &str, word: &str) -> bool {
    let ident = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    text.match_indices(word).any(|(i, _)| {
        !ident(text[..i].chars().next_back()) && !ident(text[i + word.len()..].chars().next())
    })
}

/// The finding of each read of a record table in `text` (lower case) that counts with a plain aggregate: its select
/// list, from the nearest `select` before the `from` or `join`, holds `count(`, `sum(` or `uniq(`, and the read has
/// no `final` and no `group by` of the whole key before the end of its statement (a `"` in Rust, a `;` in SQL).
fn plain_counts(text: &str, end: char) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (table, key) in KEYS {
        for head in ["from ", "join "] {
            for (at, _) in text.match_indices(head) {
                let rest = text[at + head.len()..].trim_start();
                let rest = rest.strip_prefix("bigbrotr.").unwrap_or(rest);
                let Some(after) = rest.strip_prefix(table) else {
                    continue;
                };
                if after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    continue;
                }
                let statement = after.split(end).next().unwrap_or("");
                let next: Vec<&str> = statement.split_whitespace().take(3).collect();
                let finals = next.first() == Some(&"final")
                    || (next.first() == Some(&"as") && next.get(2) == Some(&"final"))
                    || next.get(1) == Some(&"final");
                if finals {
                    continue;
                }
                let grouped = statement.split("group by").skip(1).any(|g| {
                    let list = g.split(['\n', ')']).next().unwrap_or("");
                    key.iter().all(|k| has_word(list, k))
                });
                if grouped {
                    continue;
                }
                let Some(select) = text[..at].rfind("select") else {
                    continue;
                };
                let list = &text[select..at];
                if PLAIN
                    .iter()
                    .any(|f| has_word(list, f) && list.contains(&format!("{f}(")))
                {
                    out.push((at, format!("a plain count of {table}")));
                }
            }
        }
    }
    out.sort();
    out
}

/// Every plain count of a record table in the product code under `root`, as `<path>:<line>: <what>`.
fn findings(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for path in sources(root) {
        let text = std::fs::read_to_string(&path).unwrap();
        let code = product_code(&path, &text).to_lowercase();
        let end = if path.extension().is_some_and(|x| x == "sql") {
            ';'
        } else {
            '"'
        };
        for (at, what) in plain_counts(&code, end) {
            let line = code[..at].matches('\n').count() + 1;
            let name = path.strip_prefix(root).unwrap().display();
            out.push(format!("{name}:{line}: {what}"));
        }
    }
    out
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// Property: no product code counts a record table with a plain count(), sum() or uniq(); the exact forms (FINAL,
// GROUP BY the whole key, uniqExact), the test modules and the job SQL pass, and a planted plain count in a file under
// crates/store/src is found by its file and line. Source of truth: the rule and the exact forms of
// docs/spec/data.md#exact-counts, and the files planted here, whose findings are known by construction.
#[test]
fn plain_counts_are_refused() {
    assert_eq!(findings(&workspace()), Vec::<String>::new());

    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("plain_counts_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let file = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    file(
        "crates/store/src/planted.rs",
        "const Q: &str = \"SELECT count() FROM bigbrotr.events\";\n",
    );
    file(
        "crates/store/src/grouped.rs",
        "// one row per kind, and still every copy of each event\n\
         const A: &str = \"SELECT kind, count() FROM events \\\n    GROUP BY kind\";\n\
         const B: &str = \"SELECT uniq(id) FROM sightings WHERE created_at > 0\";\n\
         const C: &str = \"SELECT count() FROM events FINAL\";\n\
         const D: &str = \"SELECT count() FROM (SELECT 1 FROM sightings GROUP BY created_at, id, relay, method, src)\";\n\
         const E: &str = \"SELECT uniqExact(created_at, id) FROM sightings\";\n\
         const F: &str = \"SELECT count() FROM sessions AS s FINAL\";\n\
         #[cfg(test)]\n\
         mod tests { const G: &str = \"SELECT count() FROM events\"; }\n",
    );
    file(
        "crates/net/src/limit/tests.rs",
        "const H: &str = \"SELECT count() FROM events\";\n",
    );
    file("crates/jobs/sql/day.sql", "SELECT count() FROM events;\n");
    file(
        "crates/jobs/src/day.sql",
        "SELECT sum(1) FROM events\nWHERE kind = 1;\nSELECT count() FROM events_next;\n",
    );
    assert_eq!(
        findings(&root),
        [
            "crates/jobs/src/day.sql:1: a plain count of events",
            "crates/store/src/grouped.rs:2: a plain count of events",
            "crates/store/src/grouped.rs:4: a plain count of sightings",
            "crates/store/src/planted.rs:1: a plain count of events",
        ]
    );
    std::fs::remove_dir_all(&root).unwrap();
}
