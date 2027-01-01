//! Saving and bringing back: what was written on a day once, each month anew in turn, and the small tables each night
//! (acts D, E and F). `tables` says of each table how it is saved.

#![expect(
    clippy::todo,
    unused_variables,
    reason = "the functions that the worker calls are named before they are written"
)]

use bigbrotr_core::time::Date;

use crate::upkeep::Turn;
use crate::{Error, Store};

/// Where the copies go: a folder, or an object store.
#[derive(Debug)]
pub struct Target;

/// A month of the tables of one kind, by the value of its partition: `2` is that of the profiles and lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    pub table: &'static str,
    pub partition: u32,
}

/// Saves a day of the tray that is over.
pub async fn day(store: &Store, target: &Target, day: Date) -> Result<Turn, Error> {
    todo!()
}

/// Saves PostgreSQL, the whole tables, the settings, and the running month of the others.
pub async fn state(store: &Store, target: &Target, today: Date) -> Result<Turn, Error> {
    todo!()
}

/// The months that have no good copy, and after them the oldest copies, in the order to make them.
pub async fn due(store: &Store, target: &Target, today: Date) -> Result<Vec<Month>, Error> {
    todo!()
}

/// Saves a month anew.
pub async fn month(store: &Store, target: &Target, month: Month) -> Result<Turn, Error> {
    todo!()
}

/// Mends a month of which the engine lost a part (act E); `None`: there is no target, so it says what is lost.
pub async fn mend(store: &Store, target: Option<&Target>, month: Month) -> Result<Turn, Error> {
    todo!()
}

/// Fills an empty installation with the night `to`, or with the newest one (act F).
pub async fn bring_back(store: &Store, target: &Target, to: Option<Date>) -> Result<Turn, Error> {
    todo!()
}
