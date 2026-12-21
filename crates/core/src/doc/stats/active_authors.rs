//! `bigbrotr.stats.active_authors/1`: daily, weekly and monthly active authors, exact (`active_authors`); the
//! gift-wrap keys apart (`author_kind`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MonthCoverage, Period};
use crate::doc::{Answer, Page};

format_word!(ActiveAuthorsFormat, "bigbrotr.stats.active_authors/1");

/// A page of the active authors per day, week or month, and the gift-wrap keys apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveAuthorsDoc {
    pub format: ActiveAuthorsFormat,
    pub items: Vec<ActiveAuthors>,
    /// The keys whose every stored event is a kind 1059 gift wrap, as of the cut; in no item.
    pub gift_wrap_keys: u64,
    /// One item per month of the answer, kind-less.
    pub coverage: Vec<MonthCoverage>,
    #[serde(flatten)]
    pub answer: Answer,
    #[serde(flatten)]
    pub page: Page,
}

/// The keys with a stored event that is not a gift wrap and whose `created_at` is in the period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActiveAuthors {
    pub period: Period,
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    pub authors: u64,
}
