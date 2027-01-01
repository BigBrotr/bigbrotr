//! All events.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::Response;
use bigbrotr_core::filter::Filter;
use bigbrotr_pages::events;
use bigbrotr_pages::filter::{Asked, Choice};
use bigbrotr_pages::page::Page;
use bigbrotr_query::invalid;
use serde_json::{Map, Value};

use super::{By, Served, answered, chosen, form, limit, list};
use crate::http::params::{self, Params};
use crate::http::{App, Caller, Problem};

pub(crate) struct Events;

impl Served for Events {
    const PATH: &'static str = "/events";
    const NAME: &'static str = "events";
    const SAYS: &'static str =
        "The events of a filter, the newest first or as they came here, or how many they are";
    const EXAMPLE: &'static str = include_str!("../../tests/data/events.json");
    const NAMES: &'static [(&'static str, &'static str)] = &[];
    const CHOICES: &'static [Choice] = &events::CHOICES;
    type Asked = (Asked, u16);
    type Answer = events::Events;

    fn asked(_: &[String], _: Option<String>, p: &mut Params) -> Result<Self::Asked, Problem> {
        Ok((chosen(Self::CHOICES, &["after"], p), limit(p)))
    }

    async fn answer(by: By<'_>, (asked, limit): &Self::Asked) -> Result<events::Events, Problem> {
        let query = by.query();
        let answer = query.all_events(asked.clone(), None, *limit, by.budget());
        Ok(answer.await?)
    }

    fn page(answer: &events::Events, _: &Self::Asked) -> Page {
        events::page(answer)
    }
}

/// What a filter of NIP-01 says itself.
pub(crate) const OF_THE_BODY: [&str; 7] =
    ["author", "id", "kind", "search", "since", "tag", "until"];

/// The same answer for a program that has a whole filter of NIP-01: it stands in the body, and the rest in the address.
pub(crate) async fn by_filter(
    State(app): State<Arc<App>>,
    caller: Caller,
    uri: Uri,
    mut p: Params,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Problem> {
    let list = list::<Events>(&mut p);
    let form = form(&mut p, list.is_some());
    let beside = events::CHOICES
        .iter()
        .filter(|choice| !OF_THE_BODY.contains(&choice.name));
    let (asked, limit) = (chosen(beside, &["after"], &mut p), limit(&mut p));
    p.done()?;
    let body = params::read(&headers, body).await?;
    let filter: Map<String, Value> = serde_json::from_slice(&body)
        .map_err(|_| params::refused("", "the body is not one JSON object, a filter of NIP-01"))?;
    let filter = Filter::nostr(&filter).map_err(invalid)?;
    let limit = filter.limit.unwrap_or(limit);
    let by = By {
        app: &app,
        caller: &caller,
        origin: None,
    };
    let query = by.query();
    let answer = query.all_events(asked, Some(filter), limit, by.budget());
    answered::<Events>(&answer.await?, list, form, &uri, &[])
}
