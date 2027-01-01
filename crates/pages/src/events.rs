//! Events in a list, and the page with all of them.

use bigbrotr_core::{Kind, num};
use schemars::JsonSchema;
use serde::Serialize;

use crate::event::Signed;
use crate::filter::{Asked, Choice, KIND, choice, main};
use crate::list::{List, Total};
use crate::page::{
    AsOf, Cell, Column, Line, Message, Order, Page, Part, Role, Section, Table, no_data, quiet,
    text, whole,
};
use crate::say;
use crate::shape::At;
use crate::things::{self, Names};
use crate::to::{Place, To};

/// The answer of `/v1/events`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Events {
    pub as_of: u64,
    pub asked: Asked,
    pub names: Names,
    /// Of the whole record, whatever was asked.
    pub known: Option<u64>,
    /// `known` can be too high by some events that are stored twice for a while; left out where it is exact.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub known_approximate: bool,
    /// When the newest one came.
    pub newest_ms: Option<i64>,
    pub events: List<Row>,
    pub not_kept: NotKept,
    /// Events found with one choice less, when there is none: the name of the choice and how many.
    pub without: Vec<Without>,
    /// Counted in place of listed: by day, month or kind.
    pub counted: Option<crate::shape::Counts>,
}

/// What this installation does not keep of what was asked, so nobody can say here that there is none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct NotKept {
    pub kinds: Vec<u16>,
    /// The events written before this second; `null`: it keeps those of any age.
    pub before: Option<u64>,
}

/// `Events written before 1 Oct 2026 are not kept.`
pub(crate) fn older(before: u64) -> String {
    let day = say::date(before).map_or_else(|| before.to_string(), say::day);
    format!("Events written before {day} are not kept.")
}

/// The newest events of a place.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Latest {
    #[serde(flatten)]
    pub list: List<Row>,
    /// There is none, and those written before this second are not kept; left out where there are some.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_kept_before: Option<u64>,
}

impl From<List<Row>> for Latest {
    fn from(list: List<Row>) -> Latest {
        Latest {
            list,
            not_kept_before: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Without {
    pub choice: &'static str,
    pub events: u64,
    /// `events` can be too high by some events that are stored twice for a while; left out where it is exact.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Row {
    pub event: Signed,
    /// So many relays have it now.
    pub found_on: Option<u64>,
    /// The relays themselves, when they were asked for.
    pub relays: Option<Vec<String>>,
    /// When this installation had it first.
    pub first_seen_ms: Option<i64>,
    /// The pubkeys and the events that cite it, where the list is ordered by them.
    pub cited_by_pubkeys: Option<u64>,
    pub cited_by_events: Option<u64>,
    /// Of a zap: the amount of the invoice.
    pub sats: Option<u64>,
}

/// What a reader can choose, in the words of the address.
pub const CHOICES: [Choice; 13] = [
    main(choice("Words", "search", &[])),
    main(choice("Author", "author", &[])),
    KIND,
    choice("Written since", "since", &[]),
    choice("Written until", "until", &[]),
    choice("Tag, as t=ferry", "tag", &[]),
    choice("Relay", "relay", &[]),
    choice(
        "Order",
        "order",
        &[("", "Newest"), ("arrival", "As they came here")],
    ),
    choice("Ids, with commas: hex, note or nevent", "id", &[]),
    choice("With order=arrival: came here since", "arrived_since", &[]),
    choice("With order=arrival: came here until", "arrived_until", &[]),
    choice(
        "Count them in place of the list",
        "by",
        &[("day", "Day"), ("month", "Month"), ("kind", "Kind")],
    ),
    choice(
        "What each event has beside",
        "with",
        &[("relays", "Relays")],
    ),
];
/// So many of them stand in the form; the others are for programs.
const IN_FORM: usize = 8;

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[("events", "events")];

pub fn page(e: &Events) -> Page {
    let at = At {
        names: &e.names,
        now: e.as_of,
    };
    let list = if let Some(counted) = &e.counted {
        Part::Table(counted.table("Events by", at.names, at.now))
    } else if e.events.rows.is_empty() {
        nothing(e)
    } else {
        let next = e.asked.next(Place::Events, &e.events.next);
        Part::Table(table(at, &e.events.rows, true).pages(e.events.first, e.events.of(), next))
    };
    let section = Section {
        list: if e.counted.is_some() {
            "counted"
        } else {
            "events"
        }
        .to_owned(),
        ..Section::new(
            "events",
            "Events",
            vec![e.asked.form(&CHOICES[..IN_FORM]), list],
        )
    };
    let mut about: Line = Vec::new();
    let known = Total {
        n: e.known,
        is_about: e.known_approximate,
    };
    about.extend(known.words().map(|n| {
        let events = if e.known == Some(1) {
            "event"
        } else {
            "events"
        };
        text(format!("{} {events}. ", say::capital(&n)))
    }));
    about.extend(e.newest_ms.map(|ms| {
        text(format!(
            "The newest came {}. ",
            say::ago(things::seconds(ms).min(e.as_of), e.as_of)
        ))
    }));
    about.extend(e.not_kept.before.map(older).map(text));
    Page {
        to: e.asked.to(Place::Events),
        title: text("Events").into(),
        about,
        as_of: AsOf::Now,
        rows: vec![vec![section.count(e.events.of()).open()]],
        groups: vec![],
    }
}

/// What to leave out of the filter to find some.
fn nothing(e: &Events) -> Part {
    let way = |one: &Without| -> Line {
        let choices = e.asked.0.iter().filter(|(name, _)| *name != one.choice);
        let asked = Asked(choices.cloned().collect());
        let label = CHOICES.iter().find(|choice| choice.name == one.choice);
        let label = label
            .map_or(one.choice, |choice| choice.label)
            .to_lowercase();
        let events = match one.approximate {
            true => format!(" {} events", say::about(one.events)),
            false => format!(" {}", say::many(one.events, "event", "events")),
        };
        vec![
            text(format!("Any {label}")).to(asked.to(Place::Events)),
            quiet(events),
        ]
    };
    let kinds: Vec<String> = e.not_kept.kinds.iter().map(u16::to_string).collect();
    let says = match kinds.as_slice() {
        [] => "No event is like this.".to_owned(),
        [kind] => format!("This installation does not keep kind {kind}."),
        kinds => format!(
            "This installation does not keep kinds {}.",
            kinds.join(", ")
        ),
    };
    Message::nothing(text(says), e.without.iter().map(way).collect())
}

/// The section of a place with its newest events. `all`: where the rest of them stands.
pub(crate) fn latest(at: At, latest: Option<&Latest>, is_all: bool, all: Option<To>) -> Section {
    let rows = |latest: &Latest| vec![Part::Table(table(at, &latest.list.rows, is_all))];
    let section = Section::of("latest", "Latest events", "latest", latest, rows);
    if let Some(before) = latest.and_then(|latest| latest.not_kept_before) {
        return section.none(&older(before));
    }
    match (latest, all) {
        (Some(Latest { list, .. }), Some(all)) => section.all(list.rows.len(), list.of(), all),
        _ => section,
    }
}

/// `is_all`: of many authors, the newest first; else of one.
pub(crate) fn table(at: At, rows: &[Row], is_all: bool) -> Table {
    let row = |one: &Row| -> Vec<Cell> {
        let event = &one.event;
        let cited = one
            .cited_by_pubkeys
            .map_or(String::new(), |n| say::many(n, "pubkey", "pubkeys"));
        let relays = one.found_on.map_or_else(no_data, |n| match n {
            0 => text("no relay now"),
            n => text(say::many(n, "relay", "relays")),
        });
        vec![
            vec![text(start(one, at.names)).to(Place::Event(event.id.clone()))].into(),
            if is_all {
                things::pubkey(at.names, &event.pubkey).into()
            } else {
                "".into()
            },
            things::kind(event.kind).into(),
            cited.into(),
            one.cited_by_events.map_or(String::new(), say::count).into(),
            relays.into(),
            say::near(event.created_at, at.now).into(),
        ]
    };
    let is_cited = rows.iter().any(|one| one.cited_by_pubkeys.is_some());
    let order = |is: bool| is.then_some(Order::Down);
    let columns = vec![
        Column::new("Event", Role::Words),
        Column::new("Author", Role::Side),
        Column::new("Kind", Role::Side),
        Column {
            order: order(is_cited),
            ..Column::number("Cited by", Role::Main)
        },
        Column::number("Events", Role::Less),
        Column::number("Found on", Role::Side),
        Column {
            order: order(!is_cited),
            ..Column::number(
                "Written, UTC",
                if is_cited { Role::Less } else { Role::Main },
            )
        },
    ];
    Table::new(columns, rows.iter().map(row).collect())
}

/// One line for an event: what it says, or what it does when it says nothing.
pub(crate) fn start(row: &Row, names: &Names) -> String {
    let event = &row.event;
    let tags = |name: &str| {
        let found = event
            .tags
            .iter()
            .filter(|tag| tag.first().is_some_and(|n| n == name));
        found.filter_map(|tag| tag.get(1)).collect::<Vec<_>>()
    };
    let name = |key: &&String| crate::page::words(&things::pubkey(names, key).into());
    // the last one is the author of the event named (NIP-25)
    let of = || {
        tags("p").last().map_or("an event".to_owned(), |key| {
            format!("an event by {}", name(key))
        })
    };
    let content = event.content.as_deref().unwrap_or("").trim();
    let words = content
        .split_whitespace()
        .take(40)
        .collect::<Vec<_>>()
        .join(" ");
    let cut = |most: usize| {
        let start: String = words.chars().take(most).collect();
        if start.len() < words.len() {
            start + "…"
        } else {
            start
        }
    };
    let many = |name: &str, one: &str, more: &str| say::many(whole(tags(name).len()), one, more);
    match event.kind {
        0 => format!(
            "User metadata: {}",
            names.get(&event.pubkey).map_or("no name", String::as_str)
        ),
        3 => many("p", "pubkey", "pubkeys"),
        5 => format!(
            "Deletion request for {}",
            say::many(whole(tags("e").len() + tags("a").len()), "event", "events")
        ),
        6 | 16 => format!("Repost of {}", of()),
        7 => format!(
            "{} to {}",
            if matches!(content, "" | "+") {
                "+"
            } else {
                content
            },
            of()
        ),
        1984 => {
            let report = event
                .tags
                .iter()
                .find(|tag| matches!(tag.first(), Some(n) if n == "p" || n == "e"));
            // some write the relay there, which is no reason
            let why = report
                .and_then(|tag| tag.get(2).filter(|why| !why.contains("://")))
                .map_or(String::new(), |why| format!(": {why}"));
            format!(
                "Report of {}{why}",
                tags("p").first().map_or("an event".to_owned(), name)
            )
        }
        9735 => {
            let sats = row.sats.map_or("Zap".to_owned(), |n| {
                format!("{} sats", say::amount(num::float(n), say::Unit::Count))
            });
            format!(
                "{sats} to {}",
                if tags("e").is_empty() {
                    tags("p").first().map_or(String::new(), name)
                } else {
                    of()
                }
            )
        }
        10002 => format!("Relay list: {}", many("r", "relay", "relays")),
        kind if Kind(kind).is_encrypted() => {
            let to = tags("p")
                .first()
                .map_or(String::new(), |key| format!(", to {}", name(key)));
            format!("Encrypted{to}: {}", cut(16))
        }
        _ if event.content.is_none() => "Text not kept".to_owned(),
        _ => match tags("title")
            .first()
            .filter(|title| !title.trim().is_empty())
        {
            Some(title) => (*title).clone(),
            None if words.is_empty() => say::many(whole(event.tags.len()), "tag", "tags"),
            None => cut(120),
        },
    }
}
