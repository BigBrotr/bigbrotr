//! The web interface (docs/spec/web.md): server-rendered pages. The router of `http` mounts the routes of this module
//! at `/`, so a page is a route here and nothing else.
//!
//! A page is a template that extends `templates/base.html` with a `Page` as its field `page`, made of `blocks`, the
//! values of `fmt` and the words of `state`. Its handler takes a `Visit`, which asks the query core for the reader and
//! makes the `Page`. A template escapes each value but an `Html`, which only a template makes.

mod about;
mod address;
mod answer;
mod assets;
mod author;
pub mod avatar;
pub mod blocks;
pub mod chart;
mod compare;
mod config;
mod country;
mod coverage;
mod crawl;
pub(crate) mod error;
mod event;
mod event_relays;
mod events;
mod filters;
pub mod fmt;
mod go;
mod go_on;
mod head;
mod home;
mod html;
mod login;
mod map;
mod movement;
mod once;
mod page;
mod person;
mod question;
mod rank;
mod reference;
mod relay;
mod relay_cells;
mod relay_facts;
mod relay_page;
mod relay_tabs;
mod relays;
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
pub use page::{Cited, Page, Place, Reader};

/// The routes of the web interface.
pub fn pages() -> Pages {
    answer::pages(question::pages(base()))
        .public(login::PATH, get(login::form).post(login::log_in))
        .public("/logout", post(login::log_out))
        .public(home::PATH, get(home::home))
        .public(go::PATH, get(go::go).post(go::open))
        .public(about::PATH, get(about::about))
        .public(author::PATH, get(author::author))
        .public(map::PATH, get(map::map))
        .public(relays::PATH, get(relays::relays))
        .public(rank::PATH, get(rank::rank))
        .public(compare::PATH, get(compare::compare))
        .public(relay_page::PATH, get(relay_page::relay))
        .public(coverage::PATH, get(coverage::coverage))
        .public(events::PATH, get(events::events).post(events::ask))
        .public(event::PATH, get(event::event))
        .ops(status::PATH, get(status::status))
        .ops(config::PATH, get(config::config))
        .public("/robots.txt", get(crawl::robots))
        .public("/sitemap.xml", get(crawl::sitemap))
}

/// What every serve has, whatever its surfaces: the files of a page, the meaning of each error, and how each number is
/// counted.
pub fn base() -> Pages {
    Pages::default()
        .public("/static/{build}/{*file}", get(assets::file))
        .public("/docs/problems", get(reference::problems))
        .public("/docs/methods", get(reference::methods))
}

/// `pages` and the reference of the API, for a serve that has it.
pub fn with_api(pages: Pages) -> Pages {
    pages.public("/docs", get(reference::docs))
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

/// The rows with which a list opens where each of them is looked up, the text of an event or the name of a key (start value,
/// docs/spec/web.md#speed): each is a wait for the disk, and the next ones are on the next page.
const LOOKED_UP: u16 = 25;

/// The content type of a page.
pub(crate) const HTML: &str = "text/html; charset=utf-8";

/// The content security policy of docs/spec/security.md#output: a page loads nothing from another host and runs no
/// inline style or script, whatever a stranger wrote in it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; font-src 'self'; \
                      connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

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
