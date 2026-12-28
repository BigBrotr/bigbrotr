//! The resources of `/v1` (docs/spec/api.md#resources). A handler takes its parameters, asks the query core one
//! question and gives its document: no fact and no field comes from here.

pub(crate) mod authors;
pub(crate) mod coverage;
pub(crate) mod events;
mod given;
mod index;
mod installation;
pub(crate) mod rank;
pub(crate) mod relays;
pub(crate) mod stats;

use std::time::SystemTime;

use bigbrotr_core::time::{self, Axis, End, Time};
use bigbrotr_core::unix_ms;

use super::{Document, List, Problem, Routes};

/// The answer of a handler; `?` turns an error of the query core into its problem.
type Answer<T> = Result<Document<T>, Problem>;

/// The answer of a handler whose page is a file too.
type Listed<T> = Result<List<T>, Problem>;

/// Every route of the API that this build serves.
pub fn api() -> Routes {
    let routes = index::routes(Routes::default());
    let routes = events::routes(routes);
    let routes = relays::routes(routes);
    let routes = authors::routes(routes);
    let routes = rank::routes(routes);
    let routes = coverage::routes(routes);
    let routes = stats::routes(routes);
    installation::routes(routes)
}

/// A time value on this installation's clock, in milliseconds (docs/spec/api.md#time-values).
pub(crate) fn clock(text: &str, end: End) -> Result<Time, String> {
    time::parse(text, Axis::Clock, end)
}

/// The parameter `at`: one instant.
pub(crate) fn instant(text: &str) -> Result<Time, String> {
    clock(text, End::First)
}

pub(crate) fn now_ms() -> i64 {
    unix_ms(SystemTime::now())
}
