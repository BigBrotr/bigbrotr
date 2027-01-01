//! All pubkeys, each on one line, and how the ranking was made.

use bigbrotr_core::time::Date;
use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{Asked, Choice, choice, main};
use crate::list::List;
use crate::page::{
    AsOf, Cell, Column, CountedTo, Fact, Message, Page, Part, Role, Section, Series, Step, Table,
    no_data, pairs, quiet, text,
};
use crate::say::{self, Unit};
use crate::shape::{At, Counts};
use crate::things::{self, Names};
use crate::to::{Place, To};

/// The answer of `/v1/pubkeys`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Pubkeys {
    pub as_of: u64,
    /// Up to when it is counted; `null` before the first count.
    pub counted_to: Option<CountedTo>,
    pub asked: Asked,
    pub names: Names,
    pub known: Option<u64>,
    pub active_in_30_days: Option<u64>,
    pub pubkeys: Option<List<Row>>,
    pub ranking: Option<Ranking>,
    /// The pubkeys with a rank by their distance in follows from the start pubkeys.
    pub distance: Option<Counts>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Row {
    pub pubkey: String,
    /// As its user metadata states it.
    pub nip05: Option<String>,
    pub followers: Option<u64>,
    pub rank: Option<u64>,
    pub events: Option<u64>,
    pub events_in_30_days: Option<u64>,
    /// So many relays have one of its events.
    pub found_on: Option<u64>,
    /// The relays of its relay list, 0 when none was found, and those of them that give no answer.
    pub relay_list: Option<u64>,
    pub relay_list_no_answer: Option<u64>,
    /// Its events by month.
    #[serde(serialize_with = "crate::shape::month")]
    #[schemars(with = "String")]
    pub first_month: Date,
    pub by_month: Vec<Option<u64>>,
}

/// How the ranking of today was made.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Ranking {
    pub made_at: u64,
    pub start_pubkeys: u64,
    pub pubkeys: u64,
    pub follow_lists: u64,
}

pub const CHOICES: [Choice; 8] = [
    main(choice("Name, npub or name@domain", "name", &[])),
    main(choice(
        "Active",
        "active",
        &[
            ("", "Any time"),
            ("30d", "In 30 days"),
            ("7d", "In 7 days"),
            ("not-1y", "Not for one year"),
        ],
    )),
    choice(
        "Relay list",
        "relay_list",
        &[
            ("", "Any"),
            ("online", "All online"),
            ("no_answer", "One with no answer"),
            ("none", "None found"),
        ],
    ),
    choice("First event since", "first_event", &[]),
    choice(
        "User metadata",
        "metadata",
        &[("", "Any"), ("found", "Found"), ("none", "None found")],
    ),
    choice(
        "NIP-05",
        "nip05",
        &[("", "Any"), ("stated", "Stated"), ("none", "None stated")],
    ),
    choice(
        "Rank",
        "rank",
        &[
            ("", "Any"),
            ("1000", "First 1,000"),
            ("10000", "First 10,000"),
            ("100000", "First 100,000"),
            ("none", "None"),
        ],
    ),
    choice(
        "Order",
        "order",
        &[
            ("", "Followers"),
            ("rank", "Rank"),
            ("events", "Events"),
            ("new", "Newest first"),
        ],
    ),
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("pubkeys", "pubkeys"),
    ("rank", ""),
    ("distance", "distance"),
];

const NO_RANKING: &str =
    "No ranking is made yet. Where start pubkeys are set, the first night makes one.";

pub fn page(p: &Pubkeys) -> Page {
    let at = At {
        names: &p.names,
        now: p.as_of,
    };
    let form = p.asked.form(&CHOICES);
    let list = match &p.pubkeys {
        // they stand by the ranking, and that needs more than the first count
        None => {
            let why = match p.counted_to {
                Some(_) => text(NO_RANKING),
                None => no_data(),
            };
            Section::new("pubkeys", "Pubkeys", vec![form, Part::Line(why.into())])
        }
        Some(list) => {
            let rows = if list.rows.is_empty() {
                let all = text("All pubkeys").to(Place::Pubkeys);
                Message::nothing(text("No pubkey is like this."), vec![all.into()])
            } else {
                Part::Table(table(p, list))
            };
            Section {
                list: "pubkeys".to_owned(),
                ..Section::new("pubkeys", "Pubkeys", vec![form, rows]).count(list.total)
            }
        }
    };
    let list = list.open();
    let guide = To {
        section: "rank",
        ..To::from(Place::Guide)
    };
    let rank = Section::of("rank", "Rank", "", p.ranking.as_ref(), |ranking| {
        let facts = vec![
            Fact::new(
                "Starts from",
                say::many(ranking.start_pubkeys, "pubkey", "pubkeys"),
            )
            .more(quiet("chosen by the operator")),
            Fact::new("Pubkeys with a rank", say::count(ranking.pubkeys)),
            Fact::new("Follow lists", say::count(ranking.follow_lists)),
            Fact::new("Made", say::minute(ranking.made_at, p.as_of)).more(quiet("each night")),
        ];
        vec![Part::Facts(facts)]
    });
    let rank = rank.ways(text("How it is made").to(guide).into());
    let distance = at.counts(
        "distance",
        "Distance from the start pubkeys",
        "Distance, in follows",
        &p.distance,
    );
    let mut rows = vec![vec![list]];
    rows.extend(pairs([rank, distance]));
    let known = p.known.map(|n| say::many(n, "pubkey", "pubkeys"));
    let active = p
        .active_in_30_days
        .map(|n| format!("{} active in 30 days", say::count(n)));
    let about: Vec<String> = known.into_iter().chain(active).collect();
    Page {
        to: p.asked.to(Place::Pubkeys),
        title: text("Pubkeys").into(),
        about: match about.is_empty() {
            true => vec![],
            false => text(about.join(", ") + ".").into(),
        },
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
    .counted(p.counted_to)
}

fn table(p: &Pubkeys, list: &List<Row>) -> Table {
    let number =
        |n: Option<u64>| -> Cell { n.map_or_else(no_data, |n| text(say::count(n))).into() };
    let row = |one: &Row| -> Vec<Cell> {
        let mut name = vec![things::pubkey(&p.names, &one.pubkey)];
        name.extend(one.nip05.iter().map(|stated| quiet(format!(" {stated}"))));
        let relays = one.relay_list.map_or_else(no_data, |relays| {
            let all = match relays {
                0 => "none found".to_owned(),
                relays => say::many(relays, "relay", "relays"),
            };
            text(match one.relay_list_no_answer {
                Some(gone @ 1..) => format!("{all}, {} no answer", say::count(gone)),
                _ => all,
            })
        });
        let series = Series {
            start: one.first_month,
            step: Step::Month,
            values: one
                .by_month
                .iter()
                .map(|n| n.map(bigbrotr_core::num::float))
                .collect(),
            unit: Unit::Count,
            line: false,
            open: true,
        };
        vec![
            name.into(),
            number(one.followers),
            one.rank.map_or(String::new(), say::count).into(),
            number(one.events),
            number(one.events_in_30_days),
            number(one.found_on),
            relays.into(),
            Cell::Series(series),
        ]
    };
    let by = |name: &'static str, column: Column| Column {
        order: p.asked.order(name, "followers"),
        ..column
    };
    let columns = vec![
        Column::new("Pubkey", Role::Name),
        by("followers", Column::number("Followers", Role::Main)),
        by("rank", Column::number("Rank", Role::Side)),
        by("events", Column::number("Events", Role::Side)),
        Column::number("30 days", Role::Less),
        Column::number("Found on", Role::Less),
        Column::new("Relay list", Role::Side),
        Column::new("Events by month", Role::Time),
    ];
    let table = Table::new(columns, list.rows.iter().map(row).collect());
    table.pages(
        list.first,
        list.total,
        p.asked.next(Place::Pubkeys, &list.next),
    )
}
