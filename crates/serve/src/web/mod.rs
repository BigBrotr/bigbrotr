//! What every page of the web interface shares (docs/spec/web.md): the files that it loads, the login, the page of a
//! problem, what a crawler may read, and the headers. The pages are the places of `place`.

mod assets;
mod crawl;
pub(crate) mod error;
mod html;
mod login;
mod visit;

use axum::Extension;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};

use crate::http::{OwnPage, Pages};
use crate::place;

pub(crate) use crawl::tag as robots_tag;
pub use html::Html;
pub use visit::{Context, Reader, Visit};

/// The routes of the web interface.
pub fn pages() -> Pages {
    let pages = base()
        .public(login::PATH, get(login::form).post(login::log_in))
        .public("/logout", post(login::log_out))
        .public("/robots.txt", get(crawl::robots))
        .public("/sitemap.xml", get(crawl::sitemap));
    place::pages(pages)
}

/// What every serve has, whatever its surfaces: the files of a page, which the page of a problem loads too.
pub fn base() -> Pages {
    Pages::default().public("/static/{build}/{*file}", get(assets::file))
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

/// The content security policy of docs/spec/security.md#output: a page has no script, loads nothing from another host and
/// runs no inline style, whatever a stranger wrote in it.
const POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; font-src 'self'; form-action 'self'; \
                      frame-ancestors 'none'; base-uri 'none'";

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
