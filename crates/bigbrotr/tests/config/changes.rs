//! The line `config` of `migrate --dry-run` (docs/spec/cli.md#migrate): the release of each key against the
//! specification, and the keys of a file against a binary of a given release. The module `changes_tests` of
//! `crates/bigbrotr/src/config/mod.rs`; the line of the real binary on real engines is in `tests/cli.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_store::migrations::{BackupCheck, BackupResult, MigrateFormat, SchemaAfter};
use serde_json::{Value, json};

use super::changes::{Changes, of};
use super::keys::{KEYS, Key};
use super::role_tests::{SET, toml, write};
use crate::cli::Style;
use crate::date::Date;
use crate::doc::MigrateDoc;
use crate::render::migrate::migrate;

/// The keys of this build, those of `tables` added by the release `0.2.0`.
fn adding(tables: &[&str]) -> Vec<Key> {
    KEYS.iter()
        .map(|key| Key {
            release: if tables.contains(&key.table) {
                "0.2.0"
            } else {
                key.release
            },
            ..*key
        })
        .collect()
}

/// The changes of the file `text` for a binary of `version` that reads `keys`.
fn changes(name: &str, text: &str, version: &str, keys: &[Key]) -> Changes {
    of(&write(name, text), Date::today(), version, keys)
}

/// The names of the removed keys.
fn removed(changes: &Changes) -> Vec<&str> {
    changes.removed_keys.iter().map(|r| &*r.key).collect()
}

/// The text of `migrate --dry-run` in a pipe with no migration pending, and its JSON.
fn printed(changes: Changes) -> (String, Value) {
    let store = bigbrotr_store::MigrateDoc {
        format: MigrateFormat::V1,
        ok: true,
        applied: Vec::new(),
        pending: Vec::new(),
        backup: BackupCheck {
            result: BackupResult::NotNeeded,
            tag: "pre-0.2.0".to_owned(),
            id: None,
        },
        rewrites: Vec::new(),
        schema: SchemaAfter {
            clickhouse: 1,
            postgres: 1,
        },
    };
    let doc = MigrateDoc {
        store,
        config: Some(changes),
    };
    let pipe = Style {
        tty: false,
        color: false,
        quiet: false,
    };
    (migrate(&doc, &pipe), serde_json::to_value(&doc).unwrap())
}

/// Property: the release of each key that the parser reads is the one of docs/spec/config.md. Source of truth: the
/// column `From` of the row of the key, else the clause of the `Release:` line of its section that names it; a section
/// whose `Release:` line is not "per row" names the release of each of its keys there too.
#[test]
fn key_releases() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/spec/config.md");
    let spec = std::fs::read_to_string(path).unwrap();
    // `v0.1 (list, required), v0.3 (…)`: a key is read from the first release that its cell names.
    let first = |text: &str| -> String {
        let start = text.find("v0.").unwrap_or_else(|| panic!("{text}"));
        let end = |c: char| !(c.is_ascii_digit() || c == '.' || c == 'v');
        text[start..].split(end).next().unwrap().to_owned()
    };
    for key in KEYS {
        let path = key.path();
        let section = key.table.split('.').next().unwrap();
        let part = spec.split(&format!("\n## [{section}]\n")).nth(1).unwrap();
        let at = part.find("\nRelease: ").unwrap() + 1;
        let release = part[at..].lines().next().unwrap();
        let cell = [format!("| `{}` |", key.name), format!("| `[{path}]` |")];
        let mut header = "";
        let mut row = None;
        for line in part[..at].lines() {
            if line.starts_with("| Key |") {
                header = line;
            }
            if cell.iter().any(|c| line.starts_with(c)) {
                row = Some((header, line));
                break;
            }
        }
        let (header, row) = row.unwrap_or_else(|| panic!("{path} has no row"));
        let from = if header.ends_with("| From |") {
            first(row.trim_end_matches(" |").rsplit(" | ").next().unwrap())
        } else {
            let clause = release
                .split("), ")
                .find(|c| c.contains(&format!("`{}`", key.name)));
            first(clause.unwrap_or_else(|| panic!("{path}: {release}")))
        };
        assert_eq!(key.release, from, "{path}");
        assert!(
            release == "Release: per row" || release.contains(&from),
            "{path}: {release}"
        );
    }
}

/// Property: `new keys` are the keys that the minor release of the binary added and the file does not write, a whole
/// new table once; `removed keys` those of the file that the binary does not read, in the order of the file, each with
/// the error of `config check`. Both are in the text and in the document. Source of truth: docs/spec/cli.md#migrate and
/// the two files below, whose keys are counted by hand.
#[test]
fn config_line() {
    let keys = adding(&["identity"]);
    let old = "[collect]\nold_key = 3\n\n[resources]\nmemory = \"13GB\"\n";
    // A patch release and a build between two releases count as their minor release.
    for version in ["0.2.0", "0.2.7", "0.2.0-next"] {
        let found = changes("line", old, version, &keys);
        assert_eq!(found.new_keys, ["[identity]"], "{version}");
        assert_eq!(removed(&found), ["[collect] old_key"], "{version}");
    }
    let (text, doc) = printed(changes("line", old, "0.2.0", &keys));
    let message = "unknown key `old_key` in [collect]; remove it (every key: docs/spec/config.md)";
    assert_eq!(
        text,
        format!(
            "config  new keys: [identity] · removed keys: [collect] old_key\n  {message}\n\
             ok nothing to apply · schema clickhouse 0001 · postgres 0001\n"
        )
    );
    assert_eq!(
        doc["config"],
        json!({
            "not_read": null,
            "new_keys": ["[identity]"],
            "removed_keys": [{ "key": "[collect] old_key", "message": message }],
        })
    );
    // The part of the store stands beside it, as it was.
    assert_eq!(doc["format"], "bigbrotr.migrate/1");
    assert_eq!(doc["pending"], json!([]));

    // The keys of another release are not new: neither those of one that the upgrade passed over nor the later ones,
    // and no key of the base.
    for version in ["0.1.0", "0.3.0", "1.2.0"] {
        let found = changes("line", old, version, &keys);
        assert_eq!(found.new_keys, [""; 0], "{version}");
    }
    assert_eq!(changes("line", old, "0.1.0", KEYS).new_keys, [""; 0]);

    // A new table that the file writes in part: each key that it lacks. A key with a value that is refused is written,
    // and a secret key in it is never shown.
    let secret = format!("nsec1{}", "q".repeat(58));
    let part = format!("[identity]\nname = \"{secret}\"\nnip05 = 7\n");
    let found = changes("part", &part, "0.2.0", &keys);
    assert_eq!(found.new_keys, ["[identity] contact", "[identity] licence"]);
    assert_eq!(removed(&found), [""; 0]);
    let (text, doc) = printed(found);
    assert!(!format!("{text}{doc}").contains("nsec1"), "{text}{doc}");

    // Every kind of name that no parser row has: of the top level, of a later release, an alert target, a class of
    // kinds, an entry of a list; a name from the file prints inert, and no value prints.
    let odd = "\"a\\u001b[31mb\" = 1\n\
               [collect]\nnotify_url = \"https://push.example.org/token\"\n\
               [collect.kinds]\nencryptd = \"skip\"\n\
               [census]\ndirectories = [{ name = \"a\", url = \"https://a.example.org\", path = \"$\", key = 1 }]\n\
               [search]\nenabled = true\n\
               [alerts]\nheartbeat_url = \"https://push.example.org/token\"\n";
    let found = changes("odd", odd, "0.2.0", KEYS);
    assert_eq!(
        removed(&found),
        [
            "a\u{1b}[31mb",
            "[collect] notify_url",
            "[collect.kinds] encryptd",
            "directories[0] key",
            "[search]",
            "[alerts]",
            "[alerts] heartbeat_url",
        ]
    );
    let (text, _) = printed(found);
    assert!(
        text.contains("removed keys: a\\u{001b}[31mb, [collect] notify_url, "),
        "{text}"
    );
    assert!(text.contains("did you mean `encrypted`?"), "{text}");
    assert!(text.contains("[search] is read from v0.9"), "{text}");
    assert!(
        !text.contains('\u{1b}') && !text.contains("token"),
        "{text}"
    );
}

/// Property: a file that writes every key of the release changes nothing, and a file that cannot be read says so with
/// the reason, on its own line and in the document, and takes no line of the plan away. Source of truth:
/// docs/spec/cli.md#migrate; the values of `SET`, one for each key.
#[test]
fn config_line_none() {
    let tables = super::keys::tables();
    let found = changes("none", &toml(&SET), "0.2.0", &adding(&tables));
    let (text, _) = printed(found);
    let line = "config  new keys: none · removed keys: none\n";
    assert!(text.starts_with(line), "{text}");

    let missing = write("gone", "").with_file_name("no-such-file.toml");
    let bad = write("bad", "[collect]\nsince = \n");
    let bytes = write("bytes", "");
    std::fs::write(&bytes, [0xff, 0xfe]).unwrap();
    for (path, why) in [
        (&missing, "no configuration file at "),
        (&bad, "line 2: "),
        (&bytes, "cannot read "),
    ] {
        let found = of(path, Date::today(), "0.2.0", &adding(&["identity"]));
        let reason = found.not_read.clone().unwrap();
        assert!(reason.starts_with(why), "{reason}");
        let (text, doc) = printed(found);
        assert_eq!(
            text,
            format!(
                "config  not read\n  {reason}\n\
                 ok nothing to apply · schema clickhouse 0001 · postgres 0001\n"
            )
        );
        assert_eq!(doc["config"]["new_keys"], json!([]));
        assert_eq!(doc["config"]["removed_keys"], json!([]));
    }
}
