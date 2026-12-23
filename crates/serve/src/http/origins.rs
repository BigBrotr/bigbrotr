//! Which page of another origin may read an answer (docs/spec/api.md#access, "Other origins"): any page the answer of
//! an anonymous reader, and one of `[serve] allowed_origins` the answer to a token too.

use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::caller::App;
use crate::access::has_credential;

/// The headers of an answer that a page of another origin reads besides the safelisted ones.
const EXPOSED: &str =
    "etag, link, retry-after, ratelimit, ratelimit-policy, x-request-id, x-bigbrotr-as-of-ms";
const METHODS: &str = "GET, HEAD, POST";
/// The seconds that a browser keeps the answer to a preflight.
const MAX_AGE: &str = "600";

/// Mark of an answer of an operator route, in its extensions.
#[derive(Clone, Copy)]
pub(super) struct Operator;

/// What a page of the origin of one request may do with the API.
pub(super) enum Crossing {
    /// The request is one of an anonymous reader: every page reads its answer, but for an operator route.
    Everyone(Option<HeaderValue>),
    /// A listed origin: its page may send a token or the session cookie.
    Listed(HeaderValue),
    Nobody,
}

impl Crossing {
    /// For a request with these headers, or for the one that a preflight announces. A preflight does not say whether a
    /// cookie comes, so a listed origin gets the answer that allows one.
    pub(super) fn of(app: &App, headers: &HeaderMap, is_preflight: bool) -> Crossing {
        let origin = headers.get(header::ORIGIN);
        let listed = origin.filter(|origin| app.lists(origin)).cloned();
        let is_anonymous = app.is_public() && !has_credential(headers);
        match listed {
            Some(origin) if is_preflight || !is_anonymous => Crossing::Listed(origin),
            // Of a preflight alone: a shared cache does not tell a request with this header from one without it.
            listed if is_anonymous && !(is_preflight && asks_for_token(headers)) => {
                Crossing::Everyone(listed)
            }
            _ => Crossing::Nobody,
        }
    }

    /// `access-control-allow-origin` of the answer, and `true` when it lets the page send a credential.
    fn allows(&self, is_ops: bool) -> Option<(HeaderValue, bool)> {
        match self {
            Crossing::Everyone(_) if !is_ops => Some((HeaderValue::from_static("*"), false)),
            Crossing::Everyone(Some(origin)) | Crossing::Listed(origin) => {
                Some((origin.clone(), true))
            }
            Crossing::Everyone(None) | Crossing::Nobody => None,
        }
    }

    /// Writes the headers of an answer, a problem too.
    pub(super) fn write(&self, is_ops: bool, headers: &mut HeaderMap) {
        let Some((origin, with_credential)) = self.allows(is_ops) else {
            return;
        };
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        if with_credential {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
        }
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static(EXPOSED),
        );
    }

    /// The answer to a preflight; its origin is written as on every answer.
    pub(super) fn preflight(&self, is_ops: bool) -> Response {
        let mut response = StatusCode::NO_CONTENT.into_response();
        if let Some((_, with_credential)) = self.allows(is_ops) {
            let allowed = if with_credential {
                "authorization, content-type"
            } else {
                "content-type"
            };
            let headers = response.headers_mut();
            for (name, value) in [
                (header::ACCESS_CONTROL_ALLOW_METHODS, METHODS),
                (header::ACCESS_CONTROL_ALLOW_HEADERS, allowed),
                (header::ACCESS_CONTROL_MAX_AGE, MAX_AGE),
            ] {
                headers.insert(name, HeaderValue::from_static(value));
            }
        }
        if is_ops {
            response.extensions_mut().insert(Operator);
        }
        response
    }
}

/// Whether a browser asks for a page of another origin if it may send a request (Fetch, "CORS-preflight request").
pub(super) fn is_preflight(method: &Method, headers: &HeaderMap) -> bool {
    let has = |name: HeaderName| headers.contains_key(name);
    *method == Method::OPTIONS && has(header::ORIGIN) && has(header::ACCESS_CONTROL_REQUEST_METHOD)
}

fn asks_for_token(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .iter()
        .any(|names| match names.to_str() {
            Ok(names) => names
                .split(',')
                .any(|name| name.trim().eq_ignore_ascii_case("authorization")),
            // Bytes that are no name of a header: nothing is known of the request, so it gets the narrower answer.
            Err(_) => true,
        })
}
