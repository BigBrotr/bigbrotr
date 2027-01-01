//! Which events a reader asks for: a filter of NIP-01, with words (NIP-50) and a relay. It is read here for every reader:
//! the message of a Nostr client, the address of a page or of the API, and the flags of a command.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::doc::{ProblemField, quoted};
use crate::near::near;
use crate::nip19::{self, Input};
use crate::time::{self, Axis, End};
use crate::url::{self, RelayUrl};
use crate::{Event, EventId, PubKey};

/// The most values of one field.
pub const MAX_VALUES: usize = 1_000;
/// The most events of one page.
pub const MAX_LIMIT: u16 = 500;

/// An empty list puts no condition. Each list is sorted and has each value once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub ids: Vec<EventId>,
    pub authors: Vec<PubKey>,
    pub kinds: Vec<u16>,
    /// Tags of one letter, each with its values.
    /// By letter; no values: any value.
    pub tags: BTreeMap<char, Vec<String>>,
    /// `created_at`, seconds; both are included.
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub words: Option<String>,
    /// Only the events that this relay has; any URL of it.
    pub relay: Option<RelayUrl>,
    pub limit: Option<u16>,
}

/// The names of the fields: in a message of NIP-01, and in an address.
const NOSTR: [&str; 7] = [
    "ids", "authors", "kinds", "since", "until", "limit", "search",
];
const ADDRESS: [&str; 9] = [
    "id", "author", "kind", "tag", "since", "until", "limit", "search", "relay",
];

impl Filter {
    /// The filter of a message of a Nostr client. A `limit` over the largest page is the largest page (NIP-11,
    /// `max_limit`).
    pub fn nostr(filter: &Map<String, Value>) -> Result<Filter, Vec<ProblemField>> {
        let mut f = Filter::default();
        let mut wrong = Vec::new();
        for (name, value) in filter {
            let read = match (name.strip_prefix('#'), value) {
                _ if name == "limit" => match value.as_u64() {
                    Some(n) => {
                        f.limit = Some(u16::try_from(n).unwrap_or(u16::MAX).min(MAX_LIMIT));
                        Ok(())
                    }
                    None => Err("not a number".to_owned()),
                },
                (None, _) if !NOSTR.contains(&name.as_str()) => Err(unknown(name, &NOSTR)),
                (_, Value::Array(values)) if values.is_empty() => {
                    Err("an empty list matches nothing: leave the field out".to_owned())
                }
                (letter, Value::Array(values)) => {
                    let is_number = name == "kinds";
                    values.iter().try_for_each(|value| {
                        let text = match value {
                            Value::String(text) if !is_number => text.clone(),
                            Value::Number(n) if is_number => n.to_string(),
                            _ => return Err("it has a value of another type".to_owned()),
                        };
                        match letter {
                            Some(letter) => f.tag(letter).map(|values| values.push(text)),
                            None => f.set(name.trim_end_matches('s'), &text, 0),
                        }
                    })
                }
                (None, Value::Number(n)) if name == "since" || name == "until" => {
                    f.set(name, &n.to_string(), 0)
                }
                (None, Value::String(words)) if name == "search" => f.set(name, words, 0),
                _ => Err("it has a value of another type".to_owned()),
            };
            wrong.extend(read.err().map(|reason| ProblemField::new(name, reason)));
        }
        f.whole(wrong)
    }

    /// The filter of the parameters of an address, or of the flags of a command: a name that is given again adds its value.
    /// A time can be a span back from `now_ms`.
    pub fn asked<'a>(
        given: impl IntoIterator<Item = (&'a str, &'a str)>,
        now_ms: i64,
    ) -> Result<Filter, Vec<ProblemField>> {
        let mut f = Filter::default();
        let mut wrong = Vec::new();
        for (name, value) in given {
            // the value of a tag can have a comma: a second one is a second `tag`
            let many = ["id", "author", "kind"].contains(&name);
            let parts = value.split(if many { "," } else { "\0" });
            for part in parts {
                let read = f.set(name, part, now_ms);
                wrong.extend(read.err().map(|reason| ProblemField::new(name, reason)));
            }
        }
        f.whole(wrong)
    }

    fn set(&mut self, name: &str, value: &str, now_ms: i64) -> Result<(), String> {
        let is = |what: &str| match quoted(value) {
            Some(value) => format!("{value} is not {what}"),
            None => format!("not {what}"),
        };
        let time = |end| time::parse(value, Axis::CreatedAt, end);
        match name {
            "id" => match nip19::decode(value) {
                Ok(Input::Event(id) | Input::Hex(id)) => self.ids.push(id),
                _ => return Err(is("an event id (64 hex, note1 or nevent1)")),
            },
            "author" => match nip19::decode(value) {
                Ok(Input::Author(key)) => self.authors.push(key),
                Ok(Input::Hex(id)) => self.authors.push(PubKey(id.0)),
                _ => return Err(is("a pubkey (64 hex, npub1 or nprofile1)")),
            },
            "kind" => {
                let kind = value.parse().map_err(|_| is("a kind, from 0 to 65535"))?;
                self.kinds.push(kind);
            }
            "tag" => {
                let (letter, value) = match value.split_once('=') {
                    Some((letter, value)) => (letter, Some(value)),
                    None => (value, None),
                };
                let values = self.tag(letter)?;
                values.extend(value.map(str::to_owned));
            }
            "since" => self.since = Some(time(End::First)?.resolve(Axis::CreatedAt, now_ms)),
            "until" => self.until = Some(time(End::Last)?.resolve(Axis::CreatedAt, now_ms)),
            "limit" => {
                let limit = value.parse().ok().filter(|n| *n <= MAX_LIMIT);
                let what = || is(&format!("a number from 0 to {MAX_LIMIT}"));
                self.limit = Some(limit.ok_or_else(what)?);
            }
            "search" => {
                self.words = Some(value.to_owned()).filter(|words| !words.trim().is_empty())
            }
            "relay" => {
                let relay = url::reference(value);
                self.relay = Some(relay.map_err(|e| format!("not a relay, as nos.lol: {e}"))?);
            }
            _ => return Err(unknown(name, &ADDRESS)),
        }
        Ok(())
    }

    fn tag(&mut self, letter: &str) -> Result<&mut Vec<String>, String> {
        let mut letters = letter.chars();
        match (letters.next(), letters.next()) {
            (Some(letter), None) if letter.is_ascii_alphabetic() => {
                Ok(self.tags.entry(letter).or_default())
            }
            _ => Err("a tag has a name of one letter".to_owned()),
        }
    }

    fn whole(mut self, mut wrong: Vec<ProblemField>) -> Result<Filter, Vec<ProblemField>> {
        fn sort<T: Ord>(name: &str, values: &mut Vec<T>, wrong: &mut Vec<ProblemField>) {
            values.sort();
            values.dedup();
            if values.len() > MAX_VALUES {
                let reason = format!("it has more than {MAX_VALUES} values");
                wrong.push(ProblemField::new(name, reason));
            }
        }
        sort("ids", &mut self.ids, &mut wrong);
        sort("authors", &mut self.authors, &mut wrong);
        sort("kinds", &mut self.kinds, &mut wrong);
        for (letter, values) in &mut self.tags {
            sort(&format!("#{letter}"), values, &mut wrong);
        }
        if self
            .since
            .zip(self.until)
            .is_some_and(|(since, until)| since > until)
        {
            wrong.push(ProblemField::new("since", "it is after until".to_owned()));
        }
        if wrong.is_empty() {
            Ok(self)
        } else {
            Err(wrong)
        }
    }

    /// Whether `event` meets each field that it alone can answer: all but the words and the relay. Each event that comes is
    /// held against each open question of a stranger, so this is a search in sorted lists.
    pub fn takes(&self, event: &Event) -> bool {
        fn among<T: Ord>(values: &[T], value: &T) -> bool {
            values.is_empty() || values.binary_search(value).is_ok()
        }
        let has = |(letter, values): (&char, &Vec<String>)| {
            event.tags.iter().any(|tag| {
                matches!(tag.as_slice(), [name, value, ..]
                    if name.chars().eq([*letter]) && among(values, value))
            })
        };
        among(&self.ids, &event.id)
            && among(&self.authors, &event.pubkey)
            && among(&self.kinds, &event.kind.0)
            && self.since.is_none_or(|since| since <= event.created_at)
            && self.until.is_none_or(|until| event.created_at <= until)
            && self.tags.iter().all(has)
    }

    /// Whether it asks for every event.
    pub fn is_all(&self) -> bool {
        *self
            == Filter {
                limit: self.limit,
                ..Filter::default()
            }
    }
}

fn unknown(name: &str, names: &[&str]) -> String {
    match near(name, names.iter().copied()) {
        Some(name) => format!("there is no such field; did you mean {name}?"),
        None => "there is no such field".to_owned(),
    }
}
