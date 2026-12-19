//! Property: rule 3 "fuzzed" (docs/spec/code.md#dependency-rules): each public parser of `core` and of `net`, a
//! public function (`pub fn`, also `const`, `async` or `unsafe`) that takes outside bytes (`&[u8]`, `&str`, `Bytes`
//! or a `Received`), is called by a target under crates/<crate>/fuzz/fuzz_targets/ (docs/spec/code.md#fuzz). One
//! check for both crates: `net` is the upper one. A function whose `&str` is only a key, never parsed, says so in a
//! comment line `// Not a parser: <why>` among the lines right above it. Source of truth: the source files and the
//! targets themselves, not a list kept beside them.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

/// The parameter types that carry bytes from outside.
const OUTSIDE: &[&str] = &["&[u8]", "&str", "Bytes", "Received"];
/// The words that can stand between `pub` and `fn`.
const QUALIFIERS: &[&str] = &["const ", "async ", "unsafe "];
/// The comment that takes a function out of the check: its `&str` is a key, not bytes to parse.
const NOT_A_PARSER: &str = "// Not a parser:";

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

/// The names of the public functions under `src` whose parameters hold an outside type, but for those marked
/// `NOT_A_PARSER`. The test module at the end of a file is not read.
fn parsers(src: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for file in rust_files(src) {
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.split("#[cfg(test)]").next().unwrap();
        for (at, _) in text.match_indices("pub ") {
            let mut rest = &text[at + 4..];
            while let Some(q) = QUALIFIERS.iter().find(|q| rest.starts_with(**q)) {
                rest = &rest[q.len()..];
            }
            let Some(rest) = rest.strip_prefix("fn ") else {
                continue;
            };
            if marked(&text[..at]) {
                continue;
            }
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let open = rest.find('(').unwrap();
            let (mut depth, mut close) = (0, open);
            for (i, c) in rest[open..].char_indices() {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                if depth == 0 {
                    close = open + i;
                    break;
                }
            }
            if OUTSIDE.iter().any(|t| rest[open..close].contains(t)) {
                found.push(name);
            }
        }
    }
    found.sort();
    found
}

/// The lines right above a function, up to the first that is no comment or attribute, hold `NOT_A_PARSER`. `before`:
/// the text before its `pub`.
fn marked(before: &str) -> bool {
    let above = &before[..before.rfind('\n').unwrap_or(0)];
    above
        .lines()
        .rev()
        .map(str::trim)
        .take_while(|l| l.starts_with("//") || l.starts_with("#["))
        .any(|l| l.starts_with(NOT_A_PARSER))
}

/// The parsers that no fuzz target calls: no `<name>(` in a target, after a character that ends a word.
fn without_target(src: &Path, targets: &Path) -> Vec<String> {
    let calls: Vec<String> = match std::fs::read_dir(targets) {
        Ok(dir) => dir
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect(),
        Err(_) => Vec::new(),
    };
    parsers(src)
        .into_iter()
        .filter(|name| {
            !calls.iter().any(|text| {
                text.match_indices(&format!("{name}(")).any(|(at, _)| {
                    !text[..at]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                })
            })
        })
        .collect()
}

#[test]
fn each_parser_has_a_target() {
    // The crate, and parsers that the check must find in it: a check that finds none checks nothing.
    for (name, known) in [("core", &["parse", "admit"][..]), ("net", &["parse"])] {
        let krate = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name);
        let parsers = parsers(&krate.join("src"));
        for parser in known {
            assert!(
                parsers.contains(&(*parser).to_string()),
                "{name}: {parsers:?}"
            );
        }
        assert_eq!(
            without_target(&krate.join("src"), &krate.join("fuzz/fuzz_targets")),
            Vec::<String>::new(),
            "{name}"
        );
    }

    // A planted parser with no target fails, by name, also an `async` or a `const` one; a function that only shares
    // the end of its name is no call; a function marked as no parser, or with no outside type, is not one.
    let tree =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fuzzed-{}", std::process::id()));
    std::fs::create_dir_all(tree.join("src/nip")).unwrap();
    std::fs::create_dir_all(tree.join("fuzz_targets")).unwrap();
    std::fs::write(
        tree.join("src/nip/decode.rs"),
        concat!(
            "pub fn decode(\n    s: &str,\n) -> u8 { 0 }\npub fn kind(&self) -> u16 { 0 }\n",
            "pub fn read(b: bytes::Bytes, f: impl Fn(&u8)) {}\n",
            "/// Waits.\n    pub async fn request(&self, host: &str) {}\n",
            "pub const fn first(b: &[u8]) -> u8 { 0 }\n",
            "/// A key.\n// Not a parser: the host is a key of the table.\n#[must_use]\npub fn slot(host: &str) -> u8 { 0 }\n",
            "// Not a parser: a mark two lines away holds nothing.\nfn private() {}\npub fn take(b: &[u8]) {}\n",
        ),
    )
    .unwrap();
    std::fs::write(
        tree.join("fuzz_targets/one.rs"),
        "fuzz_target!(|d: &[u8]| { predecode(d); read(d.into(), |_| ()); });\n",
    )
    .unwrap();
    let found = without_target(&tree.join("src"), &tree.join("fuzz_targets"));
    std::fs::remove_dir_all(&tree).unwrap();
    assert_eq!(found, ["decode", "first", "request", "take"]);
}
