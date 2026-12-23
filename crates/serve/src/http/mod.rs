//! The HTTP surface (docs/spec/api.md): one router, and the rules that every route shares. A route is one handler that
//! asks the query core one question (`api`). The rest is here once: who asks (`caller`), the parameters (`params`), the
//! path of a relay (`relay_path`), the document and its `etag` (`document`), the errors (`problem`), the headers and the
//! log (`front`), the listener and its limits (`conn`).

mod api;
mod caller;
mod conn;
mod document;
mod front;
pub mod params;
mod problem;
mod relay_path;
mod routes;

use std::future::Future;
use std::io;
use std::sync::Arc;

use axum::Router;
use axum::middleware::from_fn;
use bigbrotr_query::{Installation, Query};
use tokio::net::TcpListener;

pub use api::api;
pub use caller::Caller;
pub use document::Document;
pub use front::Relay;
pub use params::Asked;
pub use problem::Problem;
pub use relay_path::link;
pub use routes::Routes;

/// What the handlers share, as their axum state `State<Arc<App>>`.
pub struct App {
    pub query: Arc<Query>,
    /// What the operator resources read with ClickHouse down.
    pub installation: Installation,
}

/// The surfaces as one service: the routes of the API, the pages, and the front layer around both. With no `api`, no
/// path of the API is a route, `/openapi.json` neither. The metrics, `/healthz` and `/readyz` are not here: they are on
/// the metrics port (docs/spec/deploy.md#services).
pub fn router(app: Arc<App>, api: Option<Routes>, web: Router<Arc<App>>) -> Router {
    let routes = api
        .map_or_else(Router::new, Routes::into_router)
        .merge(web)
        .method_not_allowed_fallback(async || {
            Problem::http(
                axum::http::StatusCode::METHOD_NOT_ALLOWED,
                "the route does not take this method",
            )
        })
        .route_layer(from_fn(front::template))
        .fallback(async || Problem::no_route("no route has this path"))
        .with_state(app);
    // The front layer runs before the routes match, so it can take the relay out of the path.
    Router::new()
        .fallback_service(routes)
        .layer(from_fn(front::front))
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
