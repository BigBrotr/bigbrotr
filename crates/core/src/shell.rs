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
