//! The one CSV form of a list of a document (docs/spec/api.md#res-stats, "As a file, and against another period"), for
//! the CLI and for HTTP: a header, then one row per item, each line ended by CR LF (RFC 4180).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::doc::{By, KindGroup, schema_of};

/// A text cell: always in double quotes, its quotes doubled (RFC 4180), as ClickHouse writes a String in CSV. A bare
/// cell is not its text to every reader: ClickHouse and PostgreSQL read an empty bare cell as NULL, and ClickHouse
/// drops the spaces at the ends of a bare cell; a quoted cell is read as written. A text that starts with `=`, `+`,
/// `-`, `@`, a tab or a carriage return gets a leading `'` inside the quotes, so a spreadsheet never reads it as a
/// formula (docs/spec/security.md#output).
// Not a parser: it writes the cell and reads nothing out of it.
pub fn text(text: &str) -> String {
    let guard = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", text.replace('"', "\"\""))
}

/// The first line of a file whose rows have the fields `names`.
pub fn header(names: &[String]) -> String {
    line(names.iter().map(|name| text(name)))
}

/// The line of `row`, a JSON object with these fields.
pub fn row(names: &[String], row: &str) -> serde_json::Result<String> {
    let row: Value = serde_json::from_str(row)?;
    Ok(line(names.iter().map(|name| cell(&row[name.as_str()]))))
}

/// The columns of the items of a document: each field in the order of the item, one of an object by its path. They come
/// from the type, so an object that is `null` in every item of a page has its columns too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Items(Vec<Vec<String>>);

impl Items {
    /// The columns of `items` of `D`; `first` is the first page of the file. A field that a request asks for, which its
    /// document leaves out otherwise, is a column when an item of `first` has it; the keys of `by`, behind the period of
    /// the item, and those of `compare` are columns with no item too.
    pub fn of<D: JsonSchema + Serialize>(first: &D) -> Result<Items, serde_json::Error> {
        let schema = schema_of::<D>().to_value();
        let page = serde_json::to_value(first)?;
        let mut columns = Vec::new();
        if let Some(item) = resolved(&schema, &schema["properties"]["items"]).get("items") {
            let by = By::deserialize(&page["params"]["by"]);
            let group = by.map_or(&[][..], KindGroup::keys);
            let is_compared = page["params"]["compare"].is_string();
            let asked = if is_compared { &COMPARED[..] } else { &[] };
            let first = (&*items(&page), group, asked);
            fields(&schema, item, first, &mut Vec::new(), &mut columns);
        }
        Ok(Items(columns))
    }

    pub fn header(&self) -> String {
        line(self.0.iter().map(|path| text(&path.join("."))))
    }

    /// One line per item of `page`, and how many. A number and a boolean are as in JSON, `null` is an empty cell, and a list is its
    /// JSON text.
    pub fn rows<D: Serialize>(&self, page: &D) -> Result<(String, usize), serde_json::Error> {
        let page = serde_json::to_value(page)?;
        let row = |item: &&Value| line(self.0.iter().map(|path| cell(at(item, path))));
        let items = items(&page);
        Ok((items.iter().map(row).collect(), items.len()))
    }
}

fn line(cells: impl Iterator<Item = String>) -> String {
    cells.collect::<Vec<String>>().join(",") + "\r\n"
}

fn items(page: &Value) -> Vec<&Value> {
    page["items"].as_array().into_iter().flatten().collect()
}

/// The value of `item` at `path`; `Null` where an object on the way is `null`.
fn at<'v>(item: &'v Value, path: &[String]) -> &'v Value {
    path.iter().fold(item, |value, key| &value[key.as_str()])
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::String(string) => text(string),
        Value::Array(_) | Value::Object(_) => text(&value.to_string()),
    }
}

/// `schema` without its references and its `null`.
fn resolved<'s>(root: &'s Value, schema: &'s Value) -> &'s Value {
    if let Some(target) = schema["$ref"].as_str().and_then(|r| r.strip_prefix('#')) {
        return root
            .pointer(target)
            .map_or(schema, |found| resolved(root, found));
    }
    let mut forms = schema["anyOf"].as_array().into_iter().flatten();
    let value = forms.find(|form| form["type"] != "null");
    value.map_or(schema, |form| resolved(root, form))
}

/// The keys of an item that say its period: the first ones of the type.
const PERIOD: [&str; 3] = ["start", "month", "as_of"];

/// The keys that `compare` gives an item.
const COMPARED: [&str; 3] = ["compared", "change", "coverage_changed"];

/// Adds the columns of `schema` at `path`: `required` of a document has every field that is always written, in the order
/// of the type. `group`: the keys that `by` gives an item; `asked`: the last ones, which each item has too.
fn fields(
    root: &Value,
    schema: &Value,
    (first, group, asked): (&[&Value], &[&str], &[&str]),
    path: &mut Vec<String>,
    columns: &mut Vec<Vec<String>>,
) {
    let schema = resolved(root, schema);
    let Some(properties) = schema["properties"].as_object() else {
        columns.push(path.clone());
        return;
    };
    let always = schema["required"].as_array().into_iter().flatten();
    let always: Vec<&str> = always.filter_map(Value::as_str).collect();
    // `compared` is null when there is no other item: what was asked for is in the item itself
    let of: &[String] = if *path == [COMPARED[0]] { &[] } else { path };
    let is_there = |key: &&str| {
        let has = |object: &Map<String, Value>| object.contains_key(*key);
        !always.contains(key)
            && !group.contains(key)
            && !asked.contains(key)
            && first.iter().any(|i| at(i, of).as_object().is_some_and(has))
    };
    let there = properties.keys().map(String::as_str).filter(is_there);
    // `properties` are in no order of their own
    let last: Vec<&str> = there.chain(asked.iter().copied()).collect();
    let period = always.iter().take_while(|key| PERIOD.contains(key)).count();
    let (period, numbers) = always.split_at(period);
    for key in period.iter().chain(group).chain(numbers).chain(&last) {
        path.push((*key).to_owned());
        fields(root, &properties[*key], (first, &[], &[]), path, columns);
        path.pop();
    }
}
