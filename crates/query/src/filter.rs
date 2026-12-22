//! The one input of every read surface: a NIP-01 filter inside fixed limits (docs/spec/api.md#query-core,
//! docs/spec/security.md#input-limits), and its canonical JSON, which the hash of a cursor reads
//! (docs/spec/api.md#pagination).

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use bigbrotr_core::nip19::{self, Coordinate, Input};
use bigbrotr_core::url::{self, RelayUrl};
use bigbrotr_core::{EventId, PubKey};
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::{Map, Value};

use crate::ReadError;

/// The most values of one list: `ids`, `addresses`, `authors`, `kinds`, and each tag (start value).
pub const MAX_VALUES: usize = 1_000;
/// The page size when the filter names none.
pub const DEFAULT_LIMIT: u16 = 100;
pub const MAX_LIMIT: u16 = 500;
/// An error echoes input only as a JSON string cut at this many characters (docs/spec/api.md#errors).
const ECHO_CHARS: usize = 256;

/// The order of a list (docs/spec/api.md#pagination).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    /// Newest first: (`created_at` DESC, `id` ASC).
    #[default]
    Created,
    /// By (insert epoch ASC, `id` ASC), to follow new data (docs/spec/api.md#arrival).
    Arrival,
}

impl Order {
    pub fn as_str(self) -> &'static str {
        match self {
            Order::Created => "created",
            Order::Arrival => "arrival",
        }
    }
}

/// A NIP-01 filter. An empty list puts no condition; `parse` refuses an empty list in the JSON, which NIP-01 reads as
/// "matches nothing". Every read of `Query` checks the limits again (`Filter::check`), so a filter that an adapter
/// built by hand is held to them too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub ids: Vec<EventId>,
    /// The current version of each coordinate (docs/spec/data.md#current-state).
    pub addresses: Vec<Coordinate>,
    pub authors: Vec<PubKey>,
    pub kinds: Vec<u16>,
    /// Single-letter tags only (`[A-Za-z]`, NIP-01), each to its values.
    pub tags: BTreeMap<char, Vec<String>>,
    /// `created_at`, seconds, inclusive.
    pub since: Option<u64>,
    /// `created_at`, seconds, inclusive.
    pub until: Option<u64>,
    /// Only the events seen on this relay: any address of it counts (the relay map).
    pub relay: Option<RelayUrl>,
    /// NIP-50, from v0.9.
    pub search: Option<String>,
    pub order: Order,
    pub limit: u16,
}

/// One field of a refused filter and why, in fixed words: the input is echoed only in `field`, cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    /// The key of the field, `#t` for a tag; `cursor` for a cursor; empty for the whole filter.
    pub field: String,
    pub reason: String,
}

impl FieldError {
    pub(crate) fn new(field: &str, reason: impl Into<String>) -> FieldError {
        FieldError {
            field: field.chars().take(ECHO_CHARS).collect(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.field.is_empty() {
            f.write_str(&self.reason)
        } else {
            write!(f, "{}: {}", self.field, self.reason)
        }
    }
}

impl Filter {
    /// The filter of a JSON object with the keys of NIP-01 (`ids`, `authors`, `kinds`, `#<letter>`, `since`, `until`,
    /// `limit`), NIP-50 (`search`) and the extensions of this core (`addresses`, `relay`, `order`): the keys of the
    /// canonical JSON and `limit`, so `parse(canonical(f))` gives `f` again with the default page size. An unknown or
    /// repeated key, a value of the wrong form, a list over its limit or an empty list is `400 invalid-filter`, with
    /// one entry per field.
    pub fn parse(json: &[u8]) -> Result<Filter, ReadError> {
        let entries = match serde_json::from_slice::<Entries>(json) {
            Ok(e) => e,
            Err(e) => {
                let reason = if e.is_data() {
                    "a filter is a JSON object".to_owned()
                } else {
                    format!("not JSON at line {} column {}", e.line(), e.column())
                };
                return Err(invalid(vec![FieldError::new("", reason)]));
            }
        };
        let mut filter = Filter {
            limit: DEFAULT_LIMIT,
            ..Filter::default()
        };
        let mut errors = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for (key, value) in &entries.0 {
            if !seen.insert(key.as_str()) {
                errors.push(FieldError::new(key, "given twice"));
                continue;
            }
            if let Err(reason) = filter.set(key, value) {
                errors.push(FieldError::new(key, reason));
            }
        }
        if !errors.is_empty() {
            return Err(invalid(errors));
        }
        filter.normalize();
        Ok(filter)
    }

    /// One key of the JSON into the filter, or the reason it is refused.
    fn set(&mut self, key: &str, value: &Value) -> Result<(), String> {
        match key {
            "ids" => {
                self.ids = refs(value, |input| match input {
                    Input::Event(id) | Input::Hex(id) => Some(id),
                    _ => None,
                })
                .map_err(|e| e.words("an event id (64 hex, note1 or nevent1)"))?;
            }
            "authors" => {
                self.authors = refs(value, |input| match input {
                    Input::Author(pk) => Some(pk),
                    Input::Hex(id) => Some(PubKey(id.0)),
                    _ => None,
                })
                .map_err(|e| e.words("an author key (64 hex, npub1 or nprofile1)"))?;
            }
            "addresses" => {
                self.addresses = refs(value, |input| match input {
                    Input::Address(c) => Some(c),
                    _ => None,
                })
                .map_err(|e| e.words("an address (naddr1 or kind:pubkey:d)"))?;
            }
            "kinds" => {
                self.kinds = list(value, |v| v.as_u64().and_then(|k| u16::try_from(k).ok()))
                    .map_err(|e| e.words("a kind (0 to 65535)"))?;
            }
            "since" => self.since = Some(seconds(value)?),
            "until" => self.until = Some(seconds(value)?),
            "limit" => {
                self.limit = value
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n <= MAX_LIMIT)
                    .ok_or_else(|| format!("not a number from 0 to {MAX_LIMIT}"))?;
            }
            "relay" => {
                let text = value.as_str().ok_or("not a string")?;
                self.relay =
                    Some(url::canonical(text).map_err(|e| format!("not a relay URL: {e}"))?);
            }
            "search" => self.search = Some(value.as_str().ok_or("not a string")?.to_owned()),
            "order" => {
                self.order = match value.as_str() {
                    Some("created") => Order::Created,
                    Some("arrival") => Order::Arrival,
                    _ => return Err("created or arrival".to_owned()),
                };
            }
            _ => {
                let letter =
                    tag_letter(key).ok_or("an unknown field; a tag is # and one letter")?;
                let values = list(value, |v| v.as_str().map(str::to_owned))
                    .map_err(|e| e.words("a string"))?;
                self.tags.insert(letter, values);
            }
        }
        Ok(())
    }

    /// Every list sorted with no repeat: two filters that ask the same are equal.
    fn normalize(&mut self) {
        sort(&mut self.ids);
        sort(&mut self.authors);
        sort(&mut self.kinds);
        self.addresses.sort_by_cached_key(address_text);
        self.addresses.dedup();
        for values in self.tags.values_mut() {
            sort(values);
        }
    }

    /// The limits of the filter, for one that did not come through `parse`.
    pub fn check(&self) -> Result<(), ReadError> {
        let mut errors = Vec::new();
        for (field, n) in [
            ("ids", self.ids.len()),
            ("addresses", self.addresses.len()),
            ("authors", self.authors.len()),
            ("kinds", self.kinds.len()),
        ] {
            if n > MAX_VALUES {
                errors.push(FieldError::new(field, too_many()));
            }
        }
        for (letter, values) in &self.tags {
            let field = format!("#{letter}");
            if !letter.is_ascii_alphabetic() {
                errors.push(FieldError::new(&field, "a tag name is one letter"));
            } else if values.len() > MAX_VALUES {
                errors.push(FieldError::new(&field, too_many()));
            }
        }
        if self.limit > MAX_LIMIT {
            errors.push(FieldError::new(
                "limit",
                format!("not a number from 0 to {MAX_LIMIT}"),
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(invalid(errors))
        }
    }

    /// The canonical JSON of the rows that the filter selects: keys in byte order, each list sorted with no repeat, the
    /// order always written, an empty list or an absent value left out. The page size is no part of it: a walk may
    /// change `limit` and keep its cursor (docs/spec/api.md#arrival). The cursor binds a page to its hash.
    pub fn canonical(&self) -> String {
        let mut f = self.clone();
        f.normalize();
        let mut map = Map::new();
        let hex_list = |items: Vec<String>| Value::from(items);
        if !f.ids.is_empty() {
            map.insert(
                "ids".into(),
                hex_list(f.ids.iter().map(|i| hex::encode(i.0)).collect()),
            );
        }
        if !f.addresses.is_empty() {
            map.insert(
                "addresses".into(),
                hex_list(f.addresses.iter().map(address_text).collect()),
            );
        }
        if !f.authors.is_empty() {
            map.insert(
                "authors".into(),
                hex_list(f.authors.iter().map(|a| hex::encode(a.0)).collect()),
            );
        }
        if !f.kinds.is_empty() {
            map.insert("kinds".into(), Value::from(f.kinds.clone()));
        }
        for (letter, values) in &f.tags {
            if !values.is_empty() {
                map.insert(format!("#{letter}"), Value::from(values.clone()));
            }
        }
        if let Some(since) = f.since {
            map.insert("since".into(), Value::from(since));
        }
        if let Some(until) = f.until {
            map.insert("until".into(), Value::from(until));
        }
        if let Some(relay) = &f.relay {
            map.insert("relay".into(), Value::from(relay.as_str()));
        }
        if let Some(search) = &f.search {
            map.insert("search".into(), Value::from(search.as_str()));
        }
        map.insert("order".into(), Value::from(f.order.as_str()));
        // serde_json's map is a BTreeMap here (no preserve_order): the keys come out in byte order.
        Value::Object(map).to_string()
    }

    /// The first 8 bytes of BLAKE3 over the canonical JSON (docs/spec/api.md#pagination).
    pub(crate) fn hash(&self) -> [u8; 8] {
        let digest = blake3::hash(self.canonical().as_bytes());
        let mut out = [0u8; 8];
        out.copy_from_slice(&digest.as_bytes()[..8]);
        out
    }
}

/// `400 invalid-filter` with these fields.
pub(crate) fn invalid(errors: Vec<FieldError>) -> ReadError {
    ReadError::InvalidFilter {
        status: 400,
        errors,
    }
}

fn too_many() -> String {
    "more than 1,000 values".to_owned()
}

/// The letter of a tag key `#x`.
fn tag_letter(key: &str) -> Option<char> {
    let mut chars = key.strip_prefix('#')?.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c),
        _ => None,
    }
}

fn seconds(value: &Value) -> Result<u64, String> {
    value
        .as_u64()
        .ok_or_else(|| "not a whole number of seconds from 0 to 2^64 - 1".to_owned())
}

fn sort<T: Ord>(items: &mut Vec<T>) {
    items.sort();
    items.dedup();
}

/// `kind:pubkey:d`, the text form of `nip19::encode`.
fn address_text(c: &Coordinate) -> String {
    nip19::encode(&Input::Address(c.clone()))
}

/// Why a list is refused.
enum ListError {
    NotAList,
    Empty,
    TooMany,
    /// The index of the first value of the wrong form.
    Value(usize),
}

impl ListError {
    /// The reason, with `what` a value must be.
    fn words(self, what: &str) -> String {
        match self {
            ListError::NotAList => "not a list".to_owned(),
            ListError::Empty => "an empty list matches nothing: leave the field out".to_owned(),
            ListError::TooMany => too_many(),
            ListError::Value(i) => format!("value {i} is not {what}"),
        }
    }
}

/// A JSON list of at most `MAX_VALUES` values, each read by `one`.
fn list<T>(value: &Value, one: impl Fn(&Value) -> Option<T>) -> Result<Vec<T>, ListError> {
    let items = value.as_array().ok_or(ListError::NotAList)?;
    if items.is_empty() {
        return Err(ListError::Empty);
    }
    if items.len() > MAX_VALUES {
        return Err(ListError::TooMany);
    }
    items
        .iter()
        .enumerate()
        .map(|(i, v)| one(v).ok_or(ListError::Value(i)))
        .collect()
}

/// A list of references (`nip19::decode`), each of the kind that `pick` takes.
fn refs<T>(value: &Value, pick: impl Fn(Input) -> Option<T>) -> Result<Vec<T>, ListError> {
    list(value, |v| {
        v.as_str()
            .and_then(|s| nip19::decode(s).ok())
            .and_then(&pick)
    })
}

/// The top-level keys of a JSON object in their order, repeats kept, so that `parse` can refuse a repeated key, which
/// a map would hide.
struct Entries(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Entries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Entries, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = Entries;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = map.next_entry::<String, Value>()? {
                    out.push(entry);
                }
                Ok(Entries(out))
            }
        }
        deserializer.deserialize_map(Keys)
    }
}

#[cfg(test)]
mod tests;
