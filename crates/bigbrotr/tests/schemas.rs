//! Property: each committed schema of a settled document, in any crate of the workspace, is what `bigbrotr schema
//! json` prints, and the printed schema only adds keys to it (docs/spec/cli.md#json-contract,
//! docs/spec/code.md#migrations). Source of truth: the committed files `crates/*/schemas/<name>-<major>.json`; the
//! planted copy is built from one of them, not from the check.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use bigbrotr_core::doc::removed_or_retyped;
use serde_json::Value;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every committed schema of `dirs`: (file name, parsed text).
fn committed(dirs: &[PathBuf]) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for dir in dirs {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            out.push((
                name,
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The `schemas/` folder of each crate that has one.
fn schema_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(workspace().join("crates"))
        .unwrap()
        .map(|e| e.unwrap().path().join("schemas"))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn schema_json(name: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "json"])
        .args(name)
        .output()
        .unwrap()
}

/// What `bigbrotr schema json` prints for the file `<name>-<major>.json`.
fn printed(file: &str) -> Value {
    let name = file.rsplit_once('-').unwrap().0;
    let out = schema_json(&[name]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{file}: no document type prints this name"
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The keys that the printed schemas remove or retype, per committed file.
fn broken(files: &[(String, Value)]) -> Vec<String> {
    files
        .iter()
        .flat_map(|(file, schema)| {
            removed_or_retyped(schema, &printed(file))
                .into_iter()
                .map(move |k| format!("{file}: {k}"))
        })
        .collect()
}

#[test]
fn frozen_documents_are_additive() {
    let files = committed(&schema_dirs());
    assert!(
        files.iter().any(|(f, _)| f == "status-1.json"),
        "status-1.json is settled from v0.2"
    );
    assert_eq!(broken(&files), Vec::<String>::new());

    // A committed schema with a key that the printed one lacks: the check fails and names the key.
    let (file, mut schema) = files
        .into_iter()
        .find(|(f, _)| f == "status-1.json")
        .unwrap();
    schema["properties"]
        .as_object_mut()
        .unwrap()
        .insert("planted_key".into(), serde_json::json!({"type": "string"}));
    let found = broken(&[(file, schema)]);
    assert_eq!(found, ["status-1.json: planted_key: removed (was string)"]);
}

/// The open box of #1052: the committed file equals the schema that `bigbrotr schema json status` prints.
#[test]
fn committed_equals_printed() {
    for (file, schema) in committed(&schema_dirs()) {
        assert!(
            schema == printed(&file),
            "{file} differs from what bigbrotr schema json prints"
        );
    }
}

#[path = "common/schema.rs"]
mod checker;

mod schema {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt::Write as _;
    use std::path::Path;
    use std::process::Command;

    use serde_json::Value;

    use super::{checker, committed, printed, schema_dirs, schema_json, workspace};

    /// Property: `schema json` with no name prints the name of every document, one per line and each once, and each
    /// of them is a name that `schema json` takes; a name that no document has, an earlier name among them, and the
    /// words of a name one by one exit 2 with nothing on stdout. The schema of each has the format of the document as its
    /// `$id`. Source of truth: the names of the committed schemas,
    /// docs/spec/api.md#documents (`backups` and `keys` in place of `backup.list` and `key.show`) and
    /// docs/spec/cli.md#short-commands ("no second spelling").
    #[test]
    fn json_lists_every_name() {
        let out = schema_json(&[]);
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        let names: Vec<&str> = text.lines().collect();
        let once: BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(once.len(), names.len(), "{names:?}");
        for (file, _) in committed(&schema_dirs()) {
            let name = file.rsplit_once('-').unwrap().0;
            assert!(once.contains(name), "{name} is not in {names:?}");
        }
        for name in ["backups", "keys", "key.new", "backup.run", "problem"] {
            assert!(once.contains(name), "{name} is not in {names:?}");
        }
        for name in names {
            let schema = printed(&format!("{name}-1.json"));
            assert_eq!(schema["$id"], format!("bigbrotr.{name}/1"));
            assert!(schema["$schema"].is_string(), "{name}");
        }
        for bad in [
            &["nosuch"][..],
            &["backup.list"],
            &["key.show"],
            &[""],
            &["backups/1"],
            &["key", "new"],
        ] {
            let out = schema_json(bad);
            assert_eq!(out.status.code(), Some(2), "{bad:?}");
            assert!(out.stdout.is_empty(), "{bad:?}");
        }
    }

    /// Shows each schema of `node` to `see`, with a path that names it: a property is `<type>.<name>`.
    fn each_schema(node: &Value, at: &str, see: &mut dyn FnMut(&str, &Value, bool)) {
        let Some(object) = node.as_object() else {
            let parts = node.as_array().into_iter().flatten();
            return parts.for_each(|part| each_schema(part, at, see));
        };
        for (key, part) in object {
            let named = part.as_object().into_iter().flatten();
            match key.as_str() {
                "properties" => named.for_each(|(name, property)| {
                    let at = format!("{at}.{name}");
                    see(&at, property, true);
                    each_schema(property, &at, see);
                }),
                "$defs" | "schemas" => named.for_each(|(name, part)| {
                    see(name, part, false);
                    each_schema(part, name, see);
                }),
                "const" | "enum" | "example" | "examples" => {}
                _ => {
                    see(at, part, false);
                    each_schema(part, at, see);
                }
            }
        }
    }

    /// Each schema that `bigbrotr schema json` prints, by its name, and that of the API.
    fn all_printed() -> Vec<(String, Value)> {
        let names = String::from_utf8(schema_json(&[]).stdout).unwrap();
        let schema = |name: &str| (name.to_owned(), printed(&format!("{name}-1.json")));
        let mut all: Vec<_> = names.lines().map(schema).collect();
        all.push(("openapi".to_owned(), json(&["schema", "openapi"])));
        all
    }

    fn is_text(value: &Value) -> bool {
        value.as_str().is_some_and(|text| !text.trim().is_empty())
    }

    /// Property: no property of a document and no parameter of a route lacks a title or a description, and no
    /// description names a file of the repository, a release of the past or an issue. Source of truth: the printed
    /// schemas, read here key by key (docs/spec/api.md#openapi).
    #[test]
    fn every_field_has_title_and_description() {
        let (mut bare, mut inward, mut fields) = (BTreeSet::new(), BTreeSet::new(), 0);
        for (document, schema) in all_printed() {
            each_schema(&schema, &document, &mut |at, part, is_property| {
                if is_property {
                    fields += 1;
                    if !(is_text(&part["title"]) && is_text(&part["description"])) {
                        bare.insert(at.to_owned());
                    }
                }
                let text = part["description"].as_str().unwrap_or_default();
                let inside = ["docs/spec", ".md#", ".rs", "crate::", "[`", " v0."];
                if inside.iter().any(|word| text.contains(word)) {
                    inward.insert(format!("{at}: {text}"));
                }
            });
            for (path, methods) in schema["paths"].as_object().into_iter().flatten() {
                for (method, operation) in methods.as_object().unwrap() {
                    for p in operation["parameters"].as_array().into_iter().flatten() {
                        fields += 1;
                        if !(is_text(&p["description"]) && is_text(&p["schema"]["title"])) {
                            bare.insert(format!("{method} {path} {}", p["name"]));
                        }
                    }
                }
            }
        }
        assert!(fields > 1_000, "{fields}");
        assert_eq!(bare, BTreeSet::new(), "no title or no description");
        assert_eq!(inward, BTreeSet::new(), "a description for the repository");
    }

    /// The values of an enumeration of more than one value; a single one is a constant.
    fn list_of(schema: &Value) -> Option<Vec<&Value>> {
        let plain = schema["enum"].as_array().into_iter().flatten();
        let branches = schema["oneOf"].as_array().into_iter().flatten();
        let told = branches.flat_map(|b| {
            let listed = b["enum"].as_array().into_iter().flatten();
            listed.chain(b.get("const"))
        });
        let values: Vec<&Value> = plain.chain(told).collect();
        (values.len() > 1).then_some(values)
    }

    /// Property: each enumeration of each schema says whether a release may add a value to it, and the storage levels,
    /// the presence words and the methods are closed. Source of truth: docs/spec/README.md#closed-lists.
    #[test]
    fn lists_say_open_or_closed() {
        let (mut silent, mut said) = (BTreeSet::new(), BTreeMap::new());
        for (document, schema) in all_printed() {
            if document == "openapi" {
                continue;
            }
            each_schema(&schema, &document, &mut |at, part, _| {
                let Some(values) = list_of(part) else { return };
                let text = part["description"].as_str().unwrap_or_default();
                let word = ["A closed list.", "An open list."];
                match word.iter().find(|w| text.contains(**w)) {
                    Some(word) => {
                        let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
                        said.insert(values.join(" "), *word);
                    }
                    None => {
                        silent.insert(at.to_owned());
                    }
                }
            });
        }
        assert_eq!(silent, BTreeSet::new());
        for closed in [
            r#""full" "lean" "meta""#,
            r#""served" "announced" "absent" "unknown""#,
            r#""live" "req" "neg" "import""#,
        ] {
            assert_eq!(
                said.get(closed),
                Some(&"A closed list."),
                "{closed}: {said:?}"
            );
        }
    }

    /// Runs `bigbrotr` with `args`: the exit code, stdout and stderr.
    fn run(args: &[&str]) -> (Option<i32>, String, String) {
        let bin = env!("CARGO_BIN_EXE_bigbrotr");
        let out = Command::new(bin).args(args).output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (out.status.code(), text(out.stdout), text(out.stderr))
    }

    fn json(args: &[&str]) -> Value {
        let (code, stdout, stderr) = run(args);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
        serde_json::from_str(&stdout).unwrap()
    }

    /// The cells of each table row of a Markdown text; `\|` is a `|` inside a cell.
    fn cells(text: &str) -> Vec<Vec<String>> {
        let row = |line: &str| {
            let line = line.replace("\\|", "\u{1}");
            let cells = line.trim().trim_matches('|').split('|');
            cells
                .map(|c| c.trim().replace('\u{1}', "|"))
                .collect::<Vec<_>>()
        };
        let rule = |l: &&str| l.starts_with('|') && !l.starts_with("|---");
        text.lines().filter(rule).map(row).collect()
    }

    fn spec(file: &str) -> String {
        std::fs::read_to_string(workspace().join("docs/spec").join(file)).unwrap()
    }

    /// The part of `text` between the anchor `from` and the anchor `to`.
    fn part<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
        let anchor = |name: &str| format!("<a id=\"{name}\"></a>");
        let (_, rest) = text.split_once(&anchor(from)).unwrap();
        rest.split_once(&anchor(to)).unwrap().0
    }

    /// The keys that the tables of docs/spec/config.md describe, each as (table, name) with its column "Type" without
    /// the mark of a start value, in every release. `[collect.kinds]` is a row of `[collect]`.
    fn keys_of_the_spec() -> BTreeMap<(String, String), String> {
        let text = spec("config.md");
        let mut keys = BTreeMap::new();
        let mut lines = text.lines();
        let mut table = "";
        while let Some(line) = lines.next() {
            if let Some(name) = line.strip_prefix("## [").and_then(|l| l.strip_suffix(']')) {
                table = name;
            }
            // The keys of a sub-table follow a line that names it, `[census.publish]`.
            if let Some((name, _)) = line
                .strip_prefix("**`[")
                .or_else(|| line.strip_prefix("`["))
                .and_then(|l| l.split_once("]`"))
            {
                table = name;
            }
            if !line.starts_with("| Key | Type | Meaning |") {
                continue;
            }
            let rows: Vec<&str> = lines
                .by_ref()
                .skip(1)
                .take_while(|l| l.starts_with('|'))
                .collect();
            for row in cells(&rows.join("\n")) {
                let name = row[0].trim_matches('`').to_owned();
                let kind = row[1].replace(" (start value)", "");
                assert_eq!(keys.insert((table.to_owned(), name), kind), None, "{row:?}");
            }
        }
        keys
    }

    /// The defaults of docs/spec/config.md#defaults: the first code of the cell, `None` for `unset` and for the key
    /// that a file must set.
    fn defaults_of_the_spec() -> BTreeMap<(String, String), Option<String>> {
        let text = spec("config.md");
        let mut defaults = BTreeMap::new();
        for row in cells(part(&text, "defaults", "init-rule")) {
            // `[census] geo_database`, `asn_database`: the second one is of the same table.
            let mut table = String::new();
            for code in row[0].split('`').skip(1).step_by(2) {
                let name = match code.strip_prefix('[').and_then(|c| c.split_once("] ")) {
                    Some((of, name)) => {
                        of.clone_into(&mut table);
                        name
                    }
                    None => code,
                };
                let first = || row[1].split('`').nth(1).map(str::to_owned);
                let none = row[1].starts_with("unset") || row[1].contains("(required)");
                let default = if none { None } else { first() };
                defaults.insert((table.clone(), name.to_owned()), default);
            }
        }
        defaults
    }

    /// Property: `schema config` has one row for each key that the parser of this build takes, and none for a key that
    /// it refuses; a row has the type, the unit and the default of its key, and the text has the rows of the document.
    /// Source of truth: the parser itself, asked by one file that writes every key of docs/spec/config.md; the column
    /// "Type" of its tables and its table of defaults; the units, by hand from the meaning of each quantity.
    #[test]
    fn config_lists_every_key() {
        let doc = json(&["--json", "schema", "config"]);
        let rows = doc["keys"].as_array().unwrap();
        let text = |row: &Value, key: &str| row[key].as_str().unwrap().to_owned();
        let key = |row: &Value| (text(row, "table"), text(row, "name"));
        let listed: BTreeSet<_> = rows.iter().map(key).collect();
        assert_eq!(listed.len(), rows.len(), "a key twice");

        // Every key of every release in one file, with a value that no key takes: what the parser says of a key that it
        // does not read is another error than what it says of a wrong value.
        let spec_keys = keys_of_the_spec();
        assert!(spec_keys.len() > 35, "{spec_keys:?}");
        let mut tables: BTreeMap<&str, String> = BTreeMap::new();
        for (table, name) in spec_keys.keys().filter(|(_, n)| !n.starts_with('[')) {
            let lines = tables.entry(table).or_default();
            writeln!(lines, "{name} = -1").unwrap();
        }
        let kinds = [
            "\"7\"",
            "\"30000-30099\"",
            "encrypted",
            "regular",
            "replaceable",
            "addressable",
            "ephemeral",
        ];
        tables.insert(
            "collect.kinds",
            kinds.map(|k| format!("{k} = -1\n")).concat(),
        );
        let file: String = tables
            .iter()
            .map(|(table, lines)| format!("[{table}]\n{lines}"))
            .collect();
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("schema-config-every-key.toml");
        std::fs::write(&path, &file).unwrap();
        let (code, stdout, stderr) = run(&["--json", "config", "check", path.to_str().unwrap()]);
        assert_eq!(code, Some(2), "{stderr}");
        let check: Value = serde_json::from_str(&stdout).unwrap();
        let lines: Vec<&str> = file.lines().collect();
        let mut refused = BTreeSet::new();
        for e in check["errors"].as_array().unwrap() {
            if !["unknown-key", "later-release", "ephemeral-class"]
                .contains(&e["rule"].as_str().unwrap())
            {
                continue;
            }
            let at = usize::try_from(e["line"].as_u64().unwrap()).unwrap() - 1;
            let header = |l: &&&str| l.starts_with('[');
            let table = lines[..=at].iter().rev().find(header).unwrap();
            let table = table.trim_matches(['[', ']']).to_owned();
            refused.insert((
                table,
                lines[at].split_once(" = ").map(|(n, _)| n.to_owned()),
            ));
        }
        let written = tables.iter().flat_map(|(table, lines)| {
            let name = |l: &str| l.split_once(" = ").unwrap().0.to_owned();
            lines.lines().map(move |l| ((*table).to_owned(), name(l)))
        });
        let taken: BTreeSet<_> = written
            .filter(|(table, name)| {
                // A table of a later release is refused whole, at its header.
                !refused.contains(&(table.clone(), None))
                    && !refused.contains(&(table.clone(), Some(name.clone())))
            })
            .map(|(table, name)| {
                let name = match name.as_str() {
                    "\"7\"" => "\"<kind>\"".to_owned(),
                    "\"30000-30099\"" => "\"<first>-<last>\"".to_owned(),
                    _ => name,
                };
                (table, name)
            })
            .collect();
        assert!(taken.len() > 30 && refused.len() > 1, "{refused:?}");
        assert_eq!(listed, taken);

        let units = BTreeMap::from([
            ("since", "days, months or years"),
            ("keep", "months, years or bytes"),
            ("max_event_size", "bytes"),
            ("memory", "bytes"),
            ("connections", "sockets"),
            ("disk_free_min", "bytes or percent"),
            ("bandwidth", "bytes per second"),
            ("transfer_per_month", "bytes per month"),
            ("new_connections_per_second", "connections per second"),
            ("geohash_precision", "characters"),
        ]);
        let defaults = defaults_of_the_spec();
        for row in rows {
            let (table, name) = key(row);
            // A rule of `[collect.kinds]` has a level, as `default`.
            let of = match table.as_str() {
                "collect.kinds" => ("collect".to_owned(), "default".to_owned()),
                _ => (table.clone(), name.clone()),
            };
            assert_eq!(text(row, "type"), spec_keys[&of], "[{table}] {name}");
            assert_eq!(
                row["unit"].as_str(),
                units.get(name.as_str()).copied(),
                "{name}"
            );
            let default = row["default"].as_str().filter(|d| *d != "\"\"");
            let spec = defaults.get(&(table.clone(), name.clone()));
            if table != "collect.kinds" || name == "encrypted" {
                let spec = spec.unwrap_or_else(|| panic!("no default of [{table}] {name}"));
                assert_eq!(default, spec.as_deref().filter(|d| *d != "\"\""), "{name}");
            } else {
                assert_eq!((default, spec), (None, None), "{name}");
            }
            assert_eq!(row["required"], name == "memory", "{name}");
        }

        let (code, stdout, _) = run(&["schema", "config"]);
        assert_eq!(code, Some(0));
        let heads = stdout.lines().filter(|l| l.starts_with("## ["));
        let tables: BTreeSet<&String> = listed.iter().map(|(table, _)| table).collect();
        assert_eq!(
            heads.count(),
            tables.len(),
            "one table per table of the file"
        );
        let shown = cells(&stdout);
        let shown = shown.iter().filter(|c| c[0] != "Key").map(|c| c.to_vec());
        let want = rows.iter().map(|row| {
            let default = match row["default"].as_str() {
                Some(d) => format!("`{d}`"),
                None if row["required"] == true => "required".into(),
                None => "unset".into(),
            };
            let restarts = row["restarts"].as_array().unwrap();
            let restarts: Vec<&str> = restarts.iter().map(|r| r.as_str().unwrap()).collect();
            let or_dash = |s: &str| if s.is_empty() { "-" } else { s }.to_owned();
            vec![
                format!("`{}`", text(row, "name")),
                text(row, "type"),
                or_dash(row["unit"].as_str().unwrap_or_default()),
                default,
                text(row, "release"),
                or_dash(&restarts.join(", ")),
            ]
        });
        assert_eq!(shown.collect::<Vec<_>>(), want.collect::<Vec<_>>());
    }

    /// Property: `schema alerts` has one row for each alert and each warning of the specification that this build
    /// evaluates, with the severity, what it says and the fix of the row, a condition, and the page of the rule; a
    /// warning posts nothing; the text has the rows of the document. Source of truth: the two tables of
    /// docs/spec/flow.md#alerts, read from the text, without the rules that their issues build: `DerivedLag` (v0.4),
    /// `CollectionPaused` (v0.3), `TextIndexStopped` (v0.9).
    #[test]
    fn alerts_lists_every_rule() {
        let doc = json(&["--json", "schema", "alerts"]);
        let rules = doc["rules"].as_array().unwrap();
        let flow = spec("flow.md");
        let want: BTreeMap<String, Vec<String>> = cells(part(&flow, "alerts", "status"))
            .into_iter()
            .filter(|row| row[0].starts_with('`'))
            .map(|row| (row[0].trim_matches('`').to_owned(), row))
            .filter(|(name, _)| {
                !["DerivedLag", "CollectionPaused", "TextIndexStopped"].contains(&name.as_str())
            })
            .collect();
        let text = |rule: &Value, key: &str| rule[key].as_str().unwrap().to_owned();
        let names: BTreeSet<String> = rules.iter().map(|r| text(r, "name")).collect();
        assert_eq!(names.len(), rules.len(), "a rule twice");
        assert_eq!(names, want.keys().cloned().collect());
        for rule in rules {
            let row = &want[&text(rule, "name")];
            let alert = row.len() == 5;
            let severity = if alert {
                row[1].trim_matches('`')
            } else {
                "warn"
            };
            assert_eq!(text(rule, "severity"), severity, "{row:?}");
            assert_eq!(rule["notifies"], alert, "{row:?}");
            assert_eq!(text(rule, "says"), row[row.len() - 2]);
            assert_eq!(text(rule, "fix"), row[row.len() - 1]);
            assert!(!text(rule, "condition").is_empty(), "{row:?}");
            let page = text(rule, "doc");
            assert!(page.starts_with("https://bigbrotr.com/docs/"), "{page}");
        }
        let (code, stdout, _) = run(&["schema", "alerts"]);
        assert_eq!(code, Some(0));
        let shown = cells(&stdout);
        let shown = shown.iter().filter(|c| c[0] != "Name").map(|c| c.to_vec());
        let want = rules.iter().map(|rule| {
            let keys = ["severity", "condition", "says", "fix", "doc"];
            let mut row = vec![format!("`{}`", text(rule, "name"))];
            row.extend(keys.map(|key| text(rule, key)));
            row
        });
        assert_eq!(shown.collect::<Vec<_>>(), want.collect::<Vec<_>>());
    }

    /// Property: `schema config --json` and `schema alerts --json` print a document that is valid under the schema that
    /// `schema json` prints for its name, `format` first, then `ok`. Source of truth: docs/spec/cli.md#json-contract
    /// and docs/spec/api.md#documents (the two names).
    #[test]
    fn references_as_documents() {
        for (reference, name) in [("config", "config_keys"), ("alerts", "alert_rules")] {
            let (code, stdout, _) = run(&["schema", reference, "--json"]);
            assert_eq!(code, Some(0));
            let head = format!("{{\"format\":\"bigbrotr.{name}/1\",\"ok\":true,");
            assert!(stdout.starts_with(&head), "{stdout}");
            assert_eq!(stdout.lines().count(), 1);
            let schema: Value = serde_json::from_slice(&schema_json(&[name]).stdout).unwrap();
            let doc: Value = serde_json::from_str(&stdout).unwrap();
            let mut errors = Vec::new();
            checker::validate(&schema, &schema, &doc, "$", &mut errors);
            assert_eq!(errors, Vec::<String>::new());
        }
    }

    /// Property: a word that is no reference exits 2, prints nothing on stdout and names the six references on stderr.
    /// Source of truth: the row of `schema` in docs/spec/cli.md#command-tree.
    #[test]
    fn unknown_reference_exits_2() {
        let (code, stdout, stderr) = run(&["schema", "nope"]);
        assert_eq!((code, stdout.as_str()), (Some(2), ""));
        let six = "json, metrics, docs, config, alerts, openapi";
        assert!(stderr.contains(six), "{stderr}");
    }

    /// Property: `schema json` takes one name, with dots. The words of a name one by one exit 2 and get the command with
    /// the dotted name; words that are no name get the command that lists the names, and an unknown name gets the
    /// names. Source of truth: docs/spec/cli.md#short-commands ("no second spelling").
    #[test]
    fn json_takes_one_document_name() {
        let out = schema_json(&["config.check"]);
        assert_eq!(out.status.code(), Some(0));
        let schema: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(schema.to_string().contains("bigbrotr.config.check/1"));
        for (words, command) in [
            (
                &["config", "check"][..],
                "  bigbrotr schema json config.check\n",
            ),
            (&["stats", "relay"], "  bigbrotr schema json stats.relay\n"),
            (&["config", "nope"], "  bigbrotr schema json\n"),
        ] {
            let (code, stdout, stderr) = run(&[&["schema", "json"], words].concat());
            assert_eq!((code, stdout.as_str()), (Some(2), ""), "{words:?}");
            assert!(stderr.ends_with(command), "{words:?}: {stderr}");
        }
        let (code, _, stderr) = run(&["schema", "json", "nosuch"]);
        assert_eq!(code, Some(2));
        let (_, names, _) = run(&["schema", "json"]);
        let words: BTreeSet<&str> = stderr.split([' ', ',', '\n']).collect();
        for name in names.lines() {
            assert!(words.contains(name), "{name} is not in {stderr}");
        }
        assert!(stderr.lines().all(|l| l.chars().count() <= 80), "{stderr}");
    }
}

/// Every reference of `schema` to a type beside a document, collected into `named`, and as `schema json` writes it.
fn as_printed(schema: &mut Value, named: &mut Vec<String>) {
    match schema {
        Value::Object(object) => {
            for (key, value) in object {
                match value
                    .as_str()
                    .and_then(|at| at.strip_prefix("#/components/schemas/"))
                {
                    Some(name) if key == "$ref" => {
                        named.push(name.to_owned());
                        *value = format!("#/$defs/{name}").into();
                    }
                    _ => as_printed(value, named),
                }
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|v| as_printed(v, named)),
        _ => {}
    }
}

/// Property: the schema of each document of the HTTP API is one thing on both surfaces: the component of the name in
/// `schema openapi`, with the types that it refers to put back beside it, is what `schema json` of that name prints, and
/// each answer of a route names such a component. Source of truth: the two commands, each against the other
/// (docs/spec/api.md#openapi, docs/spec/cli.md#json-contract).
#[test]
fn openapi_schemas_equal_cli() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "openapi"])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let openapi: Value = serde_json::from_slice(&out.stdout).unwrap();
    let components = openapi["components"]["schemas"].as_object().unwrap();
    // A type of a document is in capitals, a document is not.
    let is_document = |name: &&String| name.starts_with(|c: char| c.is_ascii_lowercase());
    let documents: Vec<&String> = components.keys().filter(is_document).collect();
    for methods in openapi["paths"].as_object().unwrap().values() {
        for operation in methods.as_object().unwrap().values() {
            let answer = &operation["responses"]["200"]["content"]["application/json"]["schema"];
            let name = answer["$ref"].as_str().unwrap();
            let name = name.strip_prefix("#/components/schemas/").unwrap();
            assert!(documents.iter().any(|d| *d == name), "{name}");
        }
    }
    for name in documents {
        let mut component = components[name].clone();
        let mut named = Vec::new();
        as_printed(&mut component, &mut named);
        let mut beside = serde_json::Map::new();
        while let Some(name) = named.pop() {
            if !beside.contains_key(&name) {
                let mut shared = components[&name].clone();
                as_printed(&mut shared, &mut named);
                beside.insert(name, shared);
            }
        }
        let mut printed = printed(&format!("{name}-1"));
        let printed = printed.as_object_mut().unwrap();
        assert_eq!(printed["$id"], format!("bigbrotr.{name}/1"));
        printed.remove("$id");
        printed.remove("$schema");
        let types = printed.remove("$defs").unwrap_or_default();
        assert_eq!(component, Value::Object(printed.clone()), "{name}");
        assert_eq!(Value::Object(beside), types, "{name}");
    }
}
