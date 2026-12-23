//! The relays (docs/spec/api.md#res-relays, #res-relay).

use axum::extract::Path;
use bigbrotr_core::doc::{
    ChecksDoc, Nip11VersionDoc, Nip11VersionsDoc, RelayCountsDoc, RelayDoc, RelaysBy, RelaysDoc,
    SessionsDoc,
};
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_query::{CheckFilter, RelayFilter, SessionFilter};

use super::{Answer, clock};
use crate::http::params::{self, Params};
use crate::http::{Caller, Document, Relay, Routes};

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .public(__path_relays, relays)
        .public(__path_counts, counts)
        .public(__path_relay, relay)
        .public(__path_checks, checks)
        .public(__path_sessions, sessions)
        .public(__path_nip11, nip11)
        .public(__path_nip11_version, nip11_version)
}

/// The parameters that say which relays, in every resource that lists or counts them.
fn matching(p: &mut Params) -> RelayFilter {
    let text = |text: &str| Ok(text.to_owned());
    RelayFilter {
        scope: p.one("scope", params::word).unwrap_or_default(),
        state: p.list("state", params::word),
        health: p.list("health", params::word),
        network: p.list("network", params::word),
        nip: p.one("nip", params::number),
        software: p.one("software", text),
        requires: p.one("requires", params::word),
        country: p.list("country", country),
        q: p.one("q", text),
        ..RelayFilter::default()
    }
}

/// The relays of the registry, with the counts of all of them
#[utoipa::path(get, path = "/v1/relays")]
async fn relays(caller: Caller, mut p: Params) -> Answer<RelaysDoc> {
    let filter = RelayFilter {
        sort: p.one("sort", params::word).unwrap_or_default(),
        ..matching(&mut p)
    };
    let page = p.page();
    p.done()?;
    let core = caller.query();
    let doc = core.relays(&filter, page.limit, page.after(), caller.budget());
    Ok(Document(doc.await?))
}

/// The number of relays per state, health, network or country, with their distinct addresses
#[utoipa::path(get, path = "/v1/relays/counts")]
async fn counts(caller: Caller, mut p: Params) -> Answer<RelayCountsDoc> {
    let by = p.one("by", params::word).unwrap_or(RelaysBy::State);
    let filter = matching(&mut p);
    p.done()?;
    let core = caller.query();
    let doc = core.relay_counts(&filter, by, caller.budget()).await?;
    Ok(Document(doc))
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

/// The versions of the NIP-11 document of one relay, the one it gave last first
#[utoipa::path(get, path = "/v1/relays/{relay}/-/nip11")]
async fn nip11(caller: Caller, Relay(url): Relay, mut p: Params) -> Answer<Nip11VersionsDoc> {
    let page = p.page();
    p.done()?;
    let core = caller.query();
    let doc = core.nip11(&url, page.limit, page.after(), caller.budget());
    Ok(Document(doc.await?))
}

/// One version of the NIP-11 document of one relay
#[utoipa::path(get, path = "/v1/relays/{relay}/-/nip11/{sha256}")]
async fn nip11_version(
    caller: Caller,
    Relay(url): Relay,
    Path((_, sha256)): Path<(String, String)>,
    p: Params,
) -> Answer<Nip11VersionDoc> {
    p.done()?;
    let sha256 = params::part("sha256", &sha256, hash)?;
    let core = caller.query();
    let doc = core.nip11_version(&url, sha256, caller.budget()).await?;
    Ok(Document(doc))
}

/// 32 bytes in hex.
fn hash(text: &str) -> Result<[u8; 32], String> {
    match decode(text) {
        Ok(Input::Hex(bytes)) => Ok(bytes.0),
        _ => Err("not 64 lower-case hex characters".to_owned()),
    }
}

/// An ISO 3166 code.
fn country(text: &str) -> Result<String, String> {
    let is_code = text.len() == 2 && text.bytes().all(|b| b.is_ascii_alphabetic());
    let code = is_code.then(|| text.to_ascii_uppercase());
    code.ok_or_else(|| "not a country code of two letters, as DE".to_owned())
}
