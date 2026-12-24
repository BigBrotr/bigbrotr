//! The thirteen marks of a text for people (docs/spec/cli.md#first-screen), one meaning each. This mapping is their one
//! source: the mark of a terminal, its word in a pipe, its ASCII form and its color.

use crate::cli::Style;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    /// Before a state word: up, ok, running, idle.
    Full,
    /// Before a state word: up with failed checks, interrupted.
    Half,
    /// Before a state word: down, paused, stopped, stale.
    Ring,
    /// Before a state word: unknown.
    Dotted,
    /// Done or passed.
    Done,
    /// It goes on, with something to know.
    Attention,
    /// Refused or failed.
    Refused,
    /// Between two facts.
    Dot,
    /// From … to.
    To,
    /// A text cut at its end.
    Cut,
    /// No value.
    NoValue,
    /// The filled and the empty cell of a bar.
    Filled,
    Empty,
}

impl Mark {
    pub(crate) const ALL: [Mark; 13] = [
        Mark::Full,
        Mark::Half,
        Mark::Ring,
        Mark::Dotted,
        Mark::Done,
        Mark::Attention,
        Mark::Refused,
        Mark::Dot,
        Mark::To,
        Mark::Cut,
        Mark::NoValue,
        Mark::Filled,
        Mark::Empty,
    ];

    /// The mark, its word in a pipe (`""`: left out, as the state word, a tab or the number of the bar says it), its
    /// ASCII form, and its color.
    const fn forms(self) -> (char, &'static str, &'static str, Option<&'static str>) {
        match self {
            Mark::Full => ('●', "", "*", Some("32")),
            Mark::Half => ('◐', "", "~", Some("33")),
            Mark::Ring => ('○', "", "o", Some("31")),
            Mark::Dotted => ('◌', "", "?", Some("2")),
            Mark::Done => ('✓', "ok", "+", Some("32")),
            Mark::Attention => ('!', "warning:", "!", Some("33")),
            Mark::Refused => ('✗', "error:", "x", Some("31")),
            Mark::Dot => ('·', "", "|", None),
            Mark::To => ('→', "->", "->", None),
            Mark::Cut => ('…', "", "...", None),
            // The value itself: a field of a pipe is never empty.
            Mark::NoValue => ('—', "—", "-", None),
            Mark::Filled => ('█', "", "#", None),
            Mark::Empty => ('▁', "", ".", None),
        }
    }

    pub(crate) const fn symbol(self) -> char {
        self.forms().0
    }

    /// The ASCII form of `symbol`, when it is a mark.
    pub(crate) fn ascii(symbol: char) -> Option<&'static str> {
        Mark::ALL
            .into_iter()
            .map(Mark::forms)
            .find_map(|(mark, _, ascii, _)| (mark == symbol).then_some(ascii))
    }

    /// The mark as `style` shows it: the color is on the mark only, never on the sentence.
    pub(crate) fn show(self, style: &Style) -> String {
        let (symbol, word, _, color) = self.forms();
        match (style.tty, color.filter(|_| style.color)) {
            (true, Some(color)) => format!("\x1b[{color}m{symbol}\x1b[0m"),
            (true, None) => symbol.to_string(),
            (false, _) => word.to_owned(),
        }
    }
}
