//! The web interface (docs/spec/web.md): server-rendered pages. The router of `http` mounts the routes of this module
//! at `/`, so a page is a route here and nothing else.
//!
//! A page is a template that extends `templates/base.html` with a `Page` as its field `page`, made of `blocks`, the
//! values of `fmt` and the words of `state`. Its handler takes a `Visit`, which asks the query core for the reader and
//! makes the `Page`. A template escapes each value but an `Html`, which only a template makes.

mod assets;
pub mod avatar;
pub mod blocks;
pub mod chart;
mod crawl;
pub(crate) mod error;
mod event;
mod event_relays;
pub mod fmt;
mod head;
mod html;
mod login;
mod page;
mod person;
mod relay;
pub mod state;
pub mod status;

use axum::Extension;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};

use crate::http::{OwnPage, Pages};

pub(crate) use crawl::tag as robots_tag;
pub use head::{Context, Share, Visit};
pub use html::Html;
pub use page::{Page, Place, Reader};

/// The routes of the web interface.
pub fn pages() -> Pages {
    Pages::default()
        .public("/static/{build}/{*file}", get(assets::file))
        .public(login::PATH, get(login::form).post(login::log_in))
        .public("/logout", post(login::log_out))
        .public(event::PATH, get(event::event))
        .ops(status::PATH, get(status::status))
        .public("/robots.txt", get(crawl::robots))
        .public("/sitemap.xml", get(crawl::sitemap))
}

/// Whether everybody gets the raw `path`, also in `private` mode without a token (docs/spec/api.md#access): the login,
/// and what a page and a crawler load before it. A path that only decodes to one of them is none.
pub(crate) fn is_open(path: &str) -> bool {
    path == login::PATH || path == "/robots.txt" || assets::serves(path)
}

/// `page` with a status of its own: a form that says what was wrong with it. Every other error is a `Problem`, whose
/// page the front layer writes; without this mark it would write one here too.
pub fn answer(status: StatusCode, page: Html) -> Response {
    (status, Extension(OwnPage), page).into_response()
}

/// The content type of a page.
pub(crate) const HTML: &str = "text/html; charset=utf-8";

/// The content security policy of docs/spec/security.md#output: a page loads nothing from another host and runs no
/// inline style or script, whatever a stranger wrote in it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; \
                      connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

/// Lets a browser and a proxy keep a page that an anonymous reader got, for a minute (docs/spec/web.md#speed). An
/// answer to a token stays `no-store`: its limits and its operator view are of that token.
pub(crate) fn keep(reader: Reader, response: &mut Response) {
    if reader != Reader::Visitor || response.status() != StatusCode::OK {
        return;
    }
    if let Some(html::Kept(tag)) = response.extensions_mut().remove() {
        let headers = response.headers_mut();
        headers.insert(header::ETAG, tag);
        let minute = HeaderValue::from_static("public, max-age=60");
        headers.insert(header::CACHE_CONTROL, minute);
    }
}

/// The headers of every HTML answer, set by the front layer, so no page can forget them.
pub(crate) fn secure(headers: &mut HeaderMap) {
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(POLICY),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}
