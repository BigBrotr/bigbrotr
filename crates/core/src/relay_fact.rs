//! What stays for days at a relay: the document in which it says what it is, its certificate, its addresses, whose network
//! they are in, and its server. These rules read a document and tell whether a value is another one. Who asks, and when, is
//! not known here.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FactName {
    /// `doc`, or null when the answer is no JSON object, or one of over `LEVELS`; `unread`, the fields that cannot be read
    /// and why; `bytes`.
    Document,
    /// `verify`, `ok` or why not; `issuer`, `not_before_ms`, `not_after_ms`, `fingerprint`, `names`, `key`, `protocol`.
    Certificate,
    /// `a`, `aaaa`, `cname`, `ns`.
    Addresses,
    /// `asn`, `company`, `prefix`, and `cdn`, whose network then hides the one of the relay.
    Network,
    /// `country`, `lat`, `lon`, `accuracy_km`. None behind a CDN.
    Country,
    /// `server`, the word that it gives itself.
    Server,
}

impl FactName {
    pub const ALL: [FactName; 6] = [
        FactName::Document,
        FactName::Certificate,
        FactName::Addresses,
        FactName::Network,
        FactName::Country,
        FactName::Server,
    ];

    pub fn word(self) -> &'static str {
        match self {
            FactName::Document => "document",
            FactName::Certificate => "certificate",
            FactName::Addresses => "addresses",
            FactName::Network => "network",
            FactName::Country => "country",
            FactName::Server => "server",
        }
    }

    pub fn of_word(word: &str) -> Option<FactName> {
        FactName::ALL.into_iter().find(|n| n.word() == word)
    }
}

/// The forms that NIP-11 gives to a field. Each one is also the word for a value that has another form.
const TEXT: &str = "not a text";
const KEY: &str = "not a key of 64 hex characters";
const TEXTS: &str = "not a list of texts";
const NIPS: &str = "not a list of NIP numbers";
const COUNT: &str = "not a whole number";
const YES: &str = "not true or false";
const OBJECT: &str = "not an object";
const OBJECTS: &str = "not a list of objects";

const FIELDS: [(&str, &str); 32] = [
    ("name", TEXT),
    ("description", TEXT),
    ("banner", TEXT),
    ("icon", TEXT),
    ("contact", TEXT),
    ("software", TEXT),
    ("version", TEXT),
    ("terms_of_service", TEXT),
    ("privacy_policy", TEXT),
    ("posting_policy", TEXT),
    ("payments_url", TEXT),
    ("pubkey", KEY),
    ("self", KEY),
    ("supported_nips", NIPS),
    ("relay_countries", TEXTS),
    ("language_tags", TEXTS),
    ("tags", TEXTS),
    ("attributes", TEXTS),
    ("retention", OBJECTS),
    ("fees", OBJECT),
    ("limitation", OBJECT),
    ("limitation/max_message_length", COUNT),
    ("limitation/max_subscriptions", COUNT),
    ("limitation/max_limit", COUNT),
    ("limitation/max_event_tags", COUNT),
    ("limitation/max_content_length", COUNT),
    ("limitation/min_pow_difficulty", COUNT),
    ("limitation/created_at_lower_limit", COUNT),
    ("limitation/created_at_upper_limit", COUNT),
    ("limitation/auth_required", YES),
    ("limitation/payment_required", YES),
    ("limitation/restricted_writes", YES),
];

/// Some relays count these on with the clock, so each answer has others.
const MOVING: [&str; 2] = ["created_at_lower_limit", "created_at_upper_limit"];

/// The most lists and objects inside each other in a document. A true one has 5. serde_json reads 127, and each form that
/// holds a document adds some: one at that limit would be written and never read again.
pub const LEVELS: usize = 64;

fn levels(value: &Value) -> usize {
    match value {
        Value::Array(list) => 1 + list.iter().map(levels).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(levels).max().unwrap_or(0),
        _ => 0,
    }
}

/// The value of a document whose bytes are `body`.
pub fn document(body: &[u8]) -> Value {
    let doc = serde_json::from_slice::<Map<String, Value>>(body).ok();
    let doc = doc
        .map(Value::Object)
        .filter(|doc| levels(doc) <= LEVELS)
        .unwrap_or_default();
    let unread: Map<String, Value> = FIELDS
        .iter()
        .filter(|(field, form)| {
            let stated = doc.pointer(&format!("/{field}"));
            stated.is_some_and(|value| !has_form(value, form))
        })
        .map(|(field, form)| (field.replace('/', "."), json!(form)))
        .collect();
    json!({"doc": doc, "unread": unread, "bytes": body.len()})
}

fn has_form(value: &Value, form: &str) -> bool {
    let all = |is: fn(&Value) -> bool| value.as_array().is_some_and(|list| list.iter().all(is));
    match form {
        TEXT => value.is_string(),
        KEY => value.as_str().is_some_and(is_key),
        TEXTS => all(Value::is_string),
        NIPS => all(|v| v.as_u64().is_some_and(|n| u16::try_from(n).is_ok())),
        COUNT => value.is_u64(),
        YES => value.is_boolean(),
        OBJECTS => all(Value::is_object),
        _ => value.is_object(),
    }
}

fn is_key(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A field of the value of a document, `limitation/max_limit` in the object `limitation`; `None` when the relay does not
/// state it, or in a form that cannot be read.
// Not a parser: `field` is a name that the caller writes.
pub fn field<'a>(document: &'a Value, field: &str) -> Option<&'a Value> {
    let (_, form) = FIELDS.iter().find(|(name, _)| *name == field)?;
    let value = document.get("doc")?.pointer(&format!("/{field}"))?;
    has_form(value, form).then_some(value)
}

/// Whether `new` says something else than `old`.
pub fn differs(name: FactName, old: &Value, new: &Value) -> bool {
    match name {
        FactName::Document => standing(old) != standing(new),
        _ => old != new,
    }
}

/// A document without what moves while the relay stays the same.
fn standing(document: &Value) -> Option<Value> {
    let mut doc = document.get("doc")?.clone();
    if let Some(Value::Object(limits)) = doc.get_mut("limitation") {
        limits.retain(|name, _| !MOVING.contains(&name.as_str()));
    }
    Some(doc)
}

/// The most bytes of a value in the history. A true document has one or two KiB, and a stranger can have thousands of
/// relays with another document each day.
const HISTORY_MAX: usize = 16 << 10;

/// `value`, the text of one, as the history keeps it: a longer one as its size, `{"too_long": bytes}`. What stands now is
/// always whole.
pub fn in_history(value: &str) -> String {
    match value.len() {
        0..=HISTORY_MAX => value.to_owned(),
        bytes => json!({"too_long": bytes}).to_string(),
    }
}

/// `value` with no NUL in any text: PostgreSQL stores none in `jsonb`.
#[must_use]
pub fn storable(value: Value) -> Value {
    let clean = |text: String| match text.contains('\0') {
        true => text.replace('\0', ""),
        false => text,
    };
    match value {
        Value::String(text) => Value::String(clean(text)),
        Value::Array(list) => list.into_iter().map(storable).collect(),
        Value::Object(map) => {
            let pairs = map.into_iter();
            Value::Object(pairs.map(|(k, v)| (clean(k), storable(v))).collect())
        }
        other => other,
    }
}
