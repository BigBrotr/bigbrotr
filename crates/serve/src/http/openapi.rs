//! The OpenAPI document (docs/spec/api.md#openapi): what the annotation of each handler says, what the place of its
//! route adds, and the schema of each document from its Rust type, the one that `bigbrotr schema json` prints.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{DOCUMENTS, ProblemType, RouteAccess};
use bigbrotr_query::config;
use serde_json::{Map, Value, json};
use utoipa::openapi::Required;
use utoipa::openapi::path::{
    HttpMethod, Operation, OperationBuilder, Parameter, ParameterBuilder, ParameterIn, Paths,
};
use utoipa::openapi::request_body::RequestBodyBuilder;
use utoipa::openapi::response::{Response, ResponseBuilder};
use utoipa::openapi::schema::Type;
use utoipa::openapi::security::SecurityRequirement;
use utoipa::openapi::{AllOfBuilder, ArrayBuilder, ObjectBuilder, OneOfBuilder};
use utoipa::openapi::{ContentBuilder, InfoBuilder, OpenApi, Ref, RefOr, Schema};

use super::routes::name;
use crate::place::events::OF_THE_BODY;
use crate::place::{self, Served};

/// The name of the token in the security of an operation.
const BEARER: &str = "bearer";

/// The answer `200` with the document `format`, as `bigbrotr.event/1`. A type that is no document has no schema here.
pub(super) fn answer(format: &str) -> Response {
    let answer = ResponseBuilder::new().description(format);
    match name_of(format) {
        Some(name) => {
            let schema = Ref::from_schema_name(name);
            let example = example(name).and_then(|text| serde_json::from_str::<Value>(text).ok());
            let content = ContentBuilder::new().schema(Some(schema)).example(example);
            let content = content.build();
            answer.content("application/json", content).build()
        }
        None => answer.build(),
    }
}

/// The answer `200` with one of two documents, which the parameters choose. The first gives the name.
pub(super) fn either(formats: [String; 2]) -> Response {
    let names: Vec<&str> = formats
        .iter()
        .filter_map(|format| name_of(format))
        .collect();
    let one = names.iter().fold(OneOfBuilder::new(), |one, name| {
        one.item(Ref::from_schema_name(*name))
    });
    let example = names.iter().find_map(|name| example(name));
    let example = example.and_then(|text| serde_json::from_str::<Value>(text).ok());
    let content = ContentBuilder::new()
        .schema(Some(Schema::from(one)))
        .example(example);
    ResponseBuilder::new()
        .description(formats.join(" or "))
        .content("application/json", content.build())
        .build()
}

/// An answer with this document: the golden file of its type, which a test holds equal to it.
pub(crate) fn example(name: &str) -> Option<&'static str> {
    macro_rules! golden {
        ($($name:literal)*) => {
            match name {
                $($name => Some(include_str!(concat!("../../../core/tests/golden/", $name, "-1.json"))),)*
                "config" => Some(include_str!("../../../query/tests/golden/config-1.json")),
                _ => None,
            }
        };
    }
    golden! {
        "author" "checks" "count" "coverage" "event" "event_relays" "events" "index" "meta" "nip11" "nip11_doc" "rank" "rank_estimate" "readings" "relay"
        "relay_counts" "relays" "resolve" "status" "status.hours"
    }
}

/// `event` of `bigbrotr.event/1`.
fn name_of(format: &str) -> Option<&str> {
    Some(format.strip_prefix("bigbrotr.")?.split_once('/')?.0)
}

/// What a place says of its data. Its name is its path: `readEventRelays`.
pub(super) fn place<P: Served>() -> Operation {
    let text = || ObjectBuilder::new().schema_type(Type::String);
    let parameter = |name: &str, says: &str, place: ParameterIn| {
        let is_path = matches!(place, ParameterIn::Path);
        let parameter = ParameterBuilder::new().name(name).parameter_in(place);
        parameter
            .required(if is_path {
                Required::True
            } else {
                Required::False
            })
            .description(Some(says))
            .schema(Some(Schema::from(text().title(Some(name)))))
            .build()
    };
    let of_path = P::NAMES.iter();
    let of_path = of_path.map(|(name, says)| parameter(name, says, ParameterIn::Path));
    let names = place::parameters::<P>();
    let of_query = names.iter();
    let of_query =
        of_query.map(|name| parameter(name, &place::says::<P>(name), ParameterIn::Query));
    let parameters = of_path.chain(of_query);
    let example = serde_json::from_str::<Value>(P::EXAMPLE).ok();
    let whole = ContentBuilder::new().schema(Some(Ref::from_schema_name(P::NAME)));
    let whole = whole.example(example);
    let answer = ResponseBuilder::new()
        .description(P::NAME)
        .content("application/json", whole.build());
    let answer =
        ["text/csv", "text/tab-separated-values"]
            .into_iter()
            .fold(answer, |answer, media| {
                let rows = Some(Schema::from(text()));
                answer.content(media, ContentBuilder::new().schema(rows).build())
            });
    // the first name in the address is of what the words say, and each later one is a place of its own: `/tag/{name}/{value}`
    let (names, words): (Vec<&str>, Vec<&str>) =
        P::DATA.split('/').partition(|word| word.starts_with('{'));
    let names = names.iter().skip(1);
    let names = names.map(|name| name.trim_matches(['{', '}', '*']));
    let words = words.iter().copied().chain(names);
    let words = words.flat_map(|word| word.split('-'));
    let id = words.fold("read".to_owned(), |id, word| {
        let (first, rest) = word.split_at(word.len().min(1));
        id + &first.to_uppercase() + rest
    });
    OperationBuilder::new()
        .operation_id(Some(id))
        .summary(Some(P::SAYS))
        .parameters(Some(parameters))
        .response("200", answer)
        .build()
}

/// `operation`, the one of the list of events, for a request whose body is the filter.
pub(super) fn by_filter(mut operation: Operation) -> Operation {
    let one = |of: Type| ObjectBuilder::new().schema_type(of);
    let many = |of: Type| ArrayBuilder::new().items(one(of).build());
    let filter = one(Type::Object)
        .description(Some(
            "A filter of NIP-01, with `search` of NIP-50; `#t` and each other letter have a list of values.",
        ))
        .property("ids", many(Type::String))
        .property("authors", many(Type::String))
        .property("kinds", many(Type::Integer))
        .property("since", one(Type::Integer))
        .property("until", one(Type::Integer))
        .property("limit", one(Type::Integer))
        .property("search", one(Type::String))
        .examples([json!({"kinds": [1], "#t": ["nostr"], "limit": 20})]);
    let body = ContentBuilder::new().schema(Some(Schema::from(filter.build())));
    let body = RequestBodyBuilder::new()
        .content("application/json", body.build())
        .required(Some(Required::True))
        .build();
    let is_beside = |one: &RefOr<Parameter>| match one {
        RefOr::T(one) => !OF_THE_BODY.contains(&one.name.as_str()),
        RefOr::Ref(_) => false,
    };
    operation.operation_id = Some("askEvents".to_owned());
    operation.request_body = Some(RefOr::T(body));
    operation
        .parameters
        .iter_mut()
        .for_each(|all| all.retain(is_beside));
    operation
}

/// `operation` with what its place says: its name, who may ask, and the errors that it can answer.
pub(super) fn placed(
    mut operation: Operation,
    method: &HttpMethod,
    path: &str,
    access: RouteAccess,
) -> Operation {
    let document = match operation.responses.responses.get("200") {
        Some(RefOr::T(answer)) => name_of(&answer.description),
        _ => None,
    };
    if let Some(document) = document {
        let words = document.split(['.', '_']).map(|word| {
            let (first, rest) = word.split_at(word.len().min(1));
            format!("{}{rest}", first.to_uppercase())
        });
        let of = name(method).to_lowercase();
        operation.operation_id = Some(of + &words.collect::<String>());
    }
    let security = match access {
        RouteAccess::Ops => vec![SecurityRequirement::new(BEARER, ["ops"])],
        // In `public` mode a reader needs no token.
        RouteAccess::Public => vec![
            SecurityRequirement::new(BEARER, ["read"]),
            SecurityRequirement::default(),
        ],
    };
    operation.security = Some(security);
    let answers = &mut operation.responses.responses;
    let same = "The reader has this answer: `if-none-match` holds its `etag`.";
    if *method == HttpMethod::Get {
        let same = ResponseBuilder::new().description(same).build();
        answers.insert("304".to_owned(), same.into());
    }
    let problems = problems(&operation, method, path, access);
    for kind in &problems {
        let status = kind.status();
        let together = problems.iter().filter(|other| other.status() == status);
        let refused = refused(together.copied().collect());
        let answers = &mut operation.responses.responses;
        answers.insert(status.to_string(), refused.into());
    }
    operation
}

/// The answer with one of these problems, which have one status.
fn refused(kinds: Vec<ProblemType>) -> Response {
    let names: Vec<&str> = kinds.iter().map(|kind| kind.name()).collect();
    let types = kinds.iter().map(|kind| Value::from(kind.uri()));
    let one = ObjectBuilder::new().property(
        "type",
        ObjectBuilder::new()
            .schema_type(Type::String)
            .title(Some("Type"))
            .description(Some(
                "What went wrong: the types that this status stands for here.",
            ))
            .enum_values(Some(types)),
    );
    let schema = AllOfBuilder::new()
        .item(Ref::from_schema_name("problem"))
        .item(one);
    let content = ContentBuilder::new()
        .schema(Some(Schema::from(schema)))
        .build();
    ResponseBuilder::new()
        .description(names.join(", "))
        .content("application/problem+json", content)
        .build()
}

/// The errors of an operation: those of every request, of its parameters, and of the engines that it reads.
fn problems(
    operation: &Operation,
    method: &HttpMethod,
    path: &str,
    access: RouteAccess,
) -> Vec<ProblemType> {
    let parameters = operation.parameters.iter().flatten();
    let takes: Vec<&str> = parameters
        .filter_map(|parameter| match parameter {
            RefOr::T(parameter) => Some(parameter.name.as_str()),
            RefOr::Ref(_) => None,
        })
        .collect();
    let takes = |name: &str| takes.contains(&name);
    let group = path.split('/').nth(2).unwrap_or_default();
    // The rest is about this process, and asks ClickHouse nothing or answers without it.
    let reads_record = !matches!(group, "" | "meta" | "status" | "config");
    let names_event = matches!(group, "event" | "events" | "resolve");
    let searches = takes("search") || (group == "events" && *method == HttpMethod::Post);
    let when = [
        (true, ProblemType::InvalidFilter),
        (takes("cursor"), ProblemType::CursorFilterMismatch),
        (true, ProblemType::TokenRequired),
        (access == RouteAccess::Ops, ProblemType::TokenScope),
        (
            path.contains('{')
                || takes("relay")
                || matches!(group, "resolve" | "rank")
                || *method == HttpMethod::Post,
            ProblemType::NotFound,
        ),
        (*method == HttpMethod::Post, ProblemType::BodyTooLarge),
        (reads_record, ProblemType::QueryTooBroad),
        (takes("as_of"), ProblemType::CutNotKept),
        (searches, ProblemType::SearchUnavailable),
        (access == RouteAccess::Public, ProblemType::RateLimited),
        (true, ProblemType::Internal),
        (group == "status", ProblemType::StatusRow),
        (group == "status", ProblemType::NoStatus),
        (names_event, ProblemType::IndexIncomplete),
        (searches, ProblemType::SearchBuilding),
        (group == "rank", ProblemType::RankUnavailable),
        (access == RouteAccess::Public, ProblemType::Busy),
        (
            group != "config" && !group.is_empty(),
            ProblemType::StoreUnavailable,
        ),
    ];
    when.into_iter()
        .filter_map(|(holds, kind)| holds.then_some(kind))
        .collect()
}

/// The document of `paths`: for people too, so one value a line.
pub(super) fn text(paths: Paths, answers: BTreeMap<&'static str, Value>) -> String {
    let info = InfoBuilder::new()
        .title("BigBrotr")
        .description(Some(
            "The read-only API of one BigBrotr installation, a Nostr observatory and archive.",
        ))
        .version(env!("CARGO_PKG_VERSION"))
        .build();
    let mut document = serde_json::to_value(OpenApi::new(info, paths)).unwrap_or_default();
    // The types of utoipa hold a part of JSON Schema; the schemas of the documents use all of it.
    document["components"] = json!({
        "schemas": schemas(answers),
        "securitySchemes": { BEARER: {
            "type": "http",
            "scheme": "bearer",
            "description": "A token of this installation, with the scope `read` or `ops`. A `public` installation also \
                            answers without one.",
        } },
    });
    let mut text = serde_json::to_string_pretty(&document).unwrap_or_default();
    text.push('\n');
    text
}

/// The schema of each document by its name, and beside them the types that they share: a client generator looks for a
/// type there and nowhere else.
fn schemas(answers: BTreeMap<&'static str, Value>) -> Map<String, Value> {
    let mut all = Map::new();
    let documents = DOCUMENTS.iter().chain([&config::DOCUMENT]);
    let documents = documents.map(|document| (document.name, Value::from((document.schema)())));
    let documents = documents.map(|(name, schema)| (name, schema, String::new()));
    // the types of a place have its name before them: two places can have a type of one name
    let answers = answers.into_iter();
    let answers = answers.map(|(name, schema)| (name, schema, format!("{name}.")));
    for (name, mut schema, of) in documents.chain(answers) {
        to_components(&mut schema, &of);
        if let Value::Object(schema) = &mut schema {
            // the names of a document that stands alone
            schema.remove("$schema");
            schema.remove("$id");
            if let Some(Value::Object(shared)) = schema.remove("$defs") {
                let shared = shared.into_iter();
                all.extend(shared.map(|(name, schema)| (of.clone() + &name, schema)));
            }
        }
        all.insert(name.to_owned(), schema);
    }
    all
}

/// Each reference to a type beside the document as one to the components, `of` before its name.
fn to_components(schema: &mut Value, of: &str) {
    match schema {
        Value::Object(object) => {
            for (key, value) in object {
                match value.as_str().and_then(|to| to.strip_prefix("#/$defs/")) {
                    Some(shared) if key == "$ref" => {
                        *value = Value::from(format!("#/components/schemas/{of}{shared}"));
                    }
                    _ => to_components(value, of),
                }
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|value| to_components(value, of)),
        _ => {}
    }
}
