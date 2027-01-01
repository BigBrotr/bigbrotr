//! The resources of `/v1` (docs/spec/api.md#resources). A handler takes its parameters, asks the query core one
//! question and gives its document: no fact and no field comes from here.

mod index;
mod installation;

use crate::place;

use super::{Document, Problem, Routes};

/// The answer of a handler; `?` turns an error of the query core into its problem.
type Answer<T> = Result<Document<T>, Problem>;

/// Every route of the API that this build serves.
pub fn api() -> Routes {
    let routes = index::routes(Routes::default());
    let routes = installation::routes(routes);
    place::routes(routes)
}
