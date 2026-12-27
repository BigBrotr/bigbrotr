//! A list as an answer: its document, or with `format=csv` its page as a file (docs/spec/api.md#res-stats, "As a file, and
//! against another period").

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::csv;
use bigbrotr_core::doc::{Link, Named, Source, slug};
use bigbrotr_core::time::created_day;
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

/// The page of a list, in the form that its request asks for.
pub struct List<T> {
    doc: T,
    /// The start of the name of the file, and what it answers.
    file: Option<(String, AsFile)>,
}

impl<T> List<T> {
    /// `doc`, the answer of the installation `source` to the request of `page`.
    pub fn of(page: Page, source: &Source, doc: T) -> List<T> {
        let named = |asked: AsFile| {
            (
                format!("bigbrotr-{}-{}", source.slug(), asked.said()),
                asked,
            )
        };
        List {
            doc,
            file: page.file.map(named),
        }
    }
}

impl AsFile {
    /// The question and its filter, in the characters of a file name: the days of a range alone, every other parameter
    /// behind its name. A secret path of a relay is left out.
    fn said(&self) -> String {
        let question = self.path.rsplit('/').next().unwrap_or_default();
        let filter = self.given.iter().filter_map(|(name, value)| {
            let value = match name.as_str() {
                "as_of" | "cursor" | "format" | "limit" => return None,
                "since" | "until" | "month" => return Some(value.clone()),
                name if name.starts_with("relay") => {
                    relay(value).map_or(String::new(), |r| r.shown())
                }
                _ => value.clone(),
            };
            Some(format!("{name}-{value}"))
        });
        let filter = slug(&filter.collect::<Vec<_>>().join("-"), FILTER);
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

impl<T: Serialize + Named> IntoResponse for List<T> {
    fn into_response(self) -> Response {
        let Some((name, asked)) = &self.file else {
            return Document(self.doc).into_response();
        };
        written(&self.doc, name, asked).unwrap_or_else(|_| Problem::internal().into_response())
    }
}

/// `doc` as a file, with the headers of its JSON: its tag, and the time or the cut of its numbers.
fn written<T: Serialize + Named>(
    doc: &T,
    name: &str,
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
    let next = page["next"]
        .as_str()
        .map(|next| format!("<{}>; rel=\"next\"", asked.next(next)));

    let mut response = Document(doc).into_response();
    *response.body_mut() = Body::from(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(openapi::CSV));
    let file = format!("attachment; filename=\"{name}{as_of}.csv\"");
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
