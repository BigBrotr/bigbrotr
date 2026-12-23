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

use http::{App, Mark, Pages, Routes};
use settings::Surface;

/// `bigbrotr serve`, the role. It takes no argument besides the global options (docs/spec/cli.md#short-commands).
#[derive(clap::Subcommand, Debug)]
pub enum ServeCmd {
    /// Serve the HTTP API and the web interface (docs/spec/api.md, docs/spec/web.md)
    Serve,
}

/// The service of the role: each surface of `surfaces` (`[serve] surfaces`), and nothing of the others.
pub fn router(app: Arc<App>, surfaces: &[Surface]) -> Router {
    let (api, pages) = mounted(surfaces);
    http::router(app, api, pages)
}

/// Each path of `router`, with who it answers.
pub fn marks(surfaces: &[Surface]) -> Vec<(String, Mark)> {
    let (api, pages) = mounted(surfaces);
    let api = api.as_ref().map(Routes::marks).unwrap_or_default();
    [api, pages.marks()].concat()
}

fn mounted(surfaces: &[Surface]) -> (Option<Routes>, Pages) {
    let on = |surface| surfaces.contains(&surface);
    let api = on(Surface::Api).then(Routes::default);
    let pages = on(Surface::Web).then(web::pages);
    (api, pages.unwrap_or_default())
}
