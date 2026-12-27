//! A list as an answer: its document, or with `format=csv` its page as a file (docs/spec/api.md#res-stats, "As a file, and
//! against another period").

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::csv;
use bigbrotr_core::doc::{Link, Named, Source, slug};
use bigbrotr_core::time::created_day;
use bigbrotr_core::url::HIDDEN_PATH;
use serde::Serialize;
use utoipa::IntoResponses;
use utoipa::openapi::RefOr;
use utoipa::openapi::response::Response as Described;

use super::document::Document;
use super::openapi;
use super::params::{AsFile, Page, relay};
use super::problem::Problem;

/// The most characters of the filter in the name of a file.
const FILTER: usize = 64;

/// The characters of the hash at its end.
const HASH: usize = 8;

/// The parameters that are no part of the filter: the name has the day of the cut in its place.
const APART: [&str; 4] = ["as_of", "cursor", "format", "limit"];

const RANGE: [&str; 3] = ["month", "since", "until"];

const RELAYS: [&str; 3] = ["relay", "relay_a", "relay_b"];

const SHARES: [&str; 3] = ["author_share", "group_containment", "relay_share"];

/// The parameters that take any text, or words that differ in their case alone (`p` and `P`).
const ANY_TEXT: [&str; 7] = [
    "q",
    "relay",
    "relay_a",
    "relay_b",
    "software",
    "target",
    "target_type",
];

/// The page of a list, in the form that its request asks for.
pub struct List<T> {
    doc: T,
    /// The installation in the name of the file, and what it answers.
    file: Option<(String, AsFile)>,
}

impl<T> List<T> {
    /// `doc`, the answer of the installation `source` to the request of `page`.
    pub fn of(page: Page, source: &Source, doc: T) -> List<T> {
        List {
            doc,
            file: page.file.map(|asked| (source.slug(), asked)),
        }
    }
}

impl AsFile {
    /// The question and its filter, in the characters of a file name: a month or both ends of a range alone, every other
    /// parameter behind its name. Where that says less than was asked, a part of the hash of the filter stands at the end,
    /// so two filters never have one name with no sign of it. `recent`: the start of the answer to a request that named
    /// none, which is said as if it had.
    fn said(&self, recent: Option<&str>) -> String {
        let question = self.path.rsplit('/').next().unwrap_or_default();
        let given = self.given.iter();
        let mut given: Vec<(&str, String)> = given
            .filter(|(name, _)| !APART.contains(&name.as_str()))
            .map(|(name, value)| (name.as_str(), shown(name, value)))
            .chain(recent.map(|start| ("since", start.to_owned())))
            .collect();
        given.sort();
        let of = |name: &str| given.iter().find(|(n, _)| *n == name).map(|(_, v)| v);
        let range = match (of("since"), of("until")) {
            (Some(since), Some(until)) => Some(format!("{since}-{until}")),
            (Some(since), None) => Some(format!("since-{since}")),
            (None, Some(until)) => Some(format!("until-{until}")),
            (None, None) => of("month").cloned(),
        };
        let others = given.iter().filter(|(name, _)| !RANGE.contains(name));
        // a word for the sign of a secret path, which these characters do not have
        let others =
            others.map(|(name, value)| format!("{name}-{}", value.replace(HIDDEN_PATH, "/hidden")));
        let told: Vec<String> = range.into_iter().chain(others).collect();
        let whole = slug(&told.join("-"), usize::MAX);
        let mut filter = slug(&whole, FILTER);
        // a number, a day and a word of a list have one form each in these characters; a text can share its form
        let is_plain = |text: &str| {
            text.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        };
        let mut texts = given.iter().filter(|(name, _)| ANY_TEXT.contains(name));
        if filter != whole || !texts.all(|(_, text)| is_plain(text)) {
            let asked = given
                .iter()
                .fold(Link::to(question), |link, (name, value)| {
                    link.with(name, value)
                });
            let hash = blake3::hash(asked.to_string().as_bytes()).to_hex();
            filter = format!("{}-{}", slug(&whole, FILTER - HASH - 1), &hash[..HASH]);
        }
        let parts = [question, &filter];
        parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    }

    /// The path of the page after this one.
    fn next(&self, cursor: &str) -> Link {
        let given = self.given.iter().filter(|(name, _)| name != "cursor");
        let again = given.fold(Link::to(&*self.path), |link, (name, value)| {
            link.with(name, value)
        });
        again.with("cursor", cursor)
    }
}

/// The value of a parameter in its one form: a share as `0.1`, also where `.1` was asked, which reads as `1` in the name
/// of a file; a relay without its secret path, also in a text that takes a part of a host. The path is not in the hash
/// either: with the hash of a path that names a key, a list of keys would find it.
fn shown(name: &str, value: &str) -> String {
    if SHARES.contains(&name) {
        // digits and one point, never an exponent
        return value.parse().map_or(String::new(), |s: f64| s.to_string());
    }
    let is_relay = RELAYS.contains(&name);
    match relay(value) {
        Ok(r) if is_relay || r.secret_path() => r.shown(),
        Err(_) if is_relay => String::new(),
        _ => value.to_owned(),
    }
}

impl<T: Serialize + Named> IntoResponse for List<T> {
    fn into_response(self) -> Response {
        let Some((source, asked)) = &self.file else {
            return Document(self.doc).into_response();
        };
        written(&self.doc, source, asked).unwrap_or_else(|_| Problem::internal().into_response())
    }
}

/// `doc` as a file, with the headers of its JSON: its tag, and the time or the cut of its numbers.
fn written<T: Serialize + Named>(
    doc: &T,
    source: &str,
    asked: &AsFile,
) -> serde_json::Result<Response> {
    let items = csv::Items::of(doc)?;
    let body = items.header() + &items.rows(doc)?.0;
    let page = serde_json::to_value(doc)?;
    // 0: the record has no row yet, so no day
    let now = page["as_of_ms"].as_u64().filter(|ms| *ms > 0);
    let now = now.map(|ms| created_day(ms / 1000));
    let as_of = page["cut"]["as_of"].as_str().map(str::to_owned).or(now);
    let as_of = as_of.map(|day| format!("-as-of-{day}")).unwrap_or_default();
    let range = &page["range"];
    let recent = range["since"]
        .as_str()
        .filter(|_| !range["wider"].is_null());
    let said = asked.said(recent);
    let next = page["next"]
        .as_str()
        .map(|next| format!("<{}>; rel=\"next\"", asked.next(next)));

    let mut response = Document(doc).into_response();
    *response.body_mut() = Body::from(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(openapi::CSV));
    let file = format!("attachment; filename=\"bigbrotr-{source}-{said}{as_of}.csv\"");
    // each character of the two is of the name of a file or of a path
    headers.extend(
        HeaderValue::try_from(file)
            .ok()
            .map(|v| (header::CONTENT_DISPOSITION, v)),
    );
    headers.extend(
        next.and_then(|next| HeaderValue::try_from(next).ok())
            .map(|v| (header::LINK, v)),
    );
    Ok(response)
}

/// What `/openapi.json` says of a handler that returns this list.
impl<T: Named> IntoResponses for List<T> {
    fn responses() -> BTreeMap<String, RefOr<Described>> {
        BTreeMap::from([("200".to_owned(), openapi::list(&T::format()).into())])
    }
}
