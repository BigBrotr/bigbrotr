//! The SQL files of the jobs, `crates/jobs/sql/<name>.sql` (docs/spec/code.md#dependency-rules, rule 7: never inline
//! in Rust).
//!
//! A file holds one statement, with no `;`. Its values are the query parameters of ClickHouse, `{d:UInt16}`: the
//! engine parses each value by its type, so no value can change the statement, and `system.query_log` shows the text
//! with the values in place. A part that only some callers want, as the key filter that the day job has and a rebuild
//! leaves out (docs/spec/statistics.md#rebuild), is a `Bool` parameter in the one file, `({every:Bool} OR (created_at,
//! id) IN (…))`: with `true` the engine never reads the subquery, with `false` it uses the key (measured, 26.8.59.11).

use crate::Error;

/// Each file of `sql/` with its name, in the order of the names (`build.rs`).
const FILES: &[(&str, &str)] = include!(concat!(env!("OUT_DIR"), "/sql.rs"));

/// The text of `crates/jobs/sql/<name>.sql`.
pub fn load(name: &str) -> Result<&'static str, Error> {
    FILES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, text)| *text)
        .ok_or_else(|| Error::NoSql {
            name: name.to_owned(),
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;

    use super::{FILES, load};

    // Property: every file of `sql/` loads by its name with its own bytes and nothing else is in the list; a name with
    // no file, a path and an empty name are errors that give the name. Source of truth: the folder, read here.
    #[test]
    fn load_reads_each_file() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("sql");
        let mut names = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            assert_eq!(
                load(&name).unwrap(),
                std::fs::read_to_string(&path).unwrap()
            );
            names.push(name);
        }
        names.sort();
        assert_eq!(FILES.iter().map(|(n, _)| *n).collect::<Vec<_>>(), names);
        for bad in ["", "count_rows.sql", "../sql/count_rows", "no_such_file"] {
            let e = load(bad).unwrap_err().to_string();
            assert!(e.contains(&format!("{bad:?}")), "{e}");
        }
    }

    // Property: a file is one statement: no `;` outside a comment, which would end the text before the format that the
    // client reads by. Source of truth: the rule at the top of this module.
    #[test]
    fn a_file_is_one_statement() {
        for (name, text) in FILES {
            for line in text.lines() {
                let code = line.split("--").next().unwrap();
                assert!(!code.contains(';'), "{name}: {line}");
            }
        }
    }
}
