//! What the release of this binary changes in `bigbrotr.toml`, for the line `config` of `migrate --dry-run`
//! (docs/spec/cli.md#migrate): the keys that the release added and the file does not write, and the keys of the file
//! that this binary does not read.

use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::keys::{KEYS, Key};
use super::{File, Finding, NO_FILE};
use crate::date::Date;

/// The keys of one file against the keys of this binary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Changes {
    /// Why the file could not be read; both lists are then empty. `null` when it was read.
    pub(crate) not_read: Option<String>,
    /// The keys that the release of this binary added and the file does not write, `[collect] keep`; a new table that
    /// the file writes no key of is there once, `[identity]`. The keys of a release that the upgrade passed over are in
    /// the notes of that release, not here.
    pub(crate) new_keys: Vec<String>,
    /// The keys and tables of the file that this binary does not read, in the order of the file.
    pub(crate) removed_keys: Vec<RemovedKey>,
}

/// A key or a table of the file that this binary does not read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub(crate) struct RemovedKey {
    /// `[collect] old_key`, or `[old_table]`.
    pub(crate) key: String,
    /// The error of `config check` for it, with its new form or what to do.
    pub(crate) message: String,
}

/// The changes of the file at `path` for this binary.
pub(crate) fn changes(path: &Path, today: Date) -> Changes {
    of(path, today, env!("CARGO_PKG_VERSION"), KEYS)
}

/// The changes of the file at `path` for a binary of `version` that reads `keys`.
pub(super) fn of(path: &Path, today: Date, version: &str, keys: &[Key]) -> Changes {
    let mut file = File::read(path, today, None);
    // A value with an error does not hide its key: what counts here is which keys the file writes.
    file.config();
    let whole_file = |e: &&Finding| matches!(e.rule.as_str(), NO_FILE | "file" | "toml");
    if let Some(e) = file.errors.iter().find(whole_file) {
        let line = e.line.map_or_else(String::new, |n| format!("line {n}: "));
        return Changes {
            not_read: Some(format!("{line}{}", e.message)),
            new_keys: Vec::new(),
            removed_keys: Vec::new(),
        };
    }
    file.unread.sort_by_key(|(at, _)| *at);
    Changes {
        not_read: None,
        new_keys: new_keys(&file, version, keys),
        removed_keys: file.unread.into_iter().map(|(_, key)| key).collect(),
    }
}

/// The keys of `keys` that the minor release of `version` added and `file` does not write.
fn new_keys(file: &File, version: &str, keys: &[Key]) -> Vec<String> {
    let this = minor(version);
    let is_new = |key: &Key| {
        this.is_some() && minor(key.release) == this && !file.origins.contains_key(&key.path())
    };
    let mut names: Vec<String> = Vec::new();
    for table in keys.chunk_by(|a, b| a.table == b.table) {
        match table {
            [first, ..] if table.iter().all(is_new) => names.push(format!("[{}]", first.table)),
            _ => names.extend(
                table
                    .iter()
                    .filter(|key| is_new(key))
                    .map(|key| format!("[{}] {}", key.table, key.name)),
            ),
        }
    }
    names
}

/// `(0, 4)` of `0.4.0` and of the build `0.4.0-next`. `None` for a stage, `v0.5`: the stages come before the first
/// release, which is the base, so none of their keys is ever new.
fn minor(release: &str) -> Option<(u32, u32)> {
    let mut parts = release.split('.');
    let mut number = || parts.next()?.parse().ok();
    Some((number()?, number()?))
}
