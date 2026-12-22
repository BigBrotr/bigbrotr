//! A resource as an answer (docs/spec/api.md#documents, #conventions): its JSON, and the `etag` by which a reader
//! asks again.

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::value::RawValue;

use super::front::AS_OF;
use super::problem::Problem;

/// The keys of a document that change while its facts stay: the `etag` leaves them out.
const VOLATILE: [&str; 1] = ["as_of_ms"];

/// A document of `core::doc` as `200 application/json`. The front layer turns it into `304` when the reader has it.
pub struct Document<T>(pub T);

impl<T: Serialize> IntoResponse for Document<T> {
    fn into_response(self) -> Response {
        let written = serde_json::to_vec(&self.0).and_then(|body| {
            let (etag, as_of) = facts(&body)?;
            Ok((body, etag, as_of))
        });
        let Ok((body, etag, as_of)) = written else {
            return Problem::internal().into_response();
        };
        let mut response = Response::new(Body::from(body));
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.extend(HeaderValue::from_str(&etag).ok().map(|v| (header::ETAG, v)));
        headers.extend(as_of.map(|ms| (AS_OF, HeaderValue::from(ms))));
        response
    }
}

/// The `etag` of a JSON object, and its `as_of_ms`. The tag is weak: two bodies with one tag state the same facts and
/// differ in the volatile keys. It is computed from the body that this caller gets, so a body that hides something
/// from a class of callers has a tag of its own.
fn facts(body: &[u8]) -> Result<(String, Option<i64>), serde_json::Error> {
    let object: BTreeMap<String, &RawValue> = serde_json::from_slice(body)?;
    let mut hash = blake3::Hasher::new();
    for (key, value) in &object {
        if !VOLATILE.contains(&key.as_str()) {
            // A key is a Rust field name and a value is JSON, so `:` and `,` cannot move a byte between two pairs.
            for part in [key.as_str(), ":", value.get(), ","] {
                hash.update(part.as_bytes());
            }
        }
    }
    let etag = format!("W/\"{}\"", hash.finalize().to_hex());
    let as_of = object.get("as_of_ms").and_then(|v| v.get().parse().ok());
    Ok((etag, as_of))
}

/// Whether `if-none-match` holds the tag of `response`, by the weak comparison of RFC 9110, 13.1.2.
fn reader_has(request: &HeaderMap, response: &HeaderMap) -> bool {
    let Some(tag) = response.get(header::ETAG).and_then(|t| t.to_str().ok()) else {
        return false;
    };
    let opaque = |t: &str| t.trim().trim_start_matches("W/").to_owned();
    let tag = opaque(tag);
    request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim() == "*" || opaque(t) == tag)
}

/// `304` with no body in place of an answer that the reader has already.
pub(super) fn not_modified(request: &HeaderMap, response: Response) -> Response {
    if response.status() != StatusCode::OK || !reader_has(request, response.headers()) {
        return response;
    }
    let (mut parts, _) = response.into_parts();
    parts.status = StatusCode::NOT_MODIFIED;
    parts.headers.remove(header::CONTENT_TYPE);
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::empty())
}
