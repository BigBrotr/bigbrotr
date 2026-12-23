//! The routes of the API. A handler carries its method and its path once, in its `utoipa` annotation: the router and
//! the OpenAPI document (docs/spec/api.md#openapi) read the same words, so no route is served without its description.

use std::sync::Arc;

use axum::Router;
use axum::handler::Handler;
use axum::routing::{MethodFilter, MethodRouter, get, on};
use utoipa::openapi::path::{HttpMethod, Paths};
use utoipa::openapi::{InfoBuilder, OpenApi};

use super::App;
use super::document::Document;

/// The routes of `/v1` and their description.
#[derive(Default)]
pub struct Routes {
    router: Router<Arc<App>>,
    paths: Paths,
}

impl Routes {
    /// Serves `handler`, a resource of every caller, at the path and the method of its annotation:
    /// `public(__path_event, event)` for a handler `event` under `#[utoipa::path(get, path = "/v1/events/{id}")]`.
    #[must_use]
    pub fn public<P, H, T>(self, path: P, handler: H) -> Routes
    where
        P: utoipa::Path,
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        self.mount(path, handler)
    }

    /// Serves `handler`, an operator resource (docs/spec/api.md#access).
    #[must_use]
    pub fn ops<P, H, T>(self, path: P, handler: H) -> Routes
    where
        P: utoipa::Path,
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        self.mount(path, handler)
    }

    fn mount<P, H, T>(mut self, _: P, handler: H) -> Routes
    where
        P: utoipa::Path,
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        let route = P::methods()
            .iter()
            .fold(MethodRouter::new(), |route, method| {
                route.merge(on(filter(method), handler.clone()))
            });
        self.router = self.router.route(&P::path(), route);
        self.paths
            .add_path_operation(P::path(), P::methods(), P::operation());
        self
    }

    /// The router of the routes, and `/openapi.json` with what they say of themselves.
    pub(super) fn into_router(self) -> Router<Arc<App>> {
        let info = InfoBuilder::new()
            .title("BigBrotr")
            .version(env!("CARGO_PKG_VERSION"))
            .build();
        let document = OpenApi::new(info, self.paths);
        self.router
            .route("/openapi.json", get(|| async move { Document(document) }))
    }
}

fn filter(method: &HttpMethod) -> MethodFilter {
    match method {
        HttpMethod::Get => MethodFilter::GET,
        HttpMethod::Put => MethodFilter::PUT,
        HttpMethod::Post => MethodFilter::POST,
        HttpMethod::Delete => MethodFilter::DELETE,
        HttpMethod::Options => MethodFilter::OPTIONS,
        HttpMethod::Head => MethodFilter::HEAD,
        HttpMethod::Patch => MethodFilter::PATCH,
        HttpMethod::Trace => MethodFilter::TRACE,
    }
}
