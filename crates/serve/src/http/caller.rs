//! Who asks (docs/spec/api.md#access). A route that reads the record takes the `Caller` and gets the query core from it
//! alone. The check of the token is not here yet, so no layer of the role names a caller, and each such route answers
//! `401 token-required`, also on the loopback address.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use bigbrotr_query::{Budget, Query};

use super::problem::Problem;

/// Who asks, as an extractor: a handler that takes it runs only for a request that may read.
#[derive(Clone)]
pub struct Caller {
    query: Arc<Query>,
}

impl Caller {
    /// The operator, whose core reads as `reader`.
    pub fn operator(query: Arc<Query>) -> Caller {
        Caller { query }
    }

    /// The query core for this caller.
    pub fn query(&self) -> &Query {
        &self.query
    }

    /// The budget of one request of this caller (docs/spec/api.md#budget).
    pub fn budget(&self) -> Budget {
        Budget::OPERATOR
    }
}

impl<S: Sync> FromRequestParts<S> for Caller {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Caller, Problem> {
        let caller = parts.extensions.get::<Caller>().cloned();
        caller.ok_or_else(Problem::token_required)
    }
}
