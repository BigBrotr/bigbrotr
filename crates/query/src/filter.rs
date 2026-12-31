//! The one input of every read surface: a NIP-01 filter inside fixed limits (docs/spec/api.md#query-core,
//! docs/spec/security.md#input-limits), and its canonical JSON, which the hash of a cursor reads
//! (docs/spec/api.md#pagination).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use bigbrotr_core::doc::{ProblemField, quoted};
use bigbrotr_core::near::near;
use bigbrotr_core::nip19::{self, Coordinate, Input};
use bigbrotr_core::time::{self, Axis, End, Time};
use bigbrotr_core::url::{self, RelayUrl};
use bigbrotr_core::{Event, EventId, PubKey};
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::{Map, Value};

use crate::ReadError;
use crate::cursor::digest;

/// The most values of one list: `ids`, `coordinates`, `authors`, `kinds`, and each tag (start value).
pub const MAX_VALUES: usize = 1_000;
/// The page size when the filter names none.
pub use bigbrotr_core::doc::DEFAULT_LIMIT;
pub const MAX_LIMIT: u16 = 500;
/// The most events of a page with their sightings.
pub const MAX_LIMIT_WITH_RELAYS: u16 = 100;
/// The one value of `with`.
const RELAYS: &str = "relays";

/// The field that orders a list (docs/spec/api.md#pagination); each has one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventSort {
    /// Newest first: (`created_at` DESC, `id` ASC).
    #[default]
    CreatedAt,
    /// Oldest first: (epoch number ASC, `id` ASC), to follow new data (docs/spec/api.md#arrival).
    ArrivedMs,
}

impl EventSort {
    pub const ALL: [EventSort; 2] = [EventSort::CreatedAt, EventSort::ArrivedMs];

    pub fn as_str(self) -> &'static str {
        match self {
            EventSort::CreatedAt => "created_at",
            EventSort::ArrivedMs => "arrived_ms",
        }
    }
}

/// A bound of the filter that a time value gives (docs/spec/api.md#time-values), in the order in which a cursor holds
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bound {
    Since,
    Until,
    ArrivedSince,
    ArrivedUntil,
}

/// The clocks of authors differ from the one of this installation: an event dated up to 15 min ahead is a new one, and
/// one dated later says nothing of when it was written.
const AHEAD_S: u64 = 15 * 60;

/// The events that a list with no `until` begins with (docs/spec/api.md#newest). An author can write any date, so each
/// caller of the core says which it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Newest {
    /// Those dated up to 15 minutes after this time of the request, in milliseconds.
    ToNow(i64),
    /// Those dated up to this time of the request: on a first screen for everyone, an author whose clock is ahead, by
    /// mistake or on purpose, would stand over all others.
    AtNow(i64),
    /// Those with the latest dates, also in a year to come: NIP-01 has no other end.
    OfAnyDate,
}

impl Newest {
    /// The `until` that a list of `f` gets: with `ToNow` the end of a minute, so that one filter asked twice in a minute is
    /// one document and one cursor. `None`: `f` says its own end, names its events, starts later, or follows the arrivals.
    pub fn end(self, f: &Filter) -> Option<u64> {
        let second = |ms: i64| u64::try_from(ms / 1000).unwrap_or_default();
        let end = match self {
            Newest::ToNow(now_ms) => (second(now_ms) + AHEAD_S) / 60 * 60 + 59,
            Newest::AtNow(now_ms) => second(now_ms),
            Newest::OfAnyDate => return None,
        };
        let is_open = f.until.is_none()
            && f.sort == EventSort::CreatedAt
            && f.ids.is_empty()
            && f.coordinates.is_empty()
            && f.since.is_none_or(|since| since <= end);
        is_open.then_some(end)
    }
}

/// The two bounds of a range, the start first.
const CREATED: [Bound; 2] = [Bound::Since, Bound::Until];
const ARRIVED: [Bound; 2] = [Bound::ArrivedSince, Bound::ArrivedUntil];

/// `arrived_since=now`: the end of the data, which is no time of a clock (docs/spec/api.md#arrival). And the `until` of
/// a list that has none (`Newest`), for the hash.
const NOW: &str = "now";

impl Bound {
    const ALL: [Bound; 4] = [
        Bound::Since,
        Bound::Until,
        Bound::ArrivedSince,
        Bound::ArrivedUntil,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Bound::Since => "since",
            Bound::Until => "until",
            Bound::ArrivedSince => "arrived_since",
            Bound::ArrivedUntil => "arrived_until",
        }
    }

    /// The axis of its instant, and the end of a day, a month or a second that it takes.
    fn reads(self) -> (Axis, End) {
        match self {
            Bound::Since => (Axis::CreatedAt, End::First),
            Bound::Until => (Axis::CreatedAt, End::Last),
            Bound::ArrivedSince => (Axis::Clock, End::First),
            Bound::ArrivedUntil => (Axis::Clock, End::Last),
        }
    }
}

/// A NIP-01 filter. An empty list puts no condition; `parse` refuses an empty list in the JSON, which NIP-01 reads as
/// "matches nothing". Every read of `Query` checks the limits again (`Filter::check`), so a filter that an adapter
/// built by hand is held to them too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    /// In the order of the request, as `coordinates`: `not_found` keeps it.
    pub ids: Vec<EventId>,
    // docs/spec/data.md#current-state.
    /// The current version of each coordinate.
    pub coordinates: Vec<Coordinate>,
    pub authors: Vec<PubKey>,
    pub kinds: Vec<u16>,
    /// With no `kinds`: every kind but the restricted ones (`party`). No surface sets it.
    pub without_restricted: bool,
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
    pub sort: EventSort,
    /// With `ArrivedMs`: the first epoch number of the walk, milliseconds, inclusive. `None` for `now` until a cursor
    /// gives the end at which its walk began.
    pub arrived_since: Option<u64>,
    /// With `ArrivedMs`: the last epoch number of the walk, milliseconds, inclusive.
    pub arrived_until: Option<u64>,
    /// The bounds measured from the request, as written: a span back from now, or `now`. The hash takes them so,
    /// because the next page has another "now"; its cursor has their instants.
    pub written: BTreeMap<Bound, String>,
    pub limit: u16,
    /// A Nostr client wrote no `limit`, so it is the default one. Only `parse_nostr` says it.
    pub is_unlimited: bool,
    /// `with: ["relays"]`: each item with its sightings. Like the page size, it selects no event.
    pub with_relays: bool,
}

/// The fields that a surface takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fields {
    /// With the extensions of this core.
    All,
    /// Those of NIP-01 and NIP-50.
    Nostr,
}

impl Fields {
    /// The names, those of NIP-01 and NIP-50 first; a tag has none of them.
    const NAMES: [&str; 14] = [
        "ids",
        "authors",
        "kinds",
        "since",
        "until",
        "limit",
        "search",
        "coordinates",
        "arrived_since",
        "arrived_until",
        "month",
        "relay",
        "with",
        "sort",
    ];

    fn has(self, key: &str) -> bool {
        self == Fields::All || Self::NAMES[..7].contains(&key) || tag_letter(key).is_some()
    }
}

impl Filter {
    /// This filter with the `until` that `newest` gives it. Each page of a walk has the end of its first one, which its
    /// cursor holds as that of a span back from now.
    pub(crate) fn ending(&self, newest: Newest) -> Filter {
        let mut f = self.clone();
        if let Some(end) = newest.end(self) {
            f.until = Some(end);
            f.written.insert(Bound::Until, NOW.to_owned());
        }
        f
    }

    /// The events of the filter that are dated after `end`, whatever the time of the reader: with an end of its own the
    /// answer shows them later too.
    pub fn after(&self, end: u64) -> Filter {
        let mut later = self.clone();
        later.written.remove(&Bound::Since);
        (later.since, later.until) = (Some(end.saturating_add(1)), Some(u64::MAX));
        later
    }

    /// The filter of a JSON object with the keys of NIP-01 (`ids`, `authors`, `kinds`, `#<letter>`, `since`, `until`,
    /// `limit`), NIP-50 (`search`) and the extensions of this core (`coordinates`, `relay`, `month`, `sort`, `with`,
    /// `arrived_since`, `arrived_until`). The bounds and `month` take a time value (docs/spec/api.md#time-values), a span
    /// back from `now_ms`. The canonical JSON has these keys without `limit` and `with`, and `since` and `until` for a `month`, so
    /// `parse(canonical(f))` gives `f` again with the default page size, but for the instants of the arrival, which it
    /// holds in milliseconds. An unknown or repeated key, a value of the wrong form, a list over its limit
    /// or an empty list is `400 invalid-filter`, with one entry per field, its first reason.
    pub fn parse(json: &[u8], now_ms: i64) -> Result<Filter, ReadError> {
        Filter::read(json, now_ms, Fields::All)
    }

    /// The filter of a message of a Nostr client (NIP-01, NIP-50): the extensions of this core are unknown fields, and a
    /// `limit` over the largest page is the largest page, as the NIP-11 document says it (`max_limit`).
    pub fn parse_nostr(json: &[u8], now_ms: i64) -> Result<Filter, ReadError> {
        Filter::read(json, now_ms, Fields::Nostr)
    }

    fn read(json: &[u8], now_ms: i64, fields: Fields) -> Result<Filter, ReadError> {
        let entries = match serde_json::from_slice::<Entries>(json) {
            Ok(e) => e,
            Err(e) => {
                let reason = if e.is_data() {
                    "a filter is a JSON object".to_owned()
                } else {
                    format!("not JSON at line {} column {}", e.line(), e.column())
                };
                return Err(invalid(vec![ProblemField::new("", reason)]));
            }
        };
        let mut filter = Filter {
            limit: DEFAULT_LIMIT,
            ..Filter::default()
        };
        let mut errors = Vec::new();
        // each key read so far, and whether it is refused
        let mut seen: HashMap<&str, bool> = HashMap::new();
        for (key, value) in &entries.0 {
            let reason = match seen.get(key.as_str()) {
                Some(true) => continue,
                Some(false) => Some("it is given twice".to_owned()),
                None if !fields.has(key) => Some("it is no field of a Nostr filter".to_owned()),
                None if fields == Fields::Nostr && key == "limit" => {
                    let largest = u64::from(MAX_LIMIT);
                    let cut = value.as_u64().map(|n| n.min(largest).into());
                    filter.set(key, cut.as_ref().unwrap_or(value), now_ms).err()
                }
                None => filter.set(key, value, now_ms).err(),
            };
            seen.insert(key, reason.is_some());
            if let Some(reason) = reason {
                let of_value = reason.starts_with("not ").then(|| shown(value)).flatten();
                let reason =
                    of_value.map_or(reason.clone(), |value| format!("{value} is {reason}"));
                errors.push(ProblemField::new(key, reason));
            }
        }
        let is_given = |key: &str| seen.contains_key(key);
        filter.is_unlimited = fields == Fields::Nostr && !is_given("limit");
        if seen.get("month") == Some(&false) && (is_given("since") || is_given("until")) {
            errors.push(ProblemField::new(
                "month",
                "it cannot stand beside since or until: it is short for both".to_owned(),
            ));
        } else {
            // A span moves against a date: a later page has the bounds of the first one in its cursor, so `check` judges
            // these two.
            let is_written = |b: Bound| filter.written.contains_key(&b);
            let fixed = |[s, u]: [Bound; 2]| is_written(s) == is_written(u);
            errors.extend(filter.reversed(fixed));
        }
        if !errors.is_empty() {
            return Err(invalid(errors));
        }
        unique(&mut filter.ids, |id| *id);
        unique(&mut filter.coordinates, coordinate_text);
        filter.normalize();
        Ok(filter)
    }

    /// The filter of the parameters of a `GET`, decoded, and of the flags of `bigbrotr query`
    /// (docs/spec/api.md#query-encoding): the JSON object that asks the same, by `parse`. A list parameter given again
    /// adds its values; another one given again is written twice, and refused as a repeated key.
    pub fn of_parameters(pairs: &[(String, String)], now_ms: i64) -> Result<Filter, ReadError> {
        let mut fields: Vec<(&str, Value)> = Vec::new();
        for (name, value) in pairs {
            let values: Option<Vec<Value>> = match name.as_str() {
                "ids" | "authors" | "with" => Some(value.split(',').map(Value::from).collect()),
                "kinds" => Some(value.split(',').map(number).collect()),
                // Never split: a coordinate and a tag value can hold a comma.
                "coordinates" => Some(vec![Value::from(value.as_str())]),
                tag if tag.starts_with('#') => Some(vec![Value::from(value.as_str())]),
                _ => None,
            };
            let Some(values) = values else {
                let value = match name.as_str() {
                    "limit" => number(value),
                    _ => Value::from(value.as_str()),
                };
                fields.push((name, value));
                continue;
            };
            match fields.iter_mut().find(|(n, _)| *n == name.as_str()) {
                Some((_, Value::Array(list))) => list.extend(values),
                _ => fields.push((name, Value::Array(values))),
            }
        }
        let fields: Vec<String> = fields
            .into_iter()
            .map(|(name, value)| format!("{}:{value}", Value::from(name)))
            .collect();
        Filter::parse(format!("{{{}}}", fields.join(",")).as_bytes(), now_ms)
    }

    /// This filter with the expansions `names`, comma-separated: the flag `--with`, which goes with a filter of either
    /// form.
    pub fn with(mut self, names: &str) -> Result<Filter, ReadError> {
        let names = names.split(',').map(Value::from).collect();
        match self.set("with", &names, 0) {
            Ok(()) => Ok(self),
            Err(reason) => Err(invalid(vec![ProblemField::new("with", reason)])),
        }
    }

    /// One key of the JSON into the filter, or the reason it is refused.
    fn set(&mut self, key: &str, value: &Value, now_ms: i64) -> Result<(), String> {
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
            "coordinates" => {
                self.coordinates = refs(value, |input| match input {
                    Input::Address(c) => Some(c),
                    _ => None,
                })
                .map_err(|e| e.words("a coordinate (naddr1 or kind:pubkey:d)"))?;
            }
            "kinds" => {
                self.kinds = list(value, |v| v.as_u64().and_then(|k| u16::try_from(k).ok()))
                    .map_err(|e| e.words("a kind: a number from 0 to 65535"))?;
            }
            "since" => self.set_bound(Bound::Since, value, now_ms)?,
            "until" => self.set_bound(Bound::Until, value, now_ms)?,
            "arrived_since" => self.set_bound(Bound::ArrivedSince, value, now_ms)?,
            "arrived_until" => self.set_bound(Bound::ArrivedUntil, value, now_ms)?,
            "month" => {
                let (first, last) = time::month(value.as_str().ok_or("not a string")?)?;
                (self.since, self.until) = (Some(first), Some(last));
            }
            "limit" => {
                self.limit = value
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n <= MAX_LIMIT)
                    .ok_or_else(|| format!("not a number from 0 to {MAX_LIMIT}"))?;
            }
            "relay" => {
                let text = value.as_str().ok_or("not a string")?;
                self.relay = Some(
                    url::reference(text)
                        .map_err(|e| format!("not a relay, as nos.lol or wss://nos.lol: {e}"))?,
                );
            }
            "with" => {
                list(value, |v| (v.as_str() == Some(RELAYS)).then_some(()))
                    .map_err(|e| e.words("relays, the one expansion"))?;
                self.with_relays = true;
            }
            "search" => self.search = Some(value.as_str().ok_or("not a string")?.to_owned()),
            "sort" => {
                self.sort = EventSort::ALL
                    .into_iter()
                    .find(|s| value.as_str() == Some(s.as_str()))
                    .ok_or("created_at or arrived_ms")?;
            }
            _ => {
                let letter = tag_letter(key).ok_or_else(|| unknown(key))?;
                let values = list(value, |v| v.as_str().map(str::to_owned))
                    .map_err(|e| e.words("a string"))?;
                self.tags.insert(letter, values);
            }
        }
        Ok(())
    }

    /// The time value `value` of `bound`: a number of seconds, as NIP-01 has it, or a text.
    fn set_bound(&mut self, bound: Bound, value: &Value, now_ms: i64) -> Result<(), String> {
        let (axis, end) = bound.reads();
        let time = match (value.as_str(), value.as_u64()) {
            (Some(NOW), _) if bound == Bound::ArrivedSince => {
                self.written.insert(bound, NOW.to_owned());
                return Ok(());
            }
            (Some(text), _) => time::parse(text, axis, end)?,
            (None, Some(seconds)) => time::parse(&seconds.to_string(), axis, end)?,
            (None, None) => {
                return Err("not a whole number of seconds from 0 to 2^64 - 1".to_owned());
            }
        };
        if let Time::Back(span) = time {
            self.written.insert(bound, span.to_string());
        }
        *self.instant_mut(bound) = Some(time.resolve(axis, now_ms));
        Ok(())
    }

    /// The instant of `bound`, on its axis; `None` without it, and for a `now` that no walk has read yet.
    pub(crate) fn instant(&self, bound: Bound) -> Option<u64> {
        match bound {
            Bound::Since => self.since,
            Bound::Until => self.until,
            Bound::ArrivedSince => self.arrived_since,
            Bound::ArrivedUntil => self.arrived_until,
        }
    }

    pub(crate) fn instant_mut(&mut self, bound: Bound) -> &mut Option<u64> {
        match bound {
            Bound::Since => &mut self.since,
            Bound::Until => &mut self.until,
            Bound::ArrivedSince => &mut self.arrived_since,
            Bound::ArrivedUntil => &mut self.arrived_until,
        }
    }

    /// Whether the walk by arrival starts at the end of the data, on its first page.
    pub(crate) fn is_from_now(&self) -> bool {
        self.arrived_since.is_none() && self.written.contains_key(&Bound::ArrivedSince)
    }

    /// The refusal of each range that `of` takes and whose start is after its end.
    fn reversed(&self, of: impl Fn([Bound; 2]) -> bool) -> Vec<ProblemField> {
        let is_reversed = |[since, until]: &[Bound; 2]| {
            let range = self.instant(*since).zip(self.instant(*until));
            range.is_some_and(|(since, until)| since > until)
        };
        [CREATED, ARRIVED]
            .into_iter()
            .filter(|range| of(*range) && is_reversed(range))
            .map(|[s, u]| ProblemField::new(s.as_str(), format!("it is after {}", u.as_str())))
            .collect()
    }

    /// Each list whose order no answer shows, sorted with no repeat.
    fn normalize(&mut self) {
        sort(&mut self.authors);
        sort(&mut self.kinds);
        for values in self.tags.values_mut() {
            sort(values);
        }
    }

    /// Whether `event` meets every field of a filter that NIP-01 has; the filter is one that `parse` made, with sorted
    /// lists. An event can have thousands of tags and a filter a thousand values, and serve holds each event that arrives
    /// against each filter of a stranger. The words of a `search` are for `live::Watch`.
    pub(crate) fn matches(&self, event: &Event) -> bool {
        let has = |letter: char, values: &[String]| {
            event.tags.iter().any(|tag| match tag.as_slice() {
                [name, value, ..] => {
                    name.chars().eq([letter]) && values.binary_search(value).is_ok()
                }
                _ => false,
            })
        };
        let mut tags = self.tags.iter();
        (self.kinds.is_empty() || self.kinds.contains(&event.kind.0))
            && !(self.without_restricted && event.kind.is_restricted())
            && self.since.is_none_or(|since| since <= event.created_at)
            && self.until.is_none_or(|until| event.created_at <= until)
            && (self.ids.is_empty() || self.ids.contains(&event.id))
            && (self.authors.is_empty() || self.authors.binary_search(&event.pubkey).is_ok())
            && tags.all(|(letter, values)| has(*letter, values))
    }

    /// What `parse` leaves to the request, and the limits of a filter that did not come through it.
    pub fn check(&self) -> Result<(), ReadError> {
        let mut errors = Vec::new();
        for (field, n) in [
            ("ids", self.ids.len()),
            ("coordinates", self.coordinates.len()),
            ("authors", self.authors.len()),
            ("kinds", self.kinds.len()),
        ] {
            if n > MAX_VALUES {
                errors.push(ProblemField::new(field, too_many()));
            }
        }
        for (letter, values) in &self.tags {
            let field = format!("#{letter}");
            if !letter.is_ascii_alphabetic() {
                errors.push(ProblemField::new(
                    &field,
                    "a tag name is one letter".to_owned(),
                ));
            } else if values.len() > MAX_VALUES {
                errors.push(ProblemField::new(&field, too_many()));
            }
        }
        if self.limit > MAX_LIMIT {
            errors.push(ProblemField::new(
                "limit",
                format!("not a number from 0 to {MAX_LIMIT}"),
            ));
        } else if self.limit == 0 && self.sort == EventSort::ArrivedMs {
            // its empty page would read as the end of the data (docs/spec/api.md#arrival)
            errors.push(ProblemField::new(
                "limit",
                "a page by arrival has at least 1 event".to_owned(),
            ));
        } else if self.with_relays && self.limit > MAX_LIMIT_WITH_RELAYS {
            errors.push(ProblemField::new(
                "limit",
                format!("not a number from 0 to {MAX_LIMIT_WITH_RELAYS}, the most with relays"),
            ));
        }
        if self.search.is_some() && self.sort == EventSort::ArrivedMs {
            let reason =
                "a search is in the order of created_at: leave out sort=arrived_ms".to_owned();
            errors.push(ProblemField::new("search", reason));
        }
        errors.extend(self.reversed(|_| true));
        if self.sort != EventSort::ArrivedMs {
            let is_given = |b: &Bound| self.instant(*b).is_some() || self.written.contains_key(b);
            let given = ARRIVED.into_iter().filter(is_given);
            errors.extend(
                given.map(|b| ProblemField::new(b.as_str(), "it needs sort=arrived_ms".to_owned())),
            );
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(invalid(errors))
        }
    }

    /// The canonical JSON of the rows that the filter selects: keys in byte order, each list sorted with no repeat,
    /// `sort` always written, an empty list or an absent value left out. The page size and `with` are no part of it: a
    /// walk may change them and keep its cursor (docs/spec/api.md#arrival). The cursor binds a page to its hash.
    pub fn canonical(&self) -> String {
        let mut map = self.map();
        map.insert("sort".into(), Value::from(self.sort.as_str()));
        // serde_json's map is a BTreeMap here (no preserve_order): the keys come out in byte order.
        Value::Object(map).to_string()
    }

    /// The fields of the canonical JSON but `sort`.
    fn map(&self) -> Map<String, Value> {
        let mut f = self.clone();
        f.normalize();
        sort(&mut f.ids);
        f.coordinates.sort_by_cached_key(coordinate_text);
        f.coordinates.dedup();
        let mut map = Map::new();
        let hex_list = |items: Vec<String>| Value::from(items);
        if !f.ids.is_empty() {
            map.insert(
                "ids".into(),
                hex_list(f.ids.iter().map(|i| hex::encode(i.0)).collect()),
            );
        }
        if !f.coordinates.is_empty() {
            map.insert(
                "coordinates".into(),
                hex_list(f.coordinates.iter().map(coordinate_text).collect()),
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
        for bound in Bound::ALL {
            let written = f.written.get(&bound).map(|text| Value::from(text.as_str()));
            if let Some(value) = written.or_else(|| f.instant(bound).map(Value::from)) {
                map.insert(bound.as_str().into(), value);
            }
        }
        if let Some(relay) = &f.relay {
            map.insert("relay".into(), Value::from(relay.as_str()));
        }
        if let Some(search) = &f.search {
            map.insert("search".into(), Value::from(search.as_str()));
        }
        map
    }

    /// Whether `ids` is its one field: a first page then reads every asked id, and no other field drops one.
    pub(crate) fn is_of_ids_alone(&self) -> bool {
        let others = Filter {
            ids: Vec::new(),
            limit: 0,
            is_unlimited: false,
            with_relays: false,
            ..self.clone()
        };
        !self.ids.is_empty() && others == Filter::default()
    }

    /// Whether no field chooses events, so that a count of it is one of all.
    pub fn is_of_all(&self) -> bool {
        let others = Filter {
            limit: 0,
            is_unlimited: false,
            sort: EventSort::default(),
            with_relays: false,
            ..self.clone()
        };
        others == Filter::default()
    }

    /// The filter hash of its cursors (docs/spec/api.md#pagination).
    pub(crate) fn hash(&self) -> [u8; 8] {
        digest(self.canonical().as_bytes())
    }
}

/// The most refused fields that an answer names. A body of 64 KiB can have 13,000, and the answer has the name of each three
/// times.
const REFUSED: usize = 20;

/// `400 invalid-filter` with the first of these fields and the number of the others.
pub fn invalid(mut errors: Vec<ProblemField>) -> ReadError {
    if let Some(more) = errors.len().checked_sub(REFUSED).filter(|n| *n > 0) {
        errors.truncate(REFUSED);
        errors.push(ProblemField::new("", format!("and {more} more")));
    }
    ReadError::InvalidFilter { errors }
}

fn too_many() -> String {
    "it has more than 1,000 values".to_owned()
}

/// Why `key` is no field: the field that it is near to, else the form of a tag. A client cuts a URL at a plain `#`, so
/// the filter of a tag never arrives.
fn unknown(key: &str) -> String {
    match near(key, Fields::NAMES) {
        Some(name) => format!("there is no such field; did you mean {name}?"),
        None => {
            "there is no such field; a tag is # and one letter, written %23 in a URL: %23t=bitcoin"
                .to_owned()
        }
    }
}

/// A string or a number of a filter as an error shows it (`quoted`).
fn shown(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => quoted(text),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The letter of a tag key `#x`.
fn tag_letter(key: &str) -> Option<char> {
    let mut chars = key.strip_prefix('#')?.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c),
        _ => None,
    }
}

/// Decimal digits as a number; any other text as itself, which `parse` refuses with its reason.
fn number(text: &str) -> Value {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    digits
        .then(|| text.parse::<u64>().ok())
        .flatten()
        .map_or_else(|| Value::from(text), Value::from)
}

/// The first of each repeat, in the order of the list.
fn unique<T, K: std::hash::Hash + Eq>(items: &mut Vec<T>, key: impl Fn(&T) -> K) {
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(key(item)));
}

fn sort<T: Ord>(items: &mut Vec<T>) {
    items.sort();
    items.dedup();
}

/// `kind:pubkey:d`, the text form of `nip19::encode`.
pub(crate) fn coordinate_text(c: &Coordinate) -> String {
    nip19::encode(&Input::Address(c.clone()))
}

/// Why a list is refused.
enum ListError {
    NotAList,
    Empty,
    TooMany,
    /// The index of the first value of the wrong form, and the value when it can be shown.
    Value(usize, Option<String>),
}

impl ListError {
    /// The reason, with `what` a value must be.
    fn words(self, what: &str) -> String {
        match self {
            ListError::NotAList => "not a list".to_owned(),
            ListError::Empty => "an empty list matches nothing: leave the field out".to_owned(),
            ListError::TooMany => too_many(),
            ListError::Value(_, Some(value)) => format!("{value} is not {what}"),
            ListError::Value(i, None) => format!("value {i} is not {what}"),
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
        .map(|(i, v)| one(v).ok_or_else(|| ListError::Value(i, shown(v))))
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

mod said;
#[cfg(test)]
mod tests;
