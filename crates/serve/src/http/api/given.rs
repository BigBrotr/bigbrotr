//! The parameters of the routes as `/openapi.json` tells them (docs/spec/api.md#openapi): the name on the wire, the label
//! for people, the meaning and the values. A handler names its sets in its annotation; the test
//! `openapi::parameters_are_the_ones_read` compares them with what the handler takes.

use bigbrotr_core::doc::{DEFAULT_LIMIT, Last, Network, words};
use bigbrotr_core::filter::MAX_LIMIT;
use bigbrotr_pages::things::RelayState;
use bigbrotr_query::{By as CoverageBy, MOST_ESTIMATED};
use serde_json::{Value, json};
use utoipa::IntoParams;
use utoipa::openapi::path::{Parameter, ParameterBuilder, ParameterIn, ParameterStyle};
use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Type};
use utoipa::openapi::{RefOr, Required, Schema};

/// Each set of parameters as a type that an annotation can name.
macro_rules! sets {
    ($($(#[$doc:meta])* $set:ident = [$($given:expr),* $(,)?];)*) => {$(
        $(#[$doc])*
        pub(super) struct $set;

        impl IntoParams for $set {
            fn into_params(_: impl Fn() -> Option<ParameterIn>) -> Vec<Parameter> {
                vec![$($given),*]
            }
        }
    )*};
}

sets! {
    /// The keys of the ranking.
    Ranked = [
        query("pubkey", "Key", "One key, in any form of a key: its item and the run.", text()),
        query("min_rank", "Least rank", "The least scaled rank of an item: 0 to 100.", whole(0, 100)),
        query("from", "From", "The key to rank from, in any form of a key: the answer is an estimate by walks over the \
            follow graph of the run. Beside it only `limit`.", text()),
        limit_to(1, MOST_ESTIMATED, "The most items of one page: 500, or 1000 of an estimate."),
        cursor(),
    ];
    /// `limit` and `cursor`.
    Paged = [limit(1), cursor()];
    /// `since`, `until` and `month` over the days of `created_at`.
    Days = [
        query("since", "From", "The first day or month of `created_at`: `2026-11-28` or `2026-11`.", text()),
        query("until", "To", "The last day or month of `created_at`, itself included.", text()),
        month(),
    ];
    AsOf = [query("as_of", "As of", "The insert day whose numbers are asked, `2026-12-09`: the same day gives the same \
        numbers. Without it: the last complete day.",
        ObjectBuilder::new().schema_type(Type::String).pattern(Some(r"^\d{4}-\d{2}-\d{2}$")).into())];
    HowFar = [query("last", "How far back", "The last 24 hours by hour, the last 30 days by day, or the last 392 \
        days by two weeks. Without it: `day`.", one_of(words::<Last>()))];
    CoverageOf = [
        query("by", "Per", "What one item is about. Without it: `relay`.", one_of(words::<CoverageBy>())),
        query("relay", "Relay", "The URL of the relay.", text()),
        query("network", "Network", "The networks.", list(one_of(words::<Network>()))),
        query("state", "State", "How the relay stands now.", list(one_of(words::<RelayState>()))),
    ];
}

fn cursor() -> Parameter {
    query(
        "cursor",
        "Cursor",
        "The `next` of the page before, with the same filter.",
        text(),
    )
}

fn limit(least: u16) -> Parameter {
    limit_to(least, MAX_LIMIT, "The most items of one page.")
}

fn limit_to(least: u16, most: u16, meaning: &str) -> Parameter {
    let schema = ObjectBuilder::new()
        .schema_type(Type::Integer)
        .minimum(Some(least))
        .maximum(Some(most))
        .default(Some(json!(DEFAULT_LIMIT)));
    query("limit", "Items per page", meaning, schema.into())
}

fn month() -> Parameter {
    let schema = ObjectBuilder::new()
        .schema_type(Type::String)
        .pattern(Some(r"^\d{4}-\d{2}$"));
    query(
        "month",
        "Month",
        "One month, `2026-11`, in place of `since` and `until`.",
        schema.into(),
    )
}

/// A parameter with its label as the title of its schema: the format gives a parameter none of its own. A list takes
/// its values with commas.
fn query(name: &str, title: &str, meaning: &str, mut schema: RefOr<Schema>) -> Parameter {
    let is_list = matches!(&schema, RefOr::T(Schema::Array(_)));
    match &mut schema {
        RefOr::T(Schema::Object(object)) => object.title = Some(title.to_owned()),
        RefOr::T(Schema::Array(array)) => array.title = Some(title.to_owned()),
        _ => {}
    }
    ParameterBuilder::new()
        .name(name)
        .parameter_in(ParameterIn::Query)
        .description(Some(meaning))
        .required(Required::False)
        .style(is_list.then_some(ParameterStyle::Form))
        .explode(is_list.then_some(false))
        .schema(Some(schema))
        .build()
}

fn text() -> RefOr<Schema> {
    ObjectBuilder::new().schema_type(Type::String).into()
}

fn whole(least: u16, most: u16) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::Integer)
        .minimum(Some(least))
        .maximum(Some(most))
        .into()
}

/// One word of a closed list.
fn one_of(words: Vec<Value>) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .enum_values(Some(words))
        .into()
}

fn list(item: RefOr<Schema>) -> RefOr<Schema> {
    ArrayBuilder::new().items(item).into()
}
