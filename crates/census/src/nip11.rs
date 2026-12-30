//! A NIP-11 document (docs/spec/census.md#checks, row `nip11`): the fields that `docs.facts` holds, as the relay states
//! them, the codes of the conformance rules (docs/spec/census.md#nip11-rules) and the hash that change detection uses.
//! Pure.
//!
//! The document is text that a stranger writes. `parse` keeps the fields that it names and nothing of any other key,
//! and refuses a document that reaches serde's recursion limit, 128 levels. An error holds no byte of the document.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use bigbrotr_core::doc::{KindRange, Limitation, RetentionEntry};
use bigbrotr_core::{Digest, Sha256};
use serde::Serialize;
use serde::de::{
    Deserialize, DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor,
};

/// The version of the conformance rules below. From v1.0 a changed rule raises it; before, a change edits version 1.
pub const RULE_VERSION: u8 = 1;

/// The most bytes that a field of `docs.facts` takes as JSON: the relay list reads the facts of every relay at once, and
/// a body has up to 256 KiB.
const LONGEST: usize = 4096;

/// The fields of `limitation` that some relays compute again for each request: `doc_norm` leaves them out.
const VOLATILE: [&str; 2] = ["created_at_lower_limit", "created_at_upper_limit"];

/// Why a body is no NIP-11 document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// No JSON text (an HTML page, a cut body, bytes that are not UTF-8), or one that nests too deep.
    Json,
    /// JSON, and not an object.
    NotObject,
}

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Bad::Json => "the document is not JSON",
            Bad::NotObject => "the document is not a JSON object",
        })
    }
}

impl std::error::Error for Bad {}

/// A document that `parse` read.
#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    facts: Facts,
    lists: Lists,
    /// The rule that each field breaks, by the path of the field.
    broken: BTreeMap<Cow<'static, str>, Rule>,
    norm: [u8; 32],
}

/// The fields of a document that the product uses, each as the relay states it: the keys of `latest.nip11` from
/// `software` to `retention` (`core::doc::Nip11Check`). `None`: the document does not state the field, or states it
/// against a rule other than `url` (docs/spec/census.md#nip11-rules); its key is not in the JSON.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Facts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `supported_nips` (docs/spec/census.md#checks, "Declared and tested NIPs").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared_nips: Option<Vec<u16>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limitation: Option<Limitation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention: Option<Vec<RetentionEntry>>,
}

/// The lists of texts that only the NIP-66 events carry (docs/spec/nip66.md#layer-1, #extended), each as the relay
/// states it and empty when it states none, or one against a rule. No relay document holds them, so `docs.facts` does
/// not either: `nip66` reads them from the stored body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lists {
    pub tags: Vec<String>,
    pub language_tags: Vec<String>,
    pub attributes: Vec<String>,
}

/// The kind of a conformance error, the first word of its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Type,
    Hex,
    Url,
    Legacy,
    Long,
}

impl Rule {
    fn word(self) -> &'static str {
        match self {
            Rule::Type => "type",
            Rule::Hex => "hex",
            Rule::Url => "url",
            Rule::Legacy => "legacy",
            Rule::Long => "long",
        }
    }
}

/// The texts that no part of the product reads: only their type is judged, and nothing of them is kept. So it is with
/// `KEYS`, `relay_countries` and `fees`.
const TEXTS: [(&str, Rule); 9] = [
    ("name", Rule::Type),
    ("description", Rule::Type),
    ("banner", Rule::Type),
    ("icon", Rule::Type),
    ("contact", Rule::Type),
    ("terms_of_service", Rule::Type),
    ("payments_url", Rule::Type),
    ("privacy_policy", Rule::Legacy),
    ("posting_policy", Rule::Legacy),
];
/// The public keys of a document: the operator's and the relay's own.
const KEYS: [&str; 2] = ["pubkey", "self"];

/// Reads the body of an answer.
pub fn parse(body: &str) -> Result<Doc, Bad> {
    // The first pass visits every value, so it finds what is no JSON and what nests too deep.
    let Norm(norm) = serde_json::from_str(body).map_err(|e| {
        if e.is_data() {
            Bad::NotObject
        } else {
            Bad::Json
        }
    })?;
    let mut doc: Doc = serde_json::from_str(body).map_err(|_| Bad::Json)?;
    doc.norm = norm;
    Ok(doc)
}

/// The hash of `doc` without its volatile fields: two documents that differ in those fields, in the order of their keys
/// or in the space between the tokens have one hash (docs/spec/census.md#check-result, `doc_norm`).
pub fn doc_norm(doc: &Doc) -> [u8; 32] {
    doc.norm
}

/// The fields of `doc`.
pub fn extract(doc: Doc) -> Facts {
    doc.facts
}

/// The lists of `doc`.
pub fn lists(doc: &Doc) -> &Lists {
    &doc.lists
}

impl Facts {
    /// The JSON object of `docs.facts`.
    pub fn json(&self) -> String {
        // Texts, numbers and lists of them: no value here fails to serialize.
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// The codes of the rules that an answer breaks, sorted: those of its document, and `cors` when the answer has no
/// `Access-Control-Allow-Origin` header.
pub fn conformance(doc: &Doc, cors_header: bool) -> Vec<String> {
    let mut codes: Vec<String> = doc
        .broken
        .iter()
        .map(|(field, rule)| format!("{}:{field}", rule.word()))
        .chain((!cors_header).then(|| "cors".to_owned()))
        .collect();
    codes.sort_unstable();
    codes
}

impl Doc {
    /// Notes whether the field breaks a rule. A key that the document states twice counts as its last value.
    fn judge(&mut self, field: Cow<'static, str>, broken: Option<Rule>) {
        match broken {
            Some(rule) => self.broken.insert(field, rule),
            None => self.broken.remove(&field),
        };
    }

    /// The value of `field`, whose type `rule` is about.
    fn typed<T>(&mut self, field: &'static str, rule: Rule, value: Stated<T>) -> Option<T> {
        self.judge(field.into(), value.0.is_none().then_some(rule));
        value.0
    }

    /// `typed` for a field that `docs.facts` holds: one over `LONGEST` is not kept, and has a code of its own.
    fn held<T: Serialize>(
        &mut self,
        field: &'static str,
        rule: Rule,
        value: Stated<T>,
    ) -> Option<T> {
        let value = self.typed(field, rule, value)?;
        let fits = serde_json::to_string(&value).is_ok_and(|json| json.len() <= LONGEST);
        if !fits {
            self.judge(field.into(), Some(Rule::Long));
        }
        fits.then_some(value)
    }

    /// A public key: 64 lower-case hex characters.
    fn key(&mut self, field: &'static str, value: Stated<Hex>) {
        if let Some(Hex(false)) = self.typed(field, Rule::Type, value) {
            self.judge(field.into(), Some(Rule::Hex));
        }
    }

    fn limitation(&mut self, value: Stated<Limits>) -> Option<Limitation> {
        self.broken.retain(|f, _| !f.starts_with("limitation"));
        let Limits { stated, wrong } = self.typed("limitation", Rule::Type, value)?;
        for field in wrong {
            self.judge(format!("limitation.{field}").into(), Some(Rule::Type));
        }
        Some(stated)
    }
}

impl<'de> Deserialize<'de> for Doc {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Doc, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Doc;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Doc, A::Error> {
                use Rule::{Legacy, Type};
                let mut doc = Doc {
                    facts: Facts::default(),
                    lists: Lists::default(),
                    broken: BTreeMap::new(),
                    norm: [0; 32],
                };
                while let Some(Key(key)) = map.next_key()? {
                    if let Some((field, rule)) = TEXTS.iter().find(|(f, _)| *f == key) {
                        doc.typed::<Text>(field, *rule, map.next_value()?);
                        continue;
                    }
                    if let Some(field) = KEYS.iter().find(|f| **f == key) {
                        doc.key(field, map.next_value()?);
                        continue;
                    }
                    match &*key {
                        // Texts of an earlier NIP-11, like the three lists after them.
                        "relay_countries" => {
                            doc.typed::<Vec<Text>>("relay_countries", Legacy, map.next_value()?);
                        }
                        "tags" => {
                            let list = doc.typed("tags", Legacy, map.next_value()?);
                            doc.lists.tags = list.unwrap_or_default();
                        }
                        "language_tags" => {
                            let list = doc.typed("language_tags", Legacy, map.next_value()?);
                            doc.lists.language_tags = list.unwrap_or_default();
                        }
                        "attributes" => {
                            let list = doc.typed("attributes", Legacy, map.next_value()?);
                            doc.lists.attributes = list.unwrap_or_default();
                        }
                        "fees" => {
                            doc.typed::<Object>("fees", Type, map.next_value()?);
                        }
                        "software" => {
                            doc.facts.software = doc.held("software", Type, map.next_value()?);
                            // The rule only counts: the field stays as the relay states it.
                            if doc.facts.software.as_deref().is_some_and(|s| !is_url(s)) {
                                doc.judge("software".into(), Some(Rule::Url));
                            }
                        }
                        "version" => {
                            doc.facts.version = doc.held("version", Type, map.next_value()?);
                        }
                        "supported_nips" => {
                            let list = map.next_value()?;
                            doc.facts.declared_nips = doc.held("supported_nips", Type, list);
                        }
                        "limitation" => {
                            doc.facts.limitation = doc.limitation(map.next_value()?);
                        }
                        "retention" => {
                            doc.facts.retention = doc.held("retention", Legacy, map.next_value()?);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(doc)
            }
        }
        d.deserialize_map(Fields)
    }
}

/// A URL with a scheme and something after `://`, and no space in it. The text is a claim that the product shows and
/// never opens, so nothing more is asked of it.
fn is_url(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        && !rest.is_empty()
        && !text.contains(|c: char| c.is_whitespace() || c.is_control())
}

/// A key of an object, copied only when it holds an escape.
struct Key<'a>(Cow<'a, str>);

impl<'de> Deserialize<'de> for Key<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Key<'de>, D::Error> {
        struct Text;
        impl<'de> Visitor<'de> for Text {
            type Value = Key<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a key")
            }

            fn visit_borrowed_str<E: Error>(self, s: &'de str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Borrowed(s)))
            }

            fn visit_str<E: Error>(self, s: &str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(s.to_owned())))
            }
        }
        d.deserialize_str(Text)
    }
}

/// A value of the type that its field asks for; `None`: a value of another type, `null` among them, read past.
struct Stated<T>(Option<T>);

/// What a type takes from each form of a JSON value. A form that it does not name is a wrong type.
trait Form: Sized {
    fn text(_: &str) -> Option<Self> {
        None
    }

    fn integer(_: u64) -> Option<Self> {
        None
    }

    fn truth(_: bool) -> Option<Self> {
        None
    }

    fn null() -> Option<Self> {
        None
    }

    fn list<'de, A: SeqAccess<'de>>(mut list: A) -> Result<Option<Self>, A::Error> {
        while list.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn object<'de, A: MapAccess<'de>>(mut map: A) -> Result<Option<Self>, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(None)
    }
}

impl<'de, T: Form> Deserialize<'de> for Stated<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Stated<T>, D::Error> {
        struct Any<T>(std::marker::PhantomData<T>);
        impl<'de, T: Form> Visitor<'de> for Any<T> {
            type Value = Stated<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_str<E: Error>(self, s: &str) -> Result<Stated<T>, E> {
                Ok(Stated(T::text(s)))
            }

            fn visit_u64<E: Error>(self, n: u64) -> Result<Stated<T>, E> {
                Ok(Stated(T::integer(n)))
            }

            fn visit_i64<E: Error>(self, _: i64) -> Result<Stated<T>, E> {
                Ok(Stated(None))
            }

            fn visit_f64<E: Error>(self, _: f64) -> Result<Stated<T>, E> {
                Ok(Stated(None))
            }

            fn visit_bool<E: Error>(self, b: bool) -> Result<Stated<T>, E> {
                Ok(Stated(T::truth(b)))
            }

            fn visit_unit<E: Error>(self) -> Result<Stated<T>, E> {
                Ok(Stated(T::null()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, list: A) -> Result<Stated<T>, A::Error> {
                T::list(list).map(Stated)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Stated<T>, A::Error> {
                T::object(map).map(Stated)
            }
        }
        d.deserialize_any(Any(std::marker::PhantomData))
    }
}

/// A string of which only the type counts.
struct Text;

impl Form for Text {
    fn text(_: &str) -> Option<Text> {
        Some(Text)
    }
}

/// A string of which only the form counts: whether it is 64 lower-case hex characters.
struct Hex(bool);

impl Form for Hex {
    fn text(s: &str) -> Option<Hex> {
        let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        Some(Hex(s.len() == 64 && s.bytes().all(hex)))
    }
}

/// An object of which only the type counts.
struct Object;

impl Form for Object {
    fn object<'de, A: MapAccess<'de>>(mut map: A) -> Result<Option<Object>, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(Some(Object))
    }
}

impl Form for String {
    fn text(s: &str) -> Option<String> {
        Some(s.to_owned())
    }
}

impl Form for bool {
    fn truth(b: bool) -> Option<bool> {
        Some(b)
    }
}

impl Form for u64 {
    fn integer(n: u64) -> Option<u64> {
        Some(n)
    }
}

/// The number of a NIP or a kind.
impl Form for u16 {
    fn integer(n: u64) -> Option<u16> {
        u16::try_from(n).ok()
    }
}

/// `time` and `count` of a `retention` entry: `null` is "no limit".
impl Form for Option<u64> {
    fn integer(n: u64) -> Option<Option<u64>> {
        Some(Some(n))
    }

    fn null() -> Option<Option<u64>> {
        Some(None)
    }
}

/// A list with one item of a wrong type is a value of a wrong type.
impl<T: Form> Form for Vec<T> {
    fn list<'de, A: SeqAccess<'de>>(mut list: A) -> Result<Option<Vec<T>>, A::Error> {
        let mut items = Some(Vec::new());
        while let Some(Stated(item)) = list.next_element::<Stated<T>>()? {
            match (&mut items, item) {
                (Some(items), Some(item)) => items.push(item),
                _ => items = None,
            }
        }
        Ok(items)
    }
}

/// A kind, or a list of exactly two.
impl Form for KindRange {
    fn integer(n: u64) -> Option<KindRange> {
        u16::integer(n).map(KindRange::One)
    }

    fn list<'de, A: SeqAccess<'de>>(list: A) -> Result<Option<KindRange>, A::Error> {
        let kinds = Vec::<u16>::list(list)?;
        Ok(kinds.and_then(|k| k.try_into().ok()).map(KindRange::Range))
    }
}

impl Form for RetentionEntry {
    fn object<'de, A: MapAccess<'de>>(mut map: A) -> Result<Option<RetentionEntry>, A::Error> {
        let mut entry = RetentionEntry::default();
        let mut wrong = false;
        while let Some(Key(key)) = map.next_key()? {
            wrong |= match &*key {
                "kinds" => kept(&mut entry.kinds, map.next_value()?),
                "time" => kept(&mut entry.time, map.next_value()?),
                "count" => kept(&mut entry.count, map.next_value()?),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                    false
                }
            };
        }
        Ok((!wrong).then_some(entry))
    }
}

/// Puts a stated value in its place, and says whether its type is wrong.
fn kept<T>(place: &mut Option<T>, value: Stated<T>) -> bool {
    *place = value.0;
    place.is_none()
}

/// `limitation`: the fields with their right types, and the names of the others.
#[derive(Default)]
struct Limits {
    stated: Limitation,
    wrong: Vec<&'static str>,
}

impl Form for Limits {
    fn object<'de, A: MapAccess<'de>>(mut map: A) -> Result<Option<Limits>, A::Error> {
        let mut limits = Limits::default();
        let Limits { stated: l, wrong } = &mut limits;
        while let Some(Key(key)) = map.next_key()? {
            macro_rules! fields {
                ($($name:ident)*) => {
                    match &*key {
                        $(stringify!($name) => {
                            wrong.retain(|w| *w != stringify!($name));
                            if kept(&mut l.$name, map.next_value()?) {
                                wrong.push(stringify!($name));
                            }
                        })*
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                };
            }
            fields!(
                max_message_length max_subscriptions max_limit max_event_tags max_content_length
                min_pow_difficulty auth_required payment_required restricted_writes
                created_at_lower_limit created_at_upper_limit
            );
        }
        Ok(Some(limits))
    }
}

/// The hash of an object without the volatile fields of its `limitation`.
struct Norm([u8; 32]);

impl<'de> Deserialize<'de> for Norm {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Norm, D::Error> {
        let mut hash = Sha256::new();
        // `deserialize_map`: a value that is no object is an error here.
        d.deserialize_map(Feed {
            hash: &mut hash,
            place: Place::Document,
        })?;
        Ok(Norm(hash.finalize().into()))
    }
}

/// Where a value stands in the document.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Document,
    Limitation,
    Other,
}

/// Feeds the value that it reads to `hash`, and keeps nothing else of it. Each form starts with its own byte and each
/// length is in the bytes, so two values that differ never give the same bytes. An object gives one hash per key,
/// sorted: 32 bytes for each key are all that the work on a document holds.
struct Feed<'h> {
    hash: &'h mut Sha256,
    place: Place,
}

impl Feed<'_> {
    fn text(hash: &mut Sha256, s: &str) {
        hash.update(b"\"");
        hash.update(length(s.len()));
        hash.update(s);
    }
}

fn length(n: usize) -> [u8; 8] {
    u64::try_from(n).unwrap_or(u64::MAX).to_le_bytes()
}

impl<'de> DeserializeSeed<'de> for Feed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Feed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_str<E: Error>(self, s: &str) -> Result<(), E> {
        Feed::text(self.hash, s);
        Ok(())
    }

    fn visit_u64<E: Error>(self, n: u64) -> Result<(), E> {
        self.hash.update(b"u");
        self.hash.update(n.to_le_bytes());
        Ok(())
    }

    fn visit_i64<E: Error>(self, n: i64) -> Result<(), E> {
        self.hash.update(b"i");
        self.hash.update(n.to_le_bytes());
        Ok(())
    }

    fn visit_f64<E: Error>(self, n: f64) -> Result<(), E> {
        self.hash.update(b"f");
        self.hash.update(n.to_le_bytes());
        Ok(())
    }

    fn visit_bool<E: Error>(self, b: bool) -> Result<(), E> {
        self.hash.update(if b { b"+" } else { b"-" });
        Ok(())
    }

    fn visit_unit<E: Error>(self) -> Result<(), E> {
        self.hash.update(b"0");
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<(), A::Error> {
        self.hash.update(b"[");
        let place = Place::Other;
        while list
            .next_element_seed(Feed {
                hash: &mut *self.hash,
                place,
            })?
            .is_some()
        {}
        self.hash.update(b"]");
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut members: Vec<[u8; 32]> = Vec::new();
        while let Some(Key(key)) = map.next_key()? {
            if self.place == Place::Limitation && VOLATILE.contains(&&*key) {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            let place = match (self.place, &*key) {
                (Place::Document, "limitation") => Place::Limitation,
                _ => Place::Other,
            };
            let mut member = Sha256::new();
            Feed::text(&mut member, &key);
            map.next_value_seed(Feed {
                hash: &mut member,
                place,
            })?;
            members.push(member.finalize().into());
        }
        members.sort_unstable();
        self.hash.update(b"{");
        self.hash.update(length(members.len()));
        for member in &members {
            self.hash.update(member);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(body: &str) -> Doc {
        parse(body).unwrap_or_else(|e| panic!("{e}: {body}"))
    }

    fn codes(body: &str) -> Vec<String> {
        conformance(&doc(body), true)
    }

    fn norm(body: &str) -> [u8; 32] {
        doc_norm(&doc(body))
    }

    // Property: a document that states every field gives each of those that `docs.facts` holds as stated, and breaks no
    // rule; a key that the rules do not name changes nothing. Source of truth: docs/spec/census.md#checks ("NIP-11
    // fields used elsewhere") and the keys of `latest.nip11`; the document and the values are written here by hand.
    #[test]
    fn every_field_as_stated() {
        let key = "ab".repeat(32);
        let body = format!(
            r#"{{"name":"a","description":"b","banner":"c","icon":"d","contact":"e","terms_of_service":"f",
              "privacy_policy":"g","posting_policy":"h","relay_countries":["*"],
              "fees":{{"admission":[{{"amount":1000,"unit":"msats"}}]}},
              "software":"git+https://github.com/hoytech/strfry.git","version":"1.0.4",
              "supported_nips":[1,11,65535,0],"pubkey":"{key}","self":"{key}",
              "limitation":{{"max_message_length":131072,"max_subscriptions":20,"max_limit":500,"max_event_tags":2000,
                "max_content_length":0,"min_pow_difficulty":18446744073709551615,"auth_required":false,
                "payment_required":true,"restricted_writes":false,"created_at_lower_limit":94608000,
                "created_at_upper_limit":300,"max_subid_length":[]}},
              "retention":[{{"kinds":[0,[5,7]],"time":3600}},{{"time":null}},{{"count":10,"x":1}},{{}}],
              "attributes":["Search"],"tags":["bitcoin"],"language_tags":["en","en-419"],"payments_url":"https://p/",
              "x-own":{{"deep":[1,null]}}}}"#
        );
        let doc = doc(&body);
        assert_eq!(conformance(&doc, true), Vec::<String>::new());
        let texts = |list: &[&str]| list.iter().map(|&t| t.to_owned()).collect::<Vec<_>>();
        assert_eq!(
            lists(&doc),
            &Lists {
                tags: texts(&["bitcoin"]),
                language_tags: texts(&["en", "en-419"]),
                attributes: texts(&["Search"]),
            }
        );
        assert_eq!(
            extract(doc),
            Facts {
                software: Some("git+https://github.com/hoytech/strfry.git".to_owned()),
                version: Some("1.0.4".to_owned()),
                declared_nips: Some(vec![1, 11, 65535, 0]),
                limitation: Some(Limitation {
                    max_message_length: Some(131_072),
                    max_subscriptions: Some(20),
                    max_limit: Some(500),
                    max_event_tags: Some(2000),
                    max_content_length: Some(0),
                    min_pow_difficulty: Some(u64::MAX),
                    auth_required: Some(false),
                    payment_required: Some(true),
                    restricted_writes: Some(false),
                    created_at_lower_limit: Some(94_608_000),
                    created_at_upper_limit: Some(300),
                }),
                retention: Some(vec![
                    RetentionEntry {
                        kinds: Some(vec![KindRange::One(0), KindRange::Range([5, 7])]),
                        time: Some(Some(3600)),
                        count: None,
                    },
                    RetentionEntry {
                        time: Some(None),
                        ..RetentionEntry::default()
                    },
                    RetentionEntry {
                        count: Some(Some(10)),
                        ..RetentionEntry::default()
                    },
                    RetentionEntry::default(),
                ]),
            }
        );
        assert_eq!(extract(super::tests::doc("{}")), Facts::default());
    }

    // Property: each value that a rule of v1 names as an error gives its one code, and the values beside it that the
    // rule allows give none. Source of truth: the table of docs/spec/census.md#nip11-rules, its cases written here by
    // hand.
    #[test]
    fn rules_v1() {
        let texts = [
            "name",
            "description",
            "banner",
            "icon",
            "contact",
            "software",
            "version",
            "terms_of_service",
            "payments_url",
            "pubkey",
            "self",
        ];
        for field in texts {
            for wrong in ["1", "null", "true", "[]", r#"["a"]"#, "{}"] {
                let body = format!(r#"{{"{field}":{wrong}}}"#);
                assert_eq!(codes(&body), [format!("type:{field}")], "{body}");
            }
        }
        for field in ["privacy_policy", "posting_policy"] {
            let body = format!(r#"{{"{field}":["a"]}}"#);
            assert_eq!(codes(&body), [format!("legacy:{field}")], "{body}");
        }
        for field in ["relay_countries", "language_tags", "tags", "attributes"] {
            for wrong in [r#""en""#, r#"["en",1]"#, "{}", "null"] {
                let body = format!(r#"{{"{field}":{wrong}}}"#);
                assert_eq!(codes(&body), [format!("legacy:{field}")], "{body}");
            }
        }
        let numbers = [
            "max_message_length",
            "max_subscriptions",
            "max_limit",
            "max_event_tags",
            "max_content_length",
            "min_pow_difficulty",
            "created_at_lower_limit",
            "created_at_upper_limit",
        ];
        for field in numbers {
            for wrong in ["-1", "1.5", r#""500""#, "null", "true", "[500]"] {
                let body = format!(r#"{{"limitation":{{"{field}":{wrong}}}}}"#);
                assert_eq!(codes(&body), [format!("type:limitation.{field}")], "{body}");
            }
        }
        for field in ["auth_required", "payment_required", "restricted_writes"] {
            for wrong in ["0", r#""false""#, "null"] {
                let body = format!(r#"{{"limitation":{{"{field}":{wrong}}}}}"#);
                assert_eq!(codes(&body), [format!("type:limitation.{field}")], "{body}");
            }
        }
        let key = "0f".repeat(32);
        for (body, want) in [
            (
                r#"{"supported_nips":[1,"11"]}"#.to_owned(),
                "type:supported_nips",
            ),
            (
                r#"{"supported_nips":[1.0]}"#.to_owned(),
                "type:supported_nips",
            ),
            (
                r#"{"supported_nips":[-1]}"#.to_owned(),
                "type:supported_nips",
            ),
            (
                r#"{"supported_nips":[65536]}"#.to_owned(),
                "type:supported_nips",
            ),
            (
                r#"{"supported_nips":{"0":1}}"#.to_owned(),
                "type:supported_nips",
            ),
            (r#"{"limitation":[]}"#.to_owned(), "type:limitation"),
            (r#"{"limitation":null}"#.to_owned(), "type:limitation"),
            (r#"{"fees":[]}"#.to_owned(), "type:fees"),
            (
                format!(r#"{{"pubkey":"{}"}}"#, key.to_uppercase()),
                "hex:pubkey",
            ),
            (format!(r#"{{"self":"{}"}}"#, &key[1..]), "hex:self"),
            (r#"{"pubkey":""}"#.to_owned(), "hex:pubkey"),
            (r#"{"software":"strfry"}"#.to_owned(), "url:software"),
            (r#"{"software":""}"#.to_owned(), "url:software"),
            (
                r#"{"software":"github.com/a/b"}"#.to_owned(),
                "url:software",
            ),
            (r#"{"software":"https://"}"#.to_owned(), "url:software"),
            (r#"{"software":"my relay://x"}"#.to_owned(), "url:software"),
            (r#"{"retention":{}}"#.to_owned(), "legacy:retention"),
            (r#"{"retention":[1]}"#.to_owned(), "legacy:retention"),
            (
                r#"{"retention":[{"kinds":1}]}"#.to_owned(),
                "legacy:retention",
            ),
            (
                r#"{"retention":[{"kinds":null}]}"#.to_owned(),
                "legacy:retention",
            ),
            (
                r#"{"retention":[{"kinds":[[1,2,3]]}]}"#.to_owned(),
                "legacy:retention",
            ),
            (
                r#"{"retention":[{"kinds":["1"]}]}"#.to_owned(),
                "legacy:retention",
            ),
            (
                r#"{"retention":[{"time":-1}]}"#.to_owned(),
                "legacy:retention",
            ),
            (
                r#"{"retention":[{"time":1},{"count":"9"}]}"#.to_owned(),
                "legacy:retention",
            ),
        ] {
            assert_eq!(codes(&body), [want], "{body}");
        }
        let three =
            doc(r#"{"tags":1,"software":"x","limitation":{"max_limit":"1","auth_required":1}}"#);
        assert_eq!(
            conformance(&three, false),
            [
                "cors",
                "legacy:tags",
                "type:limitation.auth_required",
                "type:limitation.max_limit",
                "url:software"
            ]
        );
    }

    // Property: a field with a `type`, `hex` or `legacy` error is absent, and the fields beside it stay; `url:software`
    // keeps the field. A key stated twice counts as its last value, for the field and for its code. Source of truth:
    // the paragraph under the table of docs/spec/census.md#nip11-rules; the cases are written here by hand.
    #[test]
    fn broken_fields_are_absent() {
        let facts = extract(doc(
            r#"{"software":"strfry","version":4,"supported_nips":[1,"2"],"pubkey":"AB",
              "limitation":{"max_limit":"500","auth_required":true},"retention":[{"time":1},{"time":"x"}],
              "tags":["a",1]}"#,
        ));
        assert_eq!(
            facts,
            Facts {
                software: Some("strfry".to_owned()),
                limitation: Some(Limitation {
                    auth_required: Some(true),
                    ..Limitation::default()
                }),
                ..Facts::default()
            }
        );
        let twice = doc(
            r#"{"version":1,"version":"2","retention":[],"retention":3,"self":1,"self":"x","limitation":{"max_limit":"1"},
              "limitation":{"max_limit":"1","max_limit":7}}"#,
        );
        assert_eq!(conformance(&twice, true), ["hex:self", "legacy:retention"]);
        let facts = extract(twice);
        assert_eq!(
            (facts.version.as_deref(), facts.retention),
            (Some("2"), None)
        );
        assert_eq!(facts.limitation.and_then(|l| l.max_limit), Some(7));
    }

    // Property: a field over 4,096 bytes as JSON is absent with the code `long`, one of 4,096 stays, and the fields
    // beside it stay, so a document of the largest size leaves facts of a few KB. Source of truth: the paragraph under the table of
    // docs/spec/census.md#nip11-rules; the lengths are counted by hand, with the two quotes of a text.
    #[test]
    fn long_fields_are_absent() {
        let long = |n: usize| "a".repeat(n);
        let body = |version: usize, items: usize| {
            let nips = vec!["1"; items].join(",");
            let entries = vec![r#"{"time":1}"#; items].join(",");
            format!(
                r#"{{"software":"{}","version":"{}","supported_nips":[{nips}],"limitation":{{"max_limit":5}},"retention":[{entries}]}}"#,
                long(1_000_000),
                long(version),
            )
        };
        let small = doc(&body(4094, 1));
        assert_eq!(conformance(&small, true), ["long:software"]);
        assert_eq!(extract(small).version, Some(long(4094)));
        let large = doc(&body(4095, 2048));
        let codes = [
            "long:retention",
            "long:software",
            "long:supported_nips",
            "long:version",
        ];
        assert_eq!(conformance(&large, true), codes);
        let facts = extract(large);
        assert_eq!(facts.json(), r#"{"limitation":{"max_limit":5}}"#);
    }

    // Property: `doc_norm` is one for documents that differ in the two volatile fields of `limitation`, in the order of
    // their keys or in their white space, and differs for every other change: a value, a type, the order of a list, a
    // key. Source of truth: docs/spec/census.md#check-result (`docs`); the pairs are written here by hand.
    #[test]
    fn norm_drops_only_the_volatile_fields() {
        let base = r#"{"name":"a","limitation":{"max_limit":5,"created_at_lower_limit":1},"supported_nips":[1,2]}"#;
        for same in [
            r#"{"name":"a","limitation":{"max_limit":5,"created_at_lower_limit":2},"supported_nips":[1,2]}"#,
            r#"{"name":"a","limitation":{"max_limit":5,"created_at_upper_limit":9},"supported_nips":[1,2]}"#,
            r#"{"name":"a","limitation":{"max_limit":5,"created_at_lower_limit":[{}]},"supported_nips":[1,2]}"#,
            r#"{"supported_nips":[1,2],"limitation":{"max_limit":5},"name":"a"}"#,
            "{ \"name\":\t\"a\",\n\"limitation\":{\"max_limit\":5}, \"supported_nips\":[1, 2] }\n",
            r#"{"n\u0061me":"\u0061","limitation":{"max_limit":5},"supported_nips":[1,2]}"#,
        ] {
            assert_eq!(norm(base), norm(same), "{same}");
        }
        let differ = [
            base,
            r#"{"name":"b","limitation":{"max_limit":5},"supported_nips":[1,2]}"#,
            r#"{"name":"a","limitation":{"max_limit":6},"supported_nips":[1,2]}"#,
            r#"{"name":"a","limitation":{"max_limit":"5"},"supported_nips":[1,2]}"#,
            r#"{"name":"a","limitation":{"max_limit":5},"supported_nips":[2,1]}"#,
            r#"{"name":"a","limitation":{"max_limit":5},"supported_nips":[[1],2]}"#,
            r#"{"name":"a","limitation":{"max_limit":5},"supported_nips":[1,2],"created_at_lower_limit":1}"#,
            r#"{"name":"a","limitation":{"max_limit":5,"x":{"created_at_lower_limit":1}},"supported_nips":[1,2]}"#,
            r#"{"name":"a","supported_nips":[1,2]}"#,
            r#"{"name":null}"#,
            r#"{"name":false}"#,
            r#"{"name":0}"#,
            r#"{"name":-1}"#,
            r#"{"name":0.5}"#,
            r#"{"name":[]}"#,
            r#"{"name":{}}"#,
            r#"{"name":["a","b"]}"#,
            r#"{"name":["ab"]}"#,
            "{}",
        ];
        let norms: std::collections::BTreeSet<_> = differ.iter().map(|d| norm(d)).collect();
        assert_eq!(norms.len(), differ.len());
    }

    // Property: a body that is no JSON object is refused, with an error that holds no byte of it: an HTML page, an
    // empty or cut body, JSON of another type, two documents, and a document of 128 levels, itself the first, in a
    // named field or in an unknown one. A document of 127 levels passes, and so do those of the largest size. Source of
    // truth: docs/spec/census.md#checks (row `nip11`: "a JSON object", at most 256 KiB) and the recursion limit of
    // serde_json (128).
    #[test]
    fn hostile_bodies() {
        let nested = |field: &str, levels: usize| {
            let (open, close) = ("[".repeat(levels), "]".repeat(levels));
            format!(r#"{{"{field}":{open}{close}}}"#)
        };
        for body in [
            "<!DOCTYPE html><html><body>marker</body></html>",
            "",
            " ",
            r#"{"name":"mark"#,
            r#"{"name":"marker"}}"#,
            r#"{"name":"marker"} {}"#,
            "{'name':'marker'}",
            r#"{"name":marker}"#,
            &nested("name", 127),
            &nested("x", 127),
            &nested("x", 500_000),
        ] {
            assert_eq!(parse(body), Err(Bad::Json), "{body:.80}");
        }
        for body in ["[]", r#"["marker"]"#, r#""marker""#, "1", "true", "null"] {
            assert_eq!(parse(body), Err(Bad::NotObject), "{body}");
        }
        assert!(parse(&nested("x", 126)).is_ok());
        assert_eq!(codes(&nested("name", 126)), ["type:name"]);
        // The value of a volatile field is read past, not into: its depth costs nothing.
        let volatile = format!(
            r#"{{"limitation":{}}}"#,
            nested("created_at_lower_limit", 400_000)
        );
        assert_eq!(codes(&volatile), ["type:limitation.created_at_lower_limit"]);

        let limit = bigbrotr_net::fetch::DOCUMENT_MAX;
        let long = format!(r#"{{"software":"{}"}}"#, "s".repeat(limit - 15));
        assert_eq!(long.len(), limit);
        assert_eq!(codes(&long), ["long:software"]);
        for item in ["0", "[]", "{}", r#""""#] {
            let list = vec![item; limit / 4].join(",");
            let body = format!(r#"{{"x":[{list}],"supported_nips":[{list}],"version":"1"}}"#);
            assert_eq!(extract(doc(&body)).version.as_deref(), Some("1"), "{item}");
        }
    }
}
