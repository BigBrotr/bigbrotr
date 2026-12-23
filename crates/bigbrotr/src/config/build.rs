//! What this build does with the file (docs/spec/config.md#config-check): the keys that it reads but does not apply
//! yet, each with the open issue that applies it. The file is read with the keys of `RELEASE`, while the roles apply
//! them one issue at a time; the issue that a mark names removes it.

/// Why this build does not apply a value of `key` that is not its default; `None` when it does what the row of
/// `config check` says.
pub(super) fn not_applied(key: &str) -> Option<&'static str> {
    match key {
        "collect.keep" => Some("maintain of this build removes no month (#2001)"),
        "identity.licence" => Some("the export of this build names no licence (#2397)"),
        _ => None,
    }
}
