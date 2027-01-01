//! Two to four relays, side by side.

use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{AS_OF, Asked, Choice, choice, main};
use crate::page::{
    AsOf, Cell, Column, CountedTo, Fact, Message, Page, Part, Role, Section, Table, no_data, text,
};
use crate::relay::{Relay, facts, of_document, stated};
use crate::say;
use crate::shape::{At, Counts, OverTime, over_time};
use crate::things::{self, Names};
use crate::to::{Place, To};

/// The answer of `/v1/compare?relay=A&with=B`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Compare {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    /// Each as `/v1/relay/URL` has it.
    pub relays: Vec<Relay>,
    /// For each relay, the share of its events that each of the others has; `null` for itself and for "no data".
    pub in_common: Option<Vec<Vec<Option<f64>>>>,
    /// The events of the first relay, by the others that have them.
    pub of_the_first: Option<Counts>,
    pub over_time: Option<OverTime>,
}

pub const CHOICES: [Choice; 5] = [
    main(choice("Relay 1", "relay", &[])),
    main(choice("Relay 2", "with", &[])),
    choice("Relay 3", "and", &[]),
    choice("Relay 4", "and_also", &[]),
    // the events that they have in common; how each relay is stands as of now
    AS_OF,
];

/// The address of these relays beside each other: each has a name of its own.
pub fn address<'u>(urls: impl IntoIterator<Item = &'u str>) -> String {
    let names = CHOICES.iter().filter(|choice| choice.name != AS_OF.name);
    let relays = names.zip(urls);
    let relays = relays.map(|(choice, url)| (choice.name, url.to_owned()));
    Asked(relays.collect()).to(Place::Compare).address()
}

/// What is compared, in this order.
const ROWS: [&str; 22] = [
    "Now",
    "90 days",
    "Events",
    "On no other relay",
    "No longer found",
    "Delay",
    "First with an event",
    "Answers in",
    "Writes",
    "Payment required",
    "Auth required",
    "Max message length",
    "Max limit",
    "Negentropy",
    "Search",
    "NIPs",
    "In relay lists",
    "Hosting company",
    "Country",
    "Network",
    "Software",
    "Known since",
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("in-common", "in_common"),
    ("of-the-first", "of_the_first"),
    ("over-time", "over_time"),
];

pub fn page(c: &Compare) -> Page {
    let names = Names::new();
    let at = At {
        names: &names,
        now: c.as_of,
    };
    let form = c.asked.form(&CHOICES);
    let mut rows = Vec::new();
    if c.relays.len() < 2 {
        let list = vec![text("All relays").to(Place::Relays).into()];
        let words = text("Give the addresses of two to four relays.");
        let message = Part::Message(Message {
            title: "Which relays?".to_owned(),
            text: words.into(),
            ways: list,
            failed: false,
        });
        rows.push(vec![Section::first(vec![form, message])]);
    } else {
        let mut first = vec![form, Part::Table(side_by_side(&c.relays))];
        if c.asked.get("as_of").is_some() {
            let words =
                "Each relay stands here as it is now. What they have in common is as of that day.";
            first.insert(1, Part::Line(text(words).into()));
        }
        rows.push(vec![Section::first(first)]);
        let common = c.in_common.as_ref();
        let common = Section::of(
            "in-common",
            "Events in common",
            "in_common",
            common,
            |shares| vec![Part::Table(in_common(&c.relays, shares))],
        );
        let first = c
            .relays
            .first()
            .map_or("", |relay| things::address(&relay.url));
        let of_the_first = at.counts("of-the-first", "", "Also on", &c.of_the_first);
        let of_the_first = Section {
            name: format!("Events of {first}"),
            ..of_the_first
        };
        rows.push(vec![
            common.note("How much of each relay the others have."),
            of_the_first,
        ]);
        rows.push(vec![over_time(&c.over_time)]);
    }
    Page {
        to: c.asked.to(Place::Compare),
        title: text("Compare").into(),
        about: text("Two to four relays, side by side.").into(),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .counted(c.counted_to)
}

fn relays_as_columns(relays: &[Relay]) -> impl Iterator<Item = Column> {
    relays.iter().map(|relay| Column {
        name: things::relay(&relay.url),
        ..Column::new("", Role::Side)
    })
}

fn side_by_side(relays: &[Relay]) -> Table {
    let mut all: Vec<Vec<Fact>> = relays.iter().map(all_of).collect();
    let mut row = |name: &'static str| -> Vec<Cell> {
        let values = all.iter_mut().map(|facts| {
            let found = facts.iter().position(|fact| fact.name == name);
            found.map_or_else(|| no_data().into(), |i| facts.swap_remove(i).value)
        });
        [text(name).into()].into_iter().chain(values).collect()
    };
    let rows: Vec<Vec<Cell>> = ROWS.into_iter().map(&mut row).collect();
    let columns = [Column::new("What", Role::Name)]
        .into_iter()
        .chain(relays_as_columns(relays));
    Table::new(columns.collect(), rows)
}

/// The facts of a relay, and what it states.
fn all_of(relay: &Relay) -> Vec<Fact> {
    let mut all = facts(relay);
    for (name, states, _) in stated(relay) {
        if all.iter().all(|fact| fact.name != name) {
            all.push(Fact::new(
                name,
                of_document(relay.stated.as_ref(), relay.no_document, states),
            ));
        }
    }
    all
}

fn in_common(relays: &[Relay], shares: &[Vec<Option<f64>>]) -> Table {
    let row = |(i, (relay, shares)): (usize, (&Relay, &Vec<Option<f64>>))| -> Vec<Cell> {
        let cell = |(j, share): (usize, &Option<f64>)| match share {
            _ if i == j => "".into(),
            Some(share) => say::share(*share).into(),
            None => no_data().into(),
        };
        let shares = shares.iter().enumerate().map(cell);
        [things::relay(&relay.url).into()]
            .into_iter()
            .chain(shares)
            .collect()
    };
    let columns = [Column::new("Of the events of", Role::Name)]
        .into_iter()
        .chain(relays_as_columns(relays));
    Table::new(
        columns.collect(),
        relays.iter().zip(shares).enumerate().map(row).collect(),
    )
}

/// The way from a relay to this place.
pub(crate) fn with(relay: &str) -> To {
    To::from(Place::Compare).with("relay", relay)
}
