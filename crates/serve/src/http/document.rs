//! A resource as an answer (docs/spec/api.md#documents, #conventions): its JSON, and the `etag` by which a reader
//! asks again.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::Named;
use serde::Serialize;
use serde_json::value::RawValue;
use utoipa::IntoResponses;
use utoipa::openapi::RefOr;
use utoipa::openapi::response::Response as Described;

use super::front::{AS_OF, OfACut};
use super::openapi;
use super::problem::Problem;

/// The keys of a document that change while its facts stay: the `etag` leaves them out. The last three are keys of a
/// statistic, whose numbers are of its cut.
const VOLATILE: [&str; 3] = ["as_of_ms", "behind_ms", "cost"];
const VOLATILE_OF_A_CUT: [&str; 3] = ["complete_to", "failed", "rebuilding"];

/// A document of `core::doc` as `200 application/json`. The front layer turns it into `304` when the reader has it.
pub struct Document<T>(pub T);

impl<T: Serialize> IntoResponse for Document<T> {
    fn into_response(self) -> Response {
        written(serde_json::to_vec(&self.0))
    }
}

/// A JSON object that is written already.
#[derive(Clone)]
pub(super) struct Text(pub(super) Arc<str>);

impl IntoResponse for Text {
    fn into_response(self) -> Response {
        written(Ok(self.0.as_bytes().to_vec()))
    }
}

fn written(body: serde_json::Result<Vec<u8>>) -> Response {
    let answer = body.and_then(|body| {
        let facts = facts(&body)?;
        Ok((body, facts))
    });
    let Ok((
        body,
        Facts {
            etag,
            as_of,
            of_a_cut,
        },
    )) = answer
    else {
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
    if of_a_cut {
        response.extensions_mut().insert(OfACut);
    }
    response
}

/// What `/openapi.json` and the index of the routes say of a handler that returns this document.
impl<T: Named> IntoResponses for Document<T> {
    fn responses() -> BTreeMap<String, RefOr<Described>> {
        BTreeMap::from([("200".to_owned(), openapi::answer(&T::format()).into())])
    }
}

/// What the headers of an answer say of its document.
struct Facts {
    etag: String,
    as_of: Option<i64>,
    of_a_cut: bool,
}

/// The `etag` of a JSON object, and the point in time that it states. The tag is weak: two bodies with one tag state
/// the same facts and differ in the volatile keys. It is computed from the body that this caller gets, so a body that
/// hides something from a class of callers has a tag of its own.
fn facts(body: &[u8]) -> Result<Facts, serde_json::Error> {
    let object: BTreeMap<String, &RawValue> = serde_json::from_slice(body)?;
    let mut hash = blake3::Hasher::new();
    let has_cut = object.contains_key("cut");
    for (key, value) in &object {
        let key = key.as_str();
        if !(VOLATILE.contains(&key) || has_cut && VOLATILE_OF_A_CUT.contains(&key)) {
            let value = without_instant(key, value)?;
            // A key is a Rust field name and a value is JSON, so `:` and `,` cannot move a byte between two pairs.
            for part in [key, ":", &value, ","] {
                hash.update(part.as_bytes());
            }
        }
    }
    let etag = format!("W/\"{}\"", hash.finalize().to_hex());
    let as_of = object.get("as_of_ms").and_then(|v| v.get().parse().ok());
    let of_a_cut = as_of.is_none() && has_cut;
    Ok(Facts {
        etag,
        as_of,
        of_a_cut,
    })
}

/// The text of a value for the `etag`. The coverage of a count has an `as_of_ms` of its own, which moves with each read
/// of it (docs/spec/api.md#count-windows).
fn without_instant<'a>(key: &str, value: &'a RawValue) -> Result<Cow<'a, str>, serde_json::Error> {
    let value = value.get();
    if key != "coverage" || !value.starts_with('{') {
        return Ok(Cow::Borrowed(value));
    }
    let mut coverage: BTreeMap<String, &RawValue> = serde_json::from_str(value)?;
    coverage.remove("as_of_ms");
    serde_json::to_string(&coverage).map(Cow::Owned)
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
