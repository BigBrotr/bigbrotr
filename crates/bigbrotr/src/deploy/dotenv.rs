//! The file `.env` of an install folder (docs/spec/deploy.md#compose): the lines of the operator, read as Docker Compose
//! reads them, and the marked block that `config env` writes. What is outside the marks keeps every byte.

use std::ops::Range;

/// The marks of the block. A line is a mark when it starts with one of them.
const BEGIN: &str = "# >>> bigbrotr config env";
const END: &str = "# <<< bigbrotr config env";
const BEGIN_LINE: &str = "# >>> bigbrotr config env · generated · do not edit between these lines";

/// Why a text is not a `.env` that `config env` can take. It names lines, never their text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Broken {
    /// A line that Compose does not read.
    Line(String),
    /// Marks that do not enclose one block.
    Marks(String),
}

/// A `.env` as text, with the place of its block.
#[derive(Clone, Debug, Default)]
pub(super) struct DotEnv {
    text: String,
    /// The bytes of the block, its two marks and their line ends included; `None`: no block yet.
    block: Option<Range<usize>>,
    /// The assignments outside the block, in the order of the file.
    lines: Vec<Assignment>,
}

/// One `KEY=value` of the operator.
#[derive(Clone, Debug)]
struct Assignment {
    key: String,
    value: Value,
    /// 1-based.
    line: usize,
}

/// The value as Compose gives it to the services, or the place where only Compose can know it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Text(String),
    /// A `$` outside single quotes, a `\` in double quotes, or a key with no `=`: Compose fills it from the shell that
    /// runs it, which this process does not see.
    OfTheShell,
}

impl DotEnv {
    pub(super) fn parse(text: String) -> Result<DotEnv, Broken> {
        let block = block(&text).map_err(Broken::Marks)?;
        let lines = assignments(&text)
            .map_err(Broken::Line)?
            .into_iter()
            .filter(|(at, _)| !block.as_ref().is_some_and(|b| b.contains(at)))
            .map(|(_, line)| line)
            .collect();
        Ok(DotEnv { text, block, lines })
    }

    /// Whether the last line has no line end, so that a line added to the file would become a part of it.
    pub(super) fn is_open(&self) -> bool {
        !self.text.is_empty() && !self.text.ends_with('\n')
    }

    /// The operator's lines, one line end each: what the hash of `.env` is taken from, and what a backup holds.
    pub(super) fn own_lines(&self) -> String {
        let mut text = self.text.clone();
        if let Some(block) = &self.block {
            text.replace_range(block.clone(), "");
        }
        text.lines().map(|line| format!("{line}\n")).collect()
    }

    /// The value of `key`; empty when no line sets it. As in Compose, the last line of a key is the one that holds.
    /// `Err` is the number of a line whose value only Compose can know.
    pub(super) fn get(&self, key: &str) -> Result<&str, usize> {
        match self.lines.iter().rev().find(|l| l.key == key) {
            None => Ok(""),
            Some(Assignment {
                value: Value::Text(text),
                ..
            }) => Ok(text),
            Some(l) => Err(l.line),
        }
    }

    /// Each key that a line of the operator sets, with its value; none whose value only Compose can know.
    pub(super) fn set(&self) -> impl Iterator<Item = (&str, &str)> {
        self.lines.iter().filter_map(|line| match &line.value {
            Value::Text(text) => Some((line.key.as_str(), text.as_str())),
            Value::OfTheShell => None,
        })
    }

    /// The first line of the operator that sets a key of the block: its number and its key.
    pub(super) fn sets(&self, of_the_block: impl Fn(&str) -> bool) -> Option<(usize, &str)> {
        let line = self.lines.iter().find(|l| of_the_block(&l.key))?;
        Some((line.line, &line.key))
    }

    /// The lines between the marks.
    pub(super) fn block_lines(&self) -> Option<Vec<&str>> {
        let block = self.text.get(self.block.clone()?)?;
        let mut lines: Vec<&str> = block.lines().skip(1).collect();
        lines.pop();
        Some(lines)
    }

    /// The text with `lines` as its block: in the place of the block it has, else after its last line. The block takes
    /// the line ends of the file.
    pub(super) fn with_block(&self, lines: &[String]) -> String {
        let end = if self.text.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut block = String::new();
        for line in std::iter::once(BEGIN_LINE)
            .chain(lines.iter().map(String::as_str))
            .chain([END])
        {
            block.push_str(line);
            block.push_str(end);
        }
        match &self.block {
            Some(old) => {
                let mut text = self.text.clone();
                text.replace_range(old.clone(), &block);
                text
            }
            None if self.is_open() => format!("{}{end}{block}", self.text),
            None => format!("{}{block}", self.text),
        }
    }
}

/// The place of the one block. A mark that stands alone or twice is refused: any repair of it could take a line of the
/// operator for a generated one.
fn block(text: &str) -> Result<Option<Range<usize>>, String> {
    let mut begin: Option<(usize, usize)> = None;
    let mut found: Option<Range<usize>> = None;
    let mut at = 0;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        let n = n + 1;
        if line.starts_with(BEGIN) {
            if found.is_some() || begin.is_some() {
                return Err(format!("line {n} begins a second block of config env"));
            }
            begin = Some((at, n));
        } else if line.starts_with(END) {
            let Some((start, _)) = begin.take() else {
                return Err(format!(
                    "line {n} ends a block of config env that no line begins"
                ));
            };
            found = Some(start..at + line.len());
        }
        at += line.len();
    }
    match begin {
        Some((_, n)) => Err(format!(
            "the block of config env that line {n} begins has no line that ends it"
        )),
        None => Ok(found),
    }
}

/// Every assignment of the text with its byte offset, by the rules of Compose (compose-go, `dotenv`; the test
/// `config_env_reads_the_values_of_compose` compares the two).
fn assignments(text: &str) -> Result<Vec<(usize, Assignment)>, String> {
    let mut found = Vec::new();
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(found);
        }
        if rest.starts_with('#') {
            rest = rest.split_once('\n').map_or("", |(_, next)| next);
            continue;
        }
        let at = text.len() - rest.len();
        let line = text[..at].matches('\n').count() + 1;
        let wrong = |why: &str| format!("line {line} is not one that Docker Compose reads: {why}");

        let body = match rest.strip_prefix("export") {
            Some(after) if after.starts_with([' ', '\t']) => after.trim_start_matches([' ', '\t']),
            _ => rest,
        };
        let end = body.find(['=', ':', '\n']).unwrap_or(body.len());
        let key = body[..end].trim_end();
        let of_a_key = |c: char| c.is_alphanumeric() || "_.-[]".contains(c);
        if key.is_empty() || !key.chars().all(of_a_key) {
            return Err(wrong("no name of a variable stands before its value"));
        }
        let (value, next) = if body[end..].starts_with(['=', ':']) {
            value(body[end + 1..].trim_start_matches(|c: char| c.is_whitespace() && c != '\n'))
                .ok_or_else(|| wrong("a quote has no end"))?
        } else {
            (Value::OfTheShell, &body[end..])
        };
        rest = next;
        found.push((
            at,
            Assignment {
                key: key.to_owned(),
                value,
                line,
            },
        ));
    }
}

/// The value at the start of `src`, and what follows it. `None`: a quote with no end.
fn value(src: &str) -> Option<(Value, &str)> {
    let quote = match src.chars().next() {
        Some(quote @ ('"' | '\'')) => quote,
        _ => {
            let (line, next) = src.split_once('\n').unwrap_or((src, ""));
            let text = line
                .split_once(" #")
                .map_or(line, |(text, _)| text)
                .trim_end();
            let value = if text.contains('$') {
                Value::OfTheShell
            } else {
                Value::Text(text.to_owned())
            };
            return Some((value, next));
        }
    };
    let mut text = String::new();
    let mut escaped = false;
    for (i, c) in src.char_indices().skip(1) {
        match c {
            '\\' if !escaped => {
                escaped = true;
                continue;
            }
            c if c == quote && !escaped => {
                let value = if quote == '"' && text.contains(['$', '\\']) {
                    Value::OfTheShell
                } else {
                    Value::Text(text.replace("\r\n", "\n"))
                };
                return Some((value, &src[i + 1..]));
            }
            // A `\` before any character but the quote stays.
            c if c != quote && escaped => text.push('\\'),
            _ => {}
        }
        escaped = false;
        text.push(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> DotEnv {
        DotEnv::parse(text.to_owned()).unwrap()
    }

    // Property: the block goes in the place of the old one, or after the last line, and every byte outside the marks
    // stays, also with the line ends of Windows, with no line end at the end of the file and in an empty file; a second
    // write of the same lines changes nothing. The lines of the operator are exactly those outside the block. Source of
    // truth: the bytes of each input before and after its marks.
    #[test]
    fn the_block_replaces_only_itself() {
        let lines = ["A=1".to_owned(), "B=2".to_owned()];
        for (before, after) in [
            ("", ""),
            ("X=1\n# note · é\n\n", ""),
            ("X=1\n", "Y=2   \n\n# end"),
            ("X=1\r\nZ='a b'\r\n", "Y=2\r\n"),
        ] {
            let end = if before.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let old = format!("{BEGIN} · an older text{end}OLD=1{end}{END}{end}");
            let written = parsed(&format!("{before}{old}{after}")).with_block(&lines);
            let block = [BEGIN_LINE, "A=1", "B=2", END, ""].join(end);
            assert_eq!(written, format!("{before}{block}{after}"));
            assert_eq!(parsed(&written).with_block(&lines), written);
            assert_eq!(parsed(&written).block_lines().unwrap(), ["A=1", "B=2"]);
            let own: String = format!("{before}{after}")
                .lines()
                .map(|l| format!("{l}\n"))
                .collect();
            assert_eq!(parsed(&written).own_lines(), own);
            if after.is_empty() {
                assert_eq!(parsed(before).with_block(&lines), written, "no block yet");
            }
        }
        let open = parsed("X=1");
        assert_eq!(open.block_lines(), None);
        let written = open.with_block(&lines);
        assert!(written.starts_with(&format!("X=1\n{BEGIN_LINE}\n")));
        assert_eq!(parsed(&written).own_lines(), open.own_lines());
    }

    // Property: a mark alone, in the wrong order or twice is refused with the number of its line, so no line of the
    // operator is taken for a generated one. Source of truth: the line of each planted mark.
    #[test]
    fn a_broken_mark_is_refused() {
        for (text, line) in [
            (format!("X=1\n{BEGIN}\nA=1\n"), "line 2 begins has no"),
            (format!("X=1\nA=1\n{END}\n"), "line 3 ends"),
            (format!("{END}\nX=1\n{BEGIN}\n"), "line 1 ends"),
            (
                format!("{BEGIN}\nA=1\n{BEGIN}\n{END}\n"),
                "line 3 begins a second",
            ),
            (
                format!("{BEGIN}\n{END}\nX=1\n{BEGIN}\n{END}\n"),
                "line 4 begins a second",
            ),
            (format!("{BEGIN}\n{END}\n{END}\n"), "line 3 ends"),
        ] {
            let Err(Broken::Marks(why)) = DotEnv::parse(text.clone()) else {
                panic!("{text:?} is taken");
            };
            assert!(why.contains(line), "{text:?}: {why}");
        }
    }

    // Property: a line of the block is no line of the operator, whatever its key; a line outside that sets a key of
    // the block is found by its number. Source of truth: the numbers of the planted lines.
    #[test]
    fn a_line_of_the_operator_is_outside_the_block() {
        let env = parsed(&format!("X=1\n{BEGIN}\nA=1\nX=2\n{END}\nA=3\n"));
        assert_eq!(env.get("X"), Ok("1"));
        assert_eq!(env.sets(|key| key == "A"), Some((6, "A")));
        assert_eq!(env.sets(|key| key == "B"), None);
        assert_eq!(env.get("B"), Ok(""));
    }

    // Property: a value that only the shell of Compose can fill is refused by the number of its line, never read as
    // text; a line that Compose refuses is refused. Source of truth: the interpolation rules of Compose, checked with
    // `docker compose config --environment` (v5.8.1).
    #[test]
    fn a_value_of_the_shell_is_not_read() {
        for text in [
            "K=$HOME/x",
            "K=\"${HOME}\"",
            "K=\"a\\tb\"",
            "K",
            "K\nX=1\n",
            "K=a$$b",
        ] {
            assert_eq!(parsed(text).get("K"), Err(1), "{text:?}");
        }
        for text in ["K='$HOME'", "K = '$HOME' # home\n", "export K: '$HOME'\r\n"] {
            assert_eq!(parsed(text).get("K"), Ok("$HOME"), "{text:?}");
        }
        for text in ["X=1\nK=\"a\n", "X=1\nA B=1\n", "X=1\n%=1\n", "X=1\n=1\n"] {
            let Err(Broken::Line(why)) = DotEnv::parse(text.to_owned()) else {
                panic!("{text:?} is taken");
            };
            assert!(why.starts_with("line 2 "), "{text:?}: {why}");
        }
    }
}
