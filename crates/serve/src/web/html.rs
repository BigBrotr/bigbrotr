//! A page as an answer.

use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bigbrotr_pages::html;
use bigbrotr_pages::page::Page;

use super::assets;
use super::visit::Reader;

/// A page that the printer of `bigbrotr-pages` wrote, which makes each text safe.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Html(String);

impl Html {
    pub(crate) fn of(page: &Page, reader: Reader) -> Html {
        let has_token = matches!(reader, Reader::Token { .. });
        Html(html::page(page, &assets::BASE, has_token))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The front layer adds the headers of every HTML answer (`web::secure`) and says how long it is kept.
impl IntoResponse for Html {
    fn into_response(self) -> Response {
        let html = HeaderValue::from_static(super::HTML);
        let headers = [(header::CONTENT_TYPE, html), (header::ETAG, etag(&self.0))];
        (headers, self.0).into_response()
    }
}

pub(super) fn etag(body: &str) -> HeaderValue {
    let tag = format!("W/\"{}\"", blake3::hash(body.as_bytes()).to_hex());
    HeaderValue::from_str(&tag).unwrap_or(HeaderValue::from_static("W/\"\""))
}
