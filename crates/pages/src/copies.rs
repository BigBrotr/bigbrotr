//! An event on each relay: when that was checked, how, and what the relay answered.

use schemars::JsonSchema;
use serde::Serialize;

use crate::event::{Method, State, title_of};
use crate::filter::{Asked, Choice, choice, main};
use crate::list::List;
use crate::page::{
    AsOf, Cell, Column, Message, Page, Part, Role, Section, Table, code, quiet, sign, text, whole,
};
use crate::say;
use crate::things::{self, Names, seconds};
use crate::to::{Place, To};

/// The answer of `/v1/event/ID/relays`.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Copies {
    pub as_of: u64,
    pub asked: Asked,
    pub id: String,
    pub kind: u16,
    pub pubkey: String,
    pub created_at: u64,
    pub names: Names,
    /// The state on each relay, always in the same order; the JSON has the number of each state.
    #[serde(serialize_with = "crate::shape::numbers")]
    #[schemars(with = "Option<std::collections::BTreeMap<State, u64>>")]
    pub copies: Option<Vec<State>>,
    pub relays: List<Copy>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Copy {
    pub relay: String,
    pub state: State,
    /// When a check found it first, and when one found it last.
    pub first_seen_ms: Option<i64>,
    pub last_seen_ms: Option<i64>,
    /// The last check that says something of this event; `null` when there was none.
    pub last_check: Option<Question>,
    /// The author's relay list names the relay for writing; `null` when the list was not read.
    pub in_relay_list: Option<bool>,
}

/// One question to a relay, and what came.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Question {
    pub at_ms: i64,
    pub method: Method,
    /// The time of events that was asked for, in Unix seconds; `null` for a question by id.
    pub from: Option<u64>,
    pub to: Option<u64>,
    /// How many events or ids came.
    pub came: u64,
}

const STATES: [(State, &str, &str); 7] = [
    (State::Found, "found", "Found"),
    (State::IdOnly, "id_only", "Id only"),
    (State::OlderVersion, "older_version", "An older version"),
    (State::NewerVersion, "newer_version", "A newer version"),
    (State::NoLongerFound, "no_longer_found", "No longer found"),
    (State::NotFound, "not_found", "Not found"),
    (State::NotChecked, "not_checked", "Not checked"),
];

const CHOICES: [Choice; 4] = [
    main(choice("Relay", "relay", &[])),
    main(choice(
        "In the author's relay list",
        "in_relay_list",
        &[("", "Any"), ("yes", "Yes"), ("no", "No")],
    )),
    choice("At a time, as 2026-12-01 09:00", "as_of", &[]),
    choice(
        "Order",
        "order",
        &[
            ("", "Last checked"),
            ("name", "Name"),
            ("first_seen", "First seen"),
        ],
    ),
];

pub fn page(c: &Copies) -> Page {
    let here = || To::from(Place::Copies(c.id.clone()));
    let states = c.copies.as_deref().unwrap_or_default();
    let shown = c.asked.get("state").unwrap_or("");
    let tabs = [(None, "", "All")]
        .into_iter()
        .chain(STATES.map(|(state, key, name)| (Some(state), key, name)));
    let tabs = tabs.filter_map(|(state, key, name)| {
        let of_state = states
            .iter()
            .filter(|one| state.is_none_or(|state| state == **one));
        let (n, name) = (whole(of_state.count()), text(name));
        let to = if key.is_empty() {
            here()
        } else {
            here().with("state", key)
        };
        (n > 0 || key == shown).then(|| (if key == shown { name } else { name.to(to) }, n))
    });
    let list = if c.relays.rows.is_empty() {
        Message::nothing(
            text("No relay is like this."),
            vec![text("All relays").to(here()).into()],
        )
    } else {
        let next = c.asked.next(Place::Copies(c.id.clone()), &c.relays.next);
        Part::Table(table(c).pages(c.relays.first, c.relays.total, next))
    };
    let section = Section {
        list: "relays".to_owned(),
        ..Section::new(
            "relays",
            "Relays",
            vec![Part::Tabs(tabs.collect()), c.asked.form(&CHOICES), list],
        )
    }
    .open();
    let event = text("the event").to(Place::Event(c.id.clone()));
    Page {
        to: c.asked.to(Place::Copies(c.id.clone())),
        title: title_of(&c.names, c.kind, &c.pubkey, None),
        about: vec![
            text(format!(
                "{}, {} · ",
                say::moment(c.created_at),
                say::ago(c.created_at, c.as_of)
            )),
            code(things::note(&c.id)),
            text(" · "),
            event,
        ],
        as_of: AsOf::Now,
        rows: vec![vec![section.count(c.relays.total).open()]],
        groups: vec![],
    }
}

fn table(c: &Copies) -> Table {
    let time = |ms: Option<i64>| ms.map_or(String::new(), |ms| say::near(seconds(ms), c.as_of));
    let row = |copy: &Copy| -> Vec<Cell> {
        let state = STATES.iter().find(|(state, _, _)| *state == copy.state);
        let word = state.map_or(String::new(), |(_, _, name)| name.to_lowercase());
        let check = copy.last_check.as_ref();
        vec![
            things::relay(&copy.relay).into(),
            sign(copy.state.sign(), word).into(),
            time(copy.first_seen_ms).into(),
            time(copy.last_seen_ms).into(),
            time(check.map(|check| check.at_ms)).into(),
            check
                .map_or(String::new(), |check| how(check, c.as_of))
                .into(),
            check.map_or(vec![].into(), answer),
            crate::page::yes(copy.in_relay_list),
        ]
    };
    let columns = vec![
        Column::new("Relay", Role::Name),
        Column::new("Copy", Role::Main),
        Column::new("First seen", Role::Less),
        Column::new("Last seen", Role::Less),
        Column::new("Last checked", Role::Side),
        Column::new("How", Role::Text),
        Column::new("Answer", Role::Side),
        Column::new("In the relay list", Role::Less),
    ];
    Table::new(columns, c.relays.rows.iter().map(row).collect())
}

/// `all events of 14 Nov 2026, 08:00 to 10:00`
fn how(check: &Question, now: u64) -> String {
    let time = match (check.from, check.to) {
        (Some(from), Some(to)) => {
            let (from, to) = (say::minute(from, now), say::minute(to, now));
            match (from.rsplit_once(", "), to.rsplit_once(", ")) {
                (Some((a, _)), Some((b, until))) if a == b => format!(" of {from} to {until}"),
                _ => format!(" from {from} to {to}"),
            }
        }
        _ => String::new(),
    };
    match check.method {
        Method::Live => "it came live".to_owned(),
        Method::Past => format!("all events{time}"),
        Method::Ids => format!("list of ids (NIP-77){time}"),
        Method::Id => "by its id".to_owned(),
        Method::Import => "by an import".to_owned(),
    }
}

fn answer(check: &Question) -> Cell {
    match (check.method, check.came) {
        (Method::Live | Method::Import, _) => vec![].into(),
        (_, 0) => quiet("empty").into(),
        (Method::Ids, n) => say::many(n, "id", "ids").into(),
        (_, n) => say::many(n, "event", "events").into(),
    }
}
