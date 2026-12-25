use std::borrow::Cow;

/// `text` as one word of a shell. A relay URL keeps `$`, `;`, `&` and `(` of its path, and a stranger can have chosen
/// it: in a command that a person pastes it is only text.
// Not a parser: it quotes the text for a shell and reads nothing out of it.
pub fn shell_word(text: &str) -> Cow<'_, str> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_./:@%+=,".contains(&b);
    if !text.is_empty() && text.bytes().all(plain) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!("'{}'", text.replace('\'', r"'\''")))
    }
}

/// The controls, and the bidirectional and invisible characters of docs/spec/security.md#output with their kin: the
/// Arabic letter mark, the line separators, the joiners, the byte order mark. A line feed and a tab are layout.
pub fn is_hidden(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t'))
        || matches!(c,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// `json` with each hidden character as its escape of JSON, so that a person sees the whole text and a copy of it is the
/// same value.
// Not a parser: it writes some characters of a JSON text as their escape.
pub fn visible_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if is_hidden(c) {
            out.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a word with a character that a shell reads is quoted, so that a pasted command holds the text as it
    // is. Source of truth: POSIX.1-2024, Shell Command Language 2.2.2 (single quotes keep each character).
    #[test]
    fn shell_words() {
        for plain in ["nos.lol", "wss://nos.lol:8080/in_box", "2025-01"] {
            assert_eq!(shell_word(plain), plain);
        }
        for (text, word) in [
            ("wss://h.example/$(id);x&y", "'wss://h.example/$(id);x&y'"),
            ("wss://[2a01:4f8::1]", "'wss://[2a01:4f8::1]'"),
            ("wss://h.example/it's", r"'wss://h.example/it'\''s'"),
            ("", "''"),
        ] {
            assert_eq!(shell_word(text), word);
        }
    }
}
