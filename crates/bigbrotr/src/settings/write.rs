//! bigbrotr.toml as `init` writes it: every setting that people need, with its help above it. One at its default stands
//! behind a `#`, so a later release can give it a better one.

use std::ops::Range;

use toml::de::DeTable;

use super::table::{Row, TABLES};
use super::value::Item;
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

/// The file `text` with `value` for the setting `row`, in the place where the file has it, or where a person would write
/// it: every other byte stays. A text that is no TOML stays whole: `apply` says so.
pub(crate) fn put(text: &str, row: &Row, value: &str) -> String {
    let Ok(root) = DeTable::parse(text) else {
        return text.to_owned();
    };
    let item = (row.table.split('.')).try_fold(None, |item: Option<&Item<'_>>, name| {
        let table = item.map_or(Some(root.get_ref()), |item| item.get_ref().as_table())?;
        Some(Some(table.get(name)?))
    });
    let table = item.flatten();
    let set = table.and_then(|table| table.get_ref().as_table()?.get(row.name));
    let line = format!("{} = {value}", row.name);
    let mut out = text.to_owned();
    if let Some(item) = set {
        out.replace_range(item.span(), value);
    } else if let Some((header, default)) = places(text, row) {
        match default {
            Some(default) => out.replace_range(default, &line),
            None => out.insert_str(header, &format!("\n{line}")),
        }
    } else if let Some(table) = table {
        // With no header of its own: `table = { … }`, or each key as `table.name`.
        match text[table.span()].starts_with('{') {
            true => out.insert_str(table.span().start + 1, &format!(" {line},")),
            false => out.insert_str(0, &format!("{}.{line}\n", row.table)),
        }
    } else {
        out = format!("{}\n\n[{}]\n{line}\n", text.trim_end(), row.table);
    }
    out
}

/// Where the header of the table of `row` ends in `text`, and the line of the table that shows the default of `row`.
fn places(text: &str, row: &Row) -> Option<(usize, Option<Range<usize>>)> {
    let mut end = 0;
    let mut lines = text.split_inclusive('\n').map(|line| {
        let start = end;
        end += line.len();
        (start..start + line.trim_end().len(), line)
    });
    let header = format!("[{}]", row.table);
    let is_header = |line: &str| line.split('#').next().unwrap_or_default().trim() == header;
    let (head, _) = lines.find(|(_, line)| is_header(line))?;
    let default = format!("# {} = ", row.name);
    let default = lines
        .take_while(|(_, line)| !line.starts_with('['))
        .find(|(_, line)| line.starts_with(&default));
    Some((head.end, default.map(|(at, _)| at)))
}
