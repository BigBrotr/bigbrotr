//! The layout of a screen (docs/spec/cli.md#first-screen): at most 80 columns on a terminal, a label, then the facts of
//! its line, each way forward on a line of its own; in a pipe one tab-separated record for each line of facts, never
//! cut. `Screen` is the one place that measures and breaks a line, so no renderer counts columns.

use bigbrotr_core::service::{only_reads, way};
use bigbrotr_query::status::ScreenLine;

use super::form::DOT;
use super::inert::{columns, wide};
use super::mark::Mark;
use crate::caller::named;
use crate::cli::Style;

/// The columns of a line on a terminal; a wider terminal gets more columns of a table, and no longer lines.
pub(crate) const WIDTH: usize = 80;
/// The columns of a state after its label: the mark, a space and the word.
const STATE: usize = 12;

/// The facts of a row that says nothing.
const EMPTY: [&str; 4] = ["none", "none yet", "0", "\u{2014}"];

/// What a renderer says, line by line. The terminal, a pipe and the status page (`lines`) lay out the same words.
pub(crate) struct Screen<'a> {
    style: &'a Style,
    /// The column where the text starts, after the label.
    at: usize,
    said: Vec<Said>,
    /// The commands said so far: each stands once on a screen.
    given: Vec<String>,
}

enum Said {
    Row(String, Vec<Vec<String>>),
    /// A row with the mark of a check.
    Checked(Option<String>, String, Vec<Vec<String>>),
    Name(String, Vec<String>),
    State(String, Mark, String, Vec<Vec<String>>),
    Fix(usize, Vec<String>),
    Text(String, String),
    /// A label and a text that is never cut.
    Whole(String, String),
    /// The end of the answer.
    Answered,
    Gap,
    Line(String),
}

impl<'a> Screen<'a> {
    pub(crate) fn new(style: &'a Style, at: usize) -> Screen<'a> {
        Screen {
            style,
            at,
            said: Vec::new(),
            given: Vec::new(),
        }
    }

    /// `label`, then the facts. On a terminal each group starts a line of its own.
    pub(crate) fn row(&mut self, label: &str, groups: &[Vec<String>]) {
        self.said.push(Said::Row(label.to_owned(), groups.to_vec()));
    }

    /// `row`; one whose facts are all empty only with `-v`.
    pub(crate) fn some_row(&mut self, label: &str, groups: &[Vec<String>]) {
        let mut facts = groups.iter().flatten();
        if self.style.detail || facts.any(|f| !EMPTY.contains(&f.as_str())) {
            self.row(label, groups);
        }
    }

    /// `row` with the mark of a check before the label; a line of facts has the columns of it.
    pub(crate) fn checked(&mut self, mark: Option<&str>, label: &str, groups: &[Vec<String>]) {
        let mark = mark.map(str::to_owned);
        self.said
            .push(Said::Checked(mark, label.to_owned(), groups.to_vec()));
    }

    /// `label`, then a text that is never cut: a path or a URL.
    pub(crate) fn whole(&mut self, label: &str, text: &str) {
        self.said
            .push(Said::Whole(label.to_owned(), text.to_owned()));
    }

    /// The first line of a screen of details (docs/spec/cli.md#first-screen, rule 5): what holds now in plain words,
    /// then the ways forward.
    pub(crate) fn answer<T: AsRef<str>>(&mut self, sentences: &str, fix: &[T]) {
        let head = if self.style.tty { "" } else { "answer" };
        self.text(head, sentences);
        self.answered();
        self.fix(0, fix);
    }

    /// What stands so far is the answer: `-q` keeps it.
    pub(crate) fn answered(&mut self) {
        self.said.push(Said::Answered);
    }

    /// The first line of a command that did something: its mark, then what is done, or what is not.
    pub(crate) fn done(&mut self, good: bool, sentence: &str) {
        let mark = if good { Mark::Done } else { Mark::Refused };
        self.text(&format!("{} ", mark.show(self.style)), sentence);
        self.answered();
    }

    /// A name with no column of its own, then the facts beside it; those that its line does not hold stand under the
    /// text of the other lines.
    pub(crate) fn name(&mut self, name: &str, facts: &[String]) {
        self.said.push(Said::Name(name.to_owned(), facts.to_vec()));
    }

    /// `label`, the state with its mark, then the facts beside it.
    pub(crate) fn state(&mut self, label: &str, mark: Mark, word: &str, groups: &[Vec<String>]) {
        let (label, word) = (label.to_owned(), word.to_owned());
        self.said
            .push(Said::State(label, mark, word, groups.to_vec()));
    }

    /// The ways forward under what they mend: each a whole command, never cut; a longer one goes on under its first
    /// word. First those that change something, after `fix:`, then those that only read, after `more:`; none that
    /// stands above.
    pub(crate) fn fix<T: AsRef<str>>(&mut self, indent: usize, commands: &[T]) {
        let mut new: Vec<String> = commands.iter().map(|c| c.as_ref().to_owned()).collect();
        new.retain(|c| !self.given.contains(c));
        new.sort_by_key(|c| only_reads(c));
        self.given.extend(new.iter().cloned());
        self.said.push(Said::Fix(indent, new));
    }

    /// The last line of a screen: the command with the rest, if it does not stand above.
    pub(crate) fn more(&mut self, command: &str) {
        if !self.given.iter().any(|c| c == command) {
            self.row("more", &[vec![command.to_owned()]]);
        }
    }

    /// `head`, then a sentence broken between its words, each line after the first under the first word. In a pipe
    /// `head` without its spaces is the first field.
    pub(crate) fn text(&mut self, head: &str, sentence: &str) {
        self.said
            .push(Said::Text(head.to_owned(), sentence.to_owned()));
    }

    /// An empty line between two blocks on a terminal; a pipe has none.
    pub(crate) fn gap(&mut self) {
        self.said.push(Said::Gap);
    }

    pub(crate) fn line(&mut self, text: &str) {
        self.said.push(Said::Line(text.to_owned()));
    }

    /// The text; with `-q` its answer, or its first line, alone.
    pub(crate) fn end(self) -> String {
        let mut layout = Layout {
            style: self.style,
            at: self.at,
            out: String::new(),
        };
        let mut answer = None;
        for said in &self.said {
            match said {
                Said::Row(label, groups) => layout.row(label, groups),
                Said::Checked(mark, label, groups) => {
                    layout.checked(mark.as_deref(), label, groups);
                }
                Said::Name(name, facts) => layout.name(name, facts),
                Said::State(label, mark, word, groups) => layout.state(label, *mark, word, groups),
                Said::Fix(indent, commands) => layout.fix(*indent, commands),
                Said::Text(head, sentence) => layout.text(head, sentence),
                Said::Whole(label, text) => layout.whole(label, text),
                Said::Answered => answer = Some(layout.out.len()),
                Said::Gap => layout.gap(),
                Said::Line(text) => layout.line(text),
            }
        }
        let mut out = layout.out;
        let line = || out.find('\n').map(|end| end + 1);
        if self.style.quiet
            && let Some(end) = answer.or_else(line)
        {
            out.truncate(end);
        }
        out
    }

    /// The same for the status page, which lays the words out by itself.
    pub(crate) fn lines(self) -> Vec<ScreenLine> {
        let mut lines: Vec<ScreenLine> = Vec::new();
        for said in self.said {
            let (label, state, groups) = match said {
                Said::Row(label, groups) => (label, None, groups),
                Said::Checked(mark, label, groups) => (label, mark, groups),
                Said::Name(name, facts) => (name, None, vec![facts]),
                Said::State(label, _, word, groups) => (label, Some(word), groups),
                Said::Text(head, text) | Said::Whole(head, text) => (head, None, vec![vec![text]]),
                Said::Line(text) => (String::new(), None, vec![vec![text]]),
                Said::Fix(_, commands) => {
                    if let Some(line) = lines.last_mut() {
                        line.fix.extend(commands);
                    }
                    continue;
                }
                Said::Gap | Said::Answered => continue,
            };
            lines.push(ScreenLine {
                label,
                state,
                groups: groups.into_iter().filter(|g| !g.is_empty()).collect(),
                fix: Vec::new(),
            });
        }
        lines
    }
}

/// The lines of a `Screen` as text.
struct Layout<'a> {
    style: &'a Style,
    at: usize,
    out: String,
}

impl Layout<'_> {
    fn row(&mut self, label: &str, groups: &[Vec<String>]) {
        let head = self.label(label);
        self.facts(head, self.at, groups);
    }

    fn checked(&mut self, mark: Option<&str>, label: &str, groups: &[Vec<String>]) {
        let head = match (mark, self.style.tty) {
            (Some(mark), true) => pad(&format!("{mark} {label}"), self.at),
            (None, true) => pad(&format!("  {label}"), self.at),
            (Some(mark), false) => format!("{mark}\t{label}"),
            (None, false) => label.to_owned(),
        };
        self.facts(head, self.at, groups);
    }

    fn whole(&mut self, label: &str, text: &str) {
        let head = self.label(label);
        self.text(&head, text);
    }

    /// A label in its column; a longer one has a line of its own.
    fn label(&mut self, label: &str) -> String {
        if !self.style.tty {
            return label.to_owned();
        }
        if width(label) < self.at {
            return pad(label, self.at);
        }
        self.line(&cut(label, WIDTH));
        " ".repeat(self.at)
    }

    fn name(&mut self, name: &str, facts: &[String]) {
        if !self.style.tty {
            self.facts(name.to_owned(), 0, &[facts.to_vec()]);
            return;
        }
        let mut head = cut(name, WIDTH);
        let beside = facts
            .iter()
            .take_while(|fact| {
                let line = format!("{head}{DOT}{fact}");
                let fits = width(&line) <= WIDTH;
                if fits {
                    head = line;
                }
                fits
            })
            .count();
        self.line(&head);
        let at = self.at;
        for line in wrap(&facts[beside..], DOT, WIDTH - at) {
            self.line(&format!("{:at$}{line}", ""));
        }
    }

    fn state(&mut self, label: &str, mark: Mark, word: &str, groups: &[Vec<String>]) {
        if self.style.tty {
            let state = format!("{} {word}", mark.show(self.style));
            let head = format!("{}{}", pad(label, self.at), pad(&state, STATE));
            self.facts(head, self.at + STATE, groups);
        } else {
            self.facts(format!("{label}\t{word}"), 0, groups);
        }
    }

    /// `head`, whose text ends before the column `at`, then the facts from `at` on.
    fn facts(&mut self, head: String, at: usize, groups: &[Vec<String>]) {
        if !self.style.tty {
            let mut record = head;
            for fact in groups.iter().flatten() {
                record.push('\t');
                record.push_str(fact);
            }
            self.line(&record);
            return;
        }
        let mut lines = groups.iter().flat_map(|g| wrap(g, DOT, WIDTH - at));
        self.line(&(head + &lines.next().unwrap_or_default()));
        for line in lines {
            self.line(&format!("{:at$}{line}", ""));
        }
    }

    fn fix(&mut self, indent: usize, commands: &[String]) {
        let mut last = "";
        for command in commands {
            let name = way(command);
            if !self.style.tty {
                self.line(&format!("{name}\t{}", named(command)));
                continue;
            }
            let head = format!("{name}: ");
            let head = if name == last {
                " ".repeat(head.len())
            } else {
                head
            };
            last = name;
            self.text(&format!("{:indent$}{head}", ""), command);
        }
    }

    fn text(&mut self, head: &str, sentence: &str) {
        if !self.style.tty {
            self.line(&format!("{}\t{}", head.trim(), named(sentence)));
            return;
        }
        let at = width(head);
        for (i, line) in words(sentence, WIDTH - at).iter().enumerate() {
            let head = if i == 0 {
                head.to_owned()
            } else {
                " ".repeat(at)
            };
            self.line(&(head + line));
        }
    }

    fn gap(&mut self) {
        if self.style.tty {
            self.out.push('\n');
        }
    }

    fn line(&mut self, text: &str) {
        self.out.push_str(text.trim_end());
        self.out.push('\n');
    }
}

/// The columns of `text` on a terminal: a color sequence has none, a character those of `inert::columns`.
pub(crate) fn width(text: &str) -> usize {
    // Most texts, which the layout measures again with each word that it adds.
    if text.is_ascii() && !text.contains('\x1b') {
        return text.len();
    }
    pieces(text).map(|(_, w)| w).sum()
}

/// The columns of `text` where each mark and each sign has one, as on a terminal of UTF-8: what aligns a column. `width`
/// is what has to fit.
pub(crate) fn places(text: &str) -> usize {
    pieces(text)
        .filter(|(piece, _)| !piece.starts_with('\x1b'))
        .flat_map(|(piece, _)| piece.chars())
        .map(|c| 1 + usize::from(wide(c)))
        .sum()
}

/// `text` as its characters, a color sequence as one piece, each with its columns.
fn pieces(text: &str) -> impl Iterator<Item = (&str, usize)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let end = if first == '\x1b' {
            rest.find('m').map_or(rest.len(), |m| m + 1)
        } else {
            first.len_utf8()
        };
        let (piece, after) = rest.split_at(end);
        rest = after;
        let width = if first == '\x1b' { 0 } else { columns(first) };
        Some((piece, width))
    })
}

/// `text` with spaces up to `columns`, and one space at least after a longer one.
pub(crate) fn pad(text: &str, columns: usize) -> String {
    let spaces = columns.saturating_sub(width(text)).max(1);
    format!("{text}{:spaces$}", "")
}

/// `text` cut to `columns` with `…`.
pub(crate) fn cut(text: &str, columns: usize) -> String {
    if width(text) <= columns {
        return text.to_owned();
    }
    let mark = Mark::Cut.symbol();
    let mut left = columns.saturating_sub(width(mark.encode_utf8(&mut [0; 4])));
    let mut out: String = pieces(text)
        .take_while(|(_, w)| {
            let fits = *w <= left;
            left -= if fits { *w } else { 0 };
            fits
        })
        .map(|(piece, _)| piece)
        .collect();
    out.push(mark);
    out
}

/// The items joined by `between`, as many on a line as `columns` take. A longer item starts a line of its own and
/// breaks between its words; a longer word is cut.
pub(crate) fn wrap(items: &[String], between: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for item in items {
        if width(item) <= columns {
            add(&mut lines, item, between, columns);
            continue;
        }
        let mut words = item.split(' ').map(|word| cut(word, columns));
        lines.extend(words.next());
        for word in words {
            add(&mut lines, &word, " ", columns);
        }
    }
    lines
}

/// `item` on the last line when it fits there, else on a new one.
fn add(lines: &mut Vec<String>, item: &str, between: &str, columns: usize) {
    match lines.last_mut() {
        Some(line) if width(line) + width(between) + width(item) <= columns => {
            line.push_str(between);
            line.push_str(item);
        }
        _ => lines.push(item.to_owned()),
    }
}

/// A sentence broken between its words into lines of `columns`; a longer word is broken where the line ends, so
/// nothing of a command is lost. A command has the name that the person typed before a line is measured.
pub(crate) fn words(sentence: &str, columns: usize) -> Vec<String> {
    let mut parts = Vec::new();
    for word in named(sentence).split(' ') {
        let mut part = String::new();
        let mut used = 0;
        for (piece, w) in pieces(word) {
            if used + w > columns && !part.is_empty() {
                parts.push(std::mem::take(&mut part));
                used = 0;
            }
            part.push_str(piece);
            used += w;
        }
        parts.push(part);
    }
    wrap(&parts, " ", columns)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTY: Style = Style {
        tty: true,
        color: true,
        quiet: false,
        detail: false,
        cite: false,
        width: 80,
    };

    // Property: a line takes as many facts as its columns hold and breaks between two facts; a fact wider
    // than the line starts its own and breaks between its words, and a word wider than the line is cut with `…`, whose
    // ASCII form is three columns; a color sequence has no columns and is
    // never cut; a word wider than its line is broken and no character of it is lost. Source of truth: columns counted
    // by hand.
    #[test]
    fn lines_break_between_facts() {
        let facts = ["aaaa", "bbbb", "cc"].map(str::to_owned);
        assert_eq!(wrap(&facts, DOT, 11), ["aaaa · bbbb", "cc"]);
        assert_eq!(wrap(&facts, DOT, 10), ["aaaa", "bbbb · cc"]);
        assert_eq!(wrap(&["x".repeat(20)], DOT, 10), ["xxxxxxx…"]);
        let long = ["aa", "now xxxxxxxxxxxx yy", "bb"].map(str::to_owned);
        assert_eq!(wrap(&long, DOT, 9), ["aa", "now", "xxxxxx…", "yy · bb"]);
        let red = Mark::Refused.show(&TTY);
        assert_eq!((width(&red), width("→ …")), (1, 6));
        let marked = format!("31 h ago {red}");
        assert_eq!(cut(&marked, 10), marked);
        assert_eq!(
            cut(&format!("{red} {}", "y".repeat(9)), 8),
            format!("{red} yyy…")
        );
        assert_eq!(words("aa bbbbbbb c", 4), ["aa", "bbbb", "bbb", "c"]);
        assert_eq!(words("a → bc de", 7), ["a → bc", "de"]);
        assert_eq!(words("a /long/paths b", 5), ["a", "/long", "/path", "s b"]);
        assert_eq!(words("abcde f", 5), ["abcde", "f"]);
        assert_eq!(words("àèìòù→", 5), ["àèìòù", "→"]);
        assert_eq!(words("Обсерватория Nostr", 18), ["Обсерватория Nostr"]);
        assert_eq!(words("Обсерватория Nostr", 17), ["Обсерватория", "Nostr"]);
        assert_eq!((width("日本"), width("é"), width("≥")), (4, 1, 2));
        assert_eq!(words("", 5), [""]);
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(pad("abcd", 4), "abcd ");
    }
}
