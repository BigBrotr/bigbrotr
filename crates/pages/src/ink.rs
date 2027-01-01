//! The one door of a text onto a terminal. A `Piece` is made by `Screen::piece` only, which writes each control and each
//! hidden character as `\u{202e}`: no text of a stranger moves the cursor, sets a colour or turns a line around.

use bigbrotr_core::is_hidden;

/// The terminal, or the file, that is written to.
#[derive(Clone, Copy, Debug)]
pub struct Screen {
    /// In columns.
    pub width: usize,
    pub color: bool,
    /// Only signs that every terminal has.
    pub ascii: bool,
    /// Every row, not the first ones.
    pub all: bool,
}

/// The colours: four of the 16 of the terminal itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Paint {
    Ink,
    Accent,
    Muted,
    Care,
}

#[derive(Clone, Debug)]
pub(crate) struct Piece {
    text: String,
    paint: Paint,
}

impl Screen {
    pub(crate) fn piece(&self, text: &str, paint: Paint) -> Piece {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\t' | '\n' => out.push(' '),
                '\r' => {}
                c if is_hidden(c) => out.push_str(&format!("\\u{{{:04x}}}", u32::from(c))),
                c if self.ascii && !c.is_ascii() => out.push(ascii(c)),
                c => out.push(c),
            }
        }
        Piece { text: out, paint }
    }
}

impl Piece {
    pub(crate) fn width(&self) -> usize {
        self.text.chars().map(columns).sum()
    }

    /// The words, each with the space behind it.
    pub(crate) fn words(&self) -> impl Iterator<Item = Piece> {
        self.text.split_inclusive(' ').map(|word| self.with(word))
    }

    /// The text in pieces that fit `width`, each with one character at least.
    pub(crate) fn chunks(&self, width: usize) -> Vec<Piece> {
        let (mut out, mut from, mut used) = (Vec::new(), 0, 0);
        for (at, c) in self.text.char_indices() {
            if used + columns(c) > width && at > from {
                out.extend(self.text.get(from..at).map(|text| self.with(text)));
                (from, used) = (at, 0);
            }
            used += columns(c);
        }
        out.extend(self.text.get(from..).map(|text| self.with(text)));
        out
    }

    /// Without the space at its end.
    pub(crate) fn trimmed(&self) -> Piece {
        self.with(self.text.trim_end())
    }

    pub(crate) fn is_blank(&self) -> bool {
        self.text.trim_end().is_empty()
    }

    fn with(&self, text: &str) -> Piece {
        Piece {
            text: text.to_owned(),
            paint: self.paint,
        }
    }

    pub(crate) fn write(&self, screen: &Screen, out: &mut String) {
        let code = match self.paint {
            Paint::Accent => "35",
            Paint::Muted => "90",
            Paint::Care => "33",
            Paint::Ink => "",
        };
        if screen.color && !code.is_empty() && !self.text.trim().is_empty() {
            out.push_str(&format!("\u{1b}[{code}m{}\u{1b}[0m", self.text));
        } else {
            out.push_str(&self.text);
        }
    }
}

/// The plain sign for one of ours; `?` for a letter that the terminal does not have.
fn ascii(c: char) -> char {
    match c {
        '■' | '█' => '#',
        '▄' | '▃' | '▅' => '+',
        '□' => 'o',
        '≡' | '▆' => '=',
        '×' => 'x',
        '·' => '.',
        '─' | '−' | '▂' => '-',
        '▁' => '_',
        '…' => '~',
        '“' | '”' => '"',
        '’' => '\'',
        '↓' => 'v',
        '↑' => '^',
        _ => '?',
    }
}

/// The columns of a character: two for the wide scripts and the pictures of Unicode UAX #11, none for a mark that stands on
/// the letter before it.
fn columns(c: char) -> usize {
    match u32::from(c) {
        0..0x300 => 1,
        0x300..=0x36f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x231a..=0x231b
        | 0x23e9..=0x23ec
        | 0x23f0
        | 0x23f3
        | 0x25fd..=0x25fe
        | 0x2614..=0x2615
        | 0x2648..=0x2653
        | 0x267f
        | 0x2693
        | 0x26a1
        | 0x26aa..=0x26ab
        | 0x26bd..=0x26be
        | 0x26c4..=0x26c5
        | 0x26ce
        | 0x26d4
        | 0x26ea
        | 0x26f2..=0x26f3
        | 0x26f5
        | 0x26fa
        | 0x26fd
        | 0x2705
        | 0x270a..=0x270b
        | 0x2728
        | 0x274c
        | 0x274e
        | 0x2753..=0x2755
        | 0x2757
        | 0x2795..=0x2797
        | 0x27b0
        | 0x27bf
        | 0x2b1b..=0x2b1c
        | 0x2b50
        | 0x2b55
        | 0x2e80..=0xa4cf
        | 0xa960..=0xa97f
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff01..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}
