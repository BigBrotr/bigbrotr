//! Text from strangers made inert for a terminal (docs/spec/security.md#output), and the ASCII form of a whole text
//! (docs/spec/cli.md#output). Every string that a relay or an author wrote (content, tags, URLs, names, error texts)
//! passes `inert` before it joins a line.

use std::fmt::Write;

use super::mark::Mark;
use crate::cli::Style;

/// The longest line of stranger text that a view prints: content, tags and URLs are cut to it, with `…`.
pub(crate) const LINE_CHARS: usize = 200;

/// `text` with each control character (C0, DEL, C1), each bidirectional control and each invisible character as a
/// visible escape `\u{202e}`, so no byte of it moves the cursor, starts an escape sequence, reorders a line or hides
/// a character. The rest is unchanged.
pub(crate) fn inert(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hidden(c) {
            let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A character that a terminal does not show as itself: the controls (C0, DEL, C1, `char::is_control`), the
/// bidirectional and invisible ones that docs/spec/security.md#output lists (U+200B to U+200F, U+202A to U+202E,
/// U+2066 to U+2069), and the others of the same kind: the Arabic letter mark, the line and paragraph separators
/// (some terminals break the line there), the word joiner and the invisible operators, and the byte order mark.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// A JSON text with each hidden character as the JSON escape `\u202e`: the same value for a JSON reader, and no
/// byte that a terminal does not show as itself. `serde_json` escapes the C0 controls only; the hidden characters can
/// stand only inside strings, where the escape is valid.
pub(crate) fn inert_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if hidden(c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A stranger string as one field of a line: `inert`, cut to `LINE_CHARS`.
pub(crate) fn inert_line(text: &str) -> String {
    inert_cut(text, LINE_CHARS)
}

/// A stranger string that can be long: one field of a line on a terminal, whole in a pipe, which is never cut
/// (docs/spec/cli.md#first-screen, rule 1).
pub(crate) fn inert_field(style: &Style, text: &str) -> String {
    if style.tty {
        inert_line(text)
    } else {
        inert(text)
    }
}

/// `inert(text)` cut to `max` characters: the cut text ends with `…`.
pub(crate) fn inert_cut(text: &str, max: usize) -> String {
    let shown = inert(text);
    if shown.chars().count() <= max {
        return shown;
    }
    let mut out: String = shown.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The ASCII form of a text for people: each mark becomes its ASCII form (`Mark`), and every other character outside
/// ASCII a visible escape, but for the few signs that a sentence uses. Applied to the whole text when the terminal
/// wants ASCII, so no renderer has an ASCII path of its own.
pub(crate) fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        match sign(c) {
            Some(word) => out.push_str(word),
            None => {
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
            }
        }
    }
    out
}

/// The ASCII form of a mark or of a sign that a sentence uses.
fn sign(c: char) -> Option<&'static str> {
    Mark::ascii(c).or(match c {
        '–' | '−' => Some("-"),
        '←' => Some("<-"),
        '×' => Some("x"),
        '≥' => Some(">="),
        '≤' => Some("<="),
        _ => None,
    })
}

/// The columns of `c` on a terminal. A mark or a sign has those of its ASCII form, the widest that a terminal shows for
/// it; a character of a wide script and a wide picture have two, any other one.
pub(crate) fn columns(c: char) -> usize {
    // Every character of nearly every text, and no mark or sign of two columns.
    if c.is_ascii() {
        return 1;
    }
    sign(c).map_or(1 + usize::from(wide(c)), str::len)
}

/// A character that a terminal shows in two columns: the wide blocks of Unicode UAX #11, and its wide signs of U+2300
/// to U+2BFF.
pub(crate) fn wide(c: char) -> bool {
    matches!(
        u32::from(c),
        0x1100..=0x115f
            | 0x231a..=0x231b
            | 0x2329..=0x232a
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
            | 0x20000..=0x3fffd
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{LINE_CHARS, ascii, inert, inert_cut, wide};

    /// The code points that docs/spec/security.md#output lists, each of which must come out as a visible escape.
    fn listed() -> Vec<char> {
        ('\u{200b}'..='\u{200f}')
            .chain('\u{202a}'..='\u{202e}')
            .chain('\u{2066}'..='\u{2069}')
            .collect()
    }

    /// A control byte of a terminal: C0, DEL or C1.
    fn control(c: char) -> bool {
        matches!(u32::from(c), 0..=0x1f | 0x7f..=0x9f)
    }

    // Property: a fixture with every listed bidirectional and invisible control, every C0 and C1 byte, and the ESC
    // sequences of a colour, a cursor move, a screen clear, an OSC title and an OSC 8 link gives text with no control
    // byte, in which each listed code point is its visible escape and the printable text stays. Source of truth: the
    // lists of docs/spec/security.md#output and the C0 and C1 ranges of ECMA-48.
    #[test]
    fn fixture_has_no_control_byte() {
        let mut fixture: String = listed().into_iter().collect();
        fixture.extend((0u32..0x20).chain(0x7f..0xa0).filter_map(char::from_u32));
        fixture.push_str("\x1b[31mred\x1b[0m \x1b[2J\x1b[H \x1b]0;title\x07 \x1b]8;;https://x.example\x1b\\link\x1b]8;;\x1b\\ \u{9b}31m");
        fixture.push_str("attic \u{202e}evil.exe\u{202c} ok");
        let out = inert(&fixture);
        assert!(!out.chars().any(control), "{out:?}");
        for c in listed() {
            let escape = format!("\\u{{{:04x}}}", u32::from(c));
            assert!(out.contains(&escape), "{escape} missing in {out:?}");
            assert!(!out.contains(c), "{c:?} left in {out:?}");
        }
        assert!(out.contains("\\u{001b}[31mred\\u{001b}[0m"), "{out}");
        assert!(out.contains("attic \\u{202e}evil.exe\\u{202c} ok"), "{out}");
        // A line is one line: no line feed, carriage return, line or paragraph separator stays.
        assert_eq!(inert("a\nb\rc\u{2028}d\u{2029}e").lines().count(), 1);
    }

    // Property: a long text is cut to the limit and says so with `…`; a short one stays whole. Source of truth:
    // the count of characters, and the `…` symbol of docs/spec/cli.md#output.
    #[test]
    fn long_text_is_cut() {
        let long = "x".repeat(10 * LINE_CHARS);
        let cut = inert_cut(&long, LINE_CHARS);
        assert_eq!(cut.chars().count(), LINE_CHARS);
        assert!(cut.ends_with('…'));
        assert_eq!(inert_cut("short", LINE_CHARS), "short");
        // The escapes count: a line of controls is cut too.
        let controls = "\u{1b}".repeat(LINE_CHARS);
        assert_eq!(inert_cut(&controls, LINE_CHARS).chars().count(), LINE_CHARS);
    }

    // Property: the ASCII form holds only ASCII bytes, the marks take the forms of docs/spec/cli.md#first-screen, and
    // other characters their escapes. Source of truth: the list of marks of docs/spec/cli.md#first-screen.
    #[test]
    fn ascii_words() {
        assert_eq!(
            ascii("✓ 10 ok · 0 warnings → … — █▁ ✗ ≥ 2 now−1h"),
            "+ 10 ok | 0 warnings -> ... - #. x >= 2 now-1h"
        );
        assert_eq!(ascii("日本"), "\\u{65e5}\\u{672c}");
    }

    // Property: a character of a wide script and a wide picture have two columns, a letter and a sign of one column
    // beside them one. Source of truth: `East_Asian_Width` (W, F) of each character in the Unicode character database.
    #[test]
    fn wide_characters() {
        assert!("日本한ア⌚⏰♈⚡☕⛔✨❌➕⭐🚀".chars().all(wide));
        assert!(!"aéЖאع☀☎⚠⚢✂❤➡⬝".chars().any(wide));
    }

    /// `text` with each escape `\u{<hex>}` taken out.
    fn without_escapes(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(i) = rest.find("\\u{") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 3..];
            match after.find('}') {
                Some(j) if j > 0 && after[..j].chars().all(|c| c.is_ascii_hexdigit()) => {
                    rest = &after[j + 1..];
                }
                _ => {
                    out.push_str("\\u{");
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }

    proptest! {
        // Property: for any string with listed code points, ESC and CSI bytes mixed in, `inert` leaves no control
        // byte and no listed code point, keeps every other character in its order, and the ASCII form of the result
        // is ASCII. Source of truth: the ranges of docs/spec/security.md#output and ECMA-48, checked against the
        // input.
        #[test]
        fn random_strings_are_inert(s in any::<String>(), picks in proptest::collection::vec(0usize..14, 0..20)) {
            let list = listed();
            let mut text = s;
            for p in picks {
                text.push(list[p % list.len()]);
                text.push('\u{1b}');
                text.push('\u{9b}');
            }
            let out = inert(&text);
            prop_assert!(!out.chars().any(control));
            prop_assert!(!out.chars().any(|c| list.contains(&c)));
            let kept: String = text.chars().filter(|c| !super::hidden(*c)).collect();
            prop_assert_eq!(without_escapes(&out), without_escapes(&kept));
            prop_assert!(ascii(&out).is_ascii());
        }
    }
}
