//! The machine check of docs/spec/data.md#exact-counts: no code outside the `bb.*` views and the job SQL counts a
//! record table with a plain `count()`, `sum()` or `uniq()`, because unmerged rows count again (3x after two replays,
//! measured). And that of docs/spec/data.md#equal-rows: every read of a table that keeps equal rows, in the job SQL and in the
//! views too, takes them as one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The record tables whose rows repeat until a merge, each with the key that makes a row unique.
const KEYS: [(&str, &[&str]); 5] = [
    ("events", &["kind", "pubkey", "created_at", "id"]),
    ("sightings", &["created_at", "id", "relay", "method", "src"]),
    ("transitions", &["created_at", "id", "relay", "at"]),
    ("sessions", &["relay", "method", "id"]),
    (
        "retention",
        &[
            "relay", "at", "ended", "session", "access", "t_from", "t_min", "n", "skipped",
        ],
    ),
];

/// The read whose count and sum say only that a horizon came or merged, so that something is computed again: no answer
/// gives them. The count alone does not say it, as two equal rows can merge while one comes.
const SIGN: (&str, &str) = ("crates/query/src/complete.rs", "retention");

/// The aggregates that count a repeated row again.
const PLAIN: [&str; 6] = ["count", "countif", "sum", "sumif", "uniq", "uniqif"];

/// The two modules whose `count()` is of the rows that a read takes, held against a budget: no answer gives it as a
/// number of events. The one of the query core, and the one of discovery, for the store does not depend on that crate.
const ESTIMATES: [&str; 2] = [
    "crates/query/src/walk/estimate.rs",
    "crates/store/src/discover/estimate.rs",
];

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

/// `text` of a Rust file with the lines of each `#[cfg(test)]` item empty, so a finding keeps its line number, and the
/// names of the modules that such an item loads from a file (`mod x;`). An item counts raw rows on purpose: a test
/// shows the repeated rows that a plain count sees. The attribute counts at the start of a line only, not in a comment
/// or a string. The item ends, as rustfmt writes it, at the first line at its own indent that ends with `;`, `}` or
/// `,`, or before the first line that is indented less. A line of a raw string can end it early: the rest of the test
/// is then read as product code, which can only add a finding.
fn without_tests(text: &str) -> (String, Vec<String>) {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut out = String::new();
    let mut modules = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(rest) = line.trim_start().strip_prefix("#[cfg(test)]") else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        out.push('\n');
        let own = indent(line);
        let mut elsewhere = false;
        let mut head = rest.trim();
        loop {
            elsewhere |= head.starts_with("#[path");
            if let Some(name) = head.strip_suffix(';')
                && let Some((_, name)) = format!(" {name}").split_once(" mod ")
                && !elsewhere
            {
                modules.push(name.to_owned());
            }
            if !head.starts_with("//") && head.ends_with([';', '}', ',']) {
                break;
            }
            // The lines inside the item, up to the next one at its indent.
            head = loop {
                match lines.peek() {
                    None => break ";",
                    Some(l) if !l.trim().is_empty() && indent(l) < own => break ";",
                    Some(l) => {
                        let l = *l;
                        lines.next();
                        out.push('\n');
                        if !l.trim().is_empty() && indent(l) == own {
                            break l.trim();
                        }
                    }
                }
            };
        }
    }
    (out, modules)
}

/// The product code of each source file under `root`: Rust files without their test items, and without the files and
/// folders of modules that only a test item loads; SQL files whole.
fn product_code(root: &Path) -> Vec<(PathBuf, String)> {
    let mut out = Vec::new();
    let mut tests: Vec<PathBuf> = Vec::new();
    for path in sources(root) {
        let text = std::fs::read_to_string(&path).unwrap();
        if path.extension().is_some_and(|x| x == "sql") {
            out.push((path, text));
            continue;
        }
        let (code, modules) = without_tests(&text);
        // The folder of the submodules of a file: its own for a crate root and a `mod.rs`, else the one with its name.
        let stem = path.file_stem().unwrap();
        let folder = if ["main", "lib", "mod"].iter().any(|r| stem == *r) {
            path.parent().unwrap().to_owned()
        } else {
            path.with_extension("")
        };
        tests.extend(modules.iter().map(|m| folder.join(m)));
        out.push((path, code));
    }
    out.retain(|(path, _)| {
        !tests
            .iter()
            .any(|t| path.starts_with(t) || *path == t.with_extension("rs"))
    });
    out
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
/// no `final` and no `group by` of the whole key before the end of its statement (a `"` in Rust, a `;` in SQL). With
/// `of_cost` a `count(` is none.
fn plain_counts(text: &str, end: char, of_cost: bool) -> Vec<(usize, String)> {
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
                    .filter(|f| !(of_cost && **f == "count"))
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
    for (path, code) in product_code(root) {
        let code = code.to_lowercase();
        let end = if path.extension().is_some_and(|x| x == "sql") {
            ';'
        } else {
            '"'
        };
        let name = path.strip_prefix(root).unwrap();
        for (at, what) in plain_counts(&code, end, ESTIMATES.iter().any(|m| name == Path::new(m))) {
            if name == Path::new(SIGN.0) && what.ends_with(SIGN.1) {
                continue;
            }
            let line = code[..at].matches('\n').count() + 1;
            out.push(format!("{}:{line}: {what}", name.display()));
        }
    }
    out
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// Property: no product code counts a record table with a plain count(), sum() or uniq(); the exact forms (FINAL,
// GROUP BY the whole key, uniqExact), the test items and the job SQL pass, and a planted plain count in a file under
// crates/store/src is found by its file and line, also after an early test item; a file or a folder that only a
// `#[cfg(test)] mod` loads is test code whatever its name, and a file `tests.rs` that the product loads is not. The two
// modules of the estimates may count rows with count(), and with no other aggregate; a file beside one, one with its name
// elsewhere and one of a published document may not. The sign of `complete.rs` is a count of `retention` alone. Source of
// truth: the rule and the exact forms of docs/spec/data.md#exact-counts, and the files planted here, whose findings are
// known by construction.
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
    let count = |name: &str| format!("const {name}: &str = \"SELECT count() FROM events\";\n");
    file(
        "crates/net/src/limit.rs",
        &format!(
            "mod load;\n#[cfg(test)]\n#[allow(clippy::panic)]\nmod checks;\n\n\
             #[cfg(test)]\nuse std::{{\n    fs,\n}};\n\
             // #[cfg(test)] in a comment starts no item\n{}\
             struct S {{\n    #[cfg(test)]\n    /// A field, of a test;\n    hook: u8,\n}}\n\
             fn f() {{\n    #[cfg(test)]\n    g()\n}}\n{}\
             #[cfg(test)]\npub(crate) fn t(\n    a: u8,\n) -> u8 {{\n    if a > 0 {{\n        1\n    }}\n\n    2\n}}\n{}\
             #[cfg(test)]\nmod tests;\n#[cfg(test)]\n#[path = \"../load.rs\"]\nmod load;\n",
            count("I"),
            count("J"),
            count("K"),
        ),
    );
    file("crates/net/src/limit/checks.rs", &count("L"));
    file("crates/net/src/limit/checks/deep.rs", &count("M"));
    file("crates/net/src/limit/tests/mod.rs", &count("N"));
    file("crates/net/src/limit/load.rs", &count("O"));
    file("crates/net/src/lib.rs", "mod limit;\nmod tests;\n");
    file("crates/net/src/tests.rs", &count("P"));
    let sum = "const R: &str = \"SELECT sum(1) FROM events\";\n";
    for module in ESTIMATES {
        file(module, &format!("{}{sum}", count("Q")));
    }
    let horizons = "const W: &str = \"SELECT count(), sum(n) FROM retention\";\n";
    file(SIGN.0, &format!("{horizons}{}", count("X")));
    file("crates/query/src/horizons.rs", horizons);
    file("crates/query/src/walk/ranked.rs", &count("S"));
    file("crates/query/src/walk/estimate/more.rs", &count("T"));
    file("crates/store/src/walk/estimate.rs", &count("U"));
    file("crates/core/src/doc/count.rs", &count("V"));
    file("crates/jobs/sql/day.sql", "SELECT count() FROM events;\n");
    file(
        "crates/jobs/src/day.sql",
        "SELECT sum(1) FROM events\nWHERE kind = 1;\nSELECT count() FROM events_next;\n",
    );
    assert_eq!(
        findings(&root),
        [
            "crates/core/src/doc/count.rs:1: a plain count of events",
            "crates/jobs/src/day.sql:1: a plain count of events",
            "crates/net/src/limit/load.rs:1: a plain count of events",
            "crates/net/src/limit.rs:11: a plain count of events",
            "crates/net/src/limit.rs:21: a plain count of events",
            "crates/net/src/limit.rs:32: a plain count of events",
            "crates/net/src/tests.rs:1: a plain count of events",
            "crates/query/src/complete.rs:2: a plain count of events",
            "crates/query/src/horizons.rs:1: a plain count of retention",
            "crates/query/src/walk/estimate/more.rs:1: a plain count of events",
            "crates/query/src/walk/estimate.rs:2: a plain count of events",
            "crates/query/src/walk/ranked.rs:1: a plain count of events",
            "crates/store/src/discover/estimate.rs:2: a plain count of events",
            "crates/store/src/grouped.rs:2: a plain count of events",
            "crates/store/src/grouped.rs:4: a plain count of sightings",
            "crates/store/src/planted.rs:1: a plain count of events",
            "crates/store/src/walk/estimate.rs:1: a plain count of events",
        ]
    );
    std::fs::remove_dir_all(&root).unwrap();
}

/// The tables that keep an equal row for good.
const KEPT: [&str; 3] = ["checks", "rounds", "relay_state_log"];

/// The aggregates that a second equal row does not change, by the start of their name.
const SAME: [&str; 7] = [
    "max",
    "min",
    "argmax",
    "argmin",
    "any",
    "uniq",
    "groupuniqarray",
];

/// The aggregates that it changes, by the start of their name.
const CHANGED: [&str; 7] = [
    "count",
    "sum",
    "avg",
    "median",
    "quantile",
    "grouparray",
    "topk",
];

/// A file, a table, and how many reads of it are there.
type Read = (&'static str, &'static str, usize);

/// The reads that the form of their select does not clear, by the reason why a second equal row changes nothing. A
/// new one is judged, then written here.
const JUDGED: [(&str, &[Read]); 6] = [
    (
        "the select around it takes the newest one, a set, or each once",
        &[
            ("crates/jobs/sql/relay_census_day.sql", "rounds", 1),
            ("crates/jobs/sql/relay_health_day.sql", "checks", 1),
            ("crates/jobs/sql/relay_health_day.sql", "relay_state_log", 1),
            ("crates/query/sql/outbox.sql", "checks", 1),
            ("crates/store/src/lookup/relay.rs", "checks", 1),
            ("migrations/clickhouse/0001_record.sql", "checks", 1),
        ],
    ),
    (
        "a count that only says if there is one, or an order by distinct rounds",
        &[
            ("crates/jobs/sql/census_days.sql", "rounds", 1),
            ("crates/jobs/sql/census_rounds_ends.sql", "rounds", 1),
            ("crates/jobs/sql/holder_groups.sql", "checks", 1),
            ("crates/jobs/sql/relay_census_day.sql", "checks", 1),
            ("crates/store/src/census.rs", "rounds", 1),
            ("crates/store/src/discover.rs", "checks", 1),
            ("crates/store/src/lookup/evidence.rs", "checks", 1),
        ],
    ),
    (
        "the rows of a page, each once after the read, and the newest of each type",
        &[("crates/store/src/lookup/check.rs", "checks", 1)],
    ),
    (
        "the rows as they are stored, as the specification says of an export",
        &[("crates/jobs/src/io/export/sql/checks.sql", "checks", 1)],
    ),
    (
        "the table of PostgreSQL with this name, which has a key",
        &[
            ("crates/store/src/census/day.rs", "relay_state_log", 1),
            ("crates/store/src/census_reads.rs", "relay_state_log", 1),
            (
                "crates/store/src/pg/rows/relay_state.rs",
                "relay_state_log",
                2,
            ),
        ],
    ),
    (
        "which rows are there: a set of keys, and the newest check of the rows of a folder",
        &[
            ("crates/jobs/sql/deletion_compliance.sql", "checks", 1),
            ("crates/jobs/src/io/views/tables.sql", "checks", 2),
            ("crates/store/src/census/copies.rs", "relay_state_log", 1),
        ],
    ),
];

/// The text of a source with each comment as spaces, so a place in it stays.
fn without_comments(text: &str, sql: bool) -> String {
    let start = if sql { "--" } else { "//" };
    let blank = |line: &str| {
        let at = line
            .find(start)
            .filter(|at| sql || line[..*at].trim().is_empty());
        match at {
            Some(at) => format!("{}{}", &line[..at], " ".repeat(line.len() - at)),
            None => line.to_owned(),
        }
    };
    text.split('\n').map(blank).collect::<Vec<_>>().join("\n")
}

/// Whether `text` calls a function whose name starts with one of `names`.
fn calls(text: &str, names: &[&str]) -> bool {
    text.match_indices('(').any(|(at, _)| {
        let word = text[..at]
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        names.iter().any(|n| word.starts_with(n))
    })
}

/// `text` without what the selects in its parentheses say: what stands for the statement itself.
fn own(text: &str) -> String {
    let (mut out, mut open) = (String::new(), Vec::new());
    for c in text.chars() {
        match c {
            '(' => open.push(out.len()),
            ')' => {
                if let Some(at) = open.pop()
                    && out[at..].contains("select")
                {
                    out.truncate(at + 1);
                }
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

/// Each read of a table of `KEPT` in `text` (lower case) that a second equal row can change. An aggregate of `CHANGED`
/// in its select, its `HAVING` or its `ORDER BY` is one. Else it is cleared by `DISTINCT`, by an aggregate of `SAME`, by
/// `LIMIT 1`, or as a set (`IN`, `EXISTS`) with no other `LIMIT`.
fn repeated(text: &str, end: char) -> Vec<(usize, &'static str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    for table in KEPT {
        for head in ["from ", "join "] {
            for (at, _) in text.match_indices(head) {
                let rest = text[at + head.len()..].trim_start();
                let rest = rest.strip_prefix("bigbrotr.").unwrap_or(rest);
                let Some(after) = rest.strip_prefix(table) else {
                    continue;
                };
                let next = after.chars().next();
                if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
                    continue;
                }
                // The select of the read, and the text before the parenthesis around it.
                let (mut depth, mut select, mut around) = (0_i32, None, "");
                for i in (0..at).rev() {
                    match bytes[i] {
                        b')' => depth += 1,
                        b'(' if depth == 0 => {
                            around = text[..i].trim_end();
                            break;
                        }
                        b'(' => depth -= 1,
                        b'"' if end == '"' && bytes[i - 1] != b'\\' => break,
                        b';' if end == ';' && depth == 0 => break,
                        b's' if depth == 0
                            && select.is_none()
                            && text[i..].starts_with("select") =>
                        {
                            select = Some(i);
                        }
                        _ => {}
                    }
                }
                let mut depth = 0_i32;
                let tail = after.find(|c| {
                    depth += i32::from(c == '(') - i32::from(c == ')');
                    depth < 0 || c == end
                });
                let tail = &after[..tail.unwrap_or(after.len())];
                let list = select.map_or("", |s| &text[s..at]);
                let distinct = list["select".len().min(list.len())..]
                    .trim_start()
                    .starts_with("distinct");
                let newest = tail
                    .split_once("limit 1")
                    .is_some_and(|(_, t)| t.trim_start().is_empty() || t.starts_with(" by"));
                // Up to the next select of a `UNION`.
                let after = own(tail);
                let after = after.split("select").next().unwrap_or("");
                let set = [" in", "exists"].iter().any(|w| around.ends_with(w))
                    && !after.contains("limit ");
                let counts = calls(&own(list), &CHANGED) || calls(after, &CHANGED);
                if counts || !(distinct || newest || set || calls(list, &SAME)) {
                    out.push((at, table));
                }
            }
        }
    }
    out.sort_unstable();
    out
}

/// The reads of `repeated` under `root`, by file and table, each with its lines.
fn repeats(root: &Path) -> BTreeMap<(String, &'static str), Vec<usize>> {
    let mut texts = product_code(root);
    for folder in ["jobs/sql", "query/sql", "store/sql"].map(|f| root.join("crates").join(f)) {
        for e in std::fs::read_dir(folder).into_iter().flatten() {
            let path = e.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            texts.push((path, text));
        }
    }
    for file in ["0001_record.sql", "statistics.sql", "views.sql"] {
        let path = root.join("migrations/clickhouse").join(file);
        let text = std::fs::read_to_string(&path).unwrap();
        texts.push((path, text));
    }
    let mut out: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    for (path, text) in texts {
        let sql = path.extension().is_some_and(|x| x == "sql");
        let text = without_comments(&text.to_lowercase(), sql);
        let name = path.strip_prefix(root).unwrap().display().to_string();
        for (at, table) in repeated(&text, if sql { ';' } else { '"' }) {
            let line = text[..at].matches('\n').count() + 1;
            out.entry((name.clone(), table)).or_default().push(line);
        }
    }
    out
}

// Property: every statement of the product, of the job SQL and of the views that reads `checks`, `rounds` or
// `relay_state_log` takes equal rows as one: by `DISTINCT`, by aggregates that a second row
// does not change, by `LIMIT 1` or as a set; each other one is judged, by hand, and has its reason in `JUDGED`. A new read
// that counts, sums, lists or takes the newest few is found, and so is a reason that no read needs any more. Source of truth:
// docs/spec/data.md#equal-rows, and the statements planted here, whose findings are known by construction.
#[test]
fn equal_rows_are_read_as_one() {
    let judged: BTreeMap<(String, &str), usize> = JUDGED
        .iter()
        .flat_map(|(_, reads)| *reads)
        .map(|&(file, table, reads)| ((file.to_owned(), table), reads))
        .collect();
    let found = repeats(&workspace());
    let differ: Vec<String> = found
        .iter()
        .filter(|(read, lines)| judged.get(read) != Some(&lines.len()))
        .map(|((file, table), lines)| format!("{file}: {table} at {lines:?}"))
        .chain(
            judged
                .keys()
                .filter(|read| !found.contains_key(read))
                .map(|(file, table)| format!("{file}: {table} needs no reason any more")),
        )
        .collect();
    assert_eq!(differ, [""; 0]);

    let found = |text: &str| -> Vec<&str> {
        let text = without_comments(&text.to_lowercase(), true);
        repeated(&text, ';')
            .into_iter()
            .map(|(_, table)| table)
            .collect()
    };
    for clear in [
        "SELECT count() FROM (SELECT DISTINCT relay, at FROM checks WHERE at > 0)",
        "SELECT relay, max(at), argMax(status, at), uniqExact(at) FROM bigbrotr.checks GROUP BY relay",
        "SELECT status FROM rounds ORDER BY round DESC LIMIT 1",
        "SELECT * FROM checks ORDER BY at DESC LIMIT 1 BY type",
        "SELECT count() FROM events FINAL WHERE relay IN (SELECT relay FROM relay_state_log WHERE at > 0)",
        "SELECT count() FROM relay_checks -- FROM checks",
        "SELECT (SELECT max(at) FROM checks) AS last, count() FROM events FINAL",
    ] {
        assert_eq!(found(clear), [""; 0], "{clear}");
    }
    for (text, table) in [
        ("SELECT count() FROM checks", "checks"),
        (
            "SELECT max(at), sum(ms) FROM checks AS c GROUP BY relay",
            "checks",
        ),
        (
            "SELECT quantileExact(0.5)(ms) FROM checks GROUP BY relay",
            "checks",
        ),
        ("SELECT groupArray(started) FROM bigbrotr.rounds", "rounds"),
        (
            "SELECT at, ms FROM checks ORDER BY at DESC LIMIT 10",
            "checks",
        ),
        (
            "SELECT max(n) FROM (SELECT count() AS n FROM rounds GROUP BY status)",
            "rounds",
        ),
        (
            "SELECT DISTINCT r FROM (SELECT relay AS r, count() FROM relay_state_log GROUP BY r)",
            "relay_state_log",
        ),
        (
            "SELECT max(e.at) FROM events AS e FINAL JOIN (SELECT relay FROM checks) AS c USING (relay)",
            "checks",
        ),
        (
            "SELECT relay, max(at) FROM checks GROUP BY relay HAVING count() > 3",
            "checks",
        ),
        (
            "SELECT relay, max(at) FROM checks GROUP BY relay ORDER BY count() DESC",
            "checks",
        ),
        (
            "SELECT relay, count() AS n FROM checks GROUP BY relay ORDER BY n DESC LIMIT 1",
            "checks",
        ),
        (
            "SELECT DISTINCT status, count() FROM rounds GROUP BY status",
            "rounds",
        ),
        (
            "SELECT url FROM relays FINAL WHERE id IN (SELECT relay FROM checks GROUP BY relay HAVING count() > 3)",
            "checks",
        ),
        (
            "SELECT url FROM relays FINAL WHERE id IN (SELECT relay FROM checks ORDER BY at DESC LIMIT 10)",
            "checks",
        ),
    ] {
        assert_eq!(found(text), [table], "{text}");
    }
}
