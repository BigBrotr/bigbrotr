//! All relays, each on one line.

use bigbrotr_core::num::disk_size;
use schemars::JsonSchema;
use serde::Serialize;

use crate::filter::{Asked, Choice, KIND, choice, main};
use crate::list::List;
use crate::page::{
    AsOf, Cell, Column, Message, Page, Part, Role, Section, Table, no_data, pairs, text,
};
use crate::relay::{NoDocument, days, of_document};
use crate::say::{self, Unit};
use crate::shape::{At, Counts, Thing};
use crate::things::{self, Names, Standing, standing};
use crate::to::Place;

/// The answer of `/v1/relays`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Relays {
    pub as_of: u64,
    pub asked: Asked,
    /// Of all relays, whatever was asked.
    pub known: u64,
    /// `null` while none of them was checked.
    pub online: Option<u64>,
    pub relays: List<Row>,
    /// Relays that are not in the list because something that was asked is not known of them, as their country.
    pub not_known: u64,
    /// Those that were online for the first time in the last 7 days.
    pub new: Option<Counts>,
    /// The addresses that were not proved to be a relay, by what the last try gave.
    pub not_checked: Option<Counts>,
    /// The settings list the relays by hand, so no other address is asked.
    pub only_listed: bool,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Row {
    pub relay: String,
    pub now: Standing,
    /// For each of the last 90 days whether it answered; `null` for a day without a check.
    pub days: Vec<Option<bool>>,
    /// `null` when its events are not counted yet or were never read.
    pub events: Option<u64>,
    /// The share of its events that no other relay has.
    pub on_no_other_relay: Option<f64>,
    /// Half of its events came within so many seconds.
    pub delay_s: Option<f64>,
    /// What its document (NIP-11) states; `null` when none was read.
    pub stated: Option<Terms>,
    /// Why none was read.
    pub no_document: Option<NoDocument>,
    pub country: Option<String>,
    /// The pubkeys of the last 30 days whose relay list (kind 10002) names it; `null` while the lists are not counted.
    pub in_relay_lists: Option<u64>,
}

/// `null` in it: the document was read and does not state it.
#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct Terms {
    pub writes: Option<String>,
    pub max_message_length: Option<u64>,
    pub max_limit: Option<u64>,
    pub software: Option<String>,
}

/// The line of the addresses whose host has a relay, before their first comparison.
pub const NOT_COMPARED: &str = "other addresses of known relays, not compared yet";

pub const CHOICES: [Choice; 13] = [
    main(choice("Name or URL", "name", &[])),
    main(choice(
        "Now",
        "now",
        &[
            ("", "Any"),
            ("online", "Online"),
            ("auth_required", "Online, auth required"),
            ("refuses", "Refuses us"),
            ("error", "Answers with an error"),
            ("no_answer", "No answer"),
            ("not_checked", "Not checked yet"),
        ],
    )),
    choice(
        "No answer for",
        "no_answer_for",
        &[
            ("", "Any time"),
            ("7d", "up to 7 days"),
            ("30d", "7 to 30 days"),
            ("1y", "30 days to one year"),
            ("more", "more than one year"),
            ("never", "it never answered"),
        ],
    ),
    choice(
        "Writes",
        "writes",
        &[
            ("", "Any"),
            ("open", "open"),
            ("payment_required", "payment required"),
            ("auth_required", "auth required"),
            ("restricted", "restricted"),
            ("not_stated", "not stated"),
        ],
    ),
    Choice {
        label: "Has kind",
        less: true,
        ..KIND
    },
    choice(
        "Max message length",
        "max_message_length",
        &[
            ("", "Any"),
            ("65536", "64 KB or more"),
            ("131072", "128 KB or more"),
        ],
    ),
    choice(
        "NIP",
        "nip",
        &[
            ("", "Any"),
            ("42", "42: client authentication"),
            ("50", "50: search"),
            ("77", "77: negentropy"),
        ],
    ),
    choice("Country", "country", &[]),
    choice("Hosting company", "company", &[]),
    choice("Software", "software", &[]),
    choice(
        "Network",
        "network",
        &[("", "Any"), ("clearnet", "clearnet"), ("tor", "Tor")],
    ),
    choice("In relay lists of", "in_relay_lists", &[]),
    choice(
        "Order",
        "order",
        &[
            ("", "Events"),
            ("name", "Name"),
            ("on_no_other_relay", "On no other relay"),
            ("delay", "Delay"),
            ("online", "Online, 90 days"),
            ("in_relay_lists", "In relay lists"),
            ("new", "Newest first"),
        ],
    ),
];

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("relays", "relays"),
    ("new", "new"),
    ("not-checked", "not_checked"),
    ("see-also", ""),
];

fn why(r: &Relays) -> String {
    let why = "Not proved to be a relay, and why.";
    let rows = r.not_checked.iter().flat_map(|counts| &counts.rows);
    match rows
        .map(|(of, _)| of)
        .any(|of| matches!(of, Thing::Word(words) if *words == NOT_COMPARED))
    {
        true => format!(
            "{why} Each other address is compared with the relay of its host first: most of them are the same relay under \
             another path."
        ),
        false => why.to_owned(),
    }
}

/// What stands in place of the addresses that wait for a try: with a list by hand no try comes.
fn only_listed(r: &Relays) -> String {
    let others = r.not_checked.as_ref().and_then(|counts| counts.whole);
    let only = "Only the relays listed in the settings are asked.";
    match others.filter(|n| *n > 0) {
        Some(n) => {
            let others = say::many(n, "other address is", "other addresses are");
            format!("{only} {others} known.")
        }
        None => only.to_owned(),
    }
}

pub fn page(r: &Relays) -> Page {
    let names = Names::new();
    let at = At {
        names: &names,
        now: r.as_of,
    };
    let list = if r.relays.rows.is_empty() {
        let all = text("All relays").to(Place::Relays);
        let words = match r.not_known {
            0 => "No relay is like this.",
            _ => "No relay is known to be like this.",
        };
        Message::nothing(text(words), vec![all.into()])
    } else {
        Part::Table(table(r))
    };
    let list = Section {
        list: "relays".to_owned(),
        ..Section::new("relays", "Relays", vec![r.asked.form(&CHOICES), list])
            .count(r.relays.total)
            .open()
    };
    let list = match r.not_known {
        0 => list,
        n => list.note(format!("Not known of {}.", say::many(n, "relay", "relays"))),
    };
    let new = at
        .first_of("new", "New relays", "Relay", &r.new, Place::Changes)
        .note("7 days.");
    let tried = match r.only_listed {
        true => Section::new("not-checked", "Not checked", Vec::new()).none(&only_listed(r)),
        false => at
            .counts(
                "not-checked",
                "Not checked yet",
                "The last try",
                &r.not_checked,
            )
            .note(why(r)),
    };
    let more = [
        (
            Place::Compare,
            "Compare",
            "two to four relays, side by side",
        ),
        (
            Place::Groups,
            "Groups of relays",
            "hosting companies, countries, software, operators",
        ),
        (
            Place::Statistic("relays-online"),
            "Relays online",
            "by month",
        ),
        (
            Place::Statistic("relays-for-most-events"),
            "Relays for most events",
            "how few relays have 90 %",
        ),
        (
            Place::Statistic("relay-lists"),
            "Relay lists",
            "the relays that pubkeys name",
        ),
    ];
    let more = more.map(|(place, name, what)| vec![text(name).to(place).into(), what.into()]);
    let columns = vec![Column::new("Page", Role::Name), Column::new("", Role::Text)];
    let more = vec![Part::Table(Table::new(columns, more.into()))];
    let mut rows = vec![vec![list]];
    rows.extend(pairs([
        new,
        tried,
        Section::new("see-also", "More about relays", more),
    ]));
    Page {
        to: r.asked.to(Place::Relays),
        title: text("Relays").into(),
        about: text(format!(
            "{}, {}.",
            say::many(r.known, "relay", "relays"),
            r.online.map_or_else(
                || "none checked yet".to_owned(),
                |online| format!("{} online", say::count(online))
            )
        ))
        .into(),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
}

fn table(r: &Relays) -> Table {
    let row = |one: &Row| -> Vec<Cell> {
        let stated = |field: fn(&Terms) -> Option<String>| {
            let terms = one.stated.as_ref();
            Cell::from(of_document(terms, one.no_document, terms.and_then(field)))
        };
        vec![
            things::relay(&one.relay).into(),
            standing(&one.now, r.as_of).into(),
            days(&one.days),
            one.events
                .map_or_else(no_data, |n| text(say::count(n)))
                .into(),
            one.on_no_other_relay
                .map_or(String::new(), say::share)
                .into(),
            one.delay_s
                .map_or(String::new(), |s| say::amount(s, Unit::Seconds))
                .into(),
            stated(|terms| terms.writes.clone()),
            stated(|terms| terms.max_message_length.map(disk_size)),
            stated(|terms| terms.max_limit.map(say::count)),
            stated(|terms| terms.software.clone()),
            one.country.clone().unwrap_or_default().into(),
            one.in_relay_lists.map_or(String::new(), say::count).into(),
        ]
    };
    let by = |name: &'static str, column: Column| Column {
        order: r.asked.order(name, "events"),
        ..column
    };
    let columns = vec![
        by("name", Column::new("Relay", Role::Name)),
        Column::new("Now", Role::Side),
        by("online", Column::new("90 days", Role::Days)),
        by("events", Column::number("Events", Role::Main)),
        by(
            "on_no_other_relay",
            Column::number("On no other relay", Role::Side),
        ),
        by("delay", Column::number("Delay", Role::Side)),
        Column::new("Writes", Role::Less),
        Column::number("Max message length", Role::Less),
        Column::number("Max limit", Role::Less),
        Column::new("Software", Role::Less),
        Column::new("Country", Role::Less),
        by(
            "in_relay_lists",
            Column::number("In relay lists", Role::Less),
        ),
    ];
    let list = &r.relays;
    let table = Table::new(columns, list.rows.iter().map(row).collect());
    table.pages(
        list.first,
        list.total,
        r.asked.next(Place::Relays, &list.next),
    )
}
