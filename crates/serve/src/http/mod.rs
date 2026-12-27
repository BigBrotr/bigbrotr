//! The HTTP surface (docs/spec/api.md): one router, and the rules that every route shares. A route is one handler that
//! asks the query core one question (`api`). The rest is here once: the parameters (`params`), the path of a relay
//! (`relay_path`), the document and its `etag` (`document`), a list as a file (`list`), the errors (`problem`), who asks
//! (`caller`), from where (`client`, `origins`) and how much (`share`), the headers and the log (`front`), the listener
//! and its limits (`conn`); and what the routes and the documents are (`openapi`), with what changed in them (`changes`).

pub(crate) mod api;
mod caller;
pub mod changes;
mod client;
mod conn;
mod document;
mod front;
mod list;
mod openapi;
mod origins;
pub mod params;
mod problem;
mod relay_path;
mod routes;
mod share;

use std::future::Future;
use std::io;
use std::sync::Arc;

use axum::http::Uri;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::{Extension, Router};
use tokio::net::TcpListener;

pub use api::api;
pub(crate) use caller::Unread;
pub use caller::{App, Caller};
pub(crate) use client::Client;
pub use client::Trust;
pub(crate) use conn::Peer;
pub use document::Document;
pub(crate) use front::OwnPage;
pub use front::Relay;
pub use list::List;
pub use params::Asked;
pub use problem::Problem;
pub use relay_path::link;
pub(crate) use routes::Listed;
pub use routes::{Mounted, Pages, Routes};
pub use share::Limits;
pub(crate) use share::Open;

/// The surfaces as one service: the routes of the API, the pages, and the front layer with the access check around both.
/// With no `api`, no path of the API is a route, `/openapi.json` neither. The metrics, `/healthz` and `/readyz` are not
/// here: they are on the metrics port (docs/spec/deploy.md#services).
pub fn router(app: Arc<App>, api: Option<Routes>, web: Pages) -> Router {
    let listed = api.as_ref().map(Routes::listed).unwrap_or_default();
    let mounted = web.mounted();
    let routes = api
        .map_or_else(Router::new, Routes::into_router)
        .merge(web.into_router())
        .route_layer(from_fn(front::template))
        .fallback(nowhere)
        .layer(Extension(listed))
        .with_state(Arc::clone(&app));
    // The front layer runs before the routes match, so it can refuse a request for any path, and take the relay out of
    // the path.
    Router::new()
        .fallback_service(routes)
        .layer(from_fn_with_state((app, mounted), front::front))
}

/// A path of no route. A word in the place of a relay is a part of a host: the list finds the relays that have it.
async fn nowhere(uri: Uri) -> Problem {
    let word = uri.path().strip_prefix("/v1/relays/");
    let word = word.filter(|word| {
        let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        !word.is_empty() && word.chars().all(is_plain)
    });
    Problem::no_route("no page and no resource has this address")
        .with_fix(word.map(|word| format!("GET /v1/relays?q={word}")))
}

/// Answers on `listener` until `stop`; then no new connection, and each open one ends after its answer.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    stop: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    axum::serve(
        conn::Door::new(listener),
        router.into_make_service_with_connect_info::<conn::Peer>(),
    )
    .with_graceful_shutdown(stop)
    .await
}
