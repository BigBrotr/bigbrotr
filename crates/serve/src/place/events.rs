//! All events.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use bigbrotr_core::filter::Filter;
use bigbrotr_pages::events;
use bigbrotr_pages::filter::{self, Choice};
use bigbrotr_pages::page::Page;

use super::{By, Section, Served, answered, chosen, form, limit, list};
use crate::http::params::{self, Params};
use crate::http::{App, Caller, Problem};

pub(crate) struct Events;

pub(crate) struct Question {
    asked: filter::Asked,
    /// A whole filter, from a program that has one.
    filter: Option<Filter>,
    limit: u16,
}

impl Served for Events {
    const PATH: &'static str = "/events";
    const NAME: &'static str = "events";
    const SAYS: &'static str =
        "The events of a filter, the newest first or as they came here, or how many they are";
    const EXAMPLE: &'static str = include_str!("../../tests/data/events.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const SECTIONS: &'static [Section] = events::SECTIONS;
    const CHOICES: &'static [Choice] = &events::CHOICES;
    const OF_A_FILTER: &'static [&'static str] =
        &["author", "id", "kind", "search", "since", "tag", "until"];
    type Asked = Question;
    type Answer = events::Events;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Question, Problem> {
        let filter = p.filter();
        let choices = events::CHOICES
            .iter()
            .filter(|choice| filter.is_none() || !Self::OF_A_FILTER.contains(&choice.name));
        let (asked, limit) = (chosen(choices, &["after"], p), limit(p));
        let of_it = filter.as_ref().and_then(|filter| filter.limit);
        Ok(Question {
            asked,
            limit: of_it.unwrap_or(limit),
            filter,
        })
    }

    async fn answer(by: By<'_>, q: &Question) -> Result<events::Events, Problem> {
        let query = by.query();
        let answer = query.all_events(q.asked.clone(), q.filter.clone(), q.limit, by.budget());
        Ok(answer.await?)
    }

    fn page(answer: &events::Events, _: &Question) -> Page {
        events::page(answer)
    }
}

/// The same answer for a program that has a whole filter of NIP-01: it stands in the body, and the rest in the address.
pub(crate) async fn by_filter(
    State(app): State<Arc<App>>,
    caller: Caller,
    uri: Uri,
    p: Params,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Problem> {
    let filter = params::read(&headers, body).await?;
    let mut p = p.with_filter(Some(filter.into()));
    let list = list::<Events>(&mut p);
    let form = form(&mut p, list.is_some());
    let asked = Events::asked(&[], None, &mut p);
    p.done()?;
    let by = By {
        app: &app,
        caller: &caller,
        origin: None,
    };
    let answer = Events::answer(by, &asked?).await?;
    answered::<Events>(&answer, list, form, &uri, &[])
}
