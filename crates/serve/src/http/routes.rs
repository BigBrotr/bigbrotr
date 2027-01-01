//! The routes, each marked `public` or `ops` where it is mounted (docs/spec/api.md#access): there is no way to mount one
//! without its mark. A handler of the API carries its method and its path once, in its `utoipa` annotation: the router
//! and the OpenAPI document (docs/spec/api.md#openapi) read the same words, so no route is served without its
//! description.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::handler::Handler;
use axum::http::StatusCode;
use axum::middleware::from_fn;
use axum::routing::{MethodFilter, MethodRouter, get, on, post};
use bigbrotr_core::doc::{IndexRoute, RouteAccess};
use serde_json::Value;
use utoipa::openapi::RefOr;
use utoipa::openapi::path::{HttpMethod, Paths};

use super::caller::{App, Unread, ops_only};
use super::document::Text;
use super::openapi;
use super::problem::Problem;
use crate::place::events::{Events, by_filter};
use crate::place::{self, Served};

/// The pages of the web interface. A page is `ops` exactly when the route of its document is.
#[derive(Default)]
pub struct Pages {
    marks: Vec<(String, RouteAccess)>,
    public: Router<Arc<App>>,
    ops: Router<Arc<App>>,
}

impl Pages {
    /// A page that every caller reads; in `private` mode a caller has a token.
    #[must_use]
    pub fn public(mut self, path: &str, page: MethodRouter<Arc<App>>) -> Pages {
        self.marks.push((path.to_owned(), RouteAccess::Public));
        self.public = self.public.route(path, page);
        self
    }

    /// A page of the operator view: only for a token with the scope `ops`.
    #[must_use]
    pub fn ops(mut self, path: &str, page: MethodRouter<Arc<App>>) -> Pages {
        self.marks.push((path.to_owned(), RouteAccess::Ops));
        self.ops = self.ops.route(path, page);
        self
    }

    pub fn mounted(&self) -> Mounted {
        Mounted(self.marks.iter().map(|(path, _)| path.clone()).collect())
    }

    /// Each path that is mounted, with its mark, in the order of the mounts.
    pub fn marks(&self) -> &[(String, RouteAccess)] {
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
    listed: Vec<IndexRoute>,
    /// The schema of the answer of each place, by its name.
    answers: BTreeMap<&'static str, Value>,
}

/// The routes of `/v1` as its index lists them, in each request; none without the surface `api`.
#[derive(Clone, Default)]
pub(crate) struct Listed(pub(crate) Arc<[IndexRoute]>);

/// The paths of the pages as the router has them: `/relays/{relay}`.
#[derive(Clone, Debug, Default)]
pub struct Mounted(Arc<[String]>);

impl Mounted {
    pub fn has(&self, path: &str) -> bool {
        self.0.iter().any(|mounted| mounted == path)
    }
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
        self.mount(path, handler, RouteAccess::Public)
    }

    /// Serves `handler`, an operator resource, to a token with the scope `ops`.
    #[must_use]
    pub fn ops<P, H, T>(self, path: P, handler: H) -> Routes
    where
        P: utoipa::Path,
        H: Handler<T, Arc<App>>,
        T: 'static,
    {
        self.mount(path, handler, RouteAccess::Ops)
    }

    /// The data of the place `P`, at its address behind `/v1`.
    #[must_use]
    pub(crate) fn place<P: Served>(mut self) -> Routes {
        let path = format!("/v1{}", P::DATA);
        let access = RouteAccess::Public;
        self.mounted = self.mounted.public(&path, get(place::answer_data::<P>));
        // `{*url}`, the rest of an address, is one name for a reader
        let path = path.replace("{*", "{");
        if let Some((marked, _)) = self.mounted.marks.last_mut() {
            path.clone_into(marked);
        }
        self.listed.push(IndexRoute {
            method: "GET".to_owned(),
            path: path.clone(),
            document: P::NAME.to_owned(),
            access,
        });
        let operation = openapi::placed(openapi::place::<P>(), &HttpMethod::Get, &path, access);
        self.paths
            .add_path_operation(path, vec![HttpMethod::Get], operation);
        self.answers.insert(P::NAME, place::schema::<P>());
        self
    }

    /// The events by a whole filter, which the body of the request has.
    #[must_use]
    pub(crate) fn asked_by_filter(mut self) -> Routes {
        let path = format!("/v1{}", Events::PATH);
        let access = RouteAccess::Public;
        self.mounted = self.mounted.public(&path, post(by_filter));
        self.listed.push(IndexRoute {
            method: "POST".to_owned(),
            path: path.clone(),
            document: Events::NAME.to_owned(),
            access,
        });
        let operation = openapi::by_filter(openapi::place::<Events>());
        let operation = openapi::placed(operation, &HttpMethod::Post, &path, access);
        self.paths
            .add_path_operation(path, vec![HttpMethod::Post], operation);
        self
    }

    /// `Pages::marks`, of the API.
    pub fn marks(&self) -> &[(String, RouteAccess)] {
        self.mounted.marks()
    }

    fn mount<P, H, T>(mut self, _: P, handler: H, access: RouteAccess) -> Routes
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
        self.mounted = match access {
            RouteAccess::Public => self.mounted.public(&P::path(), route),
            RouteAccess::Ops => self.mounted.ops(&P::path(), route),
        };
        let methods = P::methods();
        let operation = match methods.first() {
            Some(method) => openapi::placed(P::operation(), method, &P::path(), access),
            None => P::operation(),
        };
        // the description of the answer is the name of its document, from the type that the handler returns; of two, the
        // first is the one of a request without parameters
        let document = match operation.responses.responses.get("200") {
            Some(RefOr::T(answer)) => {
                let names = answer.description.split(" or ");
                names.take(1).collect()
            }
            _ => String::new(),
        };
        self.listed.extend(methods.iter().map(|m| IndexRoute {
            method: name(m).to_owned(),
            path: P::path(),
            document: document.clone(),
            access,
        }));
        self.paths.add_path_operation(P::path(), methods, operation);
        self
    }

    /// The routes by path, for the index and for the pages that name them.
    pub(super) fn listed(&self) -> Listed {
        let mut listed = self.listed.clone();
        listed.sort_by(|a, b| a.path.cmp(&b.path));
        Listed(listed.into())
    }

    /// What `/openapi.json` serves.
    pub fn openapi(self) -> String {
        openapi::text(self.paths, self.answers)
    }

    /// The router of the routes, and `/openapi.json` with what they say of themselves.
    pub(super) fn into_router(self) -> Router<Arc<App>> {
        let text: Arc<str> = openapi::text(self.paths, self.answers).into();
        self.mounted
            .public("/openapi.json", get(async |_: Unread| Text(text)))
            .into_router()
    }
}

/// The name of `method` on the wire.
pub(super) fn name(method: &HttpMethod) -> &'static str {
    match method {
        HttpMethod::Get => "GET",
        HttpMethod::Put => "PUT",
        HttpMethod::Post => "POST",
        HttpMethod::Delete => "DELETE",
        HttpMethod::Options => "OPTIONS",
        HttpMethod::Head => "HEAD",
        HttpMethod::Patch => "PATCH",
        HttpMethod::Trace => "TRACE",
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
