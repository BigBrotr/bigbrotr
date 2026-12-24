//! The routes, each marked `public` or `ops` where it is mounted (docs/spec/api.md#access): there is no way to mount one
//! without its mark. A handler of the API carries its method and its path once, in its `utoipa` annotation: the router
//! and the OpenAPI document (docs/spec/api.md#openapi) read the same words, so no route is served without its
//! description.

use std::sync::Arc;

use axum::Router;
use axum::handler::Handler;
use axum::http::StatusCode;
use axum::middleware::from_fn;
use axum::routing::{MethodFilter, MethodRouter, get, on};
use utoipa::openapi::path::{HttpMethod, Paths};
use utoipa::openapi::{InfoBuilder, OpenApi};

use super::caller::{App, ops_only};
use super::document::Document;
use super::problem::Problem;

/// Who a route answers, besides the check of the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Every caller.
    Public,
    /// A token with the scope `ops`.
    Ops,
}

/// The pages of the web interface. A page is `ops` exactly when the route of its document is.
#[derive(Default)]
pub struct Pages {
    marks: Vec<(String, Mark)>,
    public: Router<Arc<App>>,
    ops: Router<Arc<App>>,
}

impl Pages {
    /// A page that every caller reads; in `private` mode a caller has a token.
    #[must_use]
    pub fn public(mut self, path: &str, page: MethodRouter<Arc<App>>) -> Pages {
        self.marks.push((path.to_owned(), Mark::Public));
        self.public = self.public.route(path, page);
        self
    }

    /// A page of the operator view: only for a token with the scope `ops`.
    #[must_use]
    pub fn ops(mut self, path: &str, page: MethodRouter<Arc<App>>) -> Pages {
        self.marks.push((path.to_owned(), Mark::Ops));
        self.ops = self.ops.route(path, page);
        self
    }

    /// Each path that is mounted, with its mark, in the order of the mounts.
    pub fn marks(&self) -> &[(String, Mark)] {
        &self.marks
    }

    /// The routes, each behind its mark, also for a method that it does not take.
    pub(super) fn into_router(self) -> Router<Arc<App>> {
        let refused = async || {
            Problem::http(
                StatusCode::METHOD_NOT_ALLOWED,
                "the route does not take this method",
            )
        };
        let ops = self.ops.method_not_allowed_fallback(refused);
        self.public
            .method_not_allowed_fallback(refused)
            .merge(ops.layer(from_fn(ops_only)))
    }
}

/// The routes of `/v1` and their description.
#[derive(Default)]
pub struct Routes {
    mounted: Pages,
    paths: Paths,
}

impl Routes {
    /// Serves `handler` to every caller, at the path and the method of its annotation: `public(__path_event, event)`
    /// for a handler `event` under `#[utoipa::path(get, path = "/v1/events/{id}")]`.
    #[must_use]
    pub fn public<P, H, T>(self, path: P, handler: H) -> Routes
    where
        P: utoipa::Path,
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        self.mount(path, handler, Pages::public)
    }

    /// Serves `handler`, an operator resource, to a token with the scope `ops`.
    #[must_use]
    pub fn ops<P, H, T>(self, path: P, handler: H) -> Routes
    where
        P: utoipa::Path,
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        self.mount(path, handler, Pages::ops)
    }

    /// `Pages::marks`, of the API.
    pub fn marks(&self) -> &[(String, Mark)] {
        self.mounted.marks()
    }

    fn mount<P, H, T>(
        mut self,
        _: P,
        handler: H,
        marked: fn(Pages, &str, MethodRouter<Arc<App>>) -> Pages,
    ) -> Routes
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
        self.mounted = marked(self.mounted, &P::path(), route);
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
        self.mounted
            .public("/openapi.json", get(|| async move { Document(document) }))
            .into_router()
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
