//! What a search found. One thing that the words name alone is no page here: it opens at once.

use schemars::JsonSchema;
use serde::{Serialize, Serializer};

use crate::events::{self, Row};
use crate::list::List;
use crate::page::{
    AsOf, Column, Message, Page, Part, Role, Section, Table, code, pairs, quiet, text,
};
use crate::shape::{At, Counts};
use crate::things::Names;
use crate::to::{Place, To};

/// The answer of `/v1/search?q=WORDS`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Search {
    pub as_of: u64,
    /// Empty when nothing was asked, and when a secret key was: that is not written anywhere.
    pub asked: String,
    pub was_secret_key: bool,
    /// The address of the one thing that the words name, `/event/751a…`; its data stands behind `/v1`. Nothing else was
    /// looked for then, and a page goes there at once.
    #[serde(serialize_with = "address")]
    #[schemars(with = "Option<String>")]
    pub opens: Option<To>,
    /// What the words can be, when they have the form of an id and it is not known: `event`, `pubkey`, `relay`.
    pub form: Option<&'static str>,
    /// No event was found, and those written before this second are not kept.
    pub not_kept_before: Option<u64>,
    pub names: Names,
    /// An empty list is "none found"; `null` is "no data", when the words could not be looked for.
    pub pubkeys: Option<Counts>,
    pub relays: Option<Counts>,
    pub kinds: Option<Counts>,
    /// Of the 30 days, those that most pubkeys used.
    pub hashtags: Option<Counts>,
    pub events: Option<List<Row>>,
}

fn address<S: Serializer>(to: &Option<To>, out: S) -> Result<S::Ok, S::Error> {
    to.as_ref().map(To::address).serialize(out)
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("pubkeys", "pubkeys"),
    ("relays", "relays"),
    ("kinds", "kinds"),
    ("hashtags", "hashtags"),
    ("events", "events"),
];

pub fn page(s: &Search) -> Page {
    let at = At {
        names: &s.names,
        now: s.as_of,
    };
    let asked = |place: Place, name| To::from(place).with(name, s.asked.clone());
    let mut first = vec![Part::Search(s.asked.clone())];
    let was_asked = !s.asked.is_empty();
    let mut found = Vec::new();
    for (id, name, head, counts, all) in [
        (
            "pubkeys",
            "Pubkeys",
            "Name",
            &s.pubkeys,
            Some(asked(Place::Pubkeys, "name")),
        ),
        (
            "relays",
            "Relays",
            "Relay",
            &s.relays,
            Some(asked(Place::Relays, "name")),
        ),
        (
            "kinds",
            "Kinds",
            "Kind",
            &s.kinds,
            Some(asked(Place::Kinds, "name")),
        ),
        ("hashtags", "Hashtags", "Hashtag", &s.hashtags, None),
    ] {
        if was_asked && counts.as_ref().is_none_or(|counts| counts.total != Some(0)) {
            let section = match all {
                Some(all) => at.first_of(id, name, head, counts, all),
                None => at.counts(id, name, head, counts),
            };
            found.push(section.open());
        }
    }
    let mut rows = pairs(found);
    if was_asked && s.events.as_ref().is_none_or(|list| list.total != Some(0)) {
        let table = |list: &List<Row>| vec![Part::Table(events::table(at, &list.rows, true))];
        let section = Section::of("events", "Events", "events", s.events.as_ref(), table);
        let all = asked(Place::Events, "search");
        let section = match &s.events {
            Some(list) => section.all(list.rows.len(), list.of(), all),
            None => section,
        };
        rows.push(vec![section.open()]);
    }
    if rows.is_empty() {
        first.extend(nothing(s));
        rows.push(vec![what_to_type()]);
    }
    rows.insert(0, vec![Section::first(first)]);
    let is_empty = s.asked.is_empty();
    Page {
        to: if is_empty {
            Place::Search.into()
        } else {
            To::from(Place::Search).with("q", s.asked.clone())
        },
        title: text(if is_empty {
            "Search".to_owned()
        } else {
            format!("Search: {}", s.asked)
        })
        .into(),
        about: vec![],
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
}

fn nothing(s: &Search) -> Option<Part> {
    if s.was_secret_key {
        let words = "It was not searched for and is not kept. It did pass over the network to this page: make a new key.";
        return Some(Part::Message(Message {
            title: "That was a secret key".to_owned(),
            text: text(words).into(),
            ways: vec![],
            failed: true,
        }));
    }
    let words = match s.form {
        _ if s.asked.is_empty() => return None,
        Some("event") => "No event has this id here. A relay that was not read yet can have it.",
        Some("pubkey") => "No event of this pubkey was found.",
        Some("relay") => "This installation does not know a relay with this address.",
        _ => "No name and no text has these words.",
    };
    let older = s.not_kept_before.map_or(String::new(), |before| {
        format!(" {}", crate::events::older(before))
    });
    Some(Message::nothing(text(format!("{words}{older}")), vec![]))
}

fn what_to_type() -> Section {
    let rows = [
        ("An event", "note1…, nevent1…, naddr1…"),
        ("A pubkey", "npub1…, name@domain"),
        ("A relay", "relay.example"),
        ("A kind or a tag", "kind 1, #photography"),
        ("Words", ""),
    ];
    let row = |(what, how): (&str, &str)| {
        let how = if how.is_empty() {
            quiet("in names and in texts")
        } else {
            code(how)
        };
        vec![what.into(), how.into()]
    };
    let columns = vec![
        Column::new("To find", Role::Name),
        Column::new("Type", Role::Text),
    ];
    let table = Table::new(columns, rows.into_iter().map(row).collect());
    Section::new("what-to-type", "What to type", vec![Part::Table(table)]).open()
}
