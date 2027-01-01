//! The one form of a list in an answer.

use schemars::JsonSchema;
use serde::Serialize;

use crate::page::whole;

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct List<T> {
    /// Of the whole list.
    pub total: u64,
    /// The rows that stand here.
    pub rows: Vec<T>,
    /// What to ask for as `after` to get the rows behind these; `null` at the end.
    pub next: Option<String>,
}

impl<T> List<T> {
    /// The place of its first row in the whole list, from 1. `next` ends with the number of the rows up to here; with no
    /// `next` they are the last ones.
    pub fn first(&self) -> u64 {
        let end = self
            .next
            .as_deref()
            .and_then(|next| next.rsplit('-').next()?.parse().ok());
        (end.unwrap_or(self.total) + 1).saturating_sub(whole(self.rows.len()))
    }
}
