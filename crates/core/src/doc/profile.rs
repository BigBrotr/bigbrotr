//! What a profile (kind 0) says of its author.

/// The characters of a text of a profile that a document or a page has: a profile can hold a name of 60 KB (start value).
const DECLARED: usize = 64;

/// What the profile `content` says of its author in `field`, `name` or `nip05`, on one line of at most 64 characters and
/// as the author wrote it: whoever prints it makes it inert. `None`: `content` is no JSON object, or says nothing there.
pub fn declared(content: &str, field: &str) -> Option<String> {
    let said: serde_json::Value = serde_json::from_str(content).ok()?;
    let text = said.get(field)?.as_str()?;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = match line.char_indices().nth(DECLARED) {
        Some((at, _)) => format!("{}…", line.get(..at)?),
        None => line,
    };
    (!cut.is_empty()).then_some(cut)
}
