//! The events (docs/spec/api.md#res-event, #res-event-relays, #res-events, #counts).

use axum::extract::Path;
use bigbrotr_core::EventId;
use bigbrotr_core::doc::{CountDoc, EventDoc, EventRelaysDoc, EventsDoc};
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::time::Axis;
use bigbrotr_query::EventRelayFilter;

use super::{Answer, instant, now_ms};
use crate::http::params::{self, Asked, Params};
use crate::http::{Caller, Document, Problem, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_event, event)
        .public(__path_relays, relays)
        .public(__path_events, events)
        .public(__path_query, query)
        .public(__path_count, count)
}

/// One event by its id or its coordinate, with its presence and its marks
#[utoipa::path(get, path = "/v1/events/{id}")]
async fn event(caller: Caller, Path(id): Path<String>, mut p: Params) -> Answer<EventDoc> {
    let at = p.one("at", instant);
    p.done()?;
    let id = params::part("id", &id, reference)?;
    let at_ms = at.map(|t| i64::try_from(t.resolve(Axis::Clock, now_ms())).unwrap_or(i64::MAX));
    let doc = caller.query().event(&id, at_ms, caller.budget()).await?;
    Ok(Document(doc))
}

/// The collected relays of one event, each with its presence word, its sightings and the proof of an absence
#[utoipa::path(get, path = "/v1/events/{id}/relays")]
async fn relays(caller: Caller, Path(id): Path<String>, mut p: Params) -> Answer<EventRelaysDoc> {
    let at = p.one("at", instant);
    p.apart("relay", &["presence", "cursor"]);
    let words = p.list("presence", params::word);
    let filter = match p.one("relay", params::relay) {
        Some(relay) => EventRelayFilter::Relay(relay),
        None if words.is_empty() => EventRelayFilter::default(),
        None => EventRelayFilter::Words(words),
    };
    let page = p.page();
    p.done()?;
    let id = stored(&caller, &params::part("id", &id, reference)?).await?;
    let (limit, after) = (page.limit, page.after());
    let core = caller.query();
    let doc = core.event_relays(&id, at, &filter, limit, after, caller.budget());
    Ok(Document(doc.await?))
}

/// The events of a filter, newest first or by arrival
#[utoipa::path(get, path = "/v1/events")]
async fn events(caller: Caller, asked: Asked) -> Answer<EventsDoc> {
    let Asked { filter, cursor } = asked;
    let core = caller.query();
    let doc = core.events(&filter, cursor.as_ref(), caller.budget());
    Ok(Document(doc.await?))
}

/// The events of a NIP-01 filter in the body: the same page as `GET /v1/events`
#[utoipa::path(post, path = "/v1/events/query")]
async fn query(caller: Caller, asked: Asked) -> Answer<EventsDoc> {
    events(caller, asked).await
}

/// The exact number of the events of a filter
#[utoipa::path(get, path = "/v1/events/count")]
async fn count(caller: Caller, asked: Asked) -> Answer<CountDoc> {
    if asked.cursor.is_some() {
        return Err(params::refused("cursor", "a count has no page").into());
    }
    let doc = caller.query().count(&asked.filter, caller.budget()).await?;
    Ok(Document(doc))
}

/// An id or a coordinate, in any form of docs/spec/api.md#conventions.
pub(crate) fn reference(text: &str) -> Result<Input, String> {
    match decode(text) {
        Ok(Input::Author(_)) => Err("an author, not an event".to_owned()),
        Ok(input) => Ok(input),
        Err(bad) => Err(bad.to_string()),
    }
}

/// The id that `input` names: for a coordinate, that of its current version.
async fn stored(caller: &Caller, input: &Input) -> Result<EventId, Problem> {
    if let Input::Event(id) | Input::Hex(id) = input {
        return Ok(*id);
    }
    let doc = caller.query().event(input, None, caller.budget()).await?;
    match decode(&doc.event.id) {
        Ok(Input::Hex(id)) => Ok(id),
        _ => Err(Problem::internal()),
    }
}
