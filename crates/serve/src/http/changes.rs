//! What changed in the API from one release to another (docs/spec/api.md#versioning): the routes, the parameters, the keys
//! and the words of two documents of `/openapi.json`, as the page "API changes" of the documentation lists them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::Value;

/// One difference, a line of the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// `GET /v1/events`, `events`, or `bigbrotr.status/1`.
    pub of: String,
    pub part: Part,
    pub how: How,
    /// What the newer document says of it, and of a part that left what the older one said.
    pub says: String,
}

/// What changed. The order is that of the page.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// The route or the document itself.
    Whole,
    Parameter(String),
    /// A key of a document by its path, `items[].coverage.low_coverage`.
    Key(String),
    /// A word that a parameter or a key takes: the name or the path, then the word.
    Word(String, String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum How {
    Added,
    /// A new parameter, or a new key of a body, without which the request is refused.
    AddedAndRequired,
    /// Its type before and its type now; of a parameter with all that it takes.
    Changed(String, String),
    Left,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Part::Whole => Ok(()),
            Part::Parameter(name) | Part::Key(name) => write!(f, "`{name}`"),
            Part::Word(name, word) => write!(f, "`{name}`: `{word}`"),
        }
    }
}

impl fmt::Display for How {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            How::Added => f.write_str("added"),
            How::AddedAndRequired => f.write_str("added, and required"),
            How::Changed(before, now) => write!(f, "changed: {before} is now {now}"),
            How::Left => f.write_str("left"),
        }
    }
}

/// What a document of `/openapi.json` says of one part: what a reader of the API relies on, and its meaning.
struct Fact {
    form: String,
    says: String,
}

type Facts = BTreeMap<(String, Part), Fact>;

/// The end of the form of a parameter that a request must have.
const REQUIRED: &str = ", required";

/// The differences between the documents `old` and `new` of `/openapi.json`, by route and document. A document that only a
/// command prints can stand beside the others, with its own `$defs`. A part of a route, of a document or of a key that is
/// new or that left has no line of its own; a text that changed is no difference.
pub fn changes(old: &Value, new: &Value) -> Vec<Change> {
    let (old, new) = (facts(old), facts(new));
    let mut out = Vec::new();
    for (at, fact) in &new {
        let how = match old.get(at) {
            Some(before) if before.form == fact.form => continue,
            Some(before) => How::Changed(before.form.clone(), fact.form.clone()),
            None if is_covered(at, &old) => continue,
            None if fact.form.ends_with(REQUIRED) => How::AddedAndRequired,
            None => How::Added,
        };
        out.push(change(at, how, fact));
    }
    for (at, fact) in &old {
        if !new.contains_key(at) && !is_covered(at, &new) {
            out.push(change(at, How::Left, fact));
        }
    }
    out.sort_by(|a, b| (&a.of, &a.part).cmp(&(&b.of, &b.part)));
    out
}

fn change((of, part): &(String, Part), how: How, fact: &Fact) -> Change {
    Change {
        of: of.clone(),
        part: part.clone(),
        how,
        says: fact.says.clone(),
    }
}

/// Whether what holds the part `at` is not in `other` either: its own line says it.
fn is_covered((of, part): &(String, Part), other: &Facts) -> bool {
    let lacks = |part: Part| !other.contains_key(&(of.clone(), part));
    let above = |path: &str| {
        let mut ends = path.match_indices(['.', '[']);
        ends.any(|(end, _)| lacks(Part::Key(key_of(&path[..end]).to_owned())))
    };
    // the name of a route has its method before it
    let is_key = !of.contains(' ');
    match part {
        Part::Whole => false,
        Part::Parameter(_) => lacks(Part::Whole),
        Part::Key(path) => lacks(Part::Whole) || above(path),
        Part::Word(name, _) if is_key => {
            lacks(Part::Whole) || lacks(Part::Key(name.clone())) || above(name)
        }
        Part::Word(name, _) => lacks(Part::Whole) || lacks(Part::Parameter(name.clone())),
    }
}

/// The key that the path of an item of its list, or of a value of its map, belongs to.
fn key_of(path: &str) -> &str {
    let key = path.trim_end_matches("[]").trim_end_matches(".*");
    if key == path { path } else { key_of(key) }
}

fn facts(document: &Value) -> Facts {
    let mut facts = Facts::new();
    let mut answered = BTreeSet::new();
    let said = |of: &Value, key: &str| of[key].as_str().unwrap_or_default().to_owned();
    for (path, methods) in document["paths"].as_object().into_iter().flatten() {
        for (method, operation) in methods.as_object().into_iter().flatten() {
            let of = format!("{} {path}", method.to_uppercase());
            let answers = operation["responses"]["200"]["content"].as_object();
            let answers = answers.into_iter().flatten();
            let answers = answers.flat_map(|(_, content)| forms(&content["schema"]));
            let mut form = String::new();
            for answer in answers.filter_map(|schema| schema["$ref"].as_str()) {
                let name = answer.rsplit('/').next().unwrap_or_default();
                answered.insert(name);
                form += name;
                form.push(' ');
            }
            let whole = Fact {
                form: form.trim_end().to_owned(),
                says: said(operation, "summary"),
            };
            facts.insert((of.clone(), Part::Whole), whole);
            let parameters = operation["parameters"].as_array().into_iter().flatten();
            let needs = |required: bool| if required { REQUIRED } else { "" };
            let parameters = parameters.map(|parameter| {
                let says = said(parameter, "description");
                let needs = needs(parameter["required"] == true);
                (said(parameter, "name"), &parameter["schema"], needs, says)
            });
            // a filter in a body has the same names
            let body = &operation["requestBody"]["content"]["application/json"]["schema"];
            let body = resolved(document, body);
            let always = body["required"].as_array();
            let body = body["properties"].as_object().into_iter().flatten();
            let body = body.map(|(name, schema)| {
                let is_required = always.is_some_and(|always| always.iter().any(|key| key == name));
                let says = said(schema, "description");
                (name.clone(), schema, needs(is_required), says)
            });
            for (name, schema, needs, says) in parameters.chain(body) {
                let form = form_of(document, &[schema]) + &limits_of(document, schema) + needs;
                words(document, &[schema], (&of, &name), &mut facts);
                facts.insert((of.clone(), Part::Parameter(name)), Fact { form, says });
            }
        }
    }
    for (name, schema) in document["components"]["schemas"]
        .as_object()
        .into_iter()
        .flatten()
    {
        let root = if schema["$defs"].is_object() {
            schema
        } else {
            document
        };
        let format = resolved(root, &schema["properties"]["format"]);
        // the answer of a place has no format: its name stands for it
        let format = format["const"].as_str().or(format["enum"][0].as_str());
        let is_answer = answered.contains(name.as_str());
        let Some(of) = format.or_else(|| is_answer.then_some(name)) else {
            continue;
        };
        let whole = Fact {
            form: String::new(),
            says: said(schema, "description"),
        };
        facts.insert((of.to_owned(), Part::Whole), whole);
        keys(root, &[schema], (of, ""), &mut Vec::new(), &mut facts);
    }
    facts
}

/// Adds the keys of the objects `schemas`, the forms of what stands at `path` of the document `of`: a key of several forms
/// is one fact with the types of all. `inside`: the types that the path went through, so a type that holds itself ends.
fn keys<'v>(
    root: &'v Value,
    schemas: &[&'v Value],
    (of, path): (&str, &str),
    inside: &mut Vec<&'v Value>,
    facts: &mut Facts,
) {
    let forms = schemas.iter().flat_map(|schema| all_forms(root, schema));
    let forms: Vec<&Value> = forms
        .filter(|form| !inside.iter().any(|seen| std::ptr::eq(*seen, *form)))
        .collect();
    let depth = inside.len();
    inside.extend(&forms);
    for (below, sign) in [("items", "[]"), ("additionalProperties", ".*")] {
        let held = forms.iter().map(|form| &form[below]);
        let held: Vec<&Value> = held.filter(|schema| schema.is_object()).collect();
        if !held.is_empty() {
            keys(root, &held, (of, &format!("{path}{sign}")), inside, facts);
        }
    }
    let objects = forms.iter().filter(|form| form["properties"].is_object());
    let objects: Vec<&Value> = objects.copied().collect();
    let mut found = BTreeMap::<&str, Vec<&Value>>::new();
    for (key, schema) in objects
        .iter()
        .flat_map(|object| object["properties"].as_object().into_iter().flatten())
    {
        found.entry(key).or_default().push(schema);
    }
    for (key, schemas) in found {
        let path = if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        };
        if path == "format" {
            continue;
        }
        let needs = |object: &&Value| {
            let always = object["required"].as_array();
            always.is_some_and(|always| always.iter().any(|name| name == key))
        };
        let absent = if objects.iter().all(needs) {
            ""
        } else {
            ", can be absent"
        };
        // the form of an item with no numbers says only why they are null
        let says = schemas
            .iter()
            .find(|schema| form_of(root, &[schema]) != "null")
            .or(schemas.first());
        let fact = Fact {
            form: form_of(root, &schemas) + absent,
            says: says.map_or(String::new(), |schema| said_of(root, schema)),
        };
        facts.insert((of.to_owned(), Part::Key(path.clone())), fact);
        words(root, &schemas, (of, &path), facts);
        keys(root, &schemas, (of, &path), inside, facts);
    }
    inside.truncate(depth);
}

/// `schema` where its reference leads.
fn resolved<'v>(root: &'v Value, schema: &'v Value) -> &'v Value {
    let place = schema["$ref"].as_str().and_then(|at| at.strip_prefix('#'));
    let found = place.and_then(|at| root.pointer(at));
    found.map_or(schema, |found| resolved(root, found))
}

/// The parts of a schema that is one of several, or all of them together; else the schema.
fn forms(schema: &Value) -> Vec<&Value> {
    let parts: Vec<&Value> = ["oneOf", "anyOf", "allOf"]
        .into_iter()
        .flat_map(|word| schema[word].as_array().into_iter().flatten())
        .collect();
    if parts.is_empty() {
        vec![schema]
    } else {
        parts
    }
}

/// Every schema that a value of `schema` can have, without references; a word of a list is no form of its own.
fn all_forms<'v>(root: &'v Value, schema: &'v Value) -> Vec<&'v Value> {
    let schema = resolved(root, schema);
    let parts = forms(schema);
    if let [one] = parts[..]
        && std::ptr::eq(one, schema)
    {
        return vec![schema];
    }
    let own = schema["properties"].is_object().then_some(schema);
    let parts = parts.into_iter().flat_map(|part| all_forms(root, part));
    own.into_iter().chain(parts).collect()
}

/// The words of the list of `schema`, or of the values of a list or of a map. A sentence, as `meaning` is one, is none.
fn list_of<'v>(root: &'v Value, schema: &'v Value) -> Vec<(&'v str, &'v Value)> {
    let mut found = Vec::new();
    for form in all_forms(root, schema) {
        let list = form["enum"].as_array().into_iter().flatten();
        let list = list.chain(form.get("const")).filter_map(Value::as_str);
        let words = list.filter(|word| !word.contains(' '));
        found.extend(words.map(|word| (word, &form["description"])));
        for held in [&form["items"], &form["additionalProperties"]] {
            if held.is_object() {
                found.extend(list_of(root, held));
            }
        }
    }
    found
}

fn words(root: &Value, schemas: &[&Value], (of, name): (&str, &str), facts: &mut Facts) {
    for (word, says) in schemas.iter().flat_map(|schema| list_of(root, schema)) {
        let fact = Fact {
            form: String::new(),
            says: says.as_str().unwrap_or_default().to_owned(),
        };
        let part = Part::Word(name.to_owned(), word.to_owned());
        facts.insert((of.to_owned(), part), fact);
    }
}

/// The type of what has the forms `schemas`, in words: `string`, `integer or null`, `list of object`, `map of integer`.
fn form_of(root: &Value, schemas: &[&Value]) -> String {
    let mut found = Vec::new();
    for form in schemas.iter().flat_map(|schema| all_forms(root, schema)) {
        let types: Vec<&str> = match &form["type"] {
            Value::String(one) => vec![one],
            Value::Array(several) => several.iter().filter_map(Value::as_str).collect(),
            _ if form["properties"].is_object() => vec!["object"],
            _ if form["enum"].is_array() || form["const"].is_string() => vec!["string"],
            _ => vec!["any"],
        };
        found.extend(types.into_iter().map(|word| match word {
            "array" => format!("list of {}", form_of(root, &[&form["items"]])),
            "object"
                if !form["properties"].is_object() && form["additionalProperties"].is_object() =>
            {
                format!("map of {}", form_of(root, &[&form["additionalProperties"]]))
            }
            other => other.to_owned(),
        }));
    }
    // `null` last, each once
    found.sort_by_key(|word| (word == "null", word.clone()));
    found.dedup();
    found.join(" or ")
}

/// What a parameter takes of its type: ` from 1 to 500`, a pattern, the start value, in the words of the reference "HTTP
/// API" of the documentation.
fn limits_of(root: &Value, schema: &Value) -> String {
    let mut said = String::new();
    let forms = all_forms(root, schema);
    let items = forms.iter().map(|form| &form["items"]);
    let items = items.flat_map(|items| all_forms(root, items));
    for form in forms.iter().copied().chain(items) {
        for (word, key) in [(" from ", "minimum"), (" to ", "maximum"), (" ", "pattern")] {
            match &form[key] {
                Value::Null => {}
                Value::String(pattern) => said += &format!("{word}`{pattern}`"),
                number => said += &format!("{word}{number}"),
            }
        }
    }
    // it stands beside a reference, never behind it
    match &schema["default"] {
        Value::Null => said,
        Value::String(start) => format!("{said}, default `{start}`"),
        start => format!("{said}, default `{start}`"),
    }
}

/// What the key says of itself, else its type.
fn said_of(root: &Value, schema: &Value) -> String {
    let own = schema["description"].as_str();
    let says = own.or_else(|| resolved(root, schema)["description"].as_str());
    says.unwrap_or_default().to_owned()
}

/// `changes` as the tables of the page "API changes", in Markdown: one for each route and each document.
pub fn tables(changes: &[Change]) -> String {
    if changes.is_empty() {
        return "Nothing changed.\n".to_owned();
    }
    let mut text = String::new();
    let mut of = "";
    for change in changes {
        if change.of != of {
            let above = if of.is_empty() { "" } else { "\n" };
            of = &change.of;
            text += &format!("{above}## {of}\n\n| Part | Change | Meaning |\n|---|---|---|\n");
        }
        let part = match (&change.part, of.starts_with("bigbrotr.")) {
            (Part::Whole, true) => "the document".to_owned(),
            (Part::Whole, false) => "the route".to_owned(),
            (part, _) => part.to_string(),
        };
        // a line break or a bar would end the cell
        let cell = |text: &str| {
            let words: Vec<&str> = text.split_whitespace().collect();
            words.join(" ").replace('|', "\\|")
        };
        let how = cell(&change.how.to_string());
        text += &format!("| {part} | {how} | {} |\n", cell(&change.says));
    }
    text
}
