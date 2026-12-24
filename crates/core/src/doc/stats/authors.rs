//! `bigbrotr.stats.authors/1`: daily, weekly and monthly active authors, exact (`active_authors`); the
//! gift-wrap keys apart (`author_dist`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AuthorsMeaning, MonthCoverage, PeriodParams};
use crate::doc::{Citation, Complete, Missing, StatsPage};

format_word!(AuthorsFormat, "bigbrotr.stats.authors/1");

/// A page of the active authors per day, week or month, and the gift-wrap keys apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorsDoc {
    pub format: AuthorsFormat,
    pub meaning: AuthorsMeaning,
    /// `day`, `week` or `month`.
    pub params: PeriodParams,
    // docs/spec/statistics.md#author-dist.
    /// The keys whose every stored event is a kind 1059 gift wrap, as of the last month end; in no item. Null with
    /// `not_measured` before the first run of that count.
    pub gift_wrap_keys: Option<u64>,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<AuthorsPerPeriod>>,
    /// One item per month of the answer, kind-less.
    pub coverage: Vec<MonthCoverage>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The keys with a stored event that is not a gift wrap and whose `created_at` is in the period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorsPerPeriod {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    /// The keys that signed an event in the period.
    #[schemars(title = "Authors")]
    pub authors: u64,
}
