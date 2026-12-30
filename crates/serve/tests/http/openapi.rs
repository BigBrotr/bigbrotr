//! The OpenAPI document (docs/spec/api.md#openapi) against the routes, their answers and the examples of the
//! specification.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{ProblemType, RouteAccess};
use bigbrotr_serve::http::{self, Pages, changes};
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::common::{Answer, OPS, asked, bare, schema::validate, send, start};

pub(crate) fn document() -> Value {
    serde_json::from_str(&http::api().openapi()).unwrap()
}

/// Every operation: its path, its method and what the document says of it.
fn operations(document: &Value) -> Vec<(&str, String, &Value)> {
    let paths = document["paths"].as_object().unwrap();
    let each = paths.iter().flat_map(|(path, methods)| {
        let methods = methods.as_object().unwrap();
        methods
            .iter()
            .map(|(m, o)| (path.as_str(), m.to_uppercase(), o))
    });
    each.collect()
}

/// The errors of `answer` as an answer of the route `path`: its status, its media type and its body.
pub(crate) fn misfits(document: &Value, method: &str, path: &str, answer: &Answer) -> Vec<String> {
    let responses = &document["paths"][path][method.to_lowercase()]["responses"];
    let media = answer.header("content-type").unwrap_or_default();
    let schema = &responses[answer.status.to_string()]["content"][media]["schema"];
    if schema.is_null() {
        let status = answer.status;
        return vec![format!(
            "{method} {path}: {status} {media} is not described"
        )];
    }
    let mut errors = Vec::new();
    validate(document, schema, &answer.json(), path, &mut errors);
    errors
}

/// Every object of `value`, itself included.
fn objects<'a>(value: &'a Value, found: &mut Vec<&'a serde_json::Map<String, Value>>) {
    match value {
        Value::Object(object) => {
            found.push(object);
            object.values().for_each(|v| objects(v, found));
        }
        Value::Array(list) => list.iter().for_each(|v| objects(v, found)),
        _ => {}
    }
}

// Property (with `index::index_lists_every_route`, which compares the paths with the routes): the document is one of
// OpenAPI 3.1 that a client generator can read: every reference has its target, every name of an operation is there
// once, each place in a path is a parameter and no other one is, and each parameter and each answer has the keys that
// the format asks for. Source of truth: the OpenAPI Specification 3.1.0, sections 4.8.8 to 4.8.17.
#[test]
fn every_route_documented() {
    let document = document();
    assert_eq!(document["openapi"], "3.1.0");
    assert!(document["info"]["title"].is_string() && document["info"]["version"].is_string());
    let mut all = Vec::new();
    objects(&document, &mut all);
    for reference in all.iter().filter_map(|object| object.get("$ref")) {
        let at = reference.as_str().unwrap().strip_prefix('#').unwrap();
        assert!(document.pointer(at).is_some(), "{reference}");
    }
    let mut names = BTreeSet::new();
    let operations = operations(&document);
    assert!(operations.len() > 20, "{}", operations.len());
    for (path, method, operation) in operations {
        let at = format!("{method} {path}");
        let name = operation["operationId"].as_str().unwrap();
        assert!(names.insert(name), "{at}: {name} twice");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric()), "{name}");
        assert!(!operation["summary"].as_str().unwrap().is_empty(), "{at}");
        let mut places = BTreeSet::new();
        let mut taken = BTreeSet::new();
        for parameter in operation["parameters"].as_array().into_iter().flatten() {
            let of = |key: &str| parameter[key].as_str().unwrap();
            assert!(taken.insert((of("in"), of("name"))), "{at}: {parameter}");
            assert!(!of("description").is_empty(), "{at}: {parameter}");
            assert!(
                parameter["schema"]["title"].is_string(),
                "{at}: {parameter}"
            );
            if of("in") == "path" {
                assert_eq!(parameter["required"], true, "{at}: {parameter}");
                places.insert(of("name"));
            }
        }
        let named = path.split('{').skip(1);
        let named: BTreeSet<&str> = named.map(|p| p.split('}').next().unwrap()).collect();
        assert_eq!(places, named, "{at}");
        let body = &operation["requestBody"]["content"]["application/json"]["schema"];
        let has_body = body["properties"]["kinds"].is_object();
        assert_eq!(has_body, method == "POST", "{at}: {body}");
        let answers = operation["responses"].as_object().unwrap();
        for (status, answer) in answers {
            assert!(answer["description"].is_string(), "{at}: {status}");
            assert_eq!(
                answer["content"].is_null(),
                status == "304",
                "{at}: {status}"
            );
        }
        for scheme in operation["security"].as_array().unwrap() {
            for scheme in scheme.as_object().unwrap().keys() {
                let known = &document["components"]["securitySchemes"][scheme];
                assert!(known["type"].is_string(), "{at}: {scheme}");
            }
        }
    }
}

// Property: each operation has what a client reads before its first request: a summary, one example that its schema
// takes, the types of its refusals under their status, and its access. An operator route needs a token of the scope `ops`;
// a public one takes a token and answers without one. Source of truth: the marks of the router, the list of the types
// with their status, and docs/spec/api.md#openapi.
#[test]
fn operations_are_complete() {
    let document = document();
    let marks: BTreeMap<String, RouteAccess> =
        bigbrotr_serve::marks(&[Surface::Api]).into_iter().collect();
    let status: BTreeMap<String, u16> = ProblemType::ALL
        .iter()
        .map(|t| (t.uri(), t.status()))
        .collect();
    for (path, method, operation) in operations(&document) {
        let at = format!("{method} {path}");
        assert!(!operation["summary"].as_str().unwrap().is_empty(), "{at}");

        let answer = &operation["responses"]["200"]["content"]["application/json"];
        let mut errors = Vec::new();
        assert!(answer["example"].is_object(), "{at}: no example");
        validate(
            &document,
            &answer["schema"],
            &answer["example"],
            &at,
            &mut errors,
        );
        assert_eq!(errors, Vec::<String>::new(), "{at}");

        let mut types = BTreeSet::new();
        for (code, refused) in operation["responses"].as_object().unwrap() {
            let schema = &refused["content"]["application/problem+json"]["schema"];
            for kind in schema["allOf"][1]["properties"]["type"]["enum"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let kind = kind.as_str().unwrap();
                assert_eq!(status[kind].to_string(), *code, "{at}: {kind}");
                types.insert(kind.to_owned());
            }
        }
        for every in ["invalid-filter", "token-required", "internal"] {
            assert!(
                types.contains(&format!("/docs/problems#{every}")),
                "{at}: {every}"
            );
        }

        let is_public = marks[path] == RouteAccess::Public;
        let want = if is_public {
            json!([{"bearer": ["read"]}, {}])
        } else {
            json!([{"bearer": ["ops"]}])
        };
        assert_eq!(operation["security"], want, "{at}");
        assert_eq!(
            types.contains("/docs/problems#token-scope"),
            !is_public,
            "{at}"
        );
    }
}

// Property: the query parameters that the document gives an operation are the ones that its handler takes: it refuses
// the name of every parameter of another route, and none of its own. Source of truth: the handlers, asked over a socket.
#[tokio::test]
async fn parameters_are_the_ones_read() {
    let document = document();
    let operations = operations(&document);
    let own = |operation: &Value| -> BTreeSet<String> {
        let parameters = operation["parameters"].as_array().into_iter().flatten();
        let of_query = parameters.filter(|p| p["in"] == "query");
        let names = of_query.map(|p| p["name"].as_str().unwrap().replace("tags", "#t"));
        names.collect()
    };
    let every: BTreeSet<String> = operations.iter().flat_map(|(.., o)| own(o)).collect();
    assert!(every.len() > 30, "{every:?}");

    let db = TempDb::unmigrated().await;
    let addr = start(bare(&db).await, http::api(), Pages::default()).await;
    let bearer = format!("authorization: Bearer {OPS}");
    for (path, method, operation) in operations {
        let target = path
            .replace("{relay}", "wss/r1.example")
            .replace("{pubkey}", &"ab".repeat(32))
            .replace("{id}", &"ab".repeat(32))
            .replace("{sha256}", &"ab".repeat(32));
        let own = own(operation);
        let mut refused = BTreeSet::new();
        // One name a request: a refusal of one can hide another.
        for name in &every {
            let target = format!("{target}?none=1&{}=%7F", name.replace('#', "%23"));
            let body = if method == "POST" { "{}" } else { "" };
            let answer = send(addr, &method, &target, &[&bearer], body).await;
            assert_eq!(answer.status, 400, "{method} {target}: {}", answer.text());
            assert_eq!(
                misfits(&document, &method, path, &answer),
                Vec::<String>::new()
            );
            let answer = answer.json();
            let errors = answer["errors"].as_array().unwrap();
            let unknown = errors.iter().any(|error| {
                let reason = error["reason"].as_str().unwrap();
                error["field"] == name.as_str()
                    && (reason.starts_with("not a parameter")
                        || reason.starts_with("an unknown field")
                        || reason.starts_with("a field of the body")
                        || reason.starts_with("a count has no"))
            });
            if unknown {
                refused.insert(name.clone());
            }
        }
        let others: BTreeSet<String> = every.difference(&own).cloned().collect();
        assert_eq!(refused, others, "{method} {path}");
    }
}

/// Whether `path` is one of the route `template`, whose relay is its scheme, a `/`, its host and its path.
fn is_of(template: &str, path: &str) -> bool {
    let Some((before, rest)) = template.split_once('{') else {
        return template == path;
    };
    let (name, after) = rest.split_once('}').unwrap();
    let Some(value) = path.strip_prefix(before) else {
        return false;
    };
    let ends = (1..=value.len()).filter(|end| value.is_char_boundary(*end));
    ends.into_iter().any(|end| {
        let (value, tail) = value.split_at(end);
        let is_value = if name == "relay" {
            value.starts_with("ws") && value.contains('/') && !value.contains("/-")
        } else {
            !value.contains('/')
        };
        is_value && is_of(after, tail)
    })
}

/// Each `$ curl` example of api.md: its line, and the JSON that it prints.
fn examples() -> Vec<(String, String)> {
    let text = include_str!("../../../../docs/spec/api.md");
    let mut found = Vec::new();
    let blocks = text
        .split("\n```")
        .filter(|block| block.contains("\n$ curl"));
    for block in blocks {
        for command in block.split("\n$ ").skip(1) {
            if command.starts_with("curl") {
                let at = command.find("\n{").unwrap_or(command.len());
                let (line, body) = command.split_at(at);
                found.push((line.to_owned(), body.to_owned()));
            }
        }
    }
    found
}

// Property: the JSON of each `$ curl` example of the specification is an answer that the document describes for its
// route and its status. Source of truth: the text of api.md. A part that an example shortens to `…` is not read.
#[test]
fn spec_examples_validate() {
    let document = document();
    let paths = document["paths"].as_object().unwrap();
    let mut later = BTreeSet::new();
    let mut read = 0;
    for (line, body) in examples() {
        let from = line.find("localhost:7070").unwrap() + "localhost:7070".len();
        let target = line[from..].split(['\'', ' ', '\n']).next().unwrap();
        let path = target.split('?').next().unwrap();
        let exact = paths.keys().find(|template| *template == path);
        let route = exact.or_else(|| paths.keys().find(|template| is_of(template, path)));
        let Some(route) = route else {
            later.insert(path.to_owned());
            continue;
        };
        let body = body
            .replace("{ … }", "\"…\"")
            .replace("[ … ]", "[\"…\"]")
            .replace(", … ]", ", \"…\" ]")
            .replace(", …]", ", \"…\"]");
        let body: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{line}: {e}"));
        let method = if path.ends_with("/query") {
            "post"
        } else {
            "get"
        };
        let status = body["status"].as_u64().unwrap_or(200).to_string();
        let answer = &document["paths"][route][method]["responses"][status];
        let content = answer["content"].as_object().unwrap();
        let schema = &content.values().next().unwrap()["schema"];
        let mut errors = Vec::new();
        validate(&document, schema, &body, route, &mut errors);
        errors.retain(|error| !error.contains('…'));
        assert_eq!(errors, Vec::<String>::new(), "{line}");
        read += 1;
    }
    assert!(read > 20, "{read}");
    assert!(later.is_empty(), "no route of this build: {later:?}");
}

// Property: `/docs` has an entry for each operation of `/openapi.json`, with its parameters and the fields of its
// document, also the ones inside a list; `/docs/problems` has one for each type that an answer can have, under the
// name that the `type` of a problem leads to. Source of truth: the document, and docs/spec/api.md#errors.
#[tokio::test]
async fn reference_has_every_entry() {
    let db = TempDb::unmigrated().await;
    let app = bare(&db).await;
    let pages = bigbrotr_serve::web::with_api(bigbrotr_serve::web::base());
    let addr = start(app, http::api(), pages).await;
    let docs = asked(addr, "/docs", OPS).await;
    let problems = asked(addr, "/docs/problems", OPS).await;
    assert_eq!((docs.status, problems.status), (200, 200));
    let document = document();
    let mut types = BTreeMap::new();
    for (path, method, operation) in operations(&document) {
        let words = path.split(['/', '-', '{', '}']).filter(|w| !w.is_empty());
        let id: Vec<&str> = words.collect();
        let id = format!("id=\"{}-{}\"", method.to_lowercase(), id.join("-"));
        assert_eq!(docs.text().matches(&id).count(), 1, "{id}");
        for answer in operation["responses"].as_object().unwrap().values() {
            let refused = &answer["content"]["application/problem+json"]["schema"]["allOf"][1];
            let kinds = refused["properties"]["type"]["enum"].as_array();
            for kind in kinds.into_iter().flatten() {
                types.insert(kind.as_str().unwrap().to_owned(), path);
            }
        }
    }
    assert!(types.len() > 10, "{types:?}");
    for (kind, path) in types {
        let name = kind.strip_prefix("/docs/problems#").unwrap();
        let entry = format!("id=\"{name}\"");
        assert_eq!(problems.text().matches(&entry).count(), 1, "{path}: {name}");
        let mut all = ProblemType::ALL.iter();
        let of_commands = all.find(|t| t.name() == name).unwrap().is_of_commands();
        assert!(!of_commands, "{path}: {name}");
        assert!(docs.text().contains(&format!("href=\"{kind}\"")), "{name}");
    }
    let nested = "<span class=\"pre\">items[].</span>presence";
    assert!(docs.text().contains(nested));
    // a name goes on on the next line at its low lines, a page is named where its words are others, and what stands
    // between backquotes is code
    for part in ["created_<wbr>at", "On a page: Signature."] {
        assert!(docs.text().contains(part), "{part}");
    }
    assert!(!docs.text().contains("On a page: First seen"));
    let methods = asked(addr, "/docs/methods", OPS).await;
    for page in [&docs, &problems, &methods] {
        let raw = page.text().find('`').map(|at| &page.text()[at..]);
        assert!(
            raw.is_none(),
            "{:?}",
            raw.map(|raw| raw.chars().take(80).collect::<String>())
        );
    }
    assert_eq!(
        json!(docs.header("content-type")),
        "text/html; charset=utf-8"
    );
}

// Property: `/docs` opens with five requests, before the rules, each a whole command with its answer: the answer names
// the path of the command as its own, and the last command asks for the page after the second with the `next` of its
// answer. Source of truth: the list of docs/spec/api.md#openapi, written here.
#[tokio::test]
async fn reference_opens_with_five_requests() {
    let db = TempDb::unmigrated().await;
    let pages = bigbrotr_serve::web::with_api(bigbrotr_serve::web::base());
    let addr = start(bare(&db).await, http::api(), pages).await;
    let docs = asked(addr, "/docs", OPS).await;
    let (before_the_rules, _) = docs.text().split_once("id=\"basics\"").unwrap();
    let text = before_the_rules
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#60;", "<")
        .replace("&#62;", ">")
        .replace("&#38;", "&");
    let commands = text.split("curl -H \"Authorization: Bearer $TOKEN\" \"$URL");
    let found: Vec<(String, Value)> = commands
        .skip(1)
        .map(|rest| {
            let (path, rest) = rest.split_once("\"</pre>").unwrap();
            let (_, answer) = rest
                .split_once("data-lang=\"json\" tabindex=\"0\">")
                .unwrap();
            let (answer, _) = answer.split_once("</pre>").unwrap();
            (path.to_owned(), serde_json::from_str(answer).unwrap())
        })
        .collect();
    let formats: Vec<&str> = found
        .iter()
        .map(|(_, a)| a["format"].as_str().unwrap())
        .collect();
    let want = [
        "bigbrotr.event/1",
        "bigbrotr.events/1",
        "bigbrotr.relay/1",
        "bigbrotr.stats.events/1",
        "bigbrotr.events/1",
    ];
    assert_eq!(formats, want);
    for (path, answer) in &found {
        assert_eq!(answer["links"]["self"], path.as_str());
    }
    let (list, page) = (&found[1], &found[4]);
    let next = list.1["next"].as_str().unwrap();
    assert_eq!(page.0, format!("{}&cursor={next}", list.0));
    assert_eq!(
        (&page.1["next"], &page.1["read_to"]),
        (&Value::Null, &Value::Null)
    );
}

// Property (`openapi::diff_table`): two documents of `/openapi.json` differ by the lines that a reader of the API needs
// and by no other: a part that is new or that left has one line and none for what it holds; a new text is no change.
// Source of truth: the lines written here by hand, and docs/spec/api.md#versioning ("What changed").
#[test]
fn diff_table() {
    let base = || {
        json!({
            "paths": { "/v1/events": { "get": {
                "summary": "The events",
                "parameters": [
                    { "name": "kinds", "description": "The kinds.", "schema": { "type": "array", "items": { "type": "integer" } } },
                    { "name": "sort", "description": "The order.", "schema": { "type": "string", "enum": ["created_at"] } },
                ],
                "responses": { "200": { "content": { "application/json": { "schema": { "$ref": "#/components/schemas/events" } } } } },
            } } },
            "components": { "schemas": {
                "events": {
                    "description": "A page of events.",
                    "required": ["format", "items", "next"],
                    "properties": {
                        "format": { "$ref": "#/components/schemas/EventsFormat" },
                        "items": { "description": "The events.", "type": "array", "items": { "$ref": "#/components/schemas/Item" } },
                        "next": { "description": "The cursor.", "type": ["string", "null"] },
                    },
                },
                "EventsFormat": { "type": "string", "enum": ["bigbrotr.events/1"] },
                "Item": {
                    "type": "object",
                    "required": ["level"],
                    "properties": {
                        "level": { "description": "How it is stored.", "$ref": "#/components/schemas/Level" },
                        "inner": { "description": "An item of its own.", "$ref": "#/components/schemas/Item" },
                    },
                },
                "Level": { "oneOf": [{ "const": "full", "description": "Every field." }, { "type": "string", "enum": ["meta"] }] },
            } },
        })
    };
    let with = |at: &str, value: Value| {
        let mut document = base();
        let (above, key) = at.rsplit_once('/').unwrap();
        let above = document.pointer_mut(above).unwrap();
        match above {
            Value::Array(list) => list.push(value),
            _ => above[key.replace("~1", "/")] = value,
        }
        document
    };
    let item = "/components/schemas/Item/properties";
    let owned = json!({ "properties": { "format": { "$ref": "#/$defs/F" }, "ok": { "type": "boolean", "description": "Whether it is." } },
        "$defs": { "F": { "const": "bigbrotr.doctor/1" } }, "description": "What doctor found." });
    let mut without_next = base();
    let page = &mut without_next["components"]["schemas"]["events"];
    page["properties"].as_object_mut().unwrap().remove("next");
    let mut retyped = with(
        "/components/schemas/events/properties/next",
        json!({ "description": "The cursor.", "type": "integer" }),
    );
    retyped["paths"]["/v1/events"]["get"]["parameters"][0]["required"] = json!(true);
    let events = "bigbrotr.events/1";
    // an item with numbers, and one with none that says why; a map of numbers, and one of words
    let forms = |events: &str, refusals: &str, words: &[&str]| {
        with(
            "/components/schemas/events/properties/months",
            json!({ "description": "The months.", "type": "array", "items": { "oneOf": [
                { "type": "object", "required": ["events"], "properties": {
                    "events": { "description": "The events of the month.", "type": events },
                    "refusals": { "description": "By word.", "type": "object", "additionalProperties": { "type": refusals } },
                    "missing": { "description": "Why.", "type": "object", "additionalProperties": { "enum": words } },
                } },
                { "type": "object", "required": ["events"], "properties": {
                    "events": { "description": "Null: not recorded.", "type": "null" },
                } },
            ] } }),
        )
    };
    // a list with a limit and a key with a form; `body`: the keys that a body needs beside its `kinds`
    let limited = |most: u64, start: u64, pattern: &str, body: Option<&[&str]>| {
        let mut document = base();
        let parameters = &mut document["paths"]["/v1/events"]["get"]["parameters"];
        let parameters = parameters.as_array_mut().unwrap();
        parameters.push(json!({ "name": "limit", "description": "The size.",
            "schema": { "type": "integer", "minimum": 1, "maximum": most, "default": start } }));
        parameters.push(json!({ "name": "author", "description": "The author.",
            "schema": { "type": "string", "pattern": pattern } }));
        if let Some(needed) = body {
            let mut keys = json!({ "kinds": { "description": "The kinds.", "type": "array", "items": { "type": "integer" } } });
            for key in needed {
                keys[key] = json!({ "description": "The ids.", "type": "array", "items": { "type": "string" } });
            }
            document["paths"]["/v1/events/query"] = json!({ "post": { "summary": "A query", "responses": {},
                "requestBody": { "content": { "application/json": { "schema": { "required": needed, "properties": keys } } } } } });
        }
        document
    };
    for (what, older, newer, lines) in [
        ("nothing", base(), base(), vec![]),
        (
            "a text",
            base(),
            with("/components/schemas/events/description", json!("Events.")),
            vec![],
        ),
        (
            "a key, with what it holds",
            base(),
            with(
                &format!("{item}/seen"),
                json!({ "description": "Where.", "type": "object", "properties": { "relay": { "type": "string" } } }),
            ),
            vec![(events, "| `items[].seen` | added | Where. |")],
        ),
        (
            "a key that left",
            base(),
            without_next.clone(),
            vec![(events, "| `next` | left | The cursor. |")],
        ),
        (
            "a key that came back",
            without_next,
            base(),
            vec![(events, "| `next` | added | The cursor. |")],
        ),
        (
            "a parameter",
            base(),
            with(
                "/paths/~1v1~1events/get/parameters/-",
                json!({ "name": "with", "description": "What is beside | each.", "schema": { "type": "string", "enum": ["relays"] } }),
            ),
            vec![(
                "GET /v1/events",
                "| `with` | added | What is beside \\| each. |",
            )],
        ),
        (
            "a route",
            base(),
            with(
                "/paths/~1v1~1kinds",
                json!({ "get": { "summary": "The kinds", "parameters": [{ "name": "q", "schema": {} }], "responses": {} } }),
            ),
            vec![("GET /v1/kinds", "| the route | added | The kinds |")],
        ),
        (
            "a word of a list",
            base(),
            with(
                "/components/schemas/Level/oneOf/-",
                json!({ "const": "none", "description": "The id alone." }),
            ),
            vec![(
                events,
                "| `items[].level`: `none` | added | The id alone. |",
            )],
        ),
        (
            "a word of a parameter",
            base(),
            with(
                "/paths/~1v1~1events/get/parameters/1/schema/enum/-",
                json!("arrived_ms"),
            ),
            vec![("GET /v1/events", "| `sort`: `arrived_ms` | added |  |")],
        ),
        (
            "two types",
            base(),
            retyped,
            vec![
                (
                    "GET /v1/events",
                    "| `kinds` | changed: list of integer is now list of integer, required | The kinds. |",
                ),
                (
                    events,
                    "| `next` | changed: string or null is now integer | The cursor. |",
                ),
            ],
        ),
        (
            "a key of one form of two, the values of a map, and a word of them",
            forms("integer", "integer", &["not_yet", "not_read"]),
            forms("string", "string", &["not_yet"]),
            vec![(
                events,
                "| `months[].events` | changed: integer or null is now string or null | The events of the month. |\n\
                     | `months[].refusals` | changed: map of integer, can be absent is now map of string, can be absent | By word. |\n\
                     | `months[].missing`: `not_read` | left |  |",
            )],
        ),
        (
            "a parameter that a request needs",
            base(),
            with(
                "/paths/~1v1~1events/get/parameters/-",
                json!({ "name": "month", "description": "The month.", "required": true, "schema": { "type": "string" } }),
            ),
            vec![(
                "GET /v1/events",
                "| `month` | added, and required | The month. |",
            )],
        ),
        (
            "the limits, the start value and the pattern of a parameter",
            limited(500, 100, "^(a|b)$", None),
            limited(100, 50, "^a$", None),
            vec![(
                "GET /v1/events",
                "| `author` | changed: string `^(a\\|b)$` is now string `^a$` | The author. |\n\
                     | `limit` | changed: integer from 1 to 500, default `100` is now integer from 1 to 100, default `50` | The size. |",
            )],
        ),
        (
            "a key that a body needs, and one that it does not",
            base(),
            limited(500, 100, "^a$", Some(&["ids"])),
            vec![
                (
                    "GET /v1/events",
                    "| `author` | added | The author. |\n| `limit` | added | The size. |",
                ),
                ("POST /v1/events/query", "| the route | added | A query |"),
            ],
        ),
        (
            "a new key of a body",
            limited(500, 100, "^a$", Some(&[])),
            limited(500, 100, "^a$", Some(&["ids"])),
            vec![(
                "POST /v1/events/query",
                "| `ids` | added, and required | The ids. |",
            )],
        ),
        (
            "a document that only a command prints",
            base(),
            with("/components/schemas/doctor", owned),
            vec![(
                "bigbrotr.doctor/1",
                "| the document | added | What doctor found. |",
            )],
        ),
    ] {
        let text = changes::tables(&changes::changes(&older, &newer));
        let mut want = String::new();
        for (of, line) in &lines {
            let above = if want.is_empty() { "" } else { "\n" };
            want +=
                &format!("{above}## {of}\n\n| Part | Change | Meaning |\n|---|---|---|\n{line}\n");
        }
        if lines.is_empty() {
            want = "Nothing changed.\n".to_owned();
        }
        assert_eq!(text, want, "{what}");
    }

    // The document of this build against itself without one of its keys.
    let newer = document();
    let mut older = newer.clone();
    let status = &mut older["components"]["schemas"]["events"]["properties"];
    assert!(status.as_object_mut().unwrap().remove("until").is_some());
    assert_eq!(changes::changes(&newer, &newer), []);
    let found = changes::changes(&older, &newer);
    let [one] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(
        (&*one.of, one.part.to_string()),
        ("bigbrotr.events/1", "`until`".to_owned())
    );
}
