//! The parameters of the routes as `/openapi.json` tells them (docs/spec/api.md#openapi): the name on the wire, the label
//! for people, the meaning and the values. A handler names its sets in its annotation; the test
//! `openapi::parameters_are_the_ones_read` compares them with what the handler takes.

use bigbrotr_core::Method;
use bigbrotr_core::doc::{
    AUTHOR_SHARE, Asks, By, CensusFact, CensusScope, CheckType, Common, Compare, CountBy,
    GROUP_CONTAINMENT, GROUP_MIN_SHARED, GroupBy, Headline, Health, Last, MIN_ANSWERS, MIN_CHECKS,
    Network, Only, Period, PresenceWord, REACH_DAYS, RELAY_SHARE, Reference, RelayScope,
    RelayState, RelaysBy, Written, ZapTarget, words,
};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::session::Status;
use bigbrotr_query::filter::{DEFAULT_LIMIT, EventSort, MAX_LIMIT};
use bigbrotr_query::stats::{MAX_REACH_DAYS, MOST_LARGEST, Sort as StatsSort, SpotCheckSort};
use bigbrotr_query::{By as CoverageBy, MOST_ESTIMATED, Socket, Sort};
use serde_json::{Value, json};
use utoipa::openapi::path::{Parameter, ParameterBuilder, ParameterIn, ParameterStyle};
use utoipa::openapi::schema::{
    AdditionalProperties, ArrayBuilder, ObjectBuilder, SchemaType, Type,
};
use utoipa::openapi::{RefOr, Required, Schema};
use utoipa::{IntoParams, PartialSchema, ToSchema};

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
    /// `{id}` of an event.
    EventId = [part("id", "Event", "The event: 64 hex characters, `note1…` or `nevent1…`; or the current version of a \
        coordinate, `naddr1…` or `kind:pubkey:d` with each `:` as it is or as `%3A`.", text())];
    /// `{pubkey}`.
    Author = [part("pubkey", "Author", "The key of the author: 64 hex characters, `npub1…` or `nprofile1…`.", text())];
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
    /// The same and `format`, of a list that is a file too.
    PagedOrFile = [
        limit(1),
        cursor(),
        query("format", "Format", "`csv`: the page as a file, one row per item. Without it: the JSON document.",
            one_of(vec!["csv".into()])),
    ];
    At = [query("at", "At", "The instant of the answer, on the clock of this installation. Without it: now.", time())];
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
    /// The periods of a statistic.
    Periods = [
        query("since", "From", "The first day or month of `created_at`: `2026-11-28` or `2026-11`; `all`: from the first \
            one. Without it: the last 30 days of a question by day, the last 12 months of one by month.", text()),
        query("until", "To", "The last day or month of `created_at`, itself included.", text()),
        month(),
    ];
    /// The same over the clock of this installation, for a question whose months are those of its requests.
    AskedPeriods = [
        query("since", "From", "The first day or month in which this installation asked: `2026-11-28` or `2026-11`; \
            `all`: from the first one. Without it: the last 12 months.", text()),
        query("until", "To", "The last day or month in which it asked, itself included.", text()),
        month(),
    ];
    /// The same over the ended days of the census.
    CensusDays = [
        query("since", "From", "The first ended UTC day or month of the census: `2026-11-28` or `2026-11`; `all`: from \
            the first one. Without it: the last 30 days.", text()),
        query("until", "To", "The last day or month, itself included.", text()),
        month(),
    ];
    AsOf = [query("as_of", "As of", "The insert day whose numbers are asked, `2026-12-09`: the same day gives the same \
        numbers. Without it: the last complete day.",
        ObjectBuilder::new().schema_type(Type::String).pattern(Some(r"^\d{4}-\d{2}-\d{2}$")).into())];
    Kinds = [kinds()];
    /// The kinds of a question that counts them alone or together.
    OfKinds = [
        query("by", "Per", "What one item counts together. Without it: `kind`.", one_of(words::<By>())),
        kinds(),
        families("The families of kinds of the registry, with `by=kind` and not beside `kinds`. The question of the \
            events takes them with `by=all` too."),
        most_first(),
    ];
    /// The order of a question whose relays have a period each.
    MostFirst = [most_first()];
    /// The lines of the kind registry.
    Registry = [kinds(), families("The families of kinds; not beside `kinds`.")];
    Headlines = [query("name", "Headlines", "The numbers. Without it: every one.", list(one_of(words::<Headline>())))];
    HowFar = [query("last", "How far back", "The last 24 hours by hour, the last 30 days by day, or the last 392 \
        days by two weeks. Without it: `day`.", one_of(words::<Last>()))];
    Grouped = [query("period", "Period", "The length of the period of one item.", one_of(words::<Period>()))];
    Against = [query("compare", "Compare", "The period that each item stands against: the one before, or the same one a year \
        before. Without it: none.", one_of(words::<Compare>()))];
    CountedBy = [query("count_by", "Counted by", "How a relay counts as one that has the event.",
        one_of(words::<CountBy>()))];
    CitedBy = [
        query("reference", "Reference", "How an event refers to another one. Without it: in any of the ways, and an \
            author counts once.", one_of(words::<Reference>())),
        query("only", "Only", "`stored`: the events of this record alone. Without it: also those of which only the \
            references are here.", one_of(words::<Only>())),
    ];
    /// Whose receipts an item has.
    ZappedOnes = [
        query("target_type", "Target type", "One item a month for each target of this type: `p` the receivers, `e` the \
            zapped events, `P` the stated senders. With neither this nor `target`: one item a month, of every receipt.",
            one_of(words::<ZapTarget>())),
        query("target", "Target", "One key or one event: 64 hex characters, `npub1…`, `nprofile1…`, `note1…` or `nevent1…`.",
            text()),
    ];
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
    RelayOrder = [query("sort", "Sort", "The field that orders the list, with its one direction. Without it: \
        `events_30d`, and `events` where collect does not run.", one_of(words::<Sort>()))];
    CountedPer = [query("by", "Per", "What one number counts. Without it: `state`.", one_of(words::<RelaysBy>()))];
    CheckKind = [query("type", "Type", "The type of the check.", one_of(words::<CheckType>()))];
    SessionMethod = [query("method", "Method", "How collect read the relay.", one_of(words::<Method>()))];
    Ended = [query("status", "Status", "How it ended.", one_of(words::<Status>()))];
    /// The relays of one event: the ones with these words, or one relay.
    Holders = [
        query("presence", "Presence", "The presence words. Without it: `served` and `announced`.",
            list(one_of(words::<PresenceWord>()))),
        query("relay", "Relay", "The one relay of this URL, whatever its word; not beside `presence` or `cursor`.",
            text()),
    ];
    CoverageOf = [
        query("by", "Per", "What one item is about. Without it: `relay`.", one_of(words::<CoverageBy>())),
        query("relay", "Relay", "The URL of the relay.", text()),
        query("network", "Network", "The networks.", list(one_of(words::<Network>()))),
        query("state", "State", "The states of the relay in the registry.", list(one_of(words::<RelayState>()))),
    ];
    Overlap = [
        query("relay", "Relay", "The URL of a relay: only its pairs.", text()),
        query("relay_a", "First relay", "The URL of one relay of a pair; needs `relay_b`.", text()),
        query("relay_b", "Second relay", "The URL of the other relay of the pair; needs `relay_a`.", text()),
        query("largest", "Largest relays", "Only the pairs between so many relays, those with the most events of the month; \
            not beside `relay`, `relay_a` or `relay_b`.", whole(2, MOST_LARGEST)),
        query("group_containment", "Containment of a group", "The share of the events of the smaller relay that the \
            other one has too, from which two relays are in one group: 0 to 1.", share(GROUP_CONTAINMENT)),
        query("group_min_shared", "Shared events of a group", "The least number of shared events of two relays in one \
            group.", from(0, json!(GROUP_MIN_SHARED))),
    ];
    /// One relay, of a question that takes it or every one.
    OfRelay = [query("relay", "Relay", "The URL of a relay: only its items.", text())];
    Answered = [
        query("min_answers", "Fewest answers", "A share of fewer answers than this one is null.",
            from(0, json!(MIN_ANSWERS))),
        query("sort", "Sort", "The order: `not_served_share` or `served_share`, the largest first and a null share last, \
            or `relay`. Without it: `not_served_share`.", one_of(words::<SpotCheckSort>())),
    ];
    StandingOut = [
        query("author_share", "Share of an author", "The least missing share of an author that stands out: 0 to 1.",
            share(AUTHOR_SHARE)),
        query("relay_share", "Share of the relay", "An author stands out only where the missing share of the relay and \
            kind is below this one: 0 to 1.", share(RELAY_SHARE)),
    ];
    Measured = [
        query("days", "Days", "The window: this many ended UTC days, up to the last one of the census.",
            ObjectBuilder::new().schema_type(Type::Integer).minimum(Some(1)).maximum(Some(MAX_REACH_DAYS))
                .default(Some(json!(REACH_DAYS))).into()),
        query("min_checks", "Fewest checks", "The share of a relay with fewer checks in the window is null.",
            from(0, json!(MIN_CHECKS))),
        query("network", "Network", "The relays of one network: a time over Tor compares with no other.",
            one_of(words::<Network>())),
    ];
    /// The fact of the census, and of which relays.
    Fact = [
        query("by", "Per", "The fact that each item has one value of. Without it: `all`, one item a day.",
            one_of(CensusFact::EVERY.map(|f| json!(f.as_str())).to_vec())),
        query("scope", "Scope", "`answered`: the relays that answered a check on the day. `known`: every relay that this \
            installation knew at its end. Without it: `answered`.",
            one_of(CensusScope::EVERY.map(|s| json!(s.as_str())).to_vec())),
    ];
    InCommon = [query("by", "Per", "One item for each group of relays with the same value of this. Without it: one item \
        for each of these properties, of all its groups together.",
        one_of(Common::EVERY.map(|c| json!(c.as_str())).to_vec()))];
    Identifier = [ParameterBuilder::from(query("q", "Identifier", "An id, a key, a coordinate, a NIP-19 text or the \
        URL of a relay.", text())).required(Required::True).build()];
    /// The events of a filter (docs/spec/api.md#query-encoding).
    EventFilter = [
        query("ids", "Ids", "The ids of events, each in any form of an event id.", list(text())),
        ParameterBuilder::from(query("coordinates", "Coordinates", "The coordinates of replaceable events, `naddr1…` or \
            `kind:pubkey:d`. In a URL repeat the parameter: a coordinate can hold a comma.", list(text())))
            .explode(Some(true)).build(),
        query("authors", "Authors", "The keys of the authors, each in any form of a key.", list(text())),
        query("kinds", "Kinds", "The event kinds.", list(whole(0, 65_535))),
        tags(),
        query("since", "From", "The first `created_at`.", time()),
        query("until", "To", "The last `created_at`, itself included. With none, a list ends 15 minutes after the request.", time()),
        month(),
        query("relay", "Relay", "The URL of a relay: only the events that it gave.", text()),
    ];
    /// What only a list of events takes.
    EventOrder = [
        query("sort", "Sort", "The field that orders the list. Without it: `created_at`, the newest first; \
            `arrived_ms` follows new data, the first that came first. With `since=48h` too it leaves out each event created \
            before that, so the history that the installation still fetches; for the past take the files that its operator \
            makes with `bigbrotr export`.",
            one_of(EventSort::ALL.iter().map(|s| json!(s.as_str())).collect())),
        query("arrived_since", "Arrived from", "The first arrival, on the clock of this installation; only with \
            `sort=arrived_ms`.", time()),
        query("with", "With", "What each event has beside it: `relays`, the relays that it was seen on. A page then has \
            at most 100 events.", list(one_of(vec![json!("relays")]))),
        query("arrived_until", "Arrived to", "The last arrival, itself included; only with `sort=arrived_ms`.", time()),
    ];
    /// The page of a list of events; a limit of 0 asks only for the state of the list.
    EventPage = [limit(0), cursor()];
    Cursor = [cursor()];
    CountGroups = [query("by", "Per", "The groups that get a number of their own: the UTC days or months of \
        `created_at`, or the kinds. Without it: only the one number.", one_of(words::<GroupBy>()))];
    /// The limit of a list in a count, so the filter of a list can be asked as it is.
    NoPage = [ParameterBuilder::from(limit(0)).description(Some("A count has no page: this changes nothing.")).build()];
}

/// The body of a query (docs/spec/api.md#query-encoding): the fields of the filter, each as its parameter is, and the
/// tags by their own names.
pub(super) struct FilterBody;

impl PartialSchema for FilterBody {
    fn schema() -> RefOr<Schema> {
        let given = [
            EventFilter::into_params(|| None),
            EventOrder::into_params(|| None),
        ];
        let given = given.into_iter().flatten().chain([limit(0)]);
        let mut body = ObjectBuilder::new();
        for parameter in given.filter(|parameter| parameter.name != TAGS) {
            let mut schema = parameter.schema.unwrap_or_else(text);
            if let RefOr::T(Schema::Object(object)) = &mut schema {
                object.description = parameter.description;
            } else if let RefOr::T(Schema::Array(array)) = &mut schema {
                array.description = parameter.description;
            }
            body = body.property(parameter.name, schema);
        }
        let mut values = ArrayBuilder::new().items(text());
        values = values.title(Some("Tags"));
        values = values.description(Some("The values of a tag, at its name `#t`."));
        let tags = AdditionalProperties::RefOr(values.into());
        body.additional_properties(Some(tags)).into()
    }
}

impl ToSchema for FilterBody {}

fn kinds() -> Parameter {
    query(
        "kinds",
        "Kinds",
        "The event kinds, 0 to 65535. Without it: every kind.",
        list(whole(0, 65_535)),
    )
}

fn most_first() -> Parameter {
    query(
        "sort",
        "Sort",
        "The order: `start`, the oldest period first, or `events`, the most events first, for one period alone. Without it: \
         `start`.",
        one_of(words::<StatsSort>()),
    )
}

fn families(meaning: &str) -> Parameter {
    query(
        "family",
        "Families",
        meaning,
        list(one_of(words::<Family>())),
    )
}

/// The name of the parameters of the tags, which have names of their own.
const TAGS: &str = "tags";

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

/// The filter on tags. No parameter of the OpenAPI format has a name with a hole, but an object whose keys become the
/// parameters does the same.
fn tags() -> Parameter {
    let names = ObjectBuilder::new()
        .schema_type(Type::String)
        .pattern(Some("^#[A-Za-z]$"));
    let schema = ObjectBuilder::new()
        .schema_type(Type::Object)
        .title(Some("Tags"))
        .property_names(Some(Schema::from(names)))
        .additional_properties(Some(AdditionalProperties::RefOr(list(text()))));
    ParameterBuilder::new()
        .name(TAGS)
        .parameter_in(ParameterIn::Query)
        .description(Some(
            "The values of a tag, by its letter: the parameter `#t`, written `%23t`. A value is never split at a comma: \
             repeat the parameter.",
        ))
        .style(Some(ParameterStyle::Form))
        .explode(Some(true))
        .schema(Some(Schema::from(schema)))
        .build()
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

/// A whole number from `least` on, with the one that stands for none given.
fn from(least: u16, start: Value) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::Integer)
        .minimum(Some(least))
        .default(Some(start))
        .into()
}

/// A share, with the one that stands for none given.
fn share(start: f64) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::Number)
        .minimum(Some(0.0))
        .maximum(Some(1.0))
        .default(Some(json!(start)))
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
