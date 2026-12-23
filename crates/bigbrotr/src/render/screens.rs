//! The reference screens (docs/spec/cli.md#first-screen): each file of `crates/bigbrotr/screens/` is what a command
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

/// Writes the files again. docs/spec/cli.md and docs/spec/code.md name the same command.
const WRITE: &str = "BIGBROTR_SCREENS=write cargo nextest run --workspace --locked -E 'test(screens_are_the_files)'";

pub(crate) const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    width: 80,
};
const WIDE: Style = Style { width: 120, ..TTY };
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

    /// The text of `doc`, or why it is no document of this screen.
    pub(crate) fn of(&self, doc: &Value, style: &Style) -> Result<String, String> {
        (self.render)(doc, style)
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
            let marked = PLACED.iter().any(|m| rest == m.symbol().to_string());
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

/// What no text shows: the `format` of the document (`""` for each one), why, and the keys, each with all below it.
type Silent = (&'static str, &'static str, &'static [&'static str]);
const SILENT: &[Silent] = &[];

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
                json!(n + 1),
                json!(far),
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

/// `value` as a person or a script reads it: as it is, or a count with its separators.
fn stands_in(value: &Value, text: &str) -> bool {
    let word = match value {
        Value::Number(n) => n.as_u64().map_or(n.to_string(), super::form::thousands),
        Value::String(s) => s.clone(),
        _ => return false,
    };
    text.split(|c: char| c.is_whitespace() || c == ':')
        .any(|w| w == word)
}

// Property: another value of any key of a document gives another text, on a terminal of 80 or 120 columns or in a pipe,
// in at least one screen of its document; a value that the parser takes only as it is (a count of a sum) stands in the
// text itself. A key that no screen shows is in `SILENT`, and `SILENT` names no key that one shows. Source of truth:
// docs/spec/cli.md#rules (the text is a rendering of the whole document), and the reasons of the list.
#[test]
fn no_value_is_lost() {
    let styles = [TTY, WIDE, PIPE];
    let (mut keys, mut empty, mut shown) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for screen in all().iter().filter(|s| s.reads()) {
        let mut found = Vec::new();
        leaves(&screen.doc, "", "", &mut found);
        let own = styles.map(|style| screen.text(&style));
        for (at, path) in found {
            // A screen of two documents has both in a list.
            let (of, path) = match (&screen.doc, at.split('/').nth(1)) {
                (Value::Array(all), Some(n)) => (&all[n.parse::<usize>().unwrap()], &path[2..]),
                _ => (&screen.doc, &*path),
            };
            let key = (of["format"].as_str().unwrap(), path.to_owned());
            let key = (key.0.to_owned(), key.1);
            let value = screen.doc.pointer(&at).unwrap();
            if value.is_null() || value.is_array() || value.is_object() {
                empty.insert(key);
                continue;
            }
            keys.insert(key.clone());
            if shown.contains(&key) {
                continue;
            }
            let mut read = false;
            let mut other = |value: Value| {
                let mut doc = screen.doc.clone();
                *doc.pointer_mut(&at).unwrap() = value;
                let texts = styles.iter().map(|style| screen.of(&doc, style));
                let texts: Result<Vec<String>, String> = texts.collect();
                texts.map(|texts| {
                    read = true;
                    texts != own
                })
            };
            let mut seen = false;
            for value in others(value) {
                match other(value) {
                    Ok(changed) => seen |= changed,
                    Err(e) => seen |= words(&e).into_iter().any(|w| other(w) == Ok(true)),
                }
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

    let silent = SILENT
        .iter()
        .flat_map(|(format, _, paths)| paths.iter().map(move |p| (*format, *p)));
    let covers = |(format, prefix): &(&str, &str), (f, path): &(String, String)| {
        (format.is_empty() || format == f)
            && path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let new: Vec<_> = lost
        .iter()
        .filter(|key| !silent.clone().any(|s| covers(&s, key)))
        .collect();
    assert!(new.is_empty(), "no text shows {}", listed(&new));
    for entry in silent {
        let found: Vec<_> = shown.iter().filter(|key| covers(&entry, key)).collect();
        assert!(
            found.is_empty(),
            "{entry:?} is silent, and a text shows {found:?}"
        );
        assert!(
            lost.iter().any(|key| covers(&entry, key)),
            "{entry:?} is in no document"
        );
    }
}

/// One line for each document with its keys.
fn listed(keys: &[&&(String, String)]) -> String {
    let mut of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (format, path) in keys {
        of.entry(format).or_default().push(path);
    }
    let lines = of
        .iter()
        .map(|(format, paths)| format!("\n{format}\n  {}", paths.join("\n  ")));
    lines.collect()
}
