//! `schema::no_trail`: nothing built on the way leaves a trail (docs/spec/README.md#no-trail). The test reads its
//! marks and its words from that section, and the files of the repository as they are.

use std::collections::BTreeSet;
use std::path::Path;

use regex::Regex;

/// The folders and the file that the check reads, from the root of the repository.
const ROOTS: [&str; 9] = [
    "crates",
    "migrations",
    "config",
    "deploy",
    "tests",
    "gates",
    "tools",
    "docs",
    "compose.yaml",
];

/// The migration files added after the tag `0.10.0`, as `<engine>/<file>`: none until that tag. The pull request that
/// adds such a file adds it here (docs/spec/data.md#fold).
const AFTER_THE_TAG: [&str; 0] = [];

const SPEC: &str = "docs/spec/README.md";

/// The text files under `ROOTS`: path from the root, with `/`, and content. A file that is not UTF-8 text holds no
/// mark and no word; a build folder is no file of the repository.
fn files(root: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<(String, String)>) {
        if at.is_dir() {
            if at.file_name().is_some_and(|n| n == "target") {
                return;
            }
            let mut entries: Vec<_> = std::fs::read_dir(at)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            entries.sort();
            for e in entries {
                walk(root, &e, out);
            }
        } else if let Ok(text) = std::fs::read_to_string(at) {
            let path = at
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((path, text));
        }
    }
    let mut out = Vec::new();
    for r in ROOTS {
        walk(root, &root.join(r), &mut out);
    }
    out
}

/// One row of the table of version marks: its name and its patterns.
struct Mark {
    name: String,
    patterns: Vec<Regex>,
}

/// The lines of the section `no-trail` of the specification.
fn section(spec: &str) -> Vec<&str> {
    spec.lines()
        .skip_while(|l| !l.contains("<a id=\"no-trail\"></a>"))
        .skip(1)
        .take_while(|l| !l.starts_with("<a id="))
        .collect()
}

/// The cells of a table row, cut at each `|` that no `\` escapes.
fn cells(row: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut escaped = false;
    for c in row.chars() {
        if c == '|' && !escaped {
            out.push(String::new());
        } else if let Some(last) = out.last_mut() {
            last.push(c);
        }
        escaped = c == '\\';
    }
    out.iter().map(|c| c.trim().to_owned()).collect()
}

/// The code spans of a cell: `` `x` `` and, for a text that holds a backquote, ``` ``x`` ```.
fn spans(cell: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = cell;
    while let Some(open) = rest.find('`') {
        let fence = if rest[open..].starts_with("``") {
            "``"
        } else {
            "`"
        };
        let body = &rest[open + fence.len()..];
        let Some(close) = body.find(fence) else { break };
        out.push(body[..close].to_owned());
        rest = &body[close + fence.len()..];
    }
    out
}

/// The marks of the table: each row after the header whose third cell holds a pattern. A cell writes `|` as `\|`.
fn marks(spec: &str) -> Vec<Mark> {
    section(spec)
        .iter()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| Mark ") && !l.starts_with("|---"))
        .map(|l| {
            let c = cells(l);
            let patterns = spans(&c[3])
                .iter()
                .map(|p| {
                    let p = p.replace("\\|", "|");
                    Regex::new(&p).unwrap_or_else(|e| panic!("the pattern {p} of {SPEC}: {e}"))
                })
                .collect();
            Mark {
                name: c[1].clone(),
                patterns,
            }
        })
        .collect()
}

/// The words of the line `Words:`, each as its pattern: a word that ends in `-` at the start of a word, a word that
/// starts with `_` at the end of an identifier, any other word at the start of an identifier; case ignored.
fn words(spec: &str) -> Vec<(String, Regex)> {
    let line = section(spec)
        .into_iter()
        .find(|l| l.starts_with("Words:"))
        .unwrap_or_else(|| panic!("{SPEC} has no line Words:"));
    spans(line)
        .into_iter()
        .map(|w| {
            let p = if let Some(stem) = w.strip_suffix('-') {
                format!(r"(?i)\b{}", regex::escape(stem))
            } else if w.starts_with('_') {
                format!(r"(?i){}\b", regex::escape(&w))
            } else {
                format!(r"(?i)\b{}", regex::escape(&w))
            };
            (w, Regex::new(&p).unwrap())
        })
        .collect()
}

/// The tables that the schema files make, by name, with the line of each.
fn tables(text: &str) -> Vec<(String, usize)> {
    let create = Regex::new(r"^CREATE TABLE (?:IF NOT EXISTS )?([a-z_0-9]+) \(").unwrap();
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| create.captures(l).map(|c| (c[1].to_owned(), i + 1)))
        .collect()
}

/// Every finding of the four checks on `files`, as `<file>:<line>: rule <n>: <what>`.
fn findings(files: &[(String, String)]) -> Vec<String> {
    let spec = &files
        .iter()
        .find(|(p, _)| p == SPEC)
        .unwrap_or_else(|| panic!("no {SPEC}"))
        .1;
    let mut out = Vec::new();

    // 1. One migration file per engine, and nothing in it for an earlier state.
    let earlier = Regex::new(r"(?i)^\s*(ALTER TABLE|DROP|RENAME)\b").unwrap();
    for engine in ["clickhouse", "postgres"] {
        let dir = format!("migrations/{engine}/");
        let found: BTreeSet<&str> = files
            .iter()
            .filter_map(|(p, _)| p.strip_prefix(&dir))
            .filter(|f| f.ends_with(".sql"))
            .collect();
        if !found.contains("0001_record.sql") {
            out.push(format!(
                "{dir}0001_record.sql:0: rule 1: the schema file is missing"
            ));
        }
        for f in &found {
            let listed = AFTER_THE_TAG.contains(&format!("{engine}/{f}").as_str());
            if *f != "0001_record.sql" && !listed {
                out.push(format!(
                    "{dir}{f}:1: rule 1: a second migration file before the tag 0.10.0"
                ));
            }
        }
    }
    for (path, text) in files
        .iter()
        .filter(|(p, _)| p.ends_with("/0001_record.sql"))
    {
        for (i, line) in text.lines().enumerate() {
            if let Some(m) = earlier.find(line) {
                out.push(format!(
                    "{path}:{}: rule 1: {} is a statement for an earlier state of the schema",
                    i + 1,
                    m.as_str().trim()
                ));
            }
        }
    }

    // 2. No version mark above 1, and each mark is somewhere. 3. No word of the list.
    let marks = marks(spec);
    assert!(!marks.is_empty(), "{SPEC}: no mark in the table");
    let mut seen = vec![false; marks.len()];
    let words = words(spec);
    assert!(!words.is_empty(), "{SPEC}: no word in the line Words:");
    for (path, text) in files {
        for (i, line) in text.lines().enumerate() {
            for (k, mark) in marks.iter().enumerate() {
                for p in &mark.patterns {
                    for c in p.captures_iter(line) {
                        seen[k] = true;
                        let number = c.get(1).map_or("", |m| m.as_str());
                        if number.parse::<u64>().map_or(true, |n| n > 1) {
                            out.push(format!(
                                "{path}:{}: rule 2: the mark {} is {number}, above 1",
                                i + 1,
                                mark.name
                            ));
                        }
                    }
                }
            }
            if path == SPEC && line.starts_with("Words:") {
                continue;
            }
            for (word, p) in &words {
                if let Some(m) = p.find(line) {
                    out.push(format!(
                        "{path}:{}: rule 3: the word {word} ({})",
                        i + 1,
                        &line[m.start()..line.len().min(m.end() + 12)]
                    ));
                }
            }
        }
    }
    for (mark, seen) in marks.iter().zip(seen) {
        if !seen {
            out.push(format!(
                "{SPEC}:0: rule 2: the mark {} matches nothing, so its row goes",
                mark.name
            ));
        }
    }

    // 4. No field or table that nothing reads.
    let source = |p: &str| {
        let mut parts = p.split('/');
        parts.next() == Some("crates") && parts.next().is_some() && parts.next() == Some("src")
    };
    for (path, text) in files.iter().filter(|(p, _)| source(p)) {
        for (i, line) in text.lines().enumerate() {
            if line.contains("allow(dead_code)") || line.contains("expect(dead_code)") {
                out.push(format!("{path}:{}: rule 4: dead code is allowed", i + 1));
            }
        }
    }
    let schema: Vec<&(String, String)> = files
        .iter()
        .filter(|(p, _)| p.starts_with("migrations/") && p.ends_with(".sql"))
        .collect();
    let reads: Vec<&str> = files
        .iter()
        .filter(|(p, _)| source(p) || p.starts_with("crates/jobs/sql/"))
        .map(|(_, t)| t.as_str())
        .chain(schema.iter().map(|(_, t)| t.as_str()))
        .collect();
    for (path, text) in &schema {
        for (table, line) in tables(text) {
            let read = Regex::new(&format!(
                r"(?i)\b(?:FROM|JOIN)\s+(?:[a-z_]+\.|\{{[a-z_]*\}}\.?)?{table}\b"
            ))
            .unwrap();
            if !reads.iter().any(|t| read.is_match(t)) {
                out.push(format!(
                    "{path}:{line}: rule 4: no FROM and no JOIN names the table {table}"
                ));
            }
        }
    }
    out
}

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

// Property: the repository holds no trail of the way to the release: one schema file per engine with no statement
// for an earlier state, no version mark above 1, no word of the list, no allowed dead code and no table that nothing
// reads. Source of truth: the section no-trail of docs/spec/README.md, which the test reads: its table of marks, its
// line of words and its four rules.
#[test]
fn no_trail() {
    let found = findings(&files(root()));
    assert!(
        found.is_empty(),
        "{} findings:\n{}",
        found.len(),
        found.join("\n")
    );
}

// Property: each rule finds its case and names the file, the line and the rule. Hostile: a second migration file, an
// ALTER TABLE in the schema file, a document name with the number 2, a word of the list, a table that no code names, each
// planted in a copy of the files in memory. Source of truth: the planted line of each case.
#[test]
fn no_trail_finds_each_planted_case() {
    let clean = files(root());
    let base: BTreeSet<String> = findings(&clean).into_iter().collect();
    let with = |path: &str, added: &str| {
        let mut planted = clean.clone();
        match planted.iter_mut().find(|(p, _)| p == path) {
            Some((_, text)) => text.push_str(added),
            None => planted.push((path.to_owned(), added.to_owned())),
        }
        let lines = planted
            .iter()
            .find(|(p, _)| p == path)
            .unwrap()
            .1
            .lines()
            .count();
        let new: Vec<String> = findings(&planted)
            .into_iter()
            .filter(|f| !base.contains(f))
            .collect();
        (new, lines)
    };
    let schema = "migrations/clickhouse/0001_record.sql";
    // The mark and the word are put together here, so that this file holds neither.
    let (version, word) = (
        format!("// bigbrotr.status/{}\n", 2),
        ["leg", "acy"].concat(),
    );
    let named = format!("let {word}_reader = 1;\n");
    for (path, added, rule, what) in [
        (
            "migrations/postgres/0002_planted.sql",
            "-- online\n",
            1,
            "a second migration file",
        ),
        (
            schema,
            "ALTER TABLE events ADD COLUMN planted UInt8;\n",
            1,
            "ALTER TABLE",
        ),
        (
            "crates/store/src/planted.rs",
            version.as_str(),
            2,
            "document name",
        ),
        (
            "crates/store/src/planted.rs",
            named.as_str(),
            3,
            word.as_str(),
        ),
        (
            schema,
            "CREATE TABLE IF NOT EXISTS planted_table (\n  x UInt8\n) ENGINE = Memory;\n",
            4,
            "planted_table",
        ),
    ] {
        let (new, lines) = with(path, added);
        let line = lines + 1 - added.lines().count();
        let want = format!("{path}:{line}: rule {rule}: ");
        assert!(
            new.len() == 1 && new[0].starts_with(&want) && new[0].contains(what),
            "planted {added:?} in {path}: want one finding {want}…{what}…, got {new:?}"
        );
    }
}
