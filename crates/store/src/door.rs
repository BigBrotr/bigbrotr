//! The door: every row of the record passes it, to the tray first and then to its table, so a kill leaves a row too many in
//! the tray and never one too few. It knows the rule in force, and it takes out what a person removed (acts A and B).

#![expect(
    clippy::todo,
    unused_variables,
    reason = "the functions that the worker calls are named before they are written"
)]

use std::num::NonZeroU16;
use std::time::SystemTime;

use bigbrotr_core::PubKey;
use bigbrotr_core::keep::Rule;
use bigbrotr_core::time::Date;

use crate::dedupe::fallback::Key;
use crate::upkeep::Turn;
use crate::{Error, Store};

/// A row of `removal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub id: i32,
    pub what: What,
    pub asked_at: SystemTime,
    pub deletes_at: Option<SystemTime>,
    pub done_at: Option<SystemTime>,
    pub allowed_at: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Pubkey(PubKey),
    Event(Key),
    Import(NonZeroU16),
}

/// Where the record lost what it had (`not_read`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRead {
    /// `created_at`, from the first to before the second.
    pub created: (u64, u64),
    pub kinds: Vec<(u16, u16)>,
    /// The readings that say nothing of it any more: those that ended from the first to before the second.
    pub ended: (SystemTime, SystemTime),
    pub why: &'static str,
}

/// What in the tray does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Misfits {
    /// So many removals, which go on again.
    pub removals: u64,
    /// Rows that the rule in force does not keep.
    pub rule: bool,
}

/// The rule in force, with what was removed, and the `rules_version` that it is of.
pub async fn rule(store: &Store) -> Result<(Rule, i64), Error> {
    todo!()
}

/// Every removal, the oldest first; those that are taken back too.
pub async fn removals(store: &Store) -> Result<Vec<Removal>, Error> {
    todo!()
}

/// Goes on with a removal that has no `done_at` (acts A and B).
pub async fn remove(store: &Store, removal: &Removal) -> Result<Turn, Error> {
    todo!()
}

/// Asks the tray what does not fit `rule`. A removal that has something there loses its `done_at`.
pub async fn misfits(store: &Store, rule: &Rule) -> Result<Misfits, Error> {
    todo!()
}

/// The days of the tray that are over, the oldest first: no insert can write there any more.
pub async fn days(store: &Store) -> Result<Vec<Date>, Error> {
    todo!()
}

/// Drops a day of the tray; `false` while something can still need it: a number that was taken before the end of the day is
/// open, or a removal deletes its events.
pub async fn drop_day(store: &Store, day: Date) -> Result<bool, Error> {
    todo!()
}

/// Writes that the record lost something, so history reads there again. Twice the same is one.
pub async fn not_read(store: &Store, lost: &[NotRead]) -> Result<(), Error> {
    todo!()
}
