//! What every request meets before the router, and every answer after it: the request id, the limits of the head, the
//! access check, the body of the request, the relay of the path, the shared headers, the body of a problem, the
//! compression, and the line of the request log. It is one layer, so no route can miss a part of it.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{ConnectInfo, FromRequestParts, MatchedPath, Request, State};
use axum::http::request::Parts;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::MAX_TARGET;
use bigbrotr_core::url::RelayUrl;
use tracing::Instrument;

use super::caller::App;
use super::conn::Peer;
use super::document;
use super::origins::{Crossing, Operator, is_preflight};
use super::params;
use super::problem::{LOG_IN, Problem};
use super::relay_path;
use super::routes::Mounted;
use super::share::{Open, Standing};
use crate::relay;
use crate::web::{self, Context, Reader};

/// The largest header block (docs/spec/security.md#input-limits).
const MAX_HEADERS: usize = 16 * 1024;
/// The most bytes of the text of a library in the log.
const MAX_CAUSE: usize = 1024;

/// The smallest body that is compressed.
const MIN_PACKED: usize = 1024;

const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");
/// The time of the data of an answer, from its `as_of_ms`.
pub(super) const AS_OF: HeaderName = HeaderName::from_static("x-bigbrotr-as-of-ms");

/// On an answer whose document has a `cut` and no `as_of_ms`: a statistic (docs/spec/api.md#cut).
#[derive(Clone)]
pub(super) struct OfACut;

/// The paths that hold a relay URL below them (docs/spec/api.md#relay-path).
const RELAY_PREFIXES: [&str; 3] = ["/v1/relays/", "/v1/stats/relays/", "/relays/"];
/// The one segment that stands for the relay when the router matches: `/v1/relays/{relay}/-/checks`.
const PLACEHOLDER: &str = "relay";

/// The relay of a route `…/{relay}`, as the path wrote it: a canonical URL, which the registry may not know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relay(pub RelayUrl);

impl<S: Sync> FromRequestParts<S> for Relay {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Relay, Problem> {
        parts
            .extensions
            .get::<Relay>()
            .cloned()
            .ok_or_else(|| no_relay(parts.uri.path()))
    }
}

/// `/v1/relays/damus`: the list that has the relays with this word in their URL.
fn no_relay(path: &str) -> Problem {
    let word = RELAY_PREFIXES.iter().find_map(|of| path.strip_prefix(of));
    let word = word.and_then(|tail| tail.split('/').next());
    let word = word.filter(|word| {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        !word.is_empty() && word.chars().all(is_plain)
    });
    let list = if path.starts_with("/v1/") {
        "/v1/relays"
    } else {
        "/relays"
    };
    Problem::no_route("the path names no relay URL")
        .with_fix(word.map(|word| format!("GET {list}?q={word}")))
}

/// On an answer with an error status whose page a handler wrote itself (`web::answer`).
#[derive(Clone)]
pub(crate) struct OwnPage;

/// The template of the route that a request met, `/v1/relays/{relay}`, on its way back to the log.
#[derive(Clone)]
struct Template(MatchedPath);

/// Runs inside the router, where the template is known.
pub(super) async fn template(route: MatchedPath, request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.extensions_mut().insert(Template(route));
    response
}

/// The one layer around the router.
pub(super) async fn front(
    State((app, mounted)): State<(Arc<App>, Mounted)>,
    mut request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    app.count();
    let peer = request
        .extensions_mut()
        .remove::<ConnectInfo<Peer>>()
        .map(|ConnectInfo(peer)| peer);
    // Dropped with this future, also when the client goes away in the middle.
    let _answering = peer.as_ref().map(Peer::answering);
    let id = request_id();
    let span = tracing::info_span!("request", id = %id);
    let address = peer
        .as_ref()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |p| p.addr().ip());
    let client = app.client(address, request.headers());
    let api = is_api(request.uri().path());
    let is_preflight = api && is_preflight(request.method(), request.headers());
    // The head first: its limits bound the work of the check. The check comes before the path is read, so in `private`
    // mode a stranger learns nothing of which paths exist.
    let admitted = refused(&request).map_or_else(
        || {
            // A browser sends no credential with a preflight. It meets the routes without a caller, so none answers it.
            if is_preflight {
                return Ok(None);
            }
            let path = request.uri().path();
            // The relay admits a client with no token, to let it prove a key, and reads nothing for it before.
            let is_relay = path == relay::PATH && mounted.has(relay::PATH);
            let is_open = is_relay || web::is_open(path);
            app.admit(request.headers(), is_open, client.address, now_ms() / 1000)
        },
        Err,
    );
    let answers_preflight = is_preflight && admitted.is_ok();
    let caller = admitted.as_ref().ok().cloned().flatten();
    let token = caller.as_ref().and_then(|c| c.name()).map(str::to_owned);
    let reader = caller.as_ref().map_or_else(|| app.nobody(), |c| c.reader());
    let head = Head {
        method: request.method().clone(),
        uri: request.uri().clone(),
        api,
        headers: conditional(request.headers()),
        context: Context::of(&app, mounted, reader, client, request.headers()),
        robots: web::robots_tag(reader, request.uri().path()),
        cache: match (&caller, reader) {
            (Some(_), Reader::Token { .. }) if api => "private, no-cache",
            (Some(_), Reader::Visitor) => "public, max-age=60",
            _ => "no-store",
        },
        takes_zstd: takes_zstd(request.headers()),
        crossing: if api {
            Crossing::of(&app, request.headers(), is_preflight)
        } else {
            Crossing::Nobody
        },
    };
    if let Some(peer) = &peer {
        tracing::debug!(parent: &span, client = %peer.addr(), "request");
    }
    // A route answers `GET`; the last step drops the body, so the headers are the ones of the `GET`.
    if head.method == Method::HEAD {
        *request.method_mut() = Method::GET;
    }

    let admitted = admitted.and_then(|_| take_relay(&mut request).map_or(Ok(()), Err));
    // The body is here before a handler takes a slot to read: a client that sends slowly holds none.
    let taken = match admitted {
        Ok(()) => take_body(request).await,
        Err(problem) => Err(problem),
    };
    let response = match (taken, &caller) {
        (Err(problem), _) => problem.into_response(),
        (Ok(mut request), caller) => {
            let extensions = request.extensions_mut();
            extensions.insert(head.context.clone());
            extensions.insert(client);
            if let Some(peer) = peer.clone() {
                extensions.insert(peer);
            }
            let answer = async |request| next.run(request).instrument(span.clone()).await;
            match caller {
                Some(caller) => {
                    extensions.insert(caller.clone());
                    caller.rows().over(answer(request)).await
                }
                None => answer(request).await,
            }
        }
    };
    let response = if answers_preflight {
        // The routes said of which kind the path is.
        head.crossing.preflight(is_operators(&response))
    } else {
        response
    };
    let (standing, open) = caller.map_or((None, None), |c| c.leave());
    let response = head
        .finish(&app, response, &id, standing, open)
        .instrument(span.clone())
        .await;

    // The template and never the path, the query string or a header: they hold tokens and the bytes of strangers. A
    // token is its name.
    let route = response
        .extensions()
        .get::<Template>()
        .map_or("none", |t| t.0.as_str());
    tracing::info!(
        parent: &span,
        method = known(&head.method),
        route,
        token,
        status = response.status().as_u16(),
        ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "answered"
    );
    response
}

/// What the answer needs of the head of its request, which the router takes.
struct Head {
    method: Method,
    uri: Uri,
    /// The API answers with a problem document; a page of the web interface with a page.
    api: bool,
    headers: HeaderMap,
    context: Context,
    /// The `x-robots-tag` of the answer.
    robots: Option<HeaderValue>,
    /// `cache-control` of an answer that states what a resource is.
    cache: &'static str,
    takes_zstd: bool,
    crossing: Crossing,
}

impl Head {
    /// The body of a problem, `304`, the headers of every answer (docs/spec/api.md#conventions) and its compression.
    /// `standing`: the quota of the token of the request. `open`: its place among the requests of its address.
    async fn finish(
        &self,
        app: &App,
        response: Response,
        id: &str,
        standing: Option<Standing>,
        open: Option<Open>,
    ) -> Response {
        let is_ops = is_operators(&response);
        let status = response.status();
        let failed = status.is_client_error() || status.is_server_error();
        let (response, problem) = match response.extensions().get::<Arc<Problem>>().cloned() {
            Some(problem) => (response, Some(problem)),
            None if failed && response.extensions().get::<OwnPage>().is_none() => {
                let response = if status.is_server_error() {
                    log_cause(response).await
                } else {
                    response
                };
                (response, Some(Problem::of_status(status).into()))
            }
            None => (response, None),
        };
        let mut response = match problem {
            Some(problem) => self.explain(app, response, &problem, id).await,
            None if matches!(self.method, Method::GET | Method::HEAD) => {
                document::not_modified(&self.headers, response)
            }
            None => response,
        };
        let of_a_cut = response.extensions().get::<OfACut>().is_some();
        let cache = match response.status() {
            StatusCode::OK | StatusCode::NOT_MODIFIED => self.cache,
            _ => "no-store",
        };
        let headers = response.headers_mut();
        if let Some(standing) = standing {
            standing.tell(headers);
        }
        self.crossing.write(is_ops, headers);
        headers.extend(HeaderValue::from_str(id).ok().map(|v| (REQUEST_ID, v)));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        // One URL has a body for each class of caller, and one for each encoding.
        headers.insert(
            header::VARY,
            HeaderValue::from_static("authorization, cookie, accept-encoding, origin"),
        );
        headers
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static(cache));
        let html = headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|t| t.as_bytes().starts_with(b"text/html"));
        if html {
            web::secure(headers);
        }
        headers.extend(self.robots.clone().map(|v| (ROBOTS_TAG, v)));
        // Every answer of the API, also one that read nothing: then it is the time of the request. Not one with a cut:
        // its numbers are of an insert day, and the time of the request would say that they are of now.
        if self.api && !of_a_cut {
            headers.entry(AS_OF).or_insert_with(|| now_ms().into());
        }
        self.pack(response, open).await
    }

    /// The body in the encoding that the client takes, and no body for a `HEAD`, whose headers are the ones of the
    /// `GET`.
    async fn pack(&self, response: Response, open: Option<Open>) -> Response {
        let status = response.status();
        let has_none = [
            StatusCode::NOT_MODIFIED,
            StatusCode::NO_CONTENT,
            StatusCode::SWITCHING_PROTOCOLS,
        ];
        if has_none.contains(&status) {
            return response;
        }
        let (mut parts, body) = response.into_parts();
        // Every body of serve is whole in memory.
        let mut body = to_bytes(body, usize::MAX).await.unwrap_or_default();
        if self.takes_zstd && body.len() >= MIN_PACKED && is_text(&parts.headers) {
            // A fault of the encoder: the plain body is as right.
            if let Ok(packed) = zstd::bulk::compress(&body, zstd::DEFAULT_COMPRESSION_LEVEL) {
                body = packed.into();
                parts
                    .headers
                    .insert(header::CONTENT_ENCODING, HeaderValue::from_static("zstd"));
            }
        }
        parts
            .headers
            .insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
        let body = if self.method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(Bytes::from_owner(Held { body, _open: open }))
        };
        Response::from_parts(parts, body)
    }

    /// The problem as the status and the body of `response`, which has its headers: a document for the API, a page for
    /// every other path.
    async fn explain(
        &self,
        app: &App,
        response: Response,
        problem: &Problem,
        id: &str,
    ) -> Response {
        let (mut parts, _) = response.into_parts();
        parts.status = problem.status();
        let mut doc = problem.doc(id);
        if !self.context.leads("/login") {
            doc.fix.retain(|way| way != LOG_IN);
        }
        let (kind, body) = if self.api {
            let body = serde_json::to_vec(&doc).unwrap_or_default();
            ("application/problem+json", body)
        } else {
            let context = self.context.clone().with_verdict(app).await;
            let page = web::error::page(&doc, &self.uri, context);
            (web::HTML, page.as_str().as_bytes().to_vec())
        };
        parts
            .headers
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
        // The length is the one of the body that this replaces.
        parts.headers.remove(header::CONTENT_LENGTH);
        Response::from_parts(parts, Body::from(body))
    }
}

/// The bytes of an answer. The connection drops them when it has written the last one, and with them the place of the
/// request.
struct Held {
    body: Bytes,
    _open: Option<Open>,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.body
    }
}

/// Whether an operator route gave `response`, or refused it.
fn is_operators(response: &Response) -> bool {
    response.extensions().get::<Operator>().is_some()
}

/// The request with its whole body in memory. A `GET` has none that a route reads.
async fn take_body(request: Request) -> Result<Request, Problem> {
    if request.method() == Method::GET {
        return Ok(request);
    }
    let (parts, body) = request.into_parts();
    let body = params::read(&parts.headers, body).await?;
    Ok(Request::from_parts(parts, Body::from(body)))
}

/// Whether `accept-encoding` names `zstd`, with a weight that is not 0 (RFC 9110, 12.5.3).
fn takes_zstd(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|coding| {
            let mut parts = coding.split(';').map(str::trim);
            let is_zstd = parts.next().is_some_and(|c| c.eq_ignore_ascii_case("zstd"));
            let weight = parts.find_map(|p| p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")));
            is_zstd && weight.is_none_or(|q| q.parse::<f32>().is_ok_and(|q| q > 0.0))
        })
}

/// Whether a body is text: the fonts and the images are packed already.
fn is_text(headers: &HeaderMap) -> bool {
    let media = headers.get(header::CONTENT_TYPE);
    media.and_then(|m| m.to_str().ok()).is_some_and(|m| {
        [
            "text/",
            "application/json",
            "application/problem+json",
            "image/svg+xml",
        ]
        .iter()
        .any(|text| m.starts_with(text))
    })
}

/// The text of a library that failed, in the log: the problem sends the reader there. Escaped, for it can hold bytes of
/// the request. The answer goes on without it.
async fn log_cause(response: Response) -> Response {
    let (parts, body) = response.into_parts();
    let cause = to_bytes(body, MAX_CAUSE).await;
    let cause = cause.as_deref().map(String::from_utf8_lossy);
    tracing::error!(cause = ?cause.unwrap_or_default(), "a request failed outside its handler");
    Response::from_parts(parts, Body::empty())
}

/// Whether a path belongs to the API; every other path is a page.
fn is_api(path: &str) -> bool {
    path == "/v1" || path.starts_with("/v1/") || path == "/openapi.json"
}

/// The `if-none-match` lines of a request.
fn conditional(headers: &HeaderMap) -> HeaderMap {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .map(|v| (header::IF_NONE_MATCH, v.clone()))
        .collect()
}

/// A head over its limits (docs/spec/security.md#input-limits).
fn refused(request: &Request) -> Option<Problem> {
    let target = request
        .uri()
        .path_and_query()
        .map_or(0, |p| p.as_str().len());
    if target > MAX_TARGET {
        return Some(Problem::http(
            StatusCode::URI_TOO_LONG,
            "a URL is at most 8 KiB",
        ));
    }
    // The bytes of the block as it came: `name: value` and the end of its line.
    let block: usize = request
        .headers()
        .iter()
        .map(|(name, value)| name.as_str().len() + value.len() + 4)
        .sum();
    (block > MAX_HEADERS).then(|| {
        Problem::http(
            StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE,
            "the headers of a request are at most 16 KiB",
        )
    })
}

/// Takes the relay out of the raw path, before any percent-decoding, so that the router matches one segment for it and
/// the segments of a stranger's URL never meet a route.
fn take_relay(request: &mut Request) -> Option<Problem> {
    let path = request.uri().path();
    let (prefix, tail) = RELAY_PREFIXES
        .iter()
        .find_map(|prefix| Some((prefix, path.strip_prefix(prefix)?)))?;
    let absent = || Some(Problem::no_route("the path holds no canonical relay URL"));
    let Some((relay, sub)) = relay_path::split(tail) else {
        // any other word is a route of its own, or none
        return relay_path::is_written(tail).then(absent).flatten();
    };
    let query = request
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let sub = sub.map(|s| format!("/-/{s}")).unwrap_or_default();
    let Ok(target) = PathAndQuery::try_from(format!("{prefix}{PLACEHOLDER}{sub}{query}")) else {
        return absent();
    };
    *request.uri_mut() = Uri::from(target);
    request.extensions_mut().insert(Relay(relay));
    None
}

/// The word of a method in the log: a client can send any token as its method.
fn known(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        Method::PATCH => "PATCH",
        _ => "other",
    }
}

fn now_ms() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// A ULID: 48 bits of the time in milliseconds and 80 random bits, in 26 characters of Crockford's base 32, so the
/// ids of a log sort by time. An id that a client sends is not used: it would be a stranger's bytes in the log.
fn request_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let random: u128 = rand::random::<u128>() >> 48;
    let value = (u128::from(now_ms()) << 80) | random;
    (0..26)
        .rev()
        .filter_map(|i| {
            let digit = usize::try_from((value >> (i * 5)) & 31).ok()?;
            ALPHABET.get(digit).copied().map(char::from)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a request id is 26 characters of Crockford's alphabet that begin with the time, and two are not one.
    // Source of truth: the ULID specification (its time part of 48 bits is the first 10 characters) and the form of
    // the `x-request-id` in docs/spec/api.md#errors.
    #[test]
    fn request_ids_are_ulids() {
        let (before, id, other, after) = (now_ms(), request_id(), request_id(), now_ms());
        assert_ne!(id, other);
        assert_eq!(id.len(), 26);
        let digit = |c: char| {
            "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
                .find(c)
                .and_then(|d| u64::try_from(d).ok())
                .unwrap()
        };
        let ms = id.chars().take(10).fold(0, |ms, c| ms * 32 + digit(c));
        assert!((before..=after).contains(&ms), "{before} {ms} {after}");
        assert!(id.chars().skip(10).all(|c| digit(c) < 32));
    }
}
