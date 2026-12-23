//! The access check (docs/spec/api.md#access). The front layer turns each request into its caller before any route
//! matches, and a handler that reads takes the `Caller`: the query core as the ClickHouse user of this caller, which
//! gives a secret relay path to an `ops` token alone.

use std::sync::Arc;

use axum::extract::{FromRequestParts, Request};
use axum::http::HeaderMap;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::CallerLimits;
use bigbrotr_query::{Budget, Installation, Query, meta};

use super::problem::Problem;
use crate::access::{Access, Holder};
use crate::tokens::Scope;
use crate::web::{self, Reader};

/// The most that one request reads (docs/spec/api.md#budget).
#[derive(Clone, Copy, Debug)]
pub struct Budgets {
    /// For a caller with a token.
    pub token: Budget,
    pub anonymous: Budget,
}

/// The state of the surfaces: who may ask, and a query core for each class of caller. It gives no core by itself; a
/// handler gets one from its `Caller`.
pub struct App {
    pub access: Access,
    /// As `reader`, with the relay paths as they are.
    ops: Arc<Query>,
    /// As `reader`, without the secret relay paths.
    read: Arc<Query>,
    /// As `reader_public`; `None` in `private` mode, in which nobody asks without a token.
    anonymous: Option<Arc<Query>>,
    /// What this serve is and runs with, for the resources about the installation.
    pub installation: Installation,
    pub budgets: Budgets,
}

impl App {
    /// `private` mode. `operator` reads as `reader`.
    pub fn private(access: Access, operator: Query, installation: Installation) -> App {
        App {
            access,
            installation,
            read: Arc::new(operator.hiding_paths()),
            ops: Arc::new(operator),
            anonymous: None,
            budgets: Budgets {
                token: Budget::OPERATOR,
                anonymous: Budget::ANONYMOUS,
            },
        }
    }

    /// `public` mode. `anonymous` reads as `reader_public`, the user of every request without a token.
    pub fn public(
        access: Access,
        operator: Query,
        anonymous: Query,
        installation: Installation,
    ) -> App {
        App {
            anonymous: Some(Arc::new(anonymous.anonymous())),
            ..App::private(access, operator, installation)
        }
    }

    /// The caller of a request for the raw `path`, at `now_s`. `None`: a request without a token in `private` mode, for
    /// one of the few files that everybody gets.
    pub(super) fn admit(
        &self,
        headers: &HeaderMap,
        path: &str,
        now_s: u64,
    ) -> Result<Option<Caller>, Problem> {
        let public = self.anonymous.is_some();
        let caller = match (self.access.holder(headers, now_s)?, &self.anonymous) {
            (Some(holder), _) => {
                let ops = holder.scope == Scope::Ops;
                Caller {
                    holder: Some(holder),
                    query: Arc::clone(if ops { &self.ops } else { &self.read }),
                    reader: Reader::Token { public, ops },
                    budget: self.budgets.token,
                }
            }
            (None, Some(query)) => Caller {
                holder: None,
                query: Arc::clone(query),
                reader: Reader::Visitor,
                budget: self.budgets.anonymous,
            },
            (None, None) if web::is_open(path) => return Ok(None),
            (None, None) => return Err(Problem::token_required()),
        };
        Ok(Some(caller))
    }

    /// The reader of a page for a request that has no caller.
    pub(super) fn nobody(&self) -> Reader {
        if self.anonymous.is_some() {
            Reader::Visitor
        } else {
            Reader::Stranger
        }
    }
}

/// Who asks, as an extractor: a handler that takes it runs only for a request that may read. In `private` mode that is
/// one with a token.
#[derive(Clone)]
pub struct Caller {
    /// `None`: an anonymous request in `public` mode.
    holder: Option<Holder>,
    query: Arc<Query>,
    reader: Reader,
    budget: Budget,
}

impl Caller {
    /// The query core for this caller: its ClickHouse user, and the form in which it gets the relay paths.
    pub fn query(&self) -> &Query {
        &self.query
    }

    /// The budget of one request of this caller (docs/spec/api.md#budget).
    pub fn budget(&self) -> Budget {
        self.budget
    }

    /// The limits that the documents of this caller name; a token has no limit of requests at once.
    pub fn limits(&self) -> CallerLimits {
        let per_minute = self.holder.as_ref().and_then(|h| h.rows_per_minute);
        meta::limits(self.budget(), per_minute, None)
    }

    /// The reader of a page for this caller.
    pub fn reader(&self) -> Reader {
        self.reader
    }

    pub(crate) fn has_token(&self) -> bool {
        self.holder.is_some()
    }

    /// Whether the token opens the operator resources.
    pub fn is_ops(&self) -> bool {
        self.holder.as_ref().is_some_and(|h| h.scope == Scope::Ops)
    }

    /// The name of the token, for the log.
    pub(super) fn name(&self) -> Option<&str> {
        self.holder.as_ref().map(|h| h.name.as_str())
    }
}

impl<S: Sync> FromRequestParts<S> for Caller {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Caller, Problem> {
        let caller = parts.extensions.get::<Caller>().cloned();
        caller.ok_or_else(Problem::token_required)
    }
}

/// Around every route that is marked `ops`: a token with that scope, or the problem that says what is missing.
pub(super) async fn ops_only(
    caller: Result<Caller, Problem>,
    request: Request,
    next: Next,
) -> Response {
    match caller {
        Ok(caller) if caller.is_ops() => next.run(request).await,
        Ok(caller) if caller.has_token() => Problem::token_scope().into_response(),
        Ok(_) => Problem::token_required().into_response(),
        Err(problem) => problem.into_response(),
    }
}
