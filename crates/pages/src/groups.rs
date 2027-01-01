//! Groups of relays: what is found only with one hosting company, country, software or operator.

use std::iter;

use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{AS_OF, Asked, Choice};
use crate::page::{AsOf, CountedTo, Fact, Page, Part, Section, quiet, text};
use crate::say;
use crate::shape::{At, Counts, Listed};
use crate::statistics::how;
use crate::things::Names;
use crate::to::Place;

/// The answer of `/v1/groups-of-relays`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Groups {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    pub names: Names,
    /// Relays with events, and of how many each property is known.
    pub relays: Option<u64>,
    pub with_company: Option<u64>,
    pub with_country: Option<u64>,
    pub with_software: Option<u64>,
    pub with_operator: Option<u64>,
    /// Why there is no number of sets of relays, in words; `null`: there is one, or nobody knows.
    pub no_whole_month: Option<String>,
    /// The largest group of each sort: the events that only it has.
    pub only_in_one: Option<Counts>,
    /// Of each group: relays, and those of them that are online.
    pub companies: Option<Counts>,
    pub as_numbers: Option<Counts>,
    pub countries: Option<Counts>,
    pub software: Option<Counts>,
    pub operators: Option<Counts>,
    /// Each NIP with the relays that state it, and those on which it was found.
    pub nips: Option<Counts>,
}

pub const CHOICES: [Choice; 1] = [AS_OF];

/// Its lists, by their names in an address.
pub const LISTS: [&str; 6] = [
    "companies",
    "as_numbers",
    "countries",
    "software",
    "operators",
    "nips",
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("only-in-one", "only_in_one"),
    ("companies", "companies"),
    ("as-numbers", "as_numbers"),
    ("countries", "countries"),
    ("software", "software"),
    ("operators", "operators"),
    ("nips", "nips"),
];

pub fn page(g: &Groups) -> Page {
    let at = At {
        names: &g.names,
        now: g.as_of,
    };
    let known = |name, n: Option<u64>, from: &str| {
        Fact::of(name, n, |n| {
            Fact::new(name, say::many(n, "relay", "relays")).more(quiet(from.to_owned()))
        })
    };
    let facts = vec![
        Fact::of("Relays", g.relays, |n| Fact::number("Relays", n, "", ""))
            .more(quiet("with events")),
        known("Company known", g.with_company, "from the IP address"),
        known("Country known", g.with_country, "from the IP address"),
        known("Software stated", g.with_software, "by the relay"),
        known("Operator stated", g.with_operator, "by the relay"),
    ];
    let first = vec![
        at.counts(
            "only-in-one",
            "Found in one group only",
            "Group",
            &g.only_in_one,
        )
        .note("The largest group of each sort.")
        .open(),
        Section::first(vec![Part::Facts(facts), g.asked.form(&[AS_OF])]),
    ];
    let of = |id, name, head, counts, list| {
        let all = g.asked.to(Place::Groups).with("list", list);
        let alone = Listed {
            place: Place::Groups,
            asked: &g.asked,
            choices: &[AS_OF],
            id,
            name,
            first: head,
        };
        let section = match g.asked.get("list") == Some(list) {
            true => alone.section(at, counts),
            false => at.first_of(id, name, head, counts, all),
        };
        (list, vec![section])
    };
    let lists = [
        of(
            "companies",
            "Hosting companies",
            "Company",
            &g.companies,
            "companies",
        ),
        of(
            "as-numbers",
            "AS numbers",
            "AS number",
            &g.as_numbers,
            "as_numbers",
        ),
        of(
            "countries",
            "Countries",
            "Country",
            &g.countries,
            "countries",
        ),
        of("software", "Software", "Software", &g.software, "software"),
        of(
            "operators",
            "Operators",
            "Operator",
            &g.operators,
            "operators",
        ),
        of("nips", "NIPs", "NIP", &g.nips, "nips"),
    ];
    let rows = match g.asked.get("list") {
        Some(asked) => lists
            .into_iter()
            .filter(|(list, _)| *list == asked)
            .map(|(_, row)| row)
            .collect(),
        None => iter::once(first)
            .chain(lists.into_iter().map(|(_, row)| row))
            .collect(),
    };
    Page {
        to: g.asked.to(Place::Groups),
        title: text("Groups of relays").into(),
        about: how("groups-of-relays"),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .because(g.no_whole_month.as_ref())
    .counted(g.counted_to)
}
