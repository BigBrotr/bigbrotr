//! The serve role (docs/spec/api.md, docs/spec/web.md): the read surfaces over HTTP, all of them on the query core.
//!
//! The binary joins `ServeCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). `http` is the
//! router, its shared rules and the listener; `web` holds the pages; `settings` are the values of `[serve]`
//! and `tokens` the file of the tokens.

pub mod access;
pub mod http;
pub mod settings;
pub mod tokens;
pub mod web;

use std::sync::Arc;

use axum::Router;

use http::{App, Pages, Routes};
use settings::Surface;

/// `bigbrotr serve`, the role. It takes no argument besides the global options (docs/spec/cli.md#short-commands).
#[derive(clap::Subcommand, Debug)]
pub enum ServeCmd {
    /// Serve the HTTP API and the web interface (docs/spec/api.md, docs/spec/web.md)
    Serve,
}

/// The service of the role: each surface of `surfaces` (`[serve] surfaces`), and nothing of the others. No route here
/// reads the record: a route that does joins with the check of the caller's token (docs/spec/api.md#access).
pub fn router(app: Arc<App>, surfaces: &[Surface]) -> Router {
    let on = |surface| surfaces.contains(&surface);
    http::router(
        app,
        on(Surface::Api).then(Routes::default),
        if on(Surface::Web) {
            web::pages()
        } else {
            Pages::default()
        },
    )
}
