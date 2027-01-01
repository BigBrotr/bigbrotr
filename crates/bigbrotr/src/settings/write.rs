//! bigbrotr.toml as `init` writes it: every setting that people need, with its help above it. One at its default stands
//! behind a `#`, so a later release can give it a better one.

use super::table::TABLES;
use super::{APPLY, Settings};
use crate::render::screen::words;

/// The width of a line of help.
const COLUMNS: usize = 98;

/// The text of `settings`. Those of `always` stand without a `#` also at their default, and every other one that a person
/// chose.
pub(crate) fn file(settings: &Settings, always: &[&str]) -> String {
    let mut text = format!(
        "# The settings of this BigBrotr. After a change: ./{APPLY}\n\
         # A line behind a # shows the default: take the # away to change it.\n\
         # There are some more that few people need: ./bigbrotr settings --all\n"
    );
    for table in TABLES {
        let is_set =
            |path: &str, value: &str, default: &str| value != default || always.contains(&path);
        let rows: Vec<String> = table
            .rows
            .iter()
            .filter_map(|row| {
                let (value, path) = ((row.write)(settings), row.path());
                let is_set = is_set(&path, &value, &row.default());
                if row.is_rare && !is_set {
                    return None;
                }
                let help = words(&row.short(), COLUMNS);
                let help: String = help.iter().map(|line| format!("# {line}\n")).collect();
                let mark = if is_set { "" } else { "# " };
                Some(format!("\n{help}{mark}{} = {value}\n", row.name))
            })
            .collect();
        if !rows.is_empty() {
            text.push_str(&format!(
                "\n\n# {}\n[{}]\n{}",
                table.about,
                table.name,
                rows.concat()
            ));
        }
    }
    text
}
