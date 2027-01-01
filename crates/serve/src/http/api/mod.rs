//! The resources of `/v1` (docs/spec/api.md#resources). A handler takes its parameters, asks the query core one
//! question and gives its document: no fact and no field comes from here.

pub(crate) mod coverage;
mod given;
mod index;
mod installation;
pub(crate) mod rank;

use bigbrotr_core::PubKey;
use bigbrotr_core::nip19::{AUTHOR_FORMS, Input, decode};
use bigbrotr_core::time::Date;

use crate::place;

use super::{Document, Problem, Routes};

/// The answer of a handler; `?` turns an error of the query core into its problem.
type Answer<T> = Result<Document<T>, Problem>;

/// Every route of the API that this build serves.
pub fn api() -> Routes {
    let routes = index::routes(Routes::default());
    let routes = rank::routes(routes);
    let routes = coverage::routes(routes);
    let routes = installation::routes(routes);
    place::routes(routes)
}

/// A pubkey in any form of docs/spec/api.md#conventions.
fn key(text: &str) -> Result<PubKey, String> {
    match decode(text) {
        Ok(Input::Author(key)) => Ok(key),
        // 64 hex characters are an event or a pubkey: the route says which.
        Ok(Input::Hex(id)) => Ok(PubKey(id.0)),
        Ok(Input::Event(_) | Input::Address(_)) => Err("an event, not a pubkey".to_owned()),
        Err(bad) => Err(bad.words(text, AUTHOR_FORMS)),
    }
}

/// The parameter `as_of`: an insert day `2026-12-09`, as days since 1970-01-01.
pub(crate) fn insert_day(text: &str) -> Result<u16, String> {
    let day = Date::parse_day(text).ok_or("not an insert day 2026-12-09")?;
    u16::try_from(day.days()).map_err(|_| "not a day from 1970-01-01 to 2149-06-06".to_owned())
}
