//! The serve role (docs/spec/api.md, docs/spec/web.md): the read surfaces over HTTP, all of them on the query core.
//!
//! The binary joins `ServeCmd` into its command tree with one flatten line (docs/spec/code.md#workspace). `http` is the
//! router, its shared rules and the listener; `web` holds the pages; `relay` is the archive relay; `settings` are the
//! values of `[serve]`, `tokens` the file of the tokens and `rank_from` the graph of the ranking in memory, with the
//! walks over it.

pub mod access;
pub mod http;
pub mod metrics;
mod place;
mod rank_from;
pub mod relay;
pub mod settings;
pub mod tokens;
pub mod web;

use std::sync::{Arc, LazyLock};

use axum::Router;
use bigbrotr_core::doc::RouteAccess;

use http::{App, Pages};
use settings::Surface;

/// `bigbrotr serve`, the role. It takes no argument besides the global options (docs/spec/cli.md#short-commands).
#[derive(clap::Subcommand, Debug)]
pub enum ServeCmd {
    /// HTTP API, web interface and archive relay
    Serve,
}

/// The service of the role: each surface of `surfaces` (`[serve] surfaces`), and nothing of the others.
pub fn router(app: Arc<App>, surfaces: &[Surface]) -> Router {
    let api = surfaces.contains(&Surface::Api).then(http::api);
    http::router(app, api, pages(surfaces))
}

/// Each path of `router`, with who it answers.
pub fn marks(surfaces: &[Surface]) -> Vec<(String, RouteAccess)> {
    // Made once: a route comes with the schema of its documents, which is most of the time of `config check`.
    static API: LazyLock<Vec<(String, RouteAccess)>> =
        LazyLock::new(|| http::api().marks().to_vec());
    let api = if surfaces.contains(&Surface::Api) {
        API.as_slice()
    } else {
        &[]
    };
    [api, pages(surfaces).marks()].concat()
}

fn pages(surfaces: &[Surface]) -> Pages {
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
        web::with_api(pages)
    } else {
        pages
    }
}
