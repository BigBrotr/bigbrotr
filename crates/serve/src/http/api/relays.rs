//! The relays (docs/spec/api.md#res-relays, #res-relay).

use bigbrotr_core::doc::{ChecksDoc, RelayDoc, RelaysDoc, SessionsDoc};
use bigbrotr_query::{CheckFilter, RelayFilter, SessionFilter};

use super::{Answer, clock};
use crate::http::params::{self, Params};
use crate::http::{Caller, Document, Relay, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_relays, relays)
        .public(__path_relay, relay)
        .public(__path_checks, checks)
        .public(__path_sessions, sessions)
}

/// The relays of the registry, with the counts of all of them
#[utoipa::path(get, path = "/v1/relays")]
async fn relays(caller: Caller, mut p: Params) -> Answer<RelaysDoc> {
    let text = |text: &str| Ok(text.to_owned());
    let filter = RelayFilter {
        scope: p.one("scope", params::word).unwrap_or_default(),
        state: p.list("state", params::word),
        health: p.list("health", params::word),
        network: p.list("network", params::word),
        nip: p.one("nip", params::number),
        software: p.one("software", text),
        requires: p.one("requires", params::word),
        q: p.one("q", text),
        sort: p.one("sort", params::word).unwrap_or_default(),
        ..RelayFilter::default()
    };
    let page = p.page();
    p.done()?;
    let core = caller.query();
    let doc = core.relays(&filter, page.limit, page.after(), caller.budget());
    Ok(Document(doc.await?))
}

/// One relay
#[utoipa::path(get, path = "/v1/relays/{relay}")]
async fn relay(caller: Caller, Relay(url): Relay, p: Params) -> Answer<RelayDoc> {
    p.done()?;
    let doc = caller.query().relay(&url, caller.budget()).await?;
    Ok(Document(doc))
}

/// The checks of one relay and of its host, the newest first
#[utoipa::path(get, path = "/v1/relays/{relay}/-/checks")]
async fn checks(caller: Caller, Relay(url): Relay, mut p: Params) -> Answer<ChecksDoc> {
    let (since, until) = p.range(clock);
    let filter = CheckFilter {
        kind: p.one("type", params::word),
        since,
        until,
    };
    let page = p.page();
    p.done()?;
    let core = caller.query();
    let doc = core.checks(&url, &filter, page.limit, page.after(), caller.budget());
    Ok(Document(doc.await?))
}

/// The sessions of one relay, the newest first
#[utoipa::path(get, path = "/v1/relays/{relay}/-/sessions")]
async fn sessions(caller: Caller, Relay(url): Relay, mut p: Params) -> Answer<SessionsDoc> {
    let (since, until) = p.range(clock);
    let filter = SessionFilter {
        method: p.one("method", params::word),
        status: p.one("status", params::word),
        since,
        until,
    };
    let page = p.page();
    p.done()?;
    let core = caller.query();
    let doc = core.sessions(&url, &filter, page.limit, page.after(), caller.budget());
    Ok(Document(doc.await?))
}
