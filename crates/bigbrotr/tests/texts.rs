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
    let to = spec[from..]
        .find("\n<a id=")
        .map_or(spec.len(), |n| from + n);
    assert!(!spec[from..to].contains("Built today:"));
}

#[test]
fn no_old_status_relay_name() {
    let form = "status relay";
    assert_eq!(places("`bigbrotr status\n/// relay 17`", form).len(), 1);
    assert_eq!(places("bigbrotr status relays", form), Vec::<String>::new());
    no_form(form, &sources_and(&["docs/spec", "deploy"]));
}

/// The code of `text`, each line with its number: without the comments, and without its module of tests.
fn code(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .zip(1..)
        .take_while(|(line, _)| !line.ends_with("mod tests {"))
        .filter(|(line, _)| !line.trim_start().starts_with("//"))
        .map(|(line, n)| (n, line.split(" // ").next().unwrap()))
}

/// Fails with each line of code that has one of `forms`, in a file that `of` takes.
fn no_text(forms: &[&str], of: impl Fn(&Path) -> bool) {
    let mut all = Vec::new();
    for dir in sources() {
        files(&dir, &mut all);
    }
    // The modules that only a test compiles, the replay server, and the schemas: a settled file names its section.
    let of_tests = ["examples.rs", "golden_texts.rs", "modes.rs", "screens.rs"];
    all.retain(|path| {
        let name = path.file_name().unwrap().to_string_lossy();
        let path = path.strip_prefix(root()).unwrap().to_string_lossy();
        !path.contains("test")
            && !path.contains("/replay/")
            && !path.contains("/schemas/")
            && !of_tests.contains(&&*name)
    });
    all.retain(|path| of(path));
    assert!(all.len() > 150, "{} files", all.len());
    let mut found = Vec::new();
    for path in all {
        let text = std::fs::read_to_string(&path).unwrap();
        // The comments of a migration, and of a script of the release, which has no extension.
        let comment = match path.extension() {
            Some(e) if e == "sql" => "--",
            None => "#",
            _ => "//",
        };
        for (n, line) in code(&text).filter(|(_, line)| !line.starts_with(comment)) {
            // A file that the source names for the compiler or for a test.
            let read = line.contains("CARGO_MANIFEST_DIR") || line.contains("include_str!");
            if !read && forms.iter().any(|form| line.contains(form)) {
                found.push(format!("{}:{n}: {}", path.display(), line.trim()));
            }
        }
    }
    assert_eq!(found, Vec::<String>::new());
}

// Property: no text of the binary names a file of the repository, which a person who installs a release does not have;
// the header of `SCHEMA.md`, a file of the repository, does. Source of truth: docs/spec/cli.md#rules.
#[test]
fn no_repository_path() {
    let planted = "// docs/spec/a.md\nlet a = \"see docs/spec/a.md#b\"; // docs/spec\n";
    assert_eq!(
        code(planted).collect::<Vec<_>>(),
        [(2, "let a = \"see docs/spec/a.md#b\";")]
    );
    no_text(
        &["docs/spec", "docs/guide", "docs/config", ".md#"],
        |path| !path.ends_with("migrations/schema.rs"),
    );
}

// Property: no text of the binary speaks of the phase of the build: the profile of a release and any other one hold the
// same texts. Source of truth: the bytes of the binary.
#[test]
fn no_build_phase_text() {
    let binary = std::fs::read(env!("CARGO_BIN_EXE_bigbrotr")).unwrap();
    let has = |words: &str| {
        let words = words.as_bytes();
        binary.windows(words.len()).any(|at| at == words)
    };
    assert!(
        has("Nothing was written: dry run"),
        "the search finds a text"
    );
    assert!(!has("in this build"));
}

// Property: the address of the site is written in one place, `bigbrotr_net::site!`, and each page of it comes from
// `site.rs`, whose list `site::texts` holds. Source of truth: the source files.
#[test]
fn docs_urls_of_one_place() {
    no_text(&["bigbrotr.com", "site!"], |path| {
        // The NIP-66 and the NIP-85 events name pages with no version: they are read for longer than one release. The
        // crate `jobs` has no way to `site!`, which is in a crate that opens sockets.
        !path.ends_with("net/src/lib.rs")
            && !path.ends_with("net/src/site.rs")
            && !path.ends_with("census/src/nip66.rs")
            && !path.ends_with("census/src/probe.rs")
            && !path.ends_with("jobs/src/nip85.rs")
    });
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap()
}

/// The cells of each row of the first table of `text` whose first cell of a row is `first`.
fn table(text: &str, first: &str) -> Vec<Vec<String>> {
    let cells = |line: &str| {
        let line = line.trim_matches('|');
        line.split('|').map(|c| c.trim().to_owned()).collect()
    };
    let start = text.find(&format!("\n| {first} |")).unwrap() + 1;
    text[start..]
        .lines()
        .take_while(|l| l.starts_with('|'))
        .map(cells)
        .collect()
}

// Property: a person reads one cost: the table of the documentation and the one of the README hold the numbers of the
// specification, row by row. Source of truth: the table of docs/spec/deploy.md#compose.
#[test]
fn cost_table_equals_the_spec() {
    let spec = table(&read("docs/spec/deploy.md"), "Machine");
    assert_eq!(spec.len(), 6);
    for path in ["docs/guide/requirements.md", "README.md"] {
        assert_eq!(table(&read(path), "Machine"), spec, "{path}");
    }
}

// Property: the first screen that the README shows is the one that this version prints. Source of truth: the reference
// screen, which a test compares with the command.
#[test]
fn readme_shows_the_first_screen() {
    let screen = read("crates/bigbrotr/screens/status/status.txt");
    assert!(read("README.md").contains(&format!("```text\n{screen}```\n")));
}

// Property: a relay operator reads the limits that the code keeps. Source of truth: the constants of the code.
#[test]
fn operators_page_has_the_limits_of_the_code() {
    use bigbrotr_core::{pace, refusal, relay_state};
    use bigbrotr_net::addr;

    let page = read("docs/guide/operators.md");
    let of_census = addr::Part::CENSUS.requests_per_minute;
    let (first, most) = (
        addr::REQUESTS_PER_MINUTE + of_census,
        addr::REQUESTS_PER_MINUTE_MAX + of_census,
    );
    let day = 86_400_000;
    for words in [
        format!(
            "| New connections | {}, and one more each {} minutes | {}, and one more each minute |",
            pace::RELAY_CONNS.size,
            pace::RELAY_CONNS.every_ms / 60_000,
            pace::HOST_CONNS.size
        ),
        format!("| Requests in a minute | {first} at the start, up to {most} | the same, for all"),
        format!(
            "| every {} minutes, or every {} hours while its live subscription delivers |",
            pace::OPEN_READ_S / 60,
            pace::LIVE_OPEN_READ_S / 3_600
        ),
        format!("(NIP-11) | every {} hours |", pace::SLOW_S / 3_600),
        format!("at least {} seconds", refusal::FIRST_WAIT_S),
        format!("up to {} hours", refusal::LADDER_MAX_S / 3_600),
        format!(
            "After {} days of refusals only",
            relay_state::REFUSES_MS / day
        ),
        format!(
            "After {} days it leaves",
            relay_state::REFUSED_DORMANT_MS / day
        ),
        "bigbrotr/<version> (+https://bigbrotr.com/operators)".to_owned(),
    ] {
        assert!(page.contains(&words), "{words}");
    }
}
