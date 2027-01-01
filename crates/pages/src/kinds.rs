//! All kinds of events, and their sums by family and by NIP.

use bigbrotr_core::kinds::Family;
use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{AS_OF, Asked, Choice, choice, main};
use crate::page::{AsOf, CountedTo, Page, Section, text};
use crate::say;
use crate::shape::{At, Count, Counts, Listed, OverTime};
use crate::things::{self, Names};
use crate::to::Place;

/// The answer of `/v1/kinds`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Kinds {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    pub known: Option<u64>,
    /// Those that a NIP defines.
    pub with_name: Option<u64>,
    /// Events, by month, pubkeys (`null` for a kind with one-time pubkeys), relays, copies, on one relay only, class, NIP.
    pub kinds: Option<Counts>,
    pub families: Option<Counts>,
    /// The share of each family, by month.
    pub families_by_month: Option<OverTime>,
    /// The use of each protocol over all its kinds; the kinds of no NIP are a line too.
    pub nips: Option<Counts>,
}

const FAMILIES: &[(&str, &str)] = &[
    ("", "All"),
    ("reactions", "Reactions"),
    ("texts", "Texts"),
    ("chats", "Chats"),
    ("payments", "Payments"),
    ("lists", "Lists"),
    ("machines", "Machines"),
    ("metadata", "Metadata"),
    ("moderation", "Moderation"),
    ("relays", "Relays"),
    ("media", "Media"),
    ("groups", "Groups"),
    ("market", "Market"),
    ("other", "Other"),
];

pub const CHOICES: [Choice; 7] = [
    main(choice("Number or name", "name", &[])),
    main(choice("Family", "family", FAMILIES)),
    choice("NIP, as 57, or none", "nip", &[]),
    choice(
        "Class",
        "class",
        &[
            ("", "All"),
            ("regular", "Regular"),
            ("replaceable", "Replaceable"),
            ("ephemeral", "Ephemeral"),
            ("addressable", "Addressable"),
        ],
    ),
    choice(
        "Events of",
        "period",
        &[("", "All time"), ("30d", "30 days"), ("7d", "7 days")],
    ),
    AS_OF,
    choice(
        "Order",
        "order",
        &[
            ("", "Events"),
            ("pubkeys", "Pubkeys"),
            ("relays", "Relays"),
            ("number", "Number"),
        ],
    ),
];

/// The share of `family` among others.
pub fn share_of(family: Family) -> Count {
    let key = things::family(family);
    let name = FAMILIES.iter().find(|(word, _)| *word == key);
    Count::share(key, name.map_or(key, |(_, name)| name))
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("kinds", "kinds"),
    ("families", "families"),
    ("families-by-month", "families_by_month"),
    ("nips", "nips"),
];

pub fn page(k: &Kinds) -> Page {
    let names = Names::new();
    let at = At {
        names: &names,
        now: k.as_of,
    };
    let list = Listed {
        place: Place::Kinds,
        asked: &k.asked,
        choices: &CHOICES,
        id: "kinds",
        name: "Kinds",
        first: "Kind",
    };
    let by_month = k.families_by_month.as_ref();
    let by_month = Section::of(
        "families-by-month",
        "Families by month",
        "families_by_month",
        by_month,
        |counts| vec![counts.layers()],
    );
    let words = match (k.known, k.with_name) {
        (Some(known), Some(named)) => format!(
            "{} of events, {} of them with a name.",
            say::many(known, "kind", "kinds"),
            say::count(named)
        ),
        _ => "The kinds of events.".to_owned(),
    };
    Page {
        to: k.asked.to(Place::Kinds),
        title: text("Kinds").into(),
        about: text(words).into(),
        as_of: AsOf::Now,
        rows: vec![
            vec![list.section(at, &k.kinds)],
            vec![
                at.counts("families", "Families", "Family", &k.families),
                by_month,
            ],
            vec![
                at.counts("nips", "By NIP", "NIP", &k.nips)
                    .note("The use of a protocol over all its kinds."),
            ],
        ],
        groups: vec![],
    }
    .counted(k.counted_to)
}
