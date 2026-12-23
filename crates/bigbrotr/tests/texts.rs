//! Property: no text of the source or of the specification names a command, a flag or a field by a form that another
//! one replaced (docs/spec/cli.md#rules, "One name for one thing": no name has a second, hidden one). Source of truth:
//! the files as they are, with each comment and string that runs over a line break read as one line; a planted text
//! shows that each search finds the old form and passes the words near to it.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Each file below `dir`.
fn files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, found);
        } else {
            found.push(path);
        }
    }
}

/// `crates/*/src`.
fn sources() -> Vec<PathBuf> {
    std::fs::read_dir(root().join("crates"))
        .unwrap()
        .map(|crate_dir| crate_dir.unwrap().path().join("src"))
        .collect()
}

/// The text with one space for each line break and the marks around it: the indent, `//`, `///`, `//!`, `#`, and the
/// `\` of a string that goes on.
fn joined(text: &str) -> String {
    text.lines()
        .map(|line| {
            line.trim()
                .trim_end_matches('\\')
                .trim_start_matches(['/', '!', '#', '-'])
                .trim()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Each place in `text` where `form` stands as words of a command: not as the start of a longer word (`rebuilds`).
fn places(text: &str, form: &str) -> Vec<String> {
    let text = joined(text);
    text.match_indices(form)
        .filter(|(at, _)| {
            let after = text[at + form.len()..].chars().next();
            !after.is_some_and(char::is_alphanumeric)
        })
        .map(|(at, _)| {
            let to = text[at..]
                .char_indices()
                .nth(70)
                .map_or(text.len(), |(i, _)| at + i);
            text[at..to].to_owned()
        })
        .collect()
}

/// Fails with each file and place of `form` below `dirs`.
fn no_form(form: &str, dirs: &[PathBuf]) {
    none_of(|text| places(text, form), dirs);
}

/// Fails with each file and place that `find` gives below `dirs`.
fn none_of(find: impl Fn(&str) -> Vec<String>, dirs: &[PathBuf]) {
    let mut all = Vec::new();
    for dir in dirs {
        files(dir, &mut all);
    }
    assert!(all.len() > 50, "{dirs:?}: {} files", all.len());
    let found: Vec<String> = all
        .iter()
        .filter_map(|path| Some((path, std::fs::read_to_string(path).ok()?)))
        .flat_map(|(path, text)| {
            find(&text)
                .into_iter()
                .map(move |place| format!("{}: {place}", path.display()))
        })
        .collect();
    assert_eq!(found, Vec::<String>::new());
}

fn sources_and(more: &[&str]) -> Vec<PathBuf> {
    let mut dirs = sources();
    dirs.extend(more.iter().map(|dir| root().join(dir)));
    dirs
}

#[test]
fn no_old_rebuild_name() {
    let form = "maintain rebuild";
    let old = "    \"run bigbrotr maintain \\\n        rebuild <table> --drop-removed\"\n/// `maintain rebuild id_index`";
    assert_eq!(places(old, form).len(), 2);
    let verb =
        "maintain rebuilds the day; `bigbrotr.maintain.rebuild/1`; bigbrotr rebuild id_index";
    assert_eq!(places(verb, form), Vec::<String>::new());
    no_form(form, &sources_and(&["docs/spec", "deploy"]));
}

#[test]
fn no_old_relay_check_name() {
    let form = "relay probe";
    assert_eq!(
        places("//! `bigbrotr relay\n//! probe <url>`", form).len(),
        1
    );
    assert_eq!(
        places("info!(\"relay probed\")", form),
        Vec::<String>::new()
    );
    no_form(form, &sources_and(&["docs/spec", "deploy"]));
}

// The alert value `census status row 31 s old` names a row, not the command.
#[test]
fn no_old_status_name() {
    let command = |text: &str| -> Vec<String> {
        places(text, "census status")
            .into_iter()
            .filter(|place| !place.starts_with("census status row"))
            .collect()
    };
    assert_eq!(command("/// `bigbrotr census\n/// status` prints").len(), 1);
    assert_eq!(command("census status row 31 s old"), Vec::<String>::new());
    assert_eq!(places("`status --why\n/// disk`", "--why").len(), 1);
    assert_eq!(places("status --stages", "--stages").len(), 1);
    let dirs = sources_and(&["docs/spec", "deploy"]);
    for form in ["--why", "--stages"] {
        no_form(form, &dirs);
    }
    none_of(command, &dirs);
}

#[test]
fn no_old_status_field() {
    let dirs = sources_and(&["docs/spec"]);
    for form in [
        "copies_per_s",
        "collection_stop_bytes",
        "history_stop_bytes",
        "days_to_history_stop",
    ] {
        assert_eq!(places(&format!("`{form}`: 1.0"), form).len(), 1);
        no_form(form, &dirs);
    }
}

#[test]
fn no_old_kind_flag() {
    let form = "prune --kind";
    let old = "/// `prune\n/// --kind 4 --to lean`";
    assert_eq!(places(old, form).len(), 1);
    assert_eq!(places("prune --kinds 4,1059", form), Vec::<String>::new());
    no_form(form, &sources_and(&["docs/spec", "deploy"]));
}

#[test]
fn no_old_migrate_flag() {
    let form = "migrate --plan";
    let old = "/// `bigbrotr migrate\n/// --plan` prints";
    assert_eq!(places(old, form).len(), 1);
    assert_eq!(places("migrate --dry-run", form), Vec::<String>::new());
    no_form(form, &sources_and(&["docs/spec"]));
    let spec = std::fs::read_to_string(root().join("docs/spec/cli.md")).unwrap();
    let from = spec.find("<a id=\"migrate\"></a>").unwrap();
    let to = from + spec[from..].find("\nRelease: ").unwrap();
    assert!(!spec[from..to].contains("Built today:"));
}
