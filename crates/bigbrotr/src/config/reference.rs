//! The reference of `bigbrotr.toml`, `bigbrotr schema config` (docs/spec/cli.md#short-commands): the rows of the table
//! that the parser reads (`keys::KEYS`), with the default that this build runs on.

use schemars::JsonSchema;
use serde::Serialize;

use super::keys::{KEYS, Key, LEVEL, REQUIRED, Service};
use super::{Config, kinds};

/// `bigbrotr.config_keys/1`: every key of `bigbrotr.toml` that this binary reads, in the order of the file.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ConfigKeysDoc {
    format: Format,
    ok: bool,
    /// The keys of the file, in its order.
    pub(crate) keys: Vec<ConfigKey>,
}

#[derive(Debug, Serialize, JsonSchema)]
enum Format {
    #[serde(rename = "bigbrotr.config_keys/1")]
    V1,
}

/// One key.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct ConfigKey {
    /// The table that holds it: `collect` for `[collect]`, `collect.kinds` for `[collect.kinds]`.
    pub(crate) table: &'static str,
    /// As the file writes it. In `collect.kinds`, `"<kind>"` stands for any kind, `"7"`, and `"<first>-<last>"` for any
    /// range, `"30000-30099"`.
    pub(crate) name: String,
    /// The values that it takes, with an example where the form is not plain.
    #[serde(rename = "type")]
    pub(crate) takes: &'static str,
    /// What the number of its value counts; `null` for a value that is no quantity.
    pub(crate) unit: Option<&'static str>,
    /// The value without the key, as TOML; `null` when the key is then unset, or required.
    pub(crate) default: Option<String>,
    /// The file must set it.
    pub(crate) required: bool,
    /// The first release that reads the key.
    pub(crate) release: &'static str,
    /// The services that a change of it makes again at `docker compose up -d`; empty: only commands read it.
    pub(crate) restarts: Vec<&'static str>,
}

impl ConfigKeysDoc {
    pub(crate) fn new() -> ConfigKeysDoc {
        let config = Config::default();
        let mut keys: Vec<ConfigKey> = KEYS.iter().flat_map(|key| rows(key, &config)).collect();
        // `[collect.kinds]` stands between two keys of `[collect]` in `KEYS`; here the rows of a table are together.
        let mut tables: Vec<&str> = Vec::new();
        for key in &keys {
            if !tables.contains(&key.table) {
                tables.push(key.table);
            }
        }
        keys.sort_by_key(|key| tables.iter().position(|t| *t == key.table));
        ConfigKeysDoc {
            format: Format::V1,
            ok: true,
            keys,
        }
    }
}

/// The row of `key`; for `[collect.kinds]`, whose own keys the user chooses, one for each form of them.
fn rows(key: &Key, config: &Config) -> Vec<ConfigKey> {
    let row = |table, name: String, takes, default| ConfigKey {
        table,
        name,
        takes,
        unit: key.unit,
        default,
        required: key.path() == REQUIRED,
        release: key.release,
        restarts: key.services().map(Service::name).collect(),
    };
    if key.path() != "collect.kinds" {
        return vec![row(
            key.table,
            key.name.to_owned(),
            key.takes,
            (key.write)(config),
        )];
    }
    let numbers = ["\"<kind>\"", "\"<first>-<last>\""].map(|name| (name.to_owned(), None));
    let names = kinds::NAMED.map(|left| {
        let encrypted = &config.kinds.encrypted;
        let default =
            (left == encrypted.left).then(|| format!("\"{}\"", kinds::level_name(encrypted.level)));
        (left.key(), default)
    });
    numbers
        .into_iter()
        .chain(names)
        .map(|(name, default)| row("collect.kinds", name, LEVEL, default))
        .collect()
}
