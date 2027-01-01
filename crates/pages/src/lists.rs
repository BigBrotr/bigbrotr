//! One list of an answer, alone: as JSON beside the time of the answer, or as a file with one row for each thing. Names
//! and columns come from the type of the answer, so an empty list has its columns too.

use bigbrotr_core::csv;
pub use schemars::JsonSchema;
use schemars::Schema;
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde_json::{Map, Value};

/// The JSON Schema of an answer, for the description of the API.
pub fn schema<T: JsonSchema>() -> Schema {
    let settings = SchemaSettings::draft2020_12().for_serialize();
    settings.into_generator().into_root_schema_for::<T>()
}

/// The lists of an answer, each with the columns of its rows: `cited_by.kinds` with `kind` and `events`. A tag has no
/// columns: it is a list itself. Nor has a row of counts, which has the names of what was counted. A list of numbers or
/// of names has one column, its own name.
pub fn of<T: JsonSchema>() -> Vec<(String, Vec<String>)> {
    let root = schema::<T>().to_value();
    let mut out = Vec::new();
    walk(&root, &root, "", &mut out);
    out
}

/// The list `name` of an answer. Under `blocks.*` each block has a list, and the answer alone knows their names.
pub fn find<T: JsonSchema>(name: &str) -> Option<(String, Vec<String>)> {
    let mut lists = of::<T>().into_iter();
    lists.find_map(|(list, columns)| match list.strip_suffix('*') {
        Some(open) => name.starts_with(open).then(|| (name.to_owned(), columns)),
        None => (list == name).then_some((list, columns)),
    })
}

fn walk(root: &Value, schema: &Value, path: &str, out: &mut Vec<(String, Vec<String>)>) {
    for (name, field) in fields(root, schema) {
        let name = join(path, name);
        // a `List` has its things in `rows`
        let rows = resolved(root, &field["properties"]["rows"]);
        let is_list = !rows["items"].is_null();
        let of = if is_list { rows } else { field };
        let item = resolved(root, &of["items"]);
        if item["properties"].is_object() || item["type"] == "array" {
            let mut names = Vec::new();
            columns(root, item, "", &mut names);
            out.push((name, names));
        } else if item["type"] == "integer" || (is_list && item["type"] == "string") {
            out.push((name.clone(), vec![last(&name).to_owned()]));
        } else {
            let each = resolved(root, &field["additionalProperties"]);
            if each["properties"]["rows"].is_object() {
                out.push((format!("{name}.*"), Vec::new()));
            }
            walk(root, field, &name, out);
        }
    }
}

fn columns(root: &Value, item: &Value, path: &str, out: &mut Vec<String>) {
    for (name, field) in fields(root, item) {
        let name = join(path, name);
        if field["properties"].is_object() {
            columns(root, field, &name, out);
        } else {
            out.push(name);
        }
    }
}

fn last(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

fn join(path: &str, name: &str) -> String {
    [path, name]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

/// The fields of an object, in the order of the type: only `required` has it, and each field of an answer is written.
fn fields<'s>(root: &'s Value, schema: &'s Value) -> impl Iterator<Item = (&'s str, &'s Value)> {
    let names = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    names.map(move |name| (name, resolved(root, &schema["properties"][name])))
}

/// `schema` without its reference and its `null`.
fn resolved<'s>(root: &'s Value, schema: &'s Value) -> &'s Value {
    if let Some(target) = schema["$ref"].as_str().and_then(|to| to.strip_prefix('#')) {
        return root
            .pointer(target)
            .map_or(schema, |found| resolved(root, found));
    }
    let mut forms = schema["anyOf"].as_array().into_iter().flatten();
    let value = forms.find(|form| form["type"] != "null");
    value.map_or(schema, |form| resolved(root, form))
}

/// The value at `cited_by.kinds`; `null` where one on the way is.
fn at<'v>(value: &'v Value, path: &str) -> &'v Value {
    path.split('.').fold(value, |value, name| &value[name])
}

/// The list `name` of `answer` beside its `as_of`.
pub fn json(answer: &impl Serialize, name: &str) -> serde_json::Result<Value> {
    let answer = serde_json::to_value(answer)?;
    let both = ["as_of", name].map(|name| (name.to_owned(), at(&answer, name).clone()));
    Ok(Value::Object(Map::from_iter(both)))
}

/// The rows of a list as JSON.
pub fn rows(list: &Value) -> impl Iterator<Item = &Value> + Clone {
    let rows = list["rows"].as_array().or(list.as_array());
    rows.into_iter().flatten()
}

/// The rows of the list `name` of `answer` under the names of `columns`. A number is as in the JSON, a text stands in
/// quotes, `null` is an empty cell, a list in a cell is its JSON. `None`: the list is not known, and a file without rows would
/// say that there are none.
pub fn file(
    answer: &impl Serialize,
    (name, columns): &(String, Vec<String>),
    separator: char,
) -> serde_json::Result<Option<String>> {
    let answer = serde_json::to_value(answer)?;
    if at(&answer, name).is_null() {
        return Ok(None);
    }
    let rows: Vec<&Value> = rows(at(&answer, name)).collect();
    let mut columns = columns.clone();
    if columns.is_empty() {
        for name in rows
            .iter()
            .filter_map(|row| row.as_object())
            .flat_map(Map::keys)
        {
            if !columns.contains(name) {
                columns.push(name.clone());
            }
        }
    }
    let line = |cells: Vec<String>| cells.join(&separator.to_string()) + "\r\n";
    let cell = |value: &Value| match value {
        Value::Null => String::new(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::String(words) => csv::text(words),
        Value::Array(_) | Value::Object(_) => csv::text(&value.to_string()),
    };
    let head = columns.iter().map(|name| csv::text(name)).collect();
    let head = if columns.is_empty() {
        String::new()
    } else {
        line(head)
    };
    let rows = rows.into_iter().map(|row| match row {
        Value::Array(tag) => line(tag.iter().map(cell).collect()),
        row if !row.is_object() => line(vec![cell(row)]),
        row => line(columns.iter().map(|name| cell(at(row, name))).collect()),
    });
    Ok(Some(rows.fold(head, |out, row| out + &row)))
}
