//! `schema::no_trail`: nothing built on the way leaves a trail (docs/spec/README.md#no-trail). The test reads its
//! marks, its words and the files that may allow dead code from that section, and the files of the repository as they
//! are. The table part of check 4 (no table that nothing reads) is not here before the tag `0.1.0` (#2246): in the
//! first release a table may be built before the code that reads it.

use std::collections::BTreeSet;
use std::path::Path;

use bigbrotr_replay::cases::Cases;
use bigbrotr_store::migrations::statements;
use regex::Regex;

/// The folders and the file that the checks read, from the root of the repository: the paths of the product. A test
/// file, a study of `gates/` and a tool hold relay paths and test inputs that are no mark of the product.
const ROOTS: [&str; 6] = [
    "crates",
    "migrations",
    "config",
    "deploy",
    "docs/spec",
    "compose.yaml",
];

/// The migration files added after the tag `1.0.0`, as `<engine>/<file>`: none until that tag. The pull request that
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

/// Whether `path` is `crates/<crate>/<folder>/…`.
fn in_crate(path: &str, folder: &str) -> bool {
    let mut parts = path.split('/');
    parts.next() == Some("crates") && parts.next().is_some() && parts.next() == Some(folder)
}

/// The paths where a name belongs to the product: check 3 reads the words there.
fn product_name(path: &str) -> bool {
    in_crate(path, "schemas")
        || path == "compose.yaml"
        || ["migrations/", "config/", "deploy/"]
            .iter()
            .any(|p| path.starts_with(p))
}

/// The paths where a version mark is a mark of the product: check 2 reads them. Not the test folders of a crate.
fn product(path: &str) -> bool {
    product_name(path)
        || in_crate(path, "src")
        || path.starts_with("crates/jobs/sql/")
        || path.starts_with("docs/spec/")
}

/// The paths where the product defines or documents its own HTTP routes: check 2 reads the API path prefix only
/// there. Elsewhere a path `/v2` is a path of a relay.
fn routes(path: &str) -> bool {
    ["crates/query/src/", "crates/serve/", "deploy/"]
        .iter()
        .any(|p| path.starts_with(p))
        || path == "docs/spec/api.md"
        || path == "docs/spec/web.md"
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

/// The files of the line `Dead code:` that may allow or expect the lint `dead_code`: its paths under a `src` folder.
fn may_allow_dead_code(spec: &str) -> Vec<String> {
    let line = section(spec)
        .into_iter()
        .find(|l| l.starts_with("Dead code:"))
        .unwrap_or_else(|| panic!("{SPEC} has no line Dead code:"));
    spans(line)
        .into_iter()
        .filter(|p| in_crate(p, "src"))
        .collect()
}

/// The first two words of the code of `statement`, in upper case, and the offset of the first: the comments before
/// and inside the statement are no code. A statement of `statements` starts with its comment lines.
fn head(statement: &str) -> (Vec<String>, usize) {
    let (mut words, mut first) = (Vec::new(), 0);
    let mut rest = statement;
    while words.len() < 2 {
        let trimmed = rest.trim_start();
        let at = statement.len() - trimmed.len();
        if let Some(after) = trimmed.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, r)| r);
        } else if let Some(after) = trimmed.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, r)| r);
        } else if trimmed.is_empty() {
            break;
        } else {
            let end = trimmed
                .find(|c: char| c.is_whitespace() || c == '-' || c == '/' || c == '(')
                .unwrap_or(trimmed.len())
                .max(1);
            if words.is_empty() {
                first = at;
            }
            words.push(trimmed[..end].to_uppercase());
            rest = &trimmed[end..];
        }
    }
    (words, first)
}

/// Every finding of the checks on `files`, as `<file>:<line>: rule <n>: <what>`.
fn findings(files: &[(String, String)]) -> Vec<String> {
    let spec = &files
        .iter()
        .find(|(p, _)| p == SPEC)
        .unwrap_or_else(|| panic!("no {SPEC}"))
        .1;
    let mut out = Vec::new();

    // 1. One migration file per engine, with the statistics and the views of ClickHouse beside it, and no statement in them for an earlier
    // state.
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
            let file = format!("{engine}/{f}");
            let beside = ["statistics.sql", "views.sql", "access.sql"];
            let beside = engine == "clickhouse" && beside.contains(f);
            let listed = beside || AFTER_THE_TAG.contains(&file.as_str());
            if *f != "0001_record.sql" && !listed {
                out.push(format!(
                    "{dir}{f}:1: rule 1: a second migration file before the tag 1.0.0"
                ));
            }
        }
    }
    for (path, text) in files.iter().filter(|(p, _)| {
        [
            "0001_record.sql",
            "statistics.sql",
            "views.sql",
            "access.sql",
        ]
        .iter()
        .any(|file| p.starts_with("migrations/") && p.ends_with(&format!("/{file}")))
    }) {
        // The statements come in the order of the text: each is found after the end of the one before it.
        let mut end = 0;
        for statement in statements(text) {
            let start = end + text[end..].find(statement).unwrap_or(0);
            end = start + statement.len();
            let (words, first) = head(statement);
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            let refused = match words.as_slice() {
                ["ALTER", "TABLE"] => "ALTER TABLE",
                ["DROP", ..] => "DROP",
                ["RENAME", ..] => "RENAME",
                // The fingerprint would count its words (docs/spec/data.md#fingerprint).
                ["COMMENT", "ON"] => "COMMENT ON",
                _ => continue,
            };
            let line = text[..start + first].matches('\n').count() + 1;
            out.push(format!(
                "{path}:{line}: rule 1: {refused} is no statement of a schema file"
            ));
        }
        if !path.contains("/postgres/") {
            continue;
        }
        // The fingerprint would read another text there than PostgreSQL does (docs/spec/data.md#fingerprint).
        for (i, line) in text.lines().enumerate() {
            let of_a_function = line.ends_with(" AS $$") || line == "$$;";
            for (sign, there) in [
                ("a backslash", line.contains('\\')),
                ("/*", line.contains("/*")),
                (
                    "$ outside of a function",
                    line.contains('$') && !of_a_function,
                ),
            ] {
                if there {
                    out.push(format!(
                        "{path}:{}: rule 1: {sign} in a file of PostgreSQL",
                        i + 1
                    ));
                }
            }
        }
    }

    // 2. No version mark above 1 in the paths of the product, and each mark is somewhere. 3. No word of the list in
    // a name of the product.
    let marks = marks(spec);
    assert!(!marks.is_empty(), "{SPEC}: no mark in the table");
    let mut seen = vec![false; marks.len()];
    let words = words(spec);
    assert!(!words.is_empty(), "{SPEC}: no word in the line Words:");
    for (path, text) in files.iter().filter(|(p, _)| product(p) || routes(p)) {
        // The name of a committed schema file is a mark too.
        let name = in_crate(path, "schemas").then_some(path.as_str());
        for (i, line) in name.into_iter().chain(text.lines()).enumerate() {
            let number = i + usize::from(name.is_none());
            for (k, mark) in marks.iter().enumerate() {
                // The API path prefix where the product has its routes, each other mark in the paths of the product.
                let read = if mark.name == "API path prefix" {
                    routes(path)
                } else {
                    product(path)
                };
                if !read {
                    continue;
                }
                for p in &mark.patterns {
                    for c in p.captures_iter(line) {
                        seen[k] = true;
                        let version = c.get(1).map_or("", |m| m.as_str());
                        if version.parse::<u64>().map_or(true, |n| n > 1) {
                            out.push(format!(
                                "{path}:{number}: rule 2: the mark {} is {version}, above 1",
                                mark.name
                            ));
                        }
                    }
                }
            }
            if !product_name(path) {
                continue;
            }
            for (word, p) in &words {
                if let Some(m) = p.find(line) {
                    out.push(format!(
                        "{path}:{number}: rule 3: the word {word} ({})",
                        &line[m.start()..]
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

    // 4. No allowed dead code but in the files of the line `Dead code:`, so the lint of the gate finds a field or a
    // function that nothing reads. The attribute in each form: alone, after other lints, with a reason, over lines.
    let dead =
        Regex::new(r"\b(?:allow|expect)\s*\(\s*(?:[A-Za-z_:]+\s*,\s*)*(dead_code)\b").unwrap();
    let may = may_allow_dead_code(spec);
    let mut used = vec![false; may.len()];
    for (path, text) in files.iter().filter(|(p, _)| in_crate(p, "src")) {
        for c in dead.captures_iter(text) {
            match may.iter().position(|m| m == path) {
                Some(k) => used[k] = true,
                None => {
                    let at = c.get(1).map_or(0, |m| m.start());
                    out.push(format!(
                        "{path}:{}: rule 4: dead code is allowed",
                        text[..at].matches('\n').count() + 1
                    ));
                }
            }
        }
    }
    for (path, used) in may.iter().zip(used) {
        if !used {
            out.push(format!(
                "{SPEC}:0: rule 4: {path} allows no dead code, so it leaves the line Dead code:"
            ));
        }
    }
    out
}

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

// Property: the repository holds no trail of the way to the release: one schema file per engine with no statement
// for an earlier state, no version mark above 1 in the paths of the product, no word of the list in a name of the
// product, and no allowed dead code but in the files that the section names. Source of truth: the section no-trail
// of docs/spec/README.md, which the test reads: its table of marks, its line of words, its line of files that may
// allow dead code, and its rules.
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

// Property: each rule finds its case and names the file, the line and the rule, and a relay path or a test input
// that is no mark of the product is no finding. Hostile: a second migration file; in the schema file an ALTER TABLE
// with two blanks, one cut by a line end, one after another statement on its line, and one after a comment; a
// document name with the number 2 in a source file and in the name of a schema file; an API prefix with the number
// 2 in the API specification and in a template of serve; a word of the list in a configuration key; the lint dead_code allowed with a reason,
// expected over several lines, and allowed for a whole module after another lint. All are planted in one copy of the
// files in memory, and the checks read it once: a case owns the findings on its planted lines, and no finding is on
// another line. Source of truth: the planted line of each case.
#[test]
fn no_trail_finds_each_planted_case() {
    // The marks and the word are put together here, so that this file holds none of them.
    let schema = "migrations/clickhouse/0001_record.sql";
    let tables = "migrations/postgres/0001_record.sql";
    let source = "crates/store/src/planted.rs";
    let test = "crates/store/tests/planted.rs";
    let version = format!("// bigbrotr.status/{}\n", 2);
    let prefix = format!("`GET /v{}/events`\n", 2);
    let word = ["leg", "acy"].concat();
    let named = format!("{word}_reader = 1\n");
    let alter = "ALTER TABLE";
    let lint = ["dead", "_code"].concat();
    let with_reason = format!("#[allow({lint}, reason = \"planted\")]\n");
    let over_lines = format!(
        "#[cfg_attr(\n    not(test),\n    expect(\n        {lint},\n        reason = \"planted\"\n    )\n)]\n"
    );
    let whole_module = format!("#![allow(unused, {lint})]\n");
    let schema_file = format!("crates/store/schemas/planted-{}.json", 2);
    // (case, file, planted text, its finding: the line counted from the first planted line, the rule, a word of it)
    type Planted<'a> = (&'a str, &'a str, &'a str, Option<(usize, u8, &'a str)>);
    let cases: [Planted; 21] = [
        (
            "a second migration file",
            "migrations/postgres/0002_planted.sql",
            "-- online\n",
            Some((0, 1, "a second migration file")),
        ),
        (
            "an ALTER TABLE with two blanks",
            schema,
            "ALTER  TABLE events ADD COLUMN planted UInt8;\n",
            Some((0, 1, alter)),
        ),
        (
            "an ALTER TABLE cut by a line end",
            schema,
            "alter\ntable events ADD COLUMN planted UInt8;\n",
            Some((0, 1, alter)),
        ),
        (
            "an ALTER TABLE after another statement on its line",
            schema,
            "SELECT 1; ALTER TABLE events ADD COLUMN planted UInt8;\n",
            Some((0, 1, alter)),
        ),
        (
            "a DROP after a comment",
            schema,
            "-- a comment\nDROP TABLE events;\n",
            Some((1, 1, "DROP")),
        ),
        (
            "a text of PostgreSQL that ends with a backslash",
            tables,
            "CREATE TABLE a (b text DEFAULT '\\', c text DEFAULT 'x -- y');\n",
            Some((0, 1, "a backslash")),
        ),
        (
            "a comment in a comment",
            tables,
            "CREATE TABLE c (b text,\n /* /* */ c text, -- */\n d text);\n",
            Some((1, 1, "/*")),
        ),
        (
            "a text of PostgreSQL between dollars",
            tables,
            "CREATE TABLE d (b text DEFAULT $$x  y$$);\n",
            Some((0, 1, "$ outside")),
        ),
        (
            "a document name in a source file",
            source,
            &version,
            Some((0, 2, "document name")),
        ),
        (
            "an API prefix in the API specification",
            "docs/spec/api.md",
            &prefix,
            Some((0, 2, "API path prefix")),
        ),
        (
            "an API prefix in a template of serve",
            "crates/serve/templates/planted.html",
            &prefix,
            Some((0, 2, "API path prefix")),
        ),
        (
            "a word of the list in a configuration key",
            "config/planted.toml",
            &named,
            Some((0, 3, &word)),
        ),
        (
            "dead code allowed with a reason",
            source,
            &with_reason,
            Some((0, 4, "dead code")),
        ),
        (
            "dead code expected over several lines",
            source,
            &over_lines,
            Some((3, 4, "dead code")),
        ),
        (
            "dead code allowed for a whole module",
            source,
            &whole_module,
            Some((0, 4, "dead code")),
        ),
        // Its name is the mark, read as the line 0 of the file.
        (
            "the name of a schema file",
            &schema_file,
            "",
            Some((0, 2, "the mark committed schema file")),
        ),
        // No mark of the product: a relay path in a source file and in the census specification, and every mark in a
        // test file.
        (
            "a relay path in a source file",
            "crates/census/src/planted.rs",
            &prefix,
            None,
        ),
        (
            "a relay path in the census specification",
            "docs/spec/census.md",
            &prefix,
            None,
        ),
        ("a document name in a test file", test, &version, None),
        ("a word of the list in a test file", test, &named, None),
        ("dead code allowed in a test file", test, &with_reason, None),
    ];
    let clean = files(root());
    let mut planted = clean.clone();
    // The lines of each case: from its first planted line up to the line after its last.
    let lines = cases.map(|(_, path, added, _)| {
        let text = match planted.iter_mut().position(|(p, _)| p == path) {
            Some(at) => &mut planted[at].1,
            None => {
                planted.push((path.to_owned(), String::new()));
                &mut planted.last_mut().unwrap().1
            }
        };
        let first = text.lines().count() + 1;
        text.push_str(added);
        if added.is_empty() {
            0..1
        } else {
            first..text.lines().count() + 1
        }
    });
    let base: BTreeSet<String> = findings(&clean).into_iter().collect();
    let mut new = findings(&planted);
    new.retain(|f| !base.contains(f));

    let mut t = Cases::default();
    for ((case, path, _, want), lines) in cases.into_iter().zip(lines) {
        t.case(case);
        let of_case: Vec<String> = new
            .extract_if(.., |f| {
                let line = f
                    .strip_prefix(&format!("{path}:"))
                    .and_then(|f| f.split(':').next()?.parse().ok());
                line.is_some_and(|l| lines.contains(&l))
            })
            .collect();
        match want {
            Some((down, rule, what)) => {
                let want = format!("{path}:{}: rule {rule}: ", lines.start + down);
                t.ok(
                    of_case.len() == 1
                        && of_case[0].starts_with(&want)
                        && of_case[0].contains(what),
                    format!("want one finding {want}…{what}…, got {of_case:?}"),
                );
            }
            None => t.eq(of_case, Vec::<String>::new()),
        }
    }
    t.case("no finding outside of the planted lines");
    t.eq(new, Vec::<String>::new());
}
