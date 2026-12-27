//! What this build does with the file (docs/spec/config.md#config-check): the keys that it reads but does not apply
//! yet, each with the open issue that applies it. The file is read with every key, while the roles apply them one issue
//! at a time; the issue that a mark names removes it.

/// Each such key, with why. This build applies every key.
const NOT_APPLIED: &[(&str, &str)] = &[];

/// Why this build does not apply a value of `key` that is not its default; `None` when it does what the row of
/// `config check` says.
pub(super) fn not_applied(key: &str) -> Option<&'static str> {
    let mut marks = NOT_APPLIED.iter();
    marks.find(|(k, _)| *k == key).map(|(_, why)| *why)
}
