//! The layout of a screen (docs/spec/cli.md#first-screen): at most 80 columns on a terminal, a label, then the facts of
//! its line, each way forward on a line of its own; in a pipe one tab-separated record for each line of facts, never
//! cut. `Screen` is the one place that measures and breaks a line, so no renderer counts columns.

use super::form::DOT;
use super::inert::{columns, wide};
use super::mark::Mark;
use crate::cli::Style;

/// The columns of a line on a terminal; a wider terminal gets more columns of a table, and no longer lines.
pub(crate) const WIDTH: usize = 80;
/// The columns of a state after its label: the mark, a space and the word.
const STATE: usize = 12;

pub(crate) struct Screen<'a> {
    style: &'a Style,
    /// The column where the text starts, after the label.
    at: usize,
    out: String,
}

impl<'a> Screen<'a> {
    pub(crate) fn new(style: &'a Style, at: usize) -> Screen<'a> {
        Screen {
            style,
            at,
            out: String::new(),
        }
    }

    /// The text; with `-q` its first line alone.
    pub(crate) fn end(mut self) -> String {
        if self.style.quiet
            && let Some(end) = self.out.find('\n')
        {
            self.out.truncate(end + 1);
        }
        self.out
    }

    /// `label`, then the facts. On a terminal each group starts a line of its own.
    pub(crate) fn row(&mut self, label: &str, groups: &[Vec<String>]) {
        let head = if self.style.tty {
            pad(label, self.at)
        } else {
            label.to_owned()
        };
        self.facts(head, self.at, groups);
    }

    /// A name with no column of its own, then the facts beside it; those that its line does not hold stand under the
    /// text of the other lines.
    pub(crate) fn name(&mut self, name: &str, facts: &[String]) {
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

    /// `label`, the state with its mark, then the facts beside it.
    pub(crate) fn state(&mut self, label: &str, mark: Mark, word: &str, groups: &[Vec<String>]) {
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

    /// The ways forward under what they mend: each a whole command, never cut; a longer one goes on under its first
    /// word.
    pub(crate) fn fix<T: AsRef<str>>(&mut self, indent: usize, commands: &[T]) {
        for (i, command) in commands.iter().enumerate() {
            let command = command.as_ref();
            if !self.style.tty {
                self.line(&format!("fix\t{command}"));
                continue;
            }
            let head = if i == 0 { "fix: " } else { "" };
            self.text(&format!("{:indent$}{head:<5}", ""), command);
        }
    }

    /// `head`, then a sentence broken between its words, each line after the first under the first word. In a pipe
    /// `head` without its spaces is the first field.
    pub(crate) fn text(&mut self, head: &str, sentence: &str) {
        if !self.style.tty {
            self.line(&format!("{}\t{sentence}", head.trim()));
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

    /// An empty line between two blocks on a terminal; a pipe has none.
    pub(crate) fn gap(&mut self) {
        if self.style.tty {
            self.out.push('\n');
        }
    }

    pub(crate) fn line(&mut self, text: &str) {
        self.out.push_str(text.trim_end());
        self.out.push('\n');
    }
}

/// The columns of `text` on a terminal: a color sequence has none, a character those of `inert::columns`.
pub(crate) fn width(text: &str) -> usize {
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
/// nothing of a command is lost.
pub(crate) fn words(sentence: &str, columns: usize) -> Vec<String> {
    let mut parts = Vec::new();
    for word in sentence.split(' ') {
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
