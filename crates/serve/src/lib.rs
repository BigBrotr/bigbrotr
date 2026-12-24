//! The serve role (docs/spec/api.md, docs/spec/web.md): the read surfaces over HTTP, all of them on the query core.
//!
//! The binary joins `ServeCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). `http` is the
//! router, its shared rules and the listener; `web` holds the pages; `relay` is the archive relay; `settings` are the
//! values of `[serve]`, `tokens` the file of the tokens and `rank_from` the graph of the ranking in memory, with the
//! walks over it.

pub mod access;
pub mod http;
mod rank_from;
pub mod relay;
pub mod settings;
pub mod tokens;
pub mod web;

use std::sync::Arc;

use axum::Router;
use bigbrotr_core::doc::RouteAccess;

use http::{App, Pages, Routes};
use settings::Surface;

/// `bigbrotr serve`, the role. It takes no argument besides the global options (docs/spec/cli.md#short-commands).
#[derive(clap::Subcommand, Debug)]
pub enum ServeCmd {
    /// HTTP API, web interface and archive relay
    Serve,
}

/// The service of the role: each surface of `surfaces` (`[serve] surfaces`), and nothing of the others.
pub fn router(app: Arc<App>, surfaces: &[Surface]) -> Router {
    let (api, pages) = mounted(surfaces);
    http::router(app, api, pages)
}

/// Each path of `router`, with who it answers.
pub fn marks(surfaces: &[Surface]) -> Vec<(String, RouteAccess)> {
    let (api, pages) = mounted(surfaces);
    let api = api.as_ref().map(Routes::marks).unwrap_or_default();
    [api, pages.marks()].concat()
}

fn mounted(surfaces: &[Surface]) -> (Option<Routes>, Pages) {
    let on = |surface| surfaces.contains(&surface);
    let pages = if on(Surface::Web) {
        web::pages()
    } else {
        web::base()
    };
    let pages = if on(Surface::Relay) {
        relay::mount(pages)
    } else {
        pages
    };
    if on(Surface::Api) {
        (Some(http::api()), web::with_api(pages))
    } else {
        (None, pages)
    }
}
