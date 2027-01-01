use std::borrow::Cow;
use std::sync::LazyLock;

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

/// How the person called the wrapper, which says it here: `bigbrotr`, `./bigbrotr` or a path.
static TYPED: LazyLock<Option<String>> = LazyLock::new(|| {
    let name = std::env::var("BIGBROTR_NAME").ok()?;
    Some(shell_word(&name).into_owned())
});

/// The name that this person typed; `None` when no person called.
pub fn typed_name() -> Option<&'static str> {
    TYPED.as_deref()
}

/// Whether a step of a problem is a command for a shell, and no words.
// Not a parser: a step is a text of this program.
pub fn is_command(step: &str) -> bool {
    ["bigbrotr ", "docker "]
        .iter()
        .any(|name| step.starts_with(name))
}

/// `lines`, each one that is a command of this program as a person types it in the folder of the installation.
// Not a parser: the text is a command of this program.
pub fn typed(lines: &str) -> String {
    let name = typed_name().unwrap_or("./bigbrotr");
    let line = |line: &str| match line.strip_prefix("bigbrotr ") {
        Some(words) => format!("{name} {words}"),
        None => line.to_owned(),
    };
    lines.lines().map(line).collect::<Vec<_>>().join("\n")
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

    // Property: what is a command is one of the folder, and a line that is none stays. Source of truth: the wrapper, which
    // `apply` writes there.
    #[test]
    fn a_command_is_typed_in_the_folder() {
        let lines = "set [rank] seeds in bigbrotr.toml\nbigbrotr apply";
        let want = "set [rank] seeds in bigbrotr.toml\n./bigbrotr apply";
        assert_eq!(typed(lines), want);
    }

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
