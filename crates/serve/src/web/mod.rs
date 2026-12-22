//! The web interface (docs/spec/web.md): server-rendered pages. The router of `http` mounts the routes of this module
//! at `/`, so a page is a route here and nothing else.
//!
//! A page is a template that extends `templates/base.html` with a `Page` as its field `page`, made of `blocks`, the
//! values of `fmt` and the words of `state`. A template escapes each value but an `Html`, which only a template makes.

mod assets;
pub mod avatar;
pub mod blocks;
pub mod chart;
pub(crate) mod error;
pub mod fmt;
mod html;
mod page;
pub mod state;

use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::routing::get;

use crate::http::App;

pub use html::Html;
pub use page::{Page, Place, Reader};

/// The routes of the web interface.
pub fn router() -> Router<Arc<App>> {
    Router::new().route("/static/{build}/{*file}", get(assets::file))
}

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
