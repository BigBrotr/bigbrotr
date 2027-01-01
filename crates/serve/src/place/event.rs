//! An event, and the relays of an event.

use bigbrotr_core::nip19::{EVENT_FORMS, Input, ShortId, decode};
use bigbrotr_core::time::{self, Axis, End};
use bigbrotr_core::{Kind, clock};
use bigbrotr_pages::event::{self, ALL, State};
use bigbrotr_pages::page::Page;
use bigbrotr_query::EventAsked;
use serde_json::Value;

use super::{By, Section, Served, after, limit};
use crate::http::Problem;
use crate::http::params::{self, Params};

/// Checked against the schema by `operations_are_complete`.
const EXAMPLE: &str = include_str!("../../tests/data/event.json");

const ID: &[(&str, &str)] = &[(
    "id",
    "The id in hex or in the short form of a table, `c25bcd77…ea93`, a note, a nevent, a naddr or a coordinate `kind:pubkey:d`.",
)];

/// The kind of a follow list.
const FOLLOWS: Kind = Kind(3);

pub(crate) struct Event;
/// The relays of an event, each with its state.
pub(crate) struct Copies;

fn asked(
    names: &[String],
    list: Option<String>,
    p: &mut Params,
) -> Result<(Named, EventAsked), Problem> {
    let at = p.one("at", |text| time::parse(text, Axis::Clock, End::First));
    let asked = EventAsked {
        at_ms: at
            .map(|at| i64::try_from(at.resolve(Axis::Clock, clock::now_ms())).unwrap_or(i64::MAX)),
        every_relay: false,
        state: None,
        relay: None,
        list,
        after: after(p),
        limit: limit(p),
    };
    let id = names.first().map_or("", String::as_str);
    Ok((params::part("id", id, reference)?, asked))
}

/// How a reader names an event.
pub(crate) enum Named {
    Whole(Input),
    /// As a table prints it.
    Short(ShortId),
}

impl Named {
    async fn read(&self, by: By<'_>, asked: &EventAsked) -> Result<event::Event, Problem> {
        let id = match self {
            Named::Whole(input) => input.clone(),
            Named::Short(short) => Input::Event(by.query().event_of(short, by.budget()).await?),
        };
        Ok(by.query().event(&id, asked, by.budget()).await?)
    }
}

fn reference(text: &str) -> Result<Named, String> {
    if let Some(short) = ShortId::read(text.trim()) {
        return Ok(Named::Short(short));
    }
    match decode(text) {
        Ok(Input::Author(_)) => Err("a pubkey, not an event".to_owned()),
        Ok(input) => Ok(Named::Whole(input)),
        Err(bad) => Err(bad.words(text, EVENT_FORMS)),
    }
}

impl Served for Event {
    const PATH: &'static str = "/event/{id}";
    const NAME: &'static str = "event.place";
    const EXAMPLE: &'static str = EXAMPLE;
    const SAYS: &'static str =
        "One event: where it is, what it cites and what cites it, its thread and its versions";
    const NAMES: &'static [(&'static str, &'static str)] = ID;
    const SECTIONS: &'static [Section] = event::SECTIONS;
    type Asked = (Named, EventAsked);
    type Answer = event::Event;

    fn asked(
        names: &[String],
        list: Option<String>,
        p: &mut Params,
    ) -> Result<Self::Asked, Problem> {
        asked(names, list, p)
    }

    async fn answer(by: By<'_>, (id, asked): &Self::Asked) -> Result<event::Event, Problem> {
        id.read(by, asked).await
    }

    fn page(answer: &event::Event, _: &Self::Asked) -> Page {
        event::page(answer)
    }

    fn never_has(answer: &event::Event, name: &str) -> Option<&'static str> {
        let kind = Kind(answer.event.kind);
        match name {
            "versions" if !kind.has_versions() => Some("an event of this kind has no versions"),
            "follows" if kind != FOLLOWS => Some("an event of this kind is no follow list"),
            _ => None,
        }
    }

    fn signed(answer: &event::Event) -> Option<Value> {
        answer.event.content.as_ref()?;
        serde_json::to_value(&answer.event).ok()
    }
}

impl Served for Copies {
    const PATH: &'static str = "/event/{id}/relays";
    const NAME: &'static str = "event.place";
    const EXAMPLE: &'static str = EXAMPLE;
    const SAYS: &'static str = "One event with the state of it on every relay";
    const NAMES: &'static [(&'static str, &'static str)] = ID;
    const SECTIONS: &'static [Section] = &[("relays", "relays")];
    type Asked = (Named, EventAsked);
    type Answer = event::Event;

    fn asked(
        names: &[String],
        list: Option<String>,
        p: &mut Params,
    ) -> Result<Self::Asked, Problem> {
        let state = p.one("state", |word| {
            let state = ALL.into_iter().find(|state| state.name() == word);
            state.ok_or_else(|| format!("not one of {}", ALL.map(State::name).join(", ")))
        });
        let relay = p.one("relay", params::relay);
        p.apart("relay", &["state", "after"]);
        let (id, asked) = asked(names, list, p)?;
        let asked = EventAsked {
            every_relay: true,
            state,
            relay,
            ..asked
        };
        Ok((id, asked))
    }

    async fn answer(by: By<'_>, (id, asked): &Self::Asked) -> Result<event::Event, Problem> {
        id.read(by, asked).await
    }

    fn page(answer: &event::Event, (_, asked): &Self::Asked) -> Page {
        event::all_relays(answer, asked.state)
    }

    fn never_has(answer: &event::Event, name: &str) -> Option<&'static str> {
        Event::never_has(answer, name)
    }

    fn signed(answer: &event::Event) -> Option<Value> {
        Event::signed(answer)
    }
}
