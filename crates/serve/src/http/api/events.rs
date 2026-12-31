//! The events (docs/spec/api.md#res-event, #res-event-relays, #res-events, #counts).

use axum::extract::Path;
use bigbrotr_core::clock;
use bigbrotr_core::doc::{CountDoc, EventDoc, EventRelaysDoc, EventsDoc, Links};
use bigbrotr_core::nip19::{EVENT_FORMS, Input, decode};
use bigbrotr_core::time::Axis;
use bigbrotr_query::{EventRelayFilter, Newest, Wait};

use super::given::{
    At, CountGroups, Cursor, EventFilter, EventId, EventOrder, EventPage, FilterBody, Holders,
    NoPage, Paged,
};
use super::{Answer, instant};
use crate::http::params::{self, Asked, Counted, Params};
use crate::http::{Caller, Document, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_event, event)
        .public(__path_relays, relays)
        .public(__path_events, events)
        .public(__path_query, query)
        .public(__path_count, count)
}

/// One event by its id or its coordinate, with its presence and its marks
#[utoipa::path(get, path = "/v1/events/{id}", params(EventId, At))]
async fn event(caller: Caller, Path(id): Path<String>, mut p: Params) -> Answer<EventDoc> {
    let at = p.one("at", instant);
    p.done()?;
    let id = params::part("id", &id, reference)?;
    let at_ms =
        at.map(|t| i64::try_from(t.resolve(Axis::Clock, clock::now_ms())).unwrap_or(i64::MAX));
    let core = caller.query();
    let found = core.event_found(&id, at_ms, caller.budget()).await?;
    let (seen, marked) = caller
        .both(core.event_seen(&found, None), core.event_marked(&found))
        .await;
    let (doc, _) = seen?.complete(marked?);
    Ok(Document(doc))
}

/// The relays of one event, each with its presence word, its sightings and the proof of an absence
#[utoipa::path(
    get,
    path = "/v1/events/{id}/relays",
    params(EventId, At, Holders, Paged)
)]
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
    let input = params::part("id", &id, reference)?;
    let (limit, after) = (page.limit, page.after());
    let core = caller.query();
    core.check_relays(&input, at, &filter, limit, after)?;
    let found = core.event_found(&input, None, caller.budget()).await?;
    let doc = core.event_relays(&found, at, &filter, limit, after);
    Ok(Document(doc.await?))
}

/// The events of a filter, newest first or by arrival
#[utoipa::path(get, path = "/v1/events", params(EventFilter, EventOrder, EventPage))]
async fn events(caller: Caller, asked: Asked) -> Answer<EventsDoc> {
    let Asked { filter, cursor } = asked;
    let (core, budget) = (caller.query(), caller.budget());
    let newest = Newest::ToNow(clock::now_ms());
    let wait = Wait::of(budget);
    let rows = core.rows(&filter, newest, cursor.as_ref(), None, budget, &wait);
    let both = async {
        match filter.search {
            Some(_) => caller.both(rows, core.matching(budget, &wait)).await,
            // one read, so one slot
            None => (rows.await, Ok(None)),
        }
    };
    Ok(Document(core.paged(budget, both).await?))
}

/// The events of a NIP-01 filter in the body: the same page as `GET /v1/events`
#[utoipa::path(post, path = "/v1/events/query", params(Cursor),
    request_body(content = inline(FilterBody), description = "The filter: one JSON object of at most 64 KiB. The values of a tag stand at its name, `\"#t\": [\"nostr\"]`."))]
async fn query(caller: Caller, asked: Asked) -> Answer<EventsDoc> {
    let Document(mut doc) = events(caller, asked).await?;
    // no path asks what a body asked
    doc.page.links = Links::default();
    Ok(Document(doc))
}

/// The number of the events of any filter that are stored now, and of each day, month or kind; `/v1/stats/events` has the
/// closed days
#[utoipa::path(
    get,
    path = "/v1/events/count",
    params(EventFilter, CountGroups, NoPage)
)]
async fn count(caller: Caller, asked: Counted) -> Answer<CountDoc> {
    let Counted { filter, by } = asked;
    let (q, budget) = (caller.query(), caller.budget());
    let (number, behind) = q.count_parts(&filter, by, budget);
    let doc = q.counted(budget, caller.both(number, behind)).await?;
    Ok(Document(doc))
}

/// An id or a coordinate, in any form of docs/spec/api.md#conventions.
pub(crate) fn reference(text: &str) -> Result<Input, String> {
    match decode(text) {
        Ok(Input::Author(_)) => Err("an author, not an event".to_owned()),
        Ok(input) => Ok(input),
        Err(bad) => Err(bad.words(text, EVENT_FORMS)),
    }
}
