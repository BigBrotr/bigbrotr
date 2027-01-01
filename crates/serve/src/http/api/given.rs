//! The parameters of the routes as `/openapi.json` tells them (docs/spec/api.md#openapi): the name on the wire, the label
//! for people, the meaning and the values. A handler names its sets in its annotation; the test
//! `openapi::parameters_are_the_ones_read` compares them with what the handler takes.

use bigbrotr_core::doc::{
    Asks, CheckType, DEFAULT_LIMIT, Health, Last, Network, ReadingOutcome, RelayScope, RelayState,
    RelaysBy, Written, words,
};
use bigbrotr_core::filter::MAX_LIMIT;
use bigbrotr_core::reading::LooksAt;
use bigbrotr_pages::things::RelayState as Stands;
use bigbrotr_query::{By as CoverageBy, MOST_ESTIMATED, Socket};
use serde_json::{Value, json};
use utoipa::IntoParams;
use utoipa::openapi::path::{Parameter, ParameterBuilder, ParameterIn, ParameterStyle};
use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, SchemaType, Type};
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
    /// `{relay}`.
    OneRelay = [part("relay", "Relay", "The relay: its scheme, a `/`, its host and its path, as `wss/relay.example`; or \
        its URL in one percent-encoded part.", text())];
    /// `{sha256}`.
    Version = [part("sha256", "Version", "The SHA-256 of the document: 64 hex characters, as `versions[].sha256` gives \
        it.", ObjectBuilder::new().schema_type(Type::String).pattern(Some("^[0-9a-fA-F]{64}$")).into())];
    /// `limit` and `cursor`.
    Paged = [limit(1), cursor()];
    /// `since`, `until` and `month` over the clock of this installation.
    Between = [
        query("since", "From", "The first instant, on the clock of this installation.", time()),
        query("until", "To", "The last instant, itself included.", time()),
        month(),
    ];
    /// The same over the days of `created_at`.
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
    /// Which relays, for a list and for a count.
    Matching = [
        query("scope", "Scope", "The part of the registry. Without it: the collected relays; every known one where collect \
            does not run, with `relay`, and with a `state` other than `active`.", one_of(words::<RelayScope>())),
        query("state", "State", "The states in the registry.", list(one_of(words::<RelayState>()))),
        query("health", "Health", "The verdicts of the census.", list(one_of(words::<Health>()))),
        query("socket", "Socket", "What the live socket of collect to the relay does.", list(one_of(words::<Socket>()))),
        query("network", "Network", "The networks.", list(one_of(words::<Network>()))),
        query("nip", "NIP", "A NIP that the relay has: as the census tested it where it tests the NIP, else as the relay \
            says.", whole(0, 65_535)),
        query("software", "Software", "The software that the relay names, in full or by its name: `strfry`.", text()),
        query("requires", "Requires", "What the relay asks for before it serves.", one_of(words::<Asks>())),
        query("writes", "Writes", "What the relay did with the event of the write probe.", list(one_of(words::<Written>()))),
        query("country", "Country", "The countries of the addresses: two letters of ISO 3166.", list(text())),
        query("relay", "Relay", "The one relay of this URL.", text()),
        query("q", "Host", "A part of the host, in any case.", text()),
    ];
    CountedPer = [query("by", "Per", "What one number counts. Without it: `state`.", one_of(words::<RelaysBy>()))];
    CheckKind = [query("type", "Type", "The type of the check.", one_of(words::<CheckType>()))];
    LooksAtOf = [query("looks_at", "Looks at", "What the reading looked at: what came while it ran, or a time of `created_at`.", one_of(words::<LooksAt>()))];
    Outcome = [query("outcome", "Outcome", "How the reading ended.", one_of(words::<ReadingOutcome>()))];
    CoverageOf = [
        query("by", "Per", "What one item is about. Without it: `relay`.", one_of(words::<CoverageBy>())),
        query("relay", "Relay", "The URL of the relay.", text()),
        query("network", "Network", "The networks.", list(one_of(words::<Network>()))),
        query("state", "State", "How the relay stands now.", list(one_of(words::<Stands>()))),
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

/// A part of the path.
fn part(name: &str, title: &str, meaning: &str, schema: RefOr<Schema>) -> Parameter {
    ParameterBuilder::from(query(name, title, meaning, schema))
        .parameter_in(ParameterIn::Path)
        .required(Required::True)
        .style(None)
        .explode(None)
        .build()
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

/// A time value (docs/spec/api.md#time-values): a client of NIP-01 writes seconds, as a number.
fn time() -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::String, Type::Integer]))
        .examples([
            json!("2026-11-28"),
            json!("2026-11-28T10:30:00Z"),
            json!(1_796_083_200),
            json!("24h"),
        ])
        .into()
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
