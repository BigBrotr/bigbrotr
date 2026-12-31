//! What each field of a document says of itself (docs/spec/api.md#openapi): a `description`, what the value is, and a
//! `title`, the label for people. A field writes only what is its own: the rest comes from its name, since one name has
//! one meaning on every surface (docs/spec/README.md#name-rules).

use std::collections::BTreeMap;
use std::sync::LazyLock;

use schemars::Schema;
use serde_json::{Map, Value};

use super::{DOCUMENTS, visit};

/// The description of a field by its name, for a field with no comment of its own.
const COMMON: &[(&str, &str)] = &[
    (
        "addresses",
        "The distinct network addresses, without those of a CDN.",
    ),
    (
        "addresses_cdn",
        "The distinct network addresses in the ranges of a CDN, counted apart.",
    ),
    (
        "as_of_ms",
        "The time of the data, in Unix milliseconds: that of the last write that the answer can hold, or of the read when it reads no event.",
    ),
    ("at_ms", "The time of it, in Unix milliseconds."),
    ("attempts", "The failed attempts in a row."),
    ("bytes", "The size, in bytes."),
    (
        "config_hash",
        "The hash of the configuration that was in force, 64 hex digits.",
    ),
    ("count", "How many there are."),
    (
        "created_at",
        "The time that the author wrote into the event, in Unix seconds.",
    ),
    (
        "declared_nips",
        "The NIPs that the relay says it supports, from its information document.",
    ),
    ("dry_run", "Only the plan was made: nothing was changed."),
    ("ended_ms", "The time of the end, in Unix milliseconds."),
    ("events", "The number of events."),
    (
        "fix",
        "The commands or the steps that repair it, the most likely first.",
    ),
    ("format", "The name of the document and its major version."),
    ("free_bytes", "The free space of the file system, in bytes."),
    (
        "heartbeat_age_s",
        "The seconds since the last sign of life of the role.",
    ),
    ("ip", "The network address that was used."),
    (
        "items",
        "The items, in the order of the list; of a list with pages, those of this page.",
    ),
    ("kind", "The kind number of the events."),
    ("last", "The span up to now that is counted, as `7d`."),
    (
        "low_coverage",
        "The month is covered too little to compare its counts with those of another month.",
    ),
    (
        "network",
        "The network of the relay: `clearnet`, `tor`, `i2p` or `loki`.",
    ),
    (
        "next",
        "The cursor of the next page, to send as `cursor`; null at the end of the list.",
    ),
    (
        "ok",
        "The command found nothing wrong: its exit status is 0.",
    ),
    (
        "open_p50_ms",
        "The median time to open a connection, in milliseconds; null with no value.",
    ),
    ("percent", "A percent, 0 to 100."),
    (
        "plan",
        "The path of the read that was chosen. It is for people: a client does not branch on it.",
    ),
    (
        "read_p50_ms",
        "The median time from a request to its first answer, in milliseconds; null with no value.",
    ),
    (
        "reason",
        "The word for what went wrong; absent when nothing did.",
    ),
    (
        "reason_text",
        "What the relay or the system said, for people; absent when it said nothing.",
    ),
    ("relay", "The URL of the relay."),
    ("relays", "The number of relays."),
    (
        "relays_collected",
        "The relays that this installation collected from in the month.",
    ),
    (
        "relays_covered",
        "Those of the collected relays whose events of the month were all asked for and received.",
    ),
    ("rows", "The number of rows."),
    (
        "run",
        "The number of the run, counted from 1 in this installation.",
    ),
    ("sightings", "The number of sightings."),
    (
        "since_ms",
        "The time since which it is so, in Unix milliseconds.",
    ),
    ("started_ms", "The time of the start, in Unix milliseconds."),
    (
        "t_from",
        "The start of the window of `created_at`, in Unix seconds, included.",
    ),
    (
        "t_to",
        "The end of the window of `created_at`, in Unix seconds, not included.",
    ),
    ("table", "The name of the table."),
    ("url", "The canonical URL of the relay."),
    ("why", "The word of the reason."),
];

/// The names, and the words of a name, whose label has another spelling.
const WORDS: &[(&str, &str)] = &[
    ("24h", "24 h"),
    ("30d", "30 d"),
    ("60s", "60 s"),
    ("api", "API"),
    ("asn", "ASN"),
    ("cdn", "CDN"),
    ("clickhouse", "ClickHouse"),
    ("dns", "DNS"),
    ("http", "HTTP"),
    ("id", "ID"),
    ("ids", "IDs"),
    ("ip", "IP"),
    ("ms", "time taken"),
    ("msat", "amount"),
    ("nip11", "NIP-11"),
    ("nip66", "NIP-66"),
    ("nip77", "NIP-77"),
    ("nip85", "NIP-85"),
    ("nips", "NIPs"),
    ("ok", "OK"),
    ("postgres", "PostgreSQL"),
    ("pubkey", "public key"),
    ("sha256", "SHA-256"),
    ("t_from", "from"),
    ("t_to", "to"),
    ("tcp", "TCP"),
    ("tls", "TLS"),
    ("url", "URL"),
    ("urls", "URLs"),
];

/// The label of a field with no `title` of its own: its name as words, without the unit at its end.
fn title(name: &str) -> String {
    let written = |name: &str| WORDS.iter().find(|(w, _)| *w == name).map(|(_, l)| *l);
    let label = written(name).map(str::to_owned).unwrap_or_else(|| {
        let unit = ["_ms", "_s", "_bytes", "_msat"];
        let bare = unit.iter().find_map(|u| name.strip_suffix(u));
        let mut label = String::new();
        for word in bare.unwrap_or(name).split('_') {
            let is_span = word.starts_with(|c: char| c.is_ascii_digit());
            if !label.is_empty() {
                label.push_str(if is_span { ", " } else { " " });
            }
            label.push_str(written(word).unwrap_or(word));
        }
        label
    });
    let mut chars = label.chars();
    let first = chars.next().map(|c| c.to_ascii_uppercase());
    first.into_iter().chain(chars).collect()
}

/// Gives each property of the schema the `title` and the `description` that its Rust field does not have: the
/// description is that of its type, else the one of its name.
pub(super) fn describe(schema: &mut Schema) {
    let mut whole = std::mem::take(schema).to_value();
    each_object(&mut whole, &mut |object| {
        // the lines of a comment are no lines of the text
        if let Some(Value::String(text)) = object.get_mut("description") {
            let paragraphs = text.split("\n\n").map(|p| p.replace('\n', " "));
            *text = paragraphs.collect::<Vec<_>>().join("\n\n");
        }
    });
    let types: BTreeMap<String, Value> = whole
        .get("$defs")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, def)| {
            Some((format!("#/$defs/{name}"), def.get("description")?.clone()))
        })
        .collect();
    each_object(&mut whole, &mut |object| properties(object, &types));
    if let Value::Object(whole) = whole {
        *schema = whole.into();
    }
}

fn each_object(node: &mut Value, change: &mut dyn FnMut(&mut Map<String, Value>)) {
    match node {
        Value::Object(object) => {
            change(object);
            object
                .values_mut()
                .for_each(|part| each_object(part, change));
        }
        Value::Array(parts) => parts.iter_mut().for_each(|part| each_object(part, change)),
        _ => {}
    }
}

fn properties(object: &mut Map<String, Value>, types: &BTreeMap<String, Value>) {
    let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    for (name, property) in properties {
        // the schema of any value
        if property == &Value::Bool(true) {
            *property = Value::Object(Map::new());
        }
        let Some(property) = property.as_object_mut() else {
            continue;
        };
        property
            .entry("title")
            .or_insert_with(|| Value::String(title(name)));
        if property.contains_key("description") {
            continue;
        }
        let of_type = target(property)
            .and_then(|target| types.get(target))
            .cloned();
        let of_name = || {
            let common = COMMON.iter().find(|(n, _)| n == name);
            common.map(|(_, text)| Value::String((*text).to_owned()))
        };
        if let Some(text) = of_type.or_else(of_name) {
            property.insert("description".to_owned(), text);
        }
    }
}

/// The definition that a property refers to, alone or beside `null`.
fn target(property: &Map<String, Value>) -> Option<&str> {
    if let Some(target) = property.get("$ref") {
        return target.as_str();
    }
    let variants = property.get("anyOf").and_then(Value::as_array)?;
    let mut targets = variants.iter().filter_map(|v| v.get("$ref")?.as_str());
    let target = targets.next()?;
    targets.next().is_none().then_some(target)
}

/// The label of each field (`items[].health`) of the document `name`: its `title` in the schema. A name of no document
/// has none.
// Not a parser: `name` is a key of the table.
pub fn labels(name: &str) -> &'static BTreeMap<String, String> {
    static NONE: BTreeMap<String, String> = BTreeMap::new();
    static LABELS: LazyLock<BTreeMap<&str, BTreeMap<String, String>>> = LazyLock::new(|| {
        let of = |schema: Value| {
            let mut labels = BTreeMap::new();
            visit(&schema, &mut |path, node, _| {
                if let Some(title) = node.get("title").and_then(Value::as_str) {
                    labels.insert(path.to_owned(), title.to_owned());
                }
            });
            labels
        };
        let documents = DOCUMENTS.iter();
        documents
            .map(|document| (document.name, of((document.schema)().to_value())))
            .collect()
    });
    LABELS.get(name).unwrap_or(&NONE)
}

#[cfg(test)]
mod tests {
    use super::title;

    // Property: a label is the name of the field as words: a unit goes, an abbreviation keeps its spelling, a span has its
    // comma. Source of truth: docs/spec/README.md#name-rules (4) and the labels written here.
    #[test]
    fn title_of_a_name() {
        for (name, want) in [
            ("url", "URL"),
            ("as_of_ms", "As of"),
            ("events_30d", "Events, 30 d"),
            ("last_24h", "Last, 24 h"),
            ("nip11", "NIP-11"),
            ("tested_nips", "Tested NIPs"),
            ("open_p50_ms", "Open p50"),
            ("retry_after_s", "Retry after"),
            ("ms", "Time taken"),
            ("t_from", "From"),
            ("max_event_tags", "Max event tags"),
        ] {
            assert_eq!(title(name), want, "{name}");
        }
    }
}
