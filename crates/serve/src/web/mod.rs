//! The web interface (docs/spec/web.md): server-rendered pages. The router of `http` mounts the routes of this module
//! at `/`, so a page is a route here and nothing else.

use std::sync::Arc;

use axum::Router;

use crate::http::App;

/// The routes of the web interface.
pub fn router() -> Router<Arc<App>> {
    Router::new()
}
