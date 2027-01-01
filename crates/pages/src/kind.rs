//! One kind of events: how many there are, where, from whom, and what stands in them.

use schemars::JsonSchema;
use serde::Serialize;

use crate::events::{Row, start};
use crate::filter::{AS_OF, Asked, Choice};
use crate::page::{AsOf, CountedTo, Fact, Page, Part, Section, Text, pairs, text};
use crate::say;
use crate::shape::{self, At, Counts, Has, Moved, OverTime, over_time};
use crate::things::{self, KindInfo, Names};
use crate::to::{Place, To};

/// The answer of `/v1/kind/N`. `null` is "no data"; a list without rows is for a kind that has nothing of the sort.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Kind {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    #[serde(flatten)]
    pub info: KindInfo,
    pub names: Names,
    pub events: Option<u64>,
    pub share_of_all: Option<f64>,
    pub in_30_days: Option<Moved>,
    pub pubkeys: Option<u64>,
    pub pubkeys_in_30_days: Option<u64>,
    pub copies_per_event: Option<f64>,
    pub on_one_relay_only: Option<f64>,
    /// The time written in the first one.
    pub first_event: Option<u64>,
    /// Whether each relay has one, always in the same order.
    #[serde(serialize_with = "shape::numbers")]
    #[schemars(with = "Option<std::collections::BTreeMap<Has, u64>>")]
    pub on_relays: Option<Vec<Has>>,
    pub over_time: Option<OverTime>,
    pub relays: Option<Counts>,
    /// The events by the number of relays that have them.
    pub copies: Option<Counts>,
    pub tags: Option<Counts>,
    pub delay: Option<Counts>,
    pub pubkeys_by_events: Option<Counts>,
    /// Replies and quotes, of a kind that has them.
    pub replies: Option<Counts>,
    pub length: Option<Counts>,
    /// Of kind 1984: what the reports say, `spam` or `nudity`.
    pub reasons: Option<Counts>,
    /// Of a kind without a name: the fields of a text that is JSON.
    pub fields: Option<Counts>,
    /// Of a kind without a name: one of its events.
    pub example: Option<Row>,
}

pub const CHOICES: [Choice; 1] = [AS_OF];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("over-time", "over_time"),
    ("relays", "relays"),
    ("copies", "copies"),
    ("tags", "tags"),
    ("delay", "delay"),
    ("pubkeys-by-events", "pubkeys_by_events"),
    ("replies", "replies"),
    ("length", "length"),
    ("fields", "fields"),
    ("reasons", "reasons"),
    ("example", ""),
];

pub fn page(k: &Kind) -> Page {
    let at = At {
        names: &k.names,
        now: k.as_of,
    };
    let n = k.info.kind;
    let here = || To::from(Place::Kind(n));
    let of_this = |place: Place| To::from(place).with("kind", n.to_string());
    let has_name = !k.info.name.is_empty();
    let first = vec![
        Section::first(vec![shape::found(&k.on_relays)]),
        Section::first(vec![Part::Facts(facts(k)), k.asked.form(&[AS_OF])]),
    ];
    let mut halves = vec![
        at.first_of(
            "relays",
            "Relays",
            "Relay",
            &k.relays,
            of_this(Place::Relays),
        ),
        at.counts("copies", "Copies", "Relays", &k.copies)
            .note("Its events by the relays that have them."),
        at.first_of("tags", "Tags", "Tag", &k.tags, of_this(Place::Tags)),
        at.counts("delay", "Delay", "To the first relay", &k.delay)
            .note("30 days."),
        at.counts(
            "pubkeys-by-events",
            "Pubkeys",
            "Pubkeys",
            &k.pubkeys_by_events,
        )
        .note("30 days."),
    ];
    let more = [
        ("replies", "Replies", "Event", &k.replies),
        ("length", "Length", "Text", &k.length),
        ("fields", "Fields of its text", "Field", &k.fields),
    ];
    let more = more
        .into_iter()
        .filter(|(_, _, _, counts)| counts.as_ref().is_none_or(|counts| counts.total != Some(0)));
    halves.extend(more.map(|(id, name, first, counts)| at.counts(id, name, first, counts)));
    if n == 1984 {
        halves.insert(0, at.counts("reasons", "Reasons", "Reason", &k.reasons));
    }
    halves.extend(k.example.as_ref().map(|one| {
        let ways = vec![
            text("The event").to(Place::Event(one.event.id.clone())),
            text("Its author").to(Place::Pubkey(one.event.pubkey.clone())),
        ];
        let words = one
            .event
            .content
            .clone()
            .unwrap_or_else(|| start(one, &k.names));
        Section::new(
            "example",
            "One event",
            vec![Part::Text(Text::Code(words)), Part::Ways(ways)],
        )
    }));
    let mut rows = vec![first, vec![over_time(&k.over_time)]];
    rows.extend(pairs(halves));
    let about = if has_name { "" } else { "No NIP defines it. " };
    Page {
        to: k.asked.to(here().place),
        title: text(if has_name {
            format!("Kind {n}: {}", k.info.name)
        } else {
            format!("Kind {n}")
        })
        .into(),
        about: vec![
            text(about),
            text("Latest events").to(of_this(Place::Events)),
        ],
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .counted(k.counted_to)
}

fn facts(k: &Kind) -> Vec<Fact> {
    let mut facts = vec![
        Fact::of("Events", k.events, |n| shape::all_time(n, k.share_of_all)),
        shape::in_30_days(k.in_30_days),
        shape::of_which("Pubkeys", k.pubkeys, k.pubkeys_in_30_days),
        shape::copies(k.copies_per_event, k.on_one_relay_only),
        Fact::new("Class", k.info.class),
        Fact::new("NIP", things::nip(k.info.nip)),
        Fact::new("Family", say::capital(k.info.family)),
    ];
    facts.extend(
        k.first_event
            .map(|at| Fact::new("First event", say::near(at, k.as_of))),
    );
    facts
}
