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

use bigbrotr_core::clock;
use bigbrotr_core::time::{self, Axis, Date, End, Time};

use crate::place;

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
    let routes = installation::routes(routes);
    place::routes(routes)
}

/// A time value on this installation's clock, in milliseconds (docs/spec/api.md#time-values).
pub(crate) fn clock(text: &str, end: End) -> Result<Time, String> {
    time::parse(text, Axis::Clock, end)
}

/// The parameter `as_of`: an insert day `2026-12-09`, as days since 1970-01-01.
pub(crate) fn insert_day(text: &str) -> Result<u16, String> {
    let day = Date::parse_day(text).ok_or("not an insert day 2026-12-09")?;
    u16::try_from(day.days()).map_err(|_| "not a day from 1970-01-01 to 2149-06-06".to_owned())
}

/// The parameter `at`: one instant.
pub(crate) fn instant(text: &str) -> Result<Time, String> {
    clock(text, End::First)
}
