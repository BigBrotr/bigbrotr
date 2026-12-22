//! What this build does with the file (docs/spec/config.md#config-check): the keys that it reads but does not apply
//! yet, each with the open issue that applies it. The file is read with the keys of `RELEASE`, while the roles apply
//! them one issue at a time; the issue that a mark names removes it. collect applies every key that it reads
//! (`collect::role`).

/// Why this build does not apply the row `key` that `config check` prints, whatever its value; `None` when it does
/// what the row says.
pub(super) fn not_applied(key: &str) -> Option<&'static str> {
    (key == "census.canary")
        .then_some("the census of this build runs no canary probe and stores each round ok (#1759)")
}
