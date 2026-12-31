//! The reference for people (docs/spec/api.md#openapi): `/docs`, drawn from the document that `/openapi.json` serves, so
//! the two cannot differ, `/docs/problems` from the list of the problem types, and `/docs/methods` from the list of the
//! statistics questions.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use askama::Template;
use bigbrotr_core::doc::{
    Axis, Counted, EventsDoc, IndexParam, ParamValue, ProblemType, RankDoc, SUMMARY_ASKS,
    SummaryMeaning, schema_of,
};
use bigbrotr_query::stats;
use serde_json::{Map, Value};

use super::head::Context;
use super::html::Html;
use super::page::{Page, Place};
use crate::http::{Unread, api, example};

/// `/docs`: every route of the API. Its body is the same for each reader, so it is drawn once.
pub(super) async fn docs(_: Unread, context: Context) -> Html {
    static BODY: LazyLock<Html> = LazyLock::new(|| {
        let document: Value = serde_json::from_str(&api().openapi()).unwrap_or_default();
        Html::of(&Api {
            tries: tries(),
            groups: groups(&document),
            version: env!("CARGO_PKG_VERSION"),
        })
    });
    page(Place::Api, "/openapi.json", context, &BODY)
}

/// `/docs/problems`: every type of a problem.
pub(super) async fn problems(context: Context) -> Html {
    static BODY: LazyLock<Html> = LazyLock::new(|| {
        let (commands, answers) = ProblemType::ALL
            .iter()
            .map(|kind| Kind {
                name: kind.name(),
                status: kind.status(),
                when: prose(kind.when()),
                next: prose(kind.next()),
                of_commands: kind.is_of_commands(),
            })
            .partition(|kind| kind.of_commands);
        Html::of(&Problems { answers, commands })
    });
    page(Place::Problems, "/openapi.json", context, &BODY)
}

/// `/docs/methods`: how each statistics question is counted, and what stands beside the questions.
pub(super) async fn methods(context: Context) -> Html {
    static BODY: LazyLock<Html> = LazyLock::new(|| {
        let questions = stats::questions().map(|(question, built)| Method {
            asks: question.asks,
            word: built.question.word(),
            path: match built.question.word() {
                "relay" => "/v1/stats/relays/{relay}".to_owned(),
                word => format!("/v1/stats/{word}"),
            },
            command: match built.question.word() {
                "relay" => "bigbrotr stats relay <url>".to_owned(),
                word => format!("bigbrotr stats {word}"),
            },
            meaning: prose(question.meaning),
            counted: match question.counted {
                Counted::Published => {
                    "Published events: also those that were replaced, deleted or expired later."
                }
                Counted::Standing => "The events that stand now: no newer version, no mark.",
                Counted::NoEvents => "No events.",
            },
            axis: match built.axis {
                Axis::CreatedAt => "The created_at of the events, which their author writes.",
                Axis::AskedAt => "The time at which this installation asked a relay.",
                Axis::CensusDay => "The ended days of the census.",
                Axis::InsertDay => "The day on which the events reached this installation.",
            },
            against: built.denominator,
            is_kept: built.question.per_insert_day(),
            params: built.params.iter().map(|p| given(p.into())).collect(),
            views: built.views,
        });
        let text = |value| match value {
            Ok(Value::String(text)) => text,
            _ => String::new(),
        };
        let beside = [
            Method {
                asks: SUMMARY_ASKS,
                word: "summary",
                path: "/v1/stats/summary".to_owned(),
                command: "bigbrotr stats summary".to_owned(),
                meaning: prose(&text(serde_json::to_value(SummaryMeaning::Sentence))),
                counted: "The numbers that this installation showed, as it showed them.",
                axis: "The period that the number is of.",
                against: None,
                is_kept: true,
                params: Vec::new(),
                views: &["bb.headline_log"],
            },
            Method {
                asks: Place::Ranking.name(),
                word: "rank",
                path: "/v1/rank".to_owned(),
                command: "bigbrotr rank".to_owned(),
                meaning: prose(&said(&schema_of::<RankDoc>().to_value(), "description")),
                counted: "The follows of the current follow lists.",
                axis: "The insert day of the run.",
                against: None,
                is_kept: false,
                params: Vec::new(),
                views: &["bb.rank"],
            },
        ];
        Html::of(&Methods {
            questions: questions.collect(),
            beside,
        })
    });
    page(Place::Methods, "/v1/stats", context, &BODY)
}

/// `by=kind (kind, nip, family, all)`: a parameter with its start value and its words.
fn given(param: IndexParam) -> (String, String) {
    let start = param.default.map(|value| match value {
        ParamValue::Word(word) => word,
        ParamValue::Count(count) => count.to_string(),
        ParamValue::Share(share) => share.to_string(),
    });
    let name = match start {
        Some(start) => format!("{}={start}", param.name),
        None => param.name,
    };
    (name, param.values.unwrap_or_default().join(", "))
}

fn page(place: Place, json: &str, context: Context, body: &'static Html) -> Html {
    Html::of(&Reference {
        page: Page {
            title: place.name().to_owned(),
            context,
            json: vec![json.to_owned()],
            cli: Some("bigbrotr schema openapi".to_owned()),
            ..Page::default()
        },
        body,
    })
}

#[derive(Template)]
#[template(path = "reference.html")]
struct Reference {
    page: Page,
    body: &'static Html,
}

#[derive(Template)]
#[template(path = "reference-api.html")]
struct Api {
    tries: Vec<Try>,
    groups: Vec<Group>,
    version: &'static str,
}

#[derive(Template)]
#[template(path = "reference-problems.html")]
struct Problems {
    /// The types that the API answers with.
    answers: Vec<Kind>,
    /// The types of the commands alone.
    commands: Vec<Kind>,
}

#[derive(Template)]
#[template(path = "reference-methods.html")]
struct Methods {
    questions: Vec<Method>,
    /// What is no question and whose numbers have a block too.
    beside: [Method; 2],
}

/// How one question is counted.
struct Method {
    /// The name of its page.
    asks: &'static str,
    /// The word of the command and the anchor of the block.
    word: &'static str,
    path: String,
    command: String,
    meaning: Html,
    counted: &'static str,
    axis: &'static str,
    /// What its counts are read against.
    against: Option<&'static str>,
    /// Whether an answer at an earlier insert day is exact.
    is_kept: bool,
    params: Vec<(String, String)>,
    views: &'static [&'static str],
}

struct Kind {
    name: &'static str,
    status: u16,
    when: Html,
    next: Html,
    of_commands: bool,
}

/// The routes under one first word of the path.
struct Group {
    id: String,
    name: &'static str,
    entries: Vec<Entry>,
}

/// One route with one method.
struct Entry {
    /// `get-v1-events-id`.
    id: String,
    verb: String,
    /// The path in pieces, each with whether it is a place for a value.
    path: Vec<(bool, String)>,
    says: Html,
    ops: bool,
    parameters: Vec<Row>,
    /// What the body of a `POST` is, and its fields.
    body_says: Html,
    body: Vec<Row>,
    /// `bigbrotr.event/1`.
    document: String,
    fields: Vec<Row>,
    /// The status and the name of each problem.
    problems: Vec<(String, String)>,
}

/// One parameter, or one field of a document.
struct Row {
    /// Where the field is in its document: `items[].`.
    under: Html,
    name: Html,
    /// `in the path` or `query`, for a parameter.
    place: &'static str,
    /// `integer | null`.
    kind: String,
    /// The words of a closed list.
    words: Vec<String>,
    /// The pattern of a text.
    pattern: String,
    /// What a page calls the value, where that is not its name.
    label: String,
    default: String,
    meaning: Html,
}

/// One request that a person can copy, with its answer.
struct Try {
    asks: Html,
    /// The block of its route.
    id: &'static str,
    /// The path with its query, as the answer names itself.
    path: String,
    answer: String,
}

/// The requests that the reference opens with. Each answer is the example of its document in `/openapi.json`; the next
/// page is that of the list before it.
fn tries() -> Vec<Try> {
    let of = |asks, id, name| {
        let answer = example(name)?;
        let doc: Value = serde_json::from_str(answer).ok()?;
        Some(Try {
            asks: prose(asks),
            id,
            path: doc["links"]["self"].as_str()?.to_owned(),
            answer: answer.to_owned(),
        })
    };
    let next_page = || {
        let mut doc: EventsDoc = serde_json::from_str(example("events")?).ok()?;
        let path = format!("{}&cursor={}", doc.page.links.self_?, doc.page.next.take()?);
        doc.page.links.self_ = Some(path.clone());
        (doc.items, doc.read_to) = (Some(Vec::new()), None);
        Some(Try {
            asks: prose(
                "The next page: the `next` of the page before as `cursor`. This one is the last, so its own `next` is null.",
            ),
            id: "get-v1-events",
            path,
            answer: serde_json::to_string_pretty(&doc).ok()?,
        })
    };
    let event = "One event, with its presence on the relays and its marks.";
    let events = "The newest events of an author, two on a page.";
    let numbers = "One statistic: the events of a kind on each day.";
    [
        of(event, "get-v1-events-id", "event"),
        of(events, "get-v1-events", "events"),
        of("One relay.", "get-v1-relays-relay", "relay"),
        of(numbers, "get-v1-stats-events", "stats.events"),
        next_page(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The groups in the order of a reader: what is here, then the record, then the numbers.
const GROUPS: [(&str, &[&str]); 5] = [
    ("Installation", &["", "resolve", "meta", "status", "config"]),
    ("Events", &["events", "kinds"]),
    ("Authors", &["authors", "rank"]),
    ("Relays", &["relays", "coverage"]),
    ("Statistics", &["stats"]),
];

fn groups(document: &Value) -> Vec<Group> {
    let empty = Map::new();
    let paths = document["paths"].as_object().unwrap_or(&empty);
    let of = |words: &[&str]| -> Vec<Entry> {
        let mut entries = Vec::new();
        for word in words {
            for (path, methods) in paths {
                if path.split('/').nth(2).unwrap_or_default() == *word {
                    let methods = methods.as_object().unwrap_or(&empty);
                    let each = methods.iter().map(|(m, o)| entry(document, path, m, o));
                    entries.extend(each);
                }
            }
        }
        entries
    };
    GROUPS
        .iter()
        .map(|(name, words)| Group {
            id: name.to_lowercase(),
            name,
            entries: of(words),
        })
        .collect()
}

fn entry(document: &Value, path: &str, method: &str, operation: &Value) -> Entry {
    let words = path.split(['/', '-', '{', '}', '.']);
    let words = words.filter(|word| !word.is_empty());
    let id: Vec<&str> = [method].into_iter().chain(words).collect();
    let pieces = path.split_inclusive('}').flat_map(|piece| {
        let (plain, place) = piece.split_at(piece.find('{').unwrap_or(piece.len()));
        [(false, plain.to_owned()), (true, place.to_owned())]
    });
    let answers = operation["responses"].as_object().into_iter().flatten();
    let refused = answers.filter(|(_, answer)| !answer["content"][PROBLEM].is_null());
    let answer = &operation["responses"]["200"];
    let scopes = operation["security"].as_array().into_iter().flatten();
    Entry {
        id: id.join("-"),
        verb: method.to_uppercase(),
        path: pieces.filter(|(_, piece)| !piece.is_empty()).collect(),
        says: prose(&said(operation, "summary")),
        body_says: prose(&said(&operation["requestBody"], "description")),
        // a label is for a value that a page shows
        body: fields(document, &operation["requestBody"]["content"])
            .into_iter()
            .map(|row| Row {
                label: String::new(),
                ..row
            })
            .collect(),
        ops: scopes.eq([&serde_json::json!({ "bearer": ["ops"] })]),
        parameters: operation["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|parameter| {
                let schema = &parameter["schema"];
                Row {
                    place: match parameter["in"].as_str() {
                        Some("path") => "in the path",
                        _ => "query",
                    },
                    meaning: prose(&said(parameter, "description")),
                    ..row(document, "", &said(parameter, "name"), schema)
                }
            })
            .collect(),
        document: said(answer, "description"),
        fields: fields(document, &answer["content"]),
        problems: refused
            .flat_map(|(status, answer)| {
                let names = said(answer, "description");
                let names = names.split(", ").map(str::to_owned);
                names.map(|name| (status.clone(), name)).collect::<Vec<_>>()
            })
            .collect(),
    }
}

/// The fields of the JSON object of a body or of an answer.
fn fields(document: &Value, content: &Value) -> Vec<Row> {
    let mut read = Fields {
        document,
        open: Vec::new(),
        seen: BTreeSet::new(),
        rows: Vec::new(),
    };
    read.of(&content["application/json"]["schema"], "");
    read.rows
}

const PROBLEM: &str = "application/problem+json";

/// The words at `key`, on one line.
fn said(of: &Value, key: &str) -> String {
    of[key].as_str().unwrap_or_default().replace('\n', " ")
}

/// Reads the fields of a document, each under the path of the field that holds it.
struct Fields<'a> {
    document: &'a Value,
    /// The types that hold the place that is read: a type inside itself ends there.
    open: Vec<&'a str>,
    /// The paths that have their row: the forms of one list can share some.
    seen: BTreeSet<String>,
    rows: Vec<Row>,
}

impl<'a> Fields<'a> {
    fn of(&mut self, schema: &'a Value, under: &str) {
        if let Some(name) = schema["$ref"].as_str() {
            if !self.open.contains(&name) {
                self.open.push(name);
                self.of(target(self.document, name), under);
                self.open.pop();
            }
            return;
        }
        for form in ["anyOf", "oneOf", "allOf"] {
            for one in schema[form].as_array().into_iter().flatten() {
                self.of(one, under);
            }
        }
        if schema["items"].is_object() {
            self.of(
                &schema["items"],
                &format!("{}[].", under.trim_end_matches('.')),
            );
        }
        if schema["additionalProperties"].is_object() {
            self.of(&schema["additionalProperties"], &format!("{under}*."));
        }
        let Some(properties) = schema["properties"].as_object() else {
            return;
        };
        // `required` has the order of the document, and every key that is always there.
        let always = schema["required"].as_array().into_iter().flatten();
        let always: Vec<&str> = always.filter_map(Value::as_str).collect();
        let others = properties.keys().map(String::as_str);
        let others = others.filter(|name| !always.contains(name));
        for name in always.iter().copied().chain(others) {
            let Some(field) = properties.get(name) else {
                continue;
            };
            if self.seen.insert(format!("{under}{name}")) {
                self.rows.push(row(self.document, under, name, field));
            }
            self.of(field, &format!("{under}{name}."));
        }
    }
}

/// The type at a reference `#/components/schemas/EventBody`.
fn target<'a>(document: &'a Value, reference: &str) -> &'a Value {
    let at = reference.trim_start_matches('#');
    document.pointer(at).unwrap_or(&Value::Null)
}

fn row(document: &Value, under: &str, name: &str, schema: &Value) -> Row {
    let mut kinds = Vec::new();
    let mut form = Form::default();
    let meaning = words(document, schema, &mut kinds, &mut form);
    // "null" at the end, as a reader says it
    kinds.sort_by_key(|kind| kind == "null");
    kinds.dedup();
    let label = said(schema, "title");
    Row {
        under: breaking(under),
        name: breaking(name),
        place: "",
        kind: kinds.join(" | "),
        words: form.words,
        pattern: form.pattern,
        label: if is_of_name(&label, name) {
            String::new()
        } else {
            label
        },
        default: match &schema["default"] {
            Value::Null => String::new(),
            value => value.to_string(),
        },
        meaning: prose(&meaning),
    }
}

/// What the text of a value can be.
#[derive(Default)]
struct Form {
    /// Those of a closed list.
    words: Vec<String>,
    pattern: String,
}

/// Whether a label is the words of the name itself, with or without the unit that ends it: "First seen" of
/// `first_seen_ms`.
fn is_of_name(label: &str, name: &str) -> bool {
    let label = label.to_lowercase().replace([' ', '-'], "_");
    let unit = |unit: &&str| name.strip_suffix(unit) == Some(label.as_str());
    label == name || ["_ms", "_s", "_bytes"].iter().any(unit)
}

/// A name that can go on on the next line after each `.` and `_`, and in the middle of no word.
fn breaking(name: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = "{% for piece in pieces %}{% if !loop.first %}<wbr>{% endif %}{{ piece }}{% endfor %}",
        ext = "html"
    )]
    struct Breaking<'a> {
        pieces: Vec<&'a str>,
    }
    Html::of(&Breaking {
        pieces: name.split_inclusive(['.', '_']).collect(),
    })
}

/// Adds the types of `schema` and its closed words, and gives its description, or else that of the type it refers to.
fn words(document: &Value, schema: &Value, kinds: &mut Vec<String>, form: &mut Form) -> String {
    let mut says = said(schema, "description");
    let named = schema["$ref"].as_str().map(|at| target(document, at));
    let forms = ["anyOf", "oneOf", "allOf"]
        .into_iter()
        .filter_map(|form| schema[form].as_array())
        .flatten();
    for one in named.into_iter().chain(forms) {
        let of_type = words(document, one, kinds, form);
        if says.is_empty() {
            says = of_type;
        }
    }
    let types = match &schema["type"] {
        Value::Array(types) => types.iter().filter_map(Value::as_str).collect(),
        one => one.as_str().into_iter().collect::<Vec<_>>(),
    };
    for kind in types {
        let kind = match (kind, schema["items"].is_object()) {
            ("array", true) => {
                let mut items = Vec::new();
                words(document, &schema["items"], &mut items, form);
                items.dedup();
                format!("array of {}", items.join(" | "))
            }
            _ => kind.to_owned(),
        };
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    let closed = schema["enum"].as_array().into_iter().flatten();
    let one = Some(&schema["const"]).filter(|word| !word.is_null());
    let text = |word: &Value| {
        word.as_str()
            .map_or_else(|| word.to_string(), str::to_owned)
    };
    form.words.extend(closed.chain(one).map(text));
    if let Some(pattern) = schema["pattern"].as_str() {
        form.pattern = pattern.to_owned();
    }
    says
}

/// A sentence whose words between backquotes are code.
fn prose(text: &str) -> Html {
    #[derive(Template)]
    #[template(
        source = "{% for (code, piece) in pieces %}{% if *code %}<code>{{ piece }}</code>{% else %}{{ piece }}{% endif %}{% endfor %}",
        ext = "html"
    )]
    struct Prose<'a> {
        pieces: Vec<(bool, &'a str)>,
    }
    let pieces = text.split('`').enumerate();
    Html::of(&Prose {
        pieces: pieces.map(|(i, piece)| (i % 2 == 1, piece)).collect(),
    })
}
