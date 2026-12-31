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
