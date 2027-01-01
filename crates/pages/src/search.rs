//! What a search found. One hit alone is not here: it opens at once.

use schemars::JsonSchema;
use serde::Serialize;

use crate::events::{self, Row};
use crate::list::List;
use crate::page::{Column, Message, Page, Part, Role, Section, Table, code, pairs, quiet, text};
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
    /// What the words can be, when they have the form of an id: `event`, `pubkey`, `relay`.
    pub form: Option<&'static str>,
    pub names: Names,
    /// An empty list is "none found"; `null` is "no data", when the words could not be looked for.
    pub pubkeys: Option<Counts>,
    pub relays: Option<Counts>,
    pub hashtags: Option<Counts>,
    pub events: Option<List<Row>>,
}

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
            asked(Place::Pubkeys, "name"),
        ),
        (
            "relays",
            "Relays",
            "Relay",
            &s.relays,
            asked(Place::Relays, "name"),
        ),
        (
            "hashtags",
            "Hashtags",
            "Hashtag",
            &s.hashtags,
            asked(Place::Tag("t".to_owned()), "name"),
        ),
    ] {
        if was_asked && counts.as_ref().is_none_or(|counts| counts.total > 0) {
            found.push(at.first_of(id, name, head, counts, all).open());
        }
    }
    let mut rows = pairs(found);
    if was_asked && s.events.as_ref().is_none_or(|list| list.total > 0) {
        let table = |list: &List<Row>| vec![Part::Table(events::table(at, &list.rows, true))];
        let section = Section::of("events", "Events", "events", s.events.as_ref(), table);
        let all = asked(Place::Events, "search");
        let section = match &s.events {
            Some(list) => section.all(list.rows.len(), list.total, all),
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
        as_of: None,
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
    Some(Message::nothing(text(words), vec![]))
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
