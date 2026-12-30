//! The reference screens (docs/spec/cli.md#reference-screens): each file of `crates/bigbrotr/screens/` is what a command
//! prints on a terminal of 80 columns from a fixed document, or of 120 where that text is another one. A person judges
//! the look in the diff of the files. The rules that hold for every screen, whatever the files say, are the tests here.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::ascii;
use super::mark::Mark;
use super::screen::width;
use crate::cli::Style;

/// Writes the files again: the command of docs/spec/cli.md#reference-screens.
const WRITE: &str = "BIGBROTR_SCREENS=write cargo nextest run --workspace --locked -E 'test(screens_are_the_files)'";

pub(crate) const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};
const WIDE: Style = Style { width: 120, ..TTY };
/// With `-v`.
pub(crate) const DETAIL: Style = Style {
    detail: true,
    ..TTY
};
pub(crate) const PIPE: Style = Style { tty: false, ..TTY };

type Render = Box<dyn Fn(&Value, &Style) -> Result<String, String>>;

/// One command with one document.
pub(crate) struct Reference {
    /// The folder of the command and the case: `status/paused`.
    pub(crate) name: &'static str,
    /// The command as a person types it.
    typed: String,
    pub(crate) doc: Value,
    render: Render,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The text comes from a document that reads back from its JSON, so a test can change each of its values.
    Read,
    /// The text comes from a document that does not read back.
    Fixed,
    /// A dialog, which exists on a terminal only.
    Dialog,
}

impl Reference {
    pub(crate) fn new<T: Serialize + DeserializeOwned>(
        name: &'static str,
        typed: impl Into<String>,
        doc: &T,
        render: impl Fn(&T, &Style) -> String + 'static,
    ) -> Reference {
        let read = move |doc: &Value, style: &Style| match T::deserialize(doc) {
            Ok(doc) => Ok(render(&doc, style)),
            Err(e) => Err(e.to_string()),
        };
        Reference {
            name,
            typed: typed.into(),
            doc: serde_json::to_value(doc).unwrap(),
            render: Box::new(read),
            kind: Kind::Read,
        }
    }

    pub(crate) fn fixed(
        name: &'static str,
        typed: impl Into<String>,
        render: impl Fn(&Style) -> String + 'static,
    ) -> Reference {
        Reference {
            name,
            typed: typed.into(),
            doc: Value::Null,
            render: Box::new(move |_, style| Ok(render(style))),
            kind: Kind::Fixed,
        }
    }

    pub(crate) fn dialog(name: &'static str, typed: impl Into<String>, text: String) -> Reference {
        let kind = Kind::Dialog;
        Reference {
            kind,
            ..Reference::fixed(name, typed, move |_| text.clone())
        }
    }

    /// The text of `doc`, or why it is no document of this screen. A command that is typed with `-v` has its detail, and
    /// one with `--cite` its citation.
    pub(crate) fn of(&self, doc: &Value, style: &Style) -> Result<String, String> {
        let detail = style.detail || self.typed.ends_with(" -v");
        let cite = style.cite || self.typed.ends_with(" --cite");
        let style = Style {
            detail,
            cite,
            ..*style
        };
        (self.render)(doc, &style)
    }

    pub(crate) fn text(&self, style: &Style) -> String {
        let text = self.of(&self.doc, style);
        text.unwrap_or_else(|e| panic!("{}: {e}", self.name))
    }

    /// A test can change the values of its document.
    pub(crate) fn reads(&self) -> bool {
        self.kind == Kind::Read
    }

    fn in_a_pipe(&self) -> Option<String> {
        (self.kind != Kind::Dialog).then(|| self.text(&PIPE))
    }
}

/// Every reference screen.
pub(crate) fn all() -> Vec<Reference> {
    let mut all = super::status::tests::references();
    all.extend(super::golden_texts::references());
    all.extend(super::migrate::tests::references());
    all.extend(super::ops::tests::references());
    all.extend(super::read_texts::references());
    all.extend(crate::cli::help::tests::references());
    all.extend(crate::config::check_tests::references());
    all.extend(crate::config::edit_tests::references());
    all.extend(crate::init::tests::references());
    all.extend(crate::key::tests::references());
    all.extend(crate::probe::tests::references());
    all.extend(crate::relay::alias::tests::references());
    all.extend(crate::relay::discover::tests::references());
    all.extend(crate::relay::sync::tests::references());
    all.extend(crate::upgrade::tests::references());
    all
}

/// The files that `screens` make, by their path in the folder of the screens.
fn files(screens: &[Reference]) -> BTreeMap<PathBuf, String> {
    let mut files = BTreeMap::new();
    for screen in screens {
        let (text, wide) = (screen.text(&TTY), screen.text(&WIDE));
        let mut file = |end: &str, text: &str| {
            let content = format!("$ {}\n{text}", screen.typed);
            let path = PathBuf::from(format!("{}{end}", screen.name));
            assert!(
                files.insert(path, content).is_none(),
                "{} twice",
                screen.name
            );
        };
        file(".txt", &text);
        if wide != text {
            file(".120.txt", &wide);
        }
    }
    files
}

/// The files in `folder` now, by their path in it.
fn stored(folder: &Path) -> BTreeMap<PathBuf, String> {
    let mut files = BTreeMap::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap().to_owned();
                files.insert(name, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    files
}

/// Each file that is not the same in both, whole and with its name.
fn differences(stored: &BTreeMap<PathBuf, String>, now: &BTreeMap<PathBuf, String>) -> String {
    let mut out = String::new();
    for name in stored.keys().chain(now.keys()).collect::<BTreeSet<_>>() {
        let (old, new) = (stored.get(name), now.get(name));
        if old != new {
            let shown =
                |text: Option<&String>| text.map_or("(no file)\n", String::as_str).to_owned();
            let _ = write!(
                out,
                "\n=== {}\n--- the file\n{}--- printed now\n{}",
                name.display(),
                shown(old),
                shown(new)
            );
        }
    }
    out
}

/// `folder` with the files of `now` and no other one.
fn write(folder: &Path, now: &BTreeMap<PathBuf, String>) {
    for name in stored(folder)
        .keys()
        .filter(|name| !now.contains_key(*name))
    {
        std::fs::remove_file(folder.join(name)).unwrap();
    }
    for (name, content) in now {
        let path = folder.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
}

// Property: each file of `crates/bigbrotr/screens/` is what its command prints now; no screen has no file, and no file
// has no screen. With `BIGBROTR_SCREENS=write` the test writes them first. Source of truth: the committed files, whose
// diff a person reads.
#[test]
fn screens_are_the_files() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("screens");
    let now = files(&all());
    match std::env::var("BIGBROTR_SCREENS").as_deref() {
        Err(_) => {}
        Ok("write") => write(&folder, &now),
        Ok(other) => panic!("BIGBROTR_SCREENS={other}: its one value is `write`"),
    }
    let found = differences(&stored(&folder), &now);
    assert!(
        found.is_empty(),
        "{found}\nIf the new screens are right, this command writes them:\n{WRITE}"
    );
}

// Property: a page of the specification names only screens that exist, each command with a screen has one on a page, and
// the page has the command that writes them. Source of truth: the pages of docs/spec and the committed files.
#[test]
fn the_pages_name_the_screens() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = stored(&root.join("screens"));
    let mut named = BTreeSet::new();
    for page in std::fs::read_dir(root.join("../../docs/spec")).unwrap() {
        let path = page.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        for link in text.split("](../../crates/bigbrotr/screens/").skip(1) {
            let name = PathBuf::from(link.split(')').next().unwrap());
            assert!(files.contains_key(&name), "{}: {link:.80}", path.display());
            named.insert(name.parent().unwrap().to_owned());
        }
        if path.ends_with("cli.md") {
            assert!(text.contains(WRITE), "cli.md names another command");
        }
    }
    let folders: BTreeSet<_> = files
        .keys()
        .map(|f| f.parent().unwrap().to_owned())
        .collect();
    assert_eq!(named, folders);
}

// Property: the guide pages of the backup and the restore say the words of the screens: each line of their text blocks is a
// line of a reference screen. Source of truth: the files under `screens/`.
#[test]
fn the_guide_quotes_the_screens() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = stored(&root.join("screens"));
    let lines: BTreeSet<&str> = files.values().flat_map(|text| text.lines()).collect();
    let page =
        |name: &str| std::fs::read_to_string(root.join("../../docs/guide").join(name)).unwrap();
    let pages = page("backup.md") + &page("restore.md");
    let quoted: Vec<&str> = pages
        .split("```text\n")
        .skip(1)
        .flat_map(|block| block.split("```").next().unwrap().lines())
        .collect();
    assert!(!quoted.is_empty());
    for line in quoted {
        assert!(lines.contains(line), "no screen has the line: {line}");
    }
}

// Property: a changed word, a screen with no file and a file with no screen are each found, with the old and the new
// text; one write mends the three, and the next one changes nothing. Source of truth: the files that this test writes.
#[test]
fn a_difference_is_shown_and_written() {
    let folder = std::env::temp_dir().join(format!("bigbrotr-screens-{}", std::process::id()));
    let of = |files: &[(&str, &str)]| -> BTreeMap<PathBuf, String> {
        let owned = |(name, text): &(&str, &str)| (PathBuf::from(name), (*text).to_owned());
        files.iter().map(owned).collect()
    };
    let old = of(&[
        ("a/one.txt", "up 1\n"),
        ("a/gone.txt", "gone\n"),
        ("b/same.txt", "same\n"),
    ]);
    let now = of(&[
        ("a/one.txt", "up 2\n"),
        ("b/same.txt", "same\n"),
        ("c/new.txt", "new\n"),
    ]);
    write(&folder, &old);
    assert_eq!(
        differences(&stored(&folder), &now),
        "\n=== a/gone.txt\n--- the file\ngone\n--- printed now\n(no file)\n\
         \n=== a/one.txt\n--- the file\nup 1\n--- printed now\nup 2\n\
         \n=== c/new.txt\n--- the file\n(no file)\n--- printed now\nnew\n"
    );
    for _ in 0..2 {
        write(&folder, &now);
        assert_eq!(stored(&folder), now);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The line of a cursor is one word to copy, so it is never broken (docs/spec/cli.md#first-screen, rule 4).
fn cursor(line: &str) -> bool {
    line.starts_with("next: --cursor ")
}

// render::first_screen_fits. Property: no line of a screen is wider than its terminal, of 80 or 120 columns, in its
// characters and in its ASCII form, but the line of a cursor. Source of truth: docs/spec/cli.md#first-screen, rule 1;
// the columns of the ASCII text are its bytes.
#[test]
fn first_screen_fits() {
    for screen in all() {
        for style in [TTY, WIDE] {
            let text = screen.text(&style);
            for line in text.lines().filter(|l| !cursor(l)) {
                let columns = width(line);
                assert!(columns <= style.width, "{}: {columns}: {line}", screen.name);
            }
            for line in ascii(&text).lines().filter(|l| !cursor(l)) {
                assert!(line.is_ascii(), "{}: {line}", screen.name);
                assert!(line.len() <= style.width, "{}: {line}", screen.name);
            }
        }
    }
}

/// The marks of a state and of a message: the others are part of a sentence.
const PLACED: [Mark; 7] = [
    Mark::Full,
    Mark::Half,
    Mark::Ring,
    Mark::Dotted,
    Mark::Done,
    Mark::Attention,
    Mark::Refused,
];

/// The marks of `line` that stand as a word of their own, by their place.
fn marks(line: &str) -> Vec<usize> {
    let found = line.char_indices().filter(|(at, c)| {
        let (before, after) = (&line[..*at], &line[at + c.len_utf8()..]);
        PLACED.iter().any(|m| m.symbol() == *c)
            && (before.is_empty() || before.ends_with(' '))
            && (after.is_empty() || after.starts_with(' '))
    });
    found.map(|(at, _)| at).collect()
}

// Property: a mark stands first on its line, after the label or in its column, or last on its line. Source of truth:
// docs/spec/cli.md#first-screen, rule 2; a label is one word, and a column ends with two spaces.
#[test]
fn a_mark_is_first_or_last() {
    let mut wrong = Vec::new();
    for screen in all() {
        for line in screen.text(&TTY).lines() {
            for at in marks(line) {
                let (before, mark) = line.split_at(at);
                let first = before.ends_with("  ") || before.split_whitespace().count() < 2;
                if !first && mark.chars().count() > 1 {
                    wrong.push(format!("{}: {line}", screen.name));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// Property: a colour is only on a mark, so the text without the codes is the reference screen; a pipe gets no code and
// no mark that has a word, also when a colour is asked for. Source of truth: docs/spec/cli.md#output, the rows
// "Terminal" and "Pipe or file".
#[test]
fn colour_is_on_the_mark_of_a_terminal() {
    let on = |style: Style| Style {
        color: true,
        ..style
    };
    let mut coloured = 0;
    for screen in all() {
        let (plain, text) = (screen.text(&TTY), screen.text(&on(TTY)));
        let mut bare = String::new();
        for (n, part) in text.split("\u{1b}[").enumerate() {
            let (code, rest) = if n == 0 {
                ("", part)
            } else {
                part.split_once('m').unwrap()
            };
            // The words that start a finding are its mark.
            let marked = ["error:", "warning:"].contains(&rest)
                || PLACED.iter().any(|m| rest == m.symbol().to_string());
            assert!(
                code.is_empty() || code == "0" || marked,
                "{}: {rest}",
                screen.name
            );
            coloured += usize::from(marked);
            bare.push_str(rest);
        }
        assert_eq!(bare, plain, "{}", screen.name);
        let Some(pipe) = screen.in_a_pipe() else {
            continue;
        };
        assert_eq!(screen.text(&on(PIPE)), pipe, "{}", screen.name);
        assert!(!pipe.contains('\u{1b}'), "{}: {pipe}", screen.name);
        for line in pipe.lines() {
            assert!(
                marks(&line.replace('\t', " ")).is_empty(),
                "{}: {line}",
                screen.name
            );
        }
    }
    assert!(coloured > 100, "{coloured} marks have a colour");
}

/// The commands that change nothing, by hand from docs/spec/cli.md#tree and the reference of Compose: of this binary,
/// then of Compose.
const READ: [&[&str]; 2] = [
    &[
        "status",
        "doctor",
        "health",
        "config check",
        "relay show",
        "relay list",
        "backup list",
        "stats",
        "rank",
    ],
    &["logs", "ps"],
];

// Property (`render::a_fix_changes_something`): on every screen a command after `fix:` is no command that only reads,
// and one after `more:` is no other; each stands as it is in the record of a pipe. Source of truth:
// docs/spec/cli.md#first-screen, rule 4; `READ`.
#[test]
fn a_fix_changes_something() {
    let (mut wrong, mut looks, mut steps) = (Vec::new(), 0, 0);
    for screen in all() {
        for line in screen.in_a_pipe().iter().flat_map(|text| text.lines()) {
            let mut fields = line.split('\t');
            let head = fields.next().unwrap();
            let Some(command) = fields.next_back() else {
                continue;
            };
            let (rest, reads) = match command.split_once(' ') {
                Some(("bigbrotr", rest)) => (rest, READ[0]),
                Some(("docker", rest)) => (rest.trim_start_matches("compose "), READ[1]),
                _ => ("", READ[0]),
            };
            let reads = reads.iter().any(|read| rest.starts_with(read));
            let is_command = command.starts_with("bigbrotr ") || command.starts_with("docker ");
            match head {
                "fix" => steps += 1,
                "more" if is_command => looks += 1,
                _ => continue,
            }
            if reads != (head == "more") && (reads || is_command) {
                wrong.push(format!("{}: {line}", screen.name));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(looks > 20 && steps > 20, "{looks} looks, {steps} steps");
}

// Property (`render::no_empty_row`): no screen of a terminal has a row whose every fact is none, zero or absent, and the
// record of `status` and of a part in a pipe has none either; the same screen with `-v` has the rows that go. Source of
// truth: docs/spec/cli.md#first-screen, rule 6; the words of a value that is not there, by hand.
#[test]
fn no_empty_row() {
    let is_empty = |fact: &str| ["none", "none yet", "0", "\u{2014}", "0 relays"].contains(&fact);
    let empty = |text: &str| -> Vec<String> {
        let rows = text.lines().filter(|line| {
            let mut facts = line.split('\t');
            facts.next();
            let facts: Vec<&str> = facts.collect();
            !facts.is_empty() && facts.into_iter().all(is_empty)
        });
        rows.map(str::to_owned).collect()
    };
    let mut wrong = Vec::new();
    let mut under_v = BTreeSet::new();
    for screen in all() {
        let asked = screen.typed.ends_with(" -v");
        // a key that is not there is what `key show` tells
        if !asked && !screen.typed.starts_with("bigbrotr key") {
            let rows = empty_rows(&screen.text(&TTY));
            let rows = rows.into_iter();
            wrong.extend(rows.map(|row| format!("{}: {row}", screen.name)));
        }
        if !screen.typed.starts_with("bigbrotr status") {
            continue;
        }
        if !asked {
            let rows = screen
                .in_a_pipe()
                .iter()
                .flat_map(|text| empty(text))
                .collect::<Vec<_>>();
            wrong.extend(
                rows.into_iter()
                    .map(|row| format!("{}: {row}", screen.name)),
            );
        }
        let detail = Style {
            detail: true,
            ..PIPE
        };
        if screen.reads() {
            under_v.extend(empty(&screen.text(&detail)));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    for row in ["alerts\tnone", "last ok\tnone yet", "not live\tnone"] {
        assert!(under_v.contains(row), "{row}: {under_v:?}");
    }
}

// Property: what the first screen of a terminal leaves out stands there with `-v`: the counts of 0, the addresses, and
// what a disk with room does not need. Source of truth: docs/spec/cli.md#first-screen, rules 5 and 6; the words by hand.
#[test]
fn what_moved_is_under_v() {
    let moved: [(&str, &[&str]); 3] = [
        (
            "doctor/doctor",
            &[
                "sightings without event 0",
                "sessions beyond data 0",
                "relays missing in clickhouse 0",
                "broken or unexpected parts of record tables 0",
            ],
        ),
        (
            "status/disk-room",
            &[
                "disk_free_min = auto",
                "ClickHouse refuses inserts",
                "whole months that prune --before",
                "ways forward",
            ],
        ),
        ("relay/list", &["on 1,103 addresses and 58 CDN addresses"]),
    ];
    let all = all();
    for (name, rows) in moved {
        let screen = all.iter().find(|s| s.name == name).unwrap();
        let (first, detail) = (screen.text(&TTY), screen.text(&DETAIL));
        for row in rows {
            assert!(!first.contains(row), "{name}: {row}: {first}");
            assert!(detail.contains(row), "{name}: {row}: {detail}");
        }
    }
}

/// The rows of a text of `TTY` with no fact that says something. A line whose first word had no room in the line before it
/// is the end of a sentence, not a row.
fn empty_rows(text: &str) -> Vec<String> {
    let mut before = 0;
    let rows = text.lines().filter(|line| {
        let word = line.split_whitespace().next().unwrap_or_default();
        let goes_on = line.starts_with(' ') && before + 1 + width(word) > TTY.width;
        before = width(line);
        !goes_on && says_nothing(line)
    });
    rows.map(str::to_owned).collect()
}

/// A row of a terminal, `label  fact · fact`, or a line that goes on under one, with no fact that says something.
fn says_nothing(line: &str) -> bool {
    let line = line.trim_start_matches(['\u{2713}', '\u{2717}', '!']);
    let label = line.trim_start().split("  ").next().unwrap_or_default();
    let indent = line.len() - line.trim_start().len();
    let of_a_row = indent <= 2 && label.starts_with(|c: char| c.is_ascii_lowercase());
    let facts = match () {
        () if of_a_row => &line[indent + label.len()..],
        // a deeper line is of a way forward
        () if (8..=14).contains(&indent) => line,
        () => return false,
    };
    let facts = facts.trim();
    let none = |fact: &str| {
        let is_zero = fact.ends_with(" 0") || of_a_row && fact.starts_with("0 ");
        let is_zero = is_zero && !fact.contains(|c: char| ('1'..='9').contains(&c));
        is_zero || ["none", "none yet", "0", "\u{2014}"].contains(&fact)
    };
    !facts.is_empty() && facts.split(" \u{b7} ").all(none)
}

// Property (`render::a_problem_is_named_once`): no command stands twice on a screen, and the alert that the verdict of
// `status` or of one of its parts names has no second line. Source of truth: docs/spec/cli.md#first-screen, rule 4.
#[test]
fn a_problem_is_named_once() {
    let mut fixes = 0;
    for screen in all() {
        let Some(text) = screen.in_a_pipe() else {
            continue;
        };
        let mut given = BTreeSet::new();
        for line in text.lines() {
            let (head, command) = line.split_once('\t').unwrap_or((line, ""));
            if ["fix", "more", "try"].contains(&head) {
                assert!(given.insert(command), "{}: {line}", screen.name);
                fixes += 1;
            }
        }
        if !screen.typed.starts_with("bigbrotr status") {
            continue;
        }
        let verdict = text.lines().find_map(|line| line.strip_prefix("verdict\t"));
        let reason = verdict.and_then(|facts| facts.split(['\t', ':']).nth(1));
        if let Some(reason) = reason.filter(|_| !screen.typed.ends_with(" -v")) {
            assert_eq!(text.matches(reason).count(), 1, "{}: {reason}", screen.name);
        }
    }
    assert!(fixes > 60, "{fixes}");
}

/// The words of the program for its own parts.
const OF_THE_BUILDER: [&str; 10] = [
    "bucket", "canary", "chain", "cold", "credit", "dedupe", "epoch", "governor", "permits",
    "wanted",
];

// Property: a screen that is not asked with `-v` has no word for a part of the program. Source of truth:
// docs/spec/cli.md#first-screen, rule 5.
#[test]
fn builder_words_are_under_v() {
    let mut wrong = Vec::new();
    let mut under_v: BTreeSet<&str> = BTreeSet::new();
    for screen in all() {
        for text in [screen.text(&TTY)].into_iter().chain(screen.in_a_pipe()) {
            // The bucket of S3 is a word of its user.
            let own = text.split_whitespace().filter(|w| !w.contains("s3://"));
            let words = own.flat_map(|w| w.split(|c: char| !c.is_alphanumeric()));
            let found = words.filter_map(|w| OF_THE_BUILDER.iter().find(|b| **b == w));
            if screen.typed.ends_with(" -v") {
                under_v.extend(found);
            } else {
                wrong.extend(found.map(|w| format!("{}: {w}", screen.name)));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(under_v.len() > 7, "{under_v:?}");
}

/// The documents whose screen has rows of details under an answer.
const ANSWERED: [&str; 7] = [
    "bigbrotr.relay/1",
    "bigbrotr.status.backup/1",
    "bigbrotr.status.census/1",
    "bigbrotr.status.collect/1",
    "bigbrotr.status.disk/1",
    "bigbrotr.status.history/1",
    "bigbrotr.status.relays/1",
];

// Property: a screen of details starts with the verdict of the installation and its way forward while that is not `ok`,
// then with its answer: whole sentences, and then `Nothing to do.` or what to do, on the next line as a command or in
// the sentence. `-q` prints these lines alone, up to the sentences. Source of truth: docs/spec/cli.md#first-screen,
// rule 5.
#[test]
fn a_detail_screen_starts_with_its_answer() {
    let mut found = BTreeSet::new();
    for screen in all() {
        let format = screen.doc["format"].as_str().unwrap_or_default().to_owned();
        if !ANSWERED.contains(&&*format) {
            continue;
        }
        let pipe = screen.text(&PIPE);
        let at = if pipe.starts_with("answer\t") {
            0
        } else {
            pipe.find("\nanswer\t").unwrap() + 1
        };
        let (verdict, pipe) = pipe.split_at(at);
        let state = screen.doc.pointer("/verdict/state");
        assert_eq!(
            state.is_some(),
            format.starts_with("bigbrotr.status."),
            "{}",
            screen.name
        );
        assert_eq!(
            verdict.starts_with("verdict\t"),
            state.is_some_and(|state| state != "ok"),
            "{}: {verdict}",
            screen.name
        );
        let (first, rest) = pipe.split_once('\n').unwrap();
        let answer = first.strip_prefix("answer\t").unwrap_or("");
        assert!(answer.ends_with('.'), "{}: {first}", screen.name);
        let quiet = screen.text(&Style {
            quiet: true,
            ..PIPE
        });
        assert_eq!(quiet, format!("{verdict}{first}\n"), "{}", screen.name);
        if answer.ends_with("Nothing to do.") {
            assert!(!rest.starts_with("fix\t"), "{}: {rest}", screen.name);
        }
        found.insert(format);
    }
    assert_eq!(found, ANSWERED.map(str::to_owned).into());
}

/// The documents that say how the installation is.
const JUDGED: [&str; 8] = [
    "bigbrotr.doctor/1",
    "bigbrotr.status.backup/1",
    "bigbrotr.status.census/1",
    "bigbrotr.status.collect/1",
    "bigbrotr.status.disk/1",
    "bigbrotr.status.history/1",
    "bigbrotr.status.relays/1",
    "bigbrotr.status/1",
];

// screens::no_calm_beside_an_alert. Property: with a verdict that is not `ok`, whatever rule gave
// it and however calm the numbers of a screen are, each screen that says how the installation is starts with that
// verdict and its reason, prints its way forward, and nowhere says that there is nothing to do; with `-q` too the
// verdict stands first. Hostile: a value with a control character prints inert. Restricted: a verdict with no reason
// and no way forward, as while maintain does not run, is as good as an alert. Source of truth: docs/spec/cli.md#judges.
#[test]
fn no_calm_beside_an_alert() {
    let rules = crate::alerts::RULES.iter().map(|rule| ("fail", rule.name));
    let others = [
        ("warn", "RoleLate"),
        ("fail", "SchemaRefused"),
        ("fail", "SchemaBehind"),
        ("starting", ""),
        ("unknown", ""),
    ];
    let verdicts: Vec<Value> = rules
        .chain(others)
        .map(|(state, reason)| {
            let (reason, fix) = match reason {
                "" => (Value::Null, json!([])),
                name => (
                    json!(name),
                    json!(["docker compose up -d --no-recreate collect"]),
                ),
            };
            json!({ "state": state, "reason": reason, "value": "a \u{1b}[2J value", "fix": fix })
        })
        .collect();
    let mut found = BTreeSet::new();
    for screen in all() {
        let format = screen.doc["format"].as_str().unwrap_or_default().to_owned();
        if !JUDGED.contains(&&*format) {
            continue;
        }
        for verdict in &verdicts {
            let mut doc = screen.doc.clone();
            doc["verdict"] = verdict.clone();
            for quiet in [false, true] {
                let text = screen.of(&doc, &Style { quiet, ..PIPE }).unwrap();
                let name = screen.name;
                let first = text.lines().next().unwrap();
                let state = verdict["state"].as_str().unwrap();
                assert!(
                    first.starts_with(&format!("verdict\t{state}\t")),
                    "{name}: {first}"
                );
                let reason = verdict["reason"].as_str().unwrap_or_default();
                assert!(first.contains(reason), "{name}: {first}");
                assert!(!text.contains('\u{1b}'), "{name}: {text:?}");
                let calm = text.to_lowercase().contains("nothing to do");
                assert!(!calm, "{name} is calm beside {first}: {text}");
                let ways = verdict["fix"].as_array().unwrap().iter();
                let printed =
                    |way: &Value| text.contains(&format!("fix\t{}\n", way.as_str().unwrap()));
                assert!(quiet || ways.clone().all(printed), "{name}: {text}");
            }
        }
        found.insert(format);
    }
    assert_eq!(found, JUDGED.map(str::to_owned).into());
}

// Property: the command above each screen is one of this binary, with options that it has; the command of a screen of
// the largest values can leave its arguments out. Source of truth: the command tree.
#[test]
fn the_command_of_a_screen_parses() {
    use clap::error::ErrorKind;

    let tree = crate::cli::help::command();
    for screen in all() {
        let line = crate::cli::help::tests::shell(&screen.typed);
        if let Err(e) = tree.clone().try_get_matches_from(line) {
            let known = [ErrorKind::DisplayHelp, ErrorKind::MissingRequiredArgument];
            assert!(known.contains(&e.kind()), "{}: {e}", screen.name);
        }
    }
}

// Property: on a terminal the last lines of `relay show` name the statistics of the relay and its details, each command
// whole on a line of its own, and both are commands of this binary. Source of truth: the command tree.
#[test]
fn relay_show_names_the_other_views() {
    let tree = crate::cli::help::command();
    let mut read = 0;
    // an alias names its relay in place of them, and a URL that is longer than a line goes on in the next one
    let shown = |s: &&Reference| {
        s.name.starts_with("relay/show")
            && !["relay/show-alias", "relay/show-largest"].contains(&s.name)
    };
    for screen in all().iter().filter(shown) {
        let text = screen.text(&TTY);
        let (_, more) = text
            .rsplit_once("\nmore: ")
            .unwrap_or_else(|| panic!("{}: {text}", screen.name));
        let commands: Vec<String> = more
            .lines()
            .map(|command| command.trim().to_owned())
            .collect();
        let of_relay = ["bigbrotr", "stats", "relay"];
        assert!(commands[0].split(' ').take(3).eq(of_relay), "{more}");
        for command in commands {
            let line = crate::cli::help::tests::shell(&command);
            tree.clone().try_get_matches_from(line).unwrap();
            read += 1;
        }
    }
    assert!(read > 10, "{read} commands");
}

/// What no text shows: the `format` of the document (`""` for every one), why, and the keys, each with all below it.
const SILENT: &[(&str, &str, &str)] = &[
    (
        "",
        "the frame of the JSON: a text has its command, the exit code and the next command in their place; `-v` says the \
         cost on stderr",
        "/format /ok /as_of_ms /plan /cost /links /items/*/links /missing /items/*/missing",
    ),
    (
        "",
        "the frame of a statistics answer is one for all: the line `cite` has its cut and its parameters, and \
         `stats/rebuilding` and `stats/not-stored` its months with no number and its next page",
        "/cut /params /rebuilding /failed /kept /not_recorded /not_stored /next",
    ),
    (
        "",
        "the command that gives more periods is one form for all, which `stats/events-recent` and `stats/summary` show",
        "/range/wider",
    ),
    (
        "",
        "the terminal reads as the operator, who gets every kind: the list is always empty there",
        "/restricted_kinds",
    ),
    ("bigbrotr.backups/1", "the list has one page", "/next"),
    (
        "bigbrotr.backups/1",
        "a person takes the marked one, which is the last one made",
        "/items/*/number",
    ),
    (
        "bigbrotr.author/1",
        "the run of a rank is one that converged, and `rank` names its seeds",
        "/rank/run/converged /rank/run/seeds /rank/run/seeds_hash",
    ),
    (
        "bigbrotr.rank/1",
        "a person reads whose opinion a rank is, over which graph and of which day: how it was computed is in the JSON",
        "/algorithm /ended_ms /floor /l1 /max_score /seeds_hash /started_ms",
    ),
    (
        "bigbrotr.author/1",
        "a relay without a marker is for reads too, and `--json` says since when each relay is declared and found",
        "/relay_list/*/marker /relay_list/*/declared_since /found_on/*/first_insert_day",
    ),
    (
        "bigbrotr.author/1",
        "the line has the time of the profile, `query` its event",
        "/profile/id",
    ),
    (
        "bigbrotr.events/1",
        "a line has the start of the content, `event` the rest and the marks",
        "/items/*/event/sig /items/*/event/tags /items/*/marks /marks_to",
    ),
    (
        "bigbrotr.events/1",
        "the column has the number of the relays, `event --relays` each one",
        "/items/*/relays",
    ),
    (
        "bigbrotr.stats/1",
        "what a question takes: its `--help` says it, and the lines under the table which one has no answer",
        "/items/*/as_of /items/*/available /items/*/axis /items/*/counts /items/*/denominator /items/*/params \
         /items/*/periods /items/*/views",
    ),
    (
        "bigbrotr.stats/1",
        "the page draws the last periods, `stats summary` prints them",
        "/items/*/now/series",
    ),
    (
        "bigbrotr.stats.arrival_spread/1",
        "the parser takes only the edges of the buckets, and the text has them as spans",
        "/items/*/buckets/*/from_ms /items/*/buckets/*/to_ms /items/*/max_ms /items/*/p50_ms/from_ms /items/*/p95_ms",
    ),
    (
        "bigbrotr.stats.author_volume/1",
        "a row has the group that `--by` asks for, and the citation the oldest day of the rows",
        "/items/*/family /items/*/nip /items/*/as_of",
    ),
    (
        "bigbrotr.stats.author_volume/1",
        "the line has the authors of each bucket",
        "/items/*/buckets/*/events",
    ),
    (
        "bigbrotr.stats.cited/1",
        "a row names the event and has the start of its content, `event` the rest and the marks",
        "/items/*/event/created_at /items/*/event/id /items/*/event/sig /items/*/event/tags /items/*/level \
         /items/*/marks",
    ),
    (
        "bigbrotr.stats.cited/1",
        "the line names the run that counts, `rank` says over which graph and whose opinion a ranking is",
        "/ranking/converged /ranking/dangling /ranking/edges /ranking/listed /ranking/nodes /ranking/passes \
         /ranking/seeds /ranking/seeds_hash",
    ),
    (
        "bigbrotr.stats.delay/1",
        "the parser takes only the edges of the buckets, and the text has them as spans",
        "/items/*/buckets/*/from_s /items/*/buckets/*/to_s /items/*/p50_s /items/*/p95_s",
    ),
    (
        "bigbrotr.stats.deletion_compliance/1",
        "the citation has the oldest day of the rows",
        "/items/*/as_of",
    ),
    (
        "bigbrotr.stats.events/1",
        "a row has the group that `--by` asks for",
        "/items/*/nip",
    ),
    (
        "bigbrotr.stats.no_holder_left/1",
        "the citation has the oldest day of the rows",
        "/items/*/as_of",
    ),
    (
        "bigbrotr.stats.one_group/1",
        "the citation has the oldest day of the rows",
        "/items/*/as_of",
    ),
    (
        "bigbrotr.stats.overlap/1",
        "the citation has the oldest day of the rows, `/docs/methods#overlap` the rule of a group",
        "/groups/group_containment /groups/group_min_shared /items/*/as_of /items/*/form",
    ),
    (
        "bigbrotr.stats.relay/1",
        "the citation has the oldest day of the rows, and the row the relays that cover the month",
        "/overlap/*/as_of /overlap/*/form /seen_on_no_other/*/as_of /seen_on_no_other/*/weighted_share",
    ),
    (
        "bigbrotr.stats.relay/1",
        "the text is of this relay",
        "/reach/relay /reach/network",
    ),
    (
        "bigbrotr.stats.relay_reach/1",
        "the line `window` has it once for every relay",
        "/items/*/days",
    ),
    (
        "bigbrotr.stats.relay_reach/1",
        "the parser takes only the seconds of the share: a pipe has them",
        "/items/*/unreachable_s",
    ),
    (
        "bigbrotr.stats.replication/1",
        "the citation has the oldest day of the rows",
        "/items/*/as_of",
    ),
    (
        "bigbrotr.stats.selective_absence/1",
        "the citation has the oldest day of the rows",
        "/items/*/as_of",
    ),
    (
        "bigbrotr.stats.summary/1",
        "the column CHANGE is the change against it",
        "/items/*/compared",
    ),
    (
        "bigbrotr.stats.zaps/1",
        "`Receipt amounts (unverified)` stands before the first amount",
        "/verified",
    ),
    (
        "bigbrotr.backup.verify/1",
        "a step that ended is past its stop",
        "/stop",
    ),
    (
        "bigbrotr.restore/1",
        "the plan says how it stops; the documents of its steps have a frame of their own",
        "/stop /reconcile/format /reconcile/ok /scrub/format",
    ),
    (
        "bigbrotr.doctor/1",
        "the finding of each says it, and the line `setup` has the page that says how",
        "/prune /wrong_folders /setup/*/fix",
    ),
    (
        "bigbrotr.doctor/1",
        "the command names the file, and the first screen of `status` has its hash",
        "/config/path /config/hash",
    ),
    (
        "bigbrotr.key.new/1",
        "the key is made here, in the one form that is written",
        "/form /source_mode",
    ),
    (
        "bigbrotr.relay.alias/1",
        "the question before it says what the address was",
        "/was",
    ),
    (
        "bigbrotr.key.import/1",
        "only the NIP-85 secret has a view, and it is made here",
        "/view",
    ),
    (
        "bigbrotr.relay.sync/1",
        "the text of a plan says that it is one",
        "/dry_run",
    ),
    (
        "bigbrotr.prune/1",
        "the text has the sums and what maintain does next, `--json` the parts, the jobs and the ids of the log",
        "/dry_run /id /kinds/*/id /kinds/*/bytes /kinds/*/months",
    ),
    (
        "bigbrotr.relays/1",
        "`… N more` says that there is a next page",
        "/next",
    ),
    (
        "bigbrotr.relays/1",
        "the footer has the collected relays and the known ones beside those that match, and the command a scope of its own",
        "/scope",
    ),
    (
        "bigbrotr.candidates/1",
        "the row has what comes next, `--json` what was",
        "/items/*/discovered_ms /items/*/last_mentioned_ms",
    ),
    ("bigbrotr.checks/1", "the command names the relay", "/relay"),
    (
        "bigbrotr.sessions/1",
        "the command names the relay",
        "/relay",
    ),
    (
        "bigbrotr.checks/1",
        "the row has the result of the check, `relay show` the parts of the last one of each type",
        "/items/*/family /items/*/ip /items/*/phases_ms /items/*/a /items/*/aaaa /items/*/as_org /items/*/asn /items/*/cdn /items/*/conformance_errors \
         /items/*/country /items/*/declared_nips /items/*/edge /items/*/events /items/*/http_status \
         /items/*/issuer /items/*/limitation /items/*/not_after_ms /items/*/prefix /items/*/probe_age_s \
         /items/*/probe_event /items/*/retention /items/*/rule_version /items/*/server \
         /items/*/software /items/*/verify /items/*/version",
    ),
    (
        "bigbrotr.event/1",
        "`--raw` and `--json` print the row as it is stored",
        "/event/sig /insert_day",
    ),
    (
        "bigbrotr.event/1",
        "the rows of the relays have each sighting, and its count of relays is the presence",
        "/sightings",
    ),
    (
        "bigbrotr.event/1",
        "the line has the sum of those that served or announced it, of all declared",
        "/write_relays/served /write_relays/announced /write_relays/absent /write_relays/unknown",
    ),
    (
        "bigbrotr.event_relays/1",
        "`bigbrotr event` prints the counts and their instant",
        "/at_ms /presence/gone /presence/gone_by_cause /presence/announced \
         /presence/unknown_by_reason/not_provable /presence/unknown_by_reason/removed \
         /presence/unknown_by_reason/restricted_kind",
    ),
    (
        "bigbrotr.event_relays/1",
        "the proof has the session, the instant and the cause; `--json` what led to it",
        "/items/*/first_seen_ms /items/*/sightings/*/session /items/*/transitions \
         /items/*/proof/session/ended_ms /items/*/proof/transition/change /items/*/proof/transition/method \
         /items/*/proof/transition/ended_ms /items/*/proof/retention/ended_ms /items/*/proof/retention/access \
         /items/*/proof/retention/t_from",
    ),
    (
        "bigbrotr.migrate/1",
        "the name of a migration says its tables",
        "/pending/*/tables",
    ),
    (
        "bigbrotr.relay/1",
        "`stats relay` and `stats relay-reach` print the days",
        "/collection/complete_to /collection/days /health_days",
    ),
    (
        "bigbrotr.relay/1",
        "the line has the share, `stats relay` what it is a share of",
        "/collection/arrived_first/as_of /collection/arrived_first/events /collection/arrived_first/first \
         /collection/seen_on_no_other/as_of /collection/seen_on_no_other/declared/unknown \
         /collection/seen_on_no_other/events /collection/seen_on_no_other/relays_collected \
         /collection/seen_on_no_other/weighted_share /reach/unknown_s",
    ),
    (
        "bigbrotr.relay/1",
        "a count of the statistics goes up to the last closed day, which `stats relay` cites",
        "/declared_by/as_of /dm_without_auth/as_of",
    ),
    (
        "bigbrotr.relay/1",
        "the line `keeps` has the last audit, not the one that found the limit",
        "/keeps/observed_ms /keeps/kinds/*/observed_ms",
    ),
    (
        "bigbrotr.relay/1",
        "the last check of its type is at most a day old, and `relay show --checks` has the time of each",
        "/latest/dns/at_ms /latest/geo/at_ms /latest/http/at_ms /latest/net/at_ms",
    ),
    (
        "bigbrotr.relay/1",
        "the line `dns · http` has the addresses and the CDN, and the AS says whose they are",
        "/latest/geo/cdn /latest/geo/ip /latest/net/ip /latest/net/prefix",
    ),
    (
        "bigbrotr.relay/1",
        "the line `keeps` has what the document states, and the errors are in words",
        "/latest/nip11/retention /latest/nip11/rule_version",
    ),
    (
        "bigbrotr.relay/1",
        "the line `writes` joins the checks of the last event of the write probe",
        "/latest/write",
    ),
    (
        "bigbrotr.relays/1",
        "`-v` has each fact of a choice, `relay show` what it rests on",
        "/items/*/access/seen /items/*/access/stated /items/*/declared_by/as_of /items/*/declared_by/events_share \
         /items/*/dm_without_auth/as_of /items/*/dm_without_auth/events /items/*/dm_without_auth/last \
         /items/*/keeps/audited_ms /items/*/keeps/declared/*/kinds /items/*/keeps/observed_ms \
         /items/*/keeps/kinds/*/observed_ms \
         /items/*/writes/at_ms /items/*/writes/reason",
    ),
    (
        "bigbrotr.relay.probe/1",
        "the command makes the checks now, in no round",
        "/checks/*/at_ms /checks/*/round",
    ),
    (
        "bigbrotr.relay.probe/1",
        "the line `class` says it in words",
        "/no_class/format /no_class/status /no_class/type",
    ),
    (
        "bigbrotr.relay.probe/1",
        "the errors are in words, and the write probe by hand reads its event back at once",
        "/checks/*/probe_age_s /checks/*/probe_event /checks/*/rule_version",
    ),
    (
        "bigbrotr.relay/1",
        "the vantage is that of the installation: `status census` prints it",
        "/latency/vantage",
    ),
    (
        "bigbrotr.relay/1",
        "the line of the check has its result and its family, `--json` its address and what each family gave",
        "/latest/open/ip /latest/open/tcp_v4 /latest/open/tcp_v6 /latest/read/at_ms /latest/read/events",
    ),
    (
        "bigbrotr.relay/1",
        "the line `live` says it for a relay that is not collected",
        "/collected",
    ),
    (
        "bigbrotr.relay/1",
        "the line `asked` says `today`, the day of the read",
        "/asked/day",
    ),
    (
        "bigbrotr.relay/1",
        "the line `refused` has the words that the refusals give together",
        "/refused/count /refused/last_ms /refused/answer/server /refused/answer/via",
    ),
    (
        "bigbrotr.relay/1",
        "the line `pace` stands only when it is true",
        "/pace/stretched",
    ),
    (
        "bigbrotr.relays/1",
        "`relay show` prints it for one relay",
        "/items/*/cdn /items/*/country /items/*/declared_nips /items/*/history /items/*/removals \
         /items/*/software /items/*/tested_nips /items/*/version /items/*/collected /items/*/last_check_ms /items/*/last_check_reason /items/*/network \
         /items/*/state_reason",
    ),
    (
        "bigbrotr.relays/1",
        "the parts of a share: the column has the share and what covers it",
        "/items/*/seen_on_no_other/as_of /items/*/seen_on_no_other/declared /items/*/seen_on_no_other/events \
         /items/*/seen_on_no_other/relays_collected /items/*/seen_on_no_other/weighted_share",
    ),
    (
        "bigbrotr.relays/1",
        "the column has the share, `stats relay-reach` its parts",
        "/items/*/reach",
    ),
    (
        "bigbrotr.relays/1",
        "`status census` prints the addresses of the registry",
        "/counts/addresses/known /counts/addresses/known_cdn",
    ),
    (
        "bigbrotr.status/1",
        "a part of `status` prints it",
        "/backup/verify/cycle_done /lag/admit_s /lag/chain_s /lag/derived_s /lag/epoch_s /roles/census/relays/addresses \
         /roles/census/relays/addresses_cdn /roles/collect/bottleneck /roles/collect/governor \
         /roles/collect/history/bytes_per_s_1h /roles/collect/history/held_by /roles/collect/history/present \
         /roles/collect/history/reached /roles/collect/history/received_bytes \
         /roles/collect/history/received_events /roles/collect/history/waits \
         /roles/collect/ingest/dedupe_hit_share \
         /roles/collect/ingest/received_per_s /roles/collect/ingest/repeated_bodies_share \
         /memory/clickhouse/limit_bytes /memory/postgres/limit_bytes",
    ),
    (
        "bigbrotr.status/1",
        "of v0.4 and later",
        "/roles/maintain/keep /roles/maintain/migration /roles/maintain/statistics_held_by \
         /roles/maintain/text_index /roles/maintain/waiting /roles/maintain/waits_for_space",
    ),
    (
        "bigbrotr.status/1",
        "`why` is the word of `reason`, the tables that wait stand behind the failed ones, and the last try is the one \
         before the next, which the line has",
        "/roles/maintain/failed/*/tried_ms /roles/maintain/failed/*/waits_for /roles/maintain/failed/*/why",
    ),
    (
        "bigbrotr.stats/1",
        "the clause of a failure is one for all: `status/statistic-failed` has its months, and `stats/failed` the table that \
         it waits for",
        "/first_count/failed/months /first_count/failed/tried_ms /first_count/failed/waits_for /first_count/failed/why",
    ),
    (
        "bigbrotr.stats/1",
        "it has one word, and `stats/first-day-in-doubt` is the sentence of it",
        "/first_count/missing/failed",
    ),
    (
        "bigbrotr.coverage/1",
        "the sentence of the first count is one for all, `stats/first-day-failed` has a failure in it, and \
         `stats/first-day-in-doubt` says that nobody knows",
        "/first_count/failed /first_count/missing",
    ),
    (
        "bigbrotr.status/1",
        "the line `setup` names one page with every step, and an alert has its fix",
        "/setup/*/fix /alerts/*/doc /warnings/*/doc",
    ),
    (
        "bigbrotr.status/1",
        "the sum of the three counts that the line has",
        "/roles/maintain/refetch/ended/events",
    ),
    (
        "bigbrotr.status/1",
        "`doctor` prints the schemas",
        "/schema",
    ),
    (
        "bigbrotr.status/1",
        "an alert that ended has its times",
        "/alerts_ended/*/severity",
    ),
    (
        "bigbrotr.status.backup/1",
        "only a verify waits",
        "/run/waits",
    ),
    (
        "bigbrotr.doctor/1",
        "one word stands for the relays and the times",
        "/data/sightings/missing/first_seen_ms /data/sightings/missing/last_seen_ms /data/sightings/missing/span_s",
    ),
    (
        "bigbrotr.doctor/1",
        "`status backup` has the cycle of the checks",
        "/backup/verify/cycle_done",
    ),
    (
        "bigbrotr.status.backup/1",
        "a run is named by its age, a proof by its partition and its backup",
        "/cycle/cycle /failed/*/at_ms /run/backup /run/started_ms /running/backup /verify_run/backup \
         /verify_run/started_ms",
    ),
    (
        "bigbrotr.status.collect/1",
        "`status` and `status history` print it",
        "/collect/history/bytes_per_s_1h /collect/history/days_left /collect/history/end /collect/history/present \
         /collect/history/reached \
         /collect/history/received_bytes /collect/history/received_events /collect/history/waits \
         /collect/relays/history_done /collect/relays/history_begun",
    ),
    (
        "bigbrotr.coverage/1",
        "the words have the day of a collect that is stopped",
        "/items/*/history/state_ms",
    ),
    (
        "bigbrotr.status.collect/1",
        "the word for what holds history has it: at its limit it has its own words",
        "/stages/sockets/history_bytes_60s",
    ),
    (
        "bigbrotr.status.collect/1",
        "the screens of `status` have the first minute",
        "/collect/relays/first_dial_s",
    ),
    (
        "bigbrotr.status.relays/1",
        "the screens of `status` have the first minute",
        "/relays/first_dial_s",
    ),
    (
        "bigbrotr.status.history/1",
        "`status` prints the first minute",
        "/collect/relays/first_dial /collect/relays/first_dial_s",
    ),
    (
        "bigbrotr.status.collect/1",
        "the line `config` of `status` names the roles that run another file",
        "/collect/config_applied",
    ),
    (
        "bigbrotr.status.collect/1",
        "a late tick is in the state of collect",
        "/governor_tick_ms",
    ),
    (
        "bigbrotr.status.history/1",
        "a late tick is in the state of collect",
        "/governor_tick_ms",
    ),
    (
        "bigbrotr.status.disk/1",
        "a late tick is in the state of collect",
        "/governor_tick_ms",
    ),
    (
        "bigbrotr.status/1",
        "the line `config` names the services of `not_applied`",
        "/roles/collect/config_applied /roles/census/config_applied /roles/serve/config_applied \
         /roles/maintain/config_applied",
    ),
    (
        "bigbrotr.status.relays/1",
        "`status` prints it",
        "/relays/history /relays/history_done /relays/history_begun",
    ),
    (
        "bigbrotr.status/1",
        "`doctor` prints the relays and the times of the sightings",
        "/sightings/relays /sightings/first_seen_ms /sightings/last_seen_ms /sightings/span_s \
         /sightings/missing/relays /sightings/missing/first_seen_ms /sightings/missing/last_seen_ms \
         /sightings/missing/span_s",
    ),
    (
        "bigbrotr.status.history/1",
        "each input has its mark, and the one that holds history its sentence",
        "/reason",
    ),
    (
        "bigbrotr.status.history/1",
        "`status` prints the month",
        "/transfer/month_bytes",
    ),
    (
        "bigbrotr.status.history/1",
        "the line `merges` has it from the key of the screen itself",
        "/collect/governor/merge_pool_share",
    ),
    (
        "bigbrotr.status.disk/1",
        "a part prints the state of its role, `status` and `status collect` its work",
        "/collect/auth_clock_off_s /collect/bottleneck /collect/config_applied /collect/governor /collect/history \
         /collect/ingest \
         /collect/relays /collect/since_ms",
    ),
    (
        "bigbrotr.status.history/1",
        "a part prints the state of its role, `status` and `status collect` its work",
        "/collect/auth_clock_off_s /collect/bottleneck /collect/config_applied /collect/governor/delayed_inserts \
         /collect/governor/wanted /collect/ingest",
    ),
    (
        "bigbrotr.status.census/1",
        "the round has its number and its word, and the line `census` the last check",
        "/round/started_ms /round/finished_ms",
    ),
    (
        "bigbrotr.status.census/1",
        "the line `active` has the relays that refuse this installation and those with no word",
        "/networks/*/unknown /networks/*/refusing",
    ),
    (
        "bigbrotr.backups/1",
        "the name of the part says both in words",
        "/items/*/damaged/*/partition /items/*/damaged/*/table",
    ),
    (
        "bigbrotr.restore/1",
        "the name of the part says it in words",
        "/damaged/*/partition",
    ),
    (
        "bigbrotr.status.relays/1",
        "a name is enough for `relay show`, which prints the rest",
        "/backoff/*/relay_id /no_live/*/relay_id /paused/*/relays /revisit/*/relay_id /spent/*/relay_id",
    ),
];

/// The scalar values of `doc`, and each empty list and object, as a JSON pointer and as the path without the numbers.
fn leaves(value: &Value, at: &str, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Array(items) if !items.is_empty() => {
            for (n, item) in items.iter().enumerate() {
                leaves(item, &format!("{at}/{n}"), &format!("{path}/*"), out);
            }
        }
        Value::Object(keys) if !keys.is_empty() => {
            for (key, item) in keys {
                let step = key.replace('~', "~0").replace('/', "~1");
                leaves(item, &format!("{at}/{step}"), &format!("{path}/{key}"), out);
            }
        }
        _ => out.push((at.to_owned(), path.to_owned())),
    }
}

/// Other values for `value`: far and near ones, since a text rounds a number and shortens a string.
fn others(value: &Value) -> Vec<Value> {
    match value {
        Value::Bool(b) => vec![json!(!b)],
        Value::Number(n) if n.is_f64() => {
            let x = n.as_f64().unwrap();
            vec![json!(x * 3.0 + 1.5), json!(x / 7.0), json!(0.5)]
        }
        Value::Number(n) => {
            let n = n.as_i64().unwrap_or(i64::MAX / 8);
            let far = n.saturating_mul(3).saturating_add(7);
            vec![
                json!(far),
                json!(n + 1),
                json!(n / 5),
                json!(0),
                json!(n - 90 * 86_400_000),
            ]
        }
        Value::String(s) => {
            let turned = |c: char| match c {
                '0' => '1',
                '1'..='9' => '0',
                other => other,
            };
            let last: String = s
                .chars()
                .rev()
                .skip(1)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            vec![
                json!("another"),
                json!(format!("{last}7")),
                json!(s.chars().map(turned).collect::<String>()),
                json!("2024-02"),
            ]
        }
        _ => Vec::new(),
    }
}

/// The words that the refusal `e` of serde names between backquotes, after the one that it refuses.
fn words(e: &str) -> Vec<Value> {
    let expected = e.split_once("expected ").map_or("", |(_, words)| words);
    let quoted = expected.split('`').skip(1).step_by(2);
    quoted.map(|word| json!(word)).collect()
}

/// `value` is a word of `text`: as it is, or a count with its separators. A number of one digit stands everywhere, so it
/// proves nothing.
fn stands_in(value: &Value, text: &str) -> bool {
    let word = match value {
        Value::Number(n) if n.as_u64().is_some_and(|n| n < 10) => return false,
        Value::Number(n) => n.as_u64().map_or(n.to_string(), super::form::thousands),
        Value::String(s) => s.clone(),
        _ => return false,
    };
    let ends = |c: char| !c.is_alphanumeric();
    if word.contains(' ') {
        // A sentence goes over lines.
        let joined: Vec<&str> = text.split_whitespace().collect();
        return joined.join(" ").contains(&word);
    }
    text.split_whitespace()
        .any(|w| w.trim_matches(ends) == word)
}

// Property: another value of any key of a document gives another text, on a terminal of 80 or 120 columns or in a pipe, with `-v` or with none,
// in at least one screen of its document; a value that the parser takes only as it is (a count of a sum) stands in the
// text itself. A key that no screen shows is in `SILENT`, and `SILENT` names no key that one shows. Source of truth:
// docs/spec/cli.md#rules (the text is a rendering of the whole document), and the reasons of the list.
#[test]
fn no_value_is_lost() {
    let detail = |style| Style {
        detail: true,
        ..style
    };
    let styles = [TTY, DETAIL, detail(WIDE), detail(PIPE)];
    let silent = SILENT
        .iter()
        .flat_map(|(format, _, paths)| paths.split_whitespace().map(move |p| (*format, p)));
    let covers = |(format, prefix): &(&str, &str), (f, path): &(String, String)| {
        (format.is_empty() || format == f)
            && path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let (mut keys, mut empty, mut shown) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for screen in all().iter().filter(|s| s.reads()) {
        let mut found = Vec::new();
        leaves(&screen.doc, "", "", &mut found);
        let own = styles.map(|style| screen.text(&style));
        let mut tried = BTreeMap::new();
        for (at, path) in found {
            // A screen of two documents has both in a list.
            let (of, path) = match (&screen.doc, at.split('/').nth(1)) {
                (Value::Array(all), Some(n)) => (&all[n.parse::<usize>().unwrap()], &path[2..]),
                _ => (&screen.doc, &*path),
            };
            let key = (of["format"].as_str().unwrap().to_owned(), path.to_owned());
            let value = screen.doc.pointer(&at).unwrap();
            if value.is_null() || value.is_array() || value.is_object() {
                empty.insert(key);
                continue;
            }
            keys.insert(key.clone());
            // Two items of a list say what a third one would.
            let tries: &mut u8 = tried.entry(key.clone()).or_default();
            *tries += 1;
            if shown.contains(&key) || *tries > 2 {
                continue;
            }
            let mut read = false;
            let mut other = |another: Value| {
                let same = another == *value;
                let mut doc = screen.doc.clone();
                *doc.pointer_mut(&at).unwrap() = another;
                let texts = styles.iter().map(|style| screen.of(&doc, style));
                let texts: Result<Vec<String>, String> = texts.collect();
                texts.map(|texts| {
                    read |= !same;
                    texts != own
                })
            };
            let mut seen = false;
            // One other value is enough for a key of the list: it finds an entry that is out of date.
            let few = if silent.clone().any(|s| covers(&s, &key)) {
                1
            } else {
                usize::MAX
            };
            for value in others(value).into_iter().take(few) {
                seen = seen
                    || match other(value) {
                        Ok(changed) => changed,
                        Err(e) => words(&e).into_iter().any(|w| other(w) == Ok(true)),
                    };
            }
            if seen || !read && own.iter().any(|text| stands_in(value, text)) {
                shown.insert(key);
            }
        }
    }
    // A key that is null or empty in one screen has its value in another one.
    let filled = |(format, path): &(String, String)| {
        let below = format!("{path}/");
        keys.iter()
            .any(|(f, p)| f == format && (p == path || p.starts_with(&below)))
    };
    empty.retain(|key| !filled(key));
    let lost: Vec<_> = keys.difference(&shown).chain(&empty).collect();

    let new = lost
        .iter()
        .filter(|key| !silent.clone().any(|s| covers(&s, key)));
    let no_document = silent
        .clone()
        .filter(|s| !lost.iter().any(|key| covers(s, key)));
    let of_a_text = silent
        .clone()
        .filter(|s| !s.0.is_empty() && shown.iter().any(|key| covers(s, key)));
    let wrong = listed("no text shows", new.map(|(f, p)| (&**f, &**p)))
        + &listed("silent, and in no document", no_document)
        + &listed("silent, and a text shows it", of_a_text);
    assert!(wrong.is_empty(), "{wrong}");
}

/// `title` and one line for each document with its keys, or nothing.
fn listed<'a>(title: &str, keys: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (format, path) in keys {
        of.entry(format).or_default().push(path);
    }
    let lines = of
        .iter()
        .map(|(format, paths)| format!("\n{title}: {format} {}", paths.join(" ")));
    lines.collect()
}
