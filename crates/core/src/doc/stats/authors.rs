//! `bigbrotr.stats.authors/1`: daily, weekly and monthly active authors, exact (`active_authors`); the
//! one-time keys apart (`author_dist`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Against, AuthorsMeaning, MonthCoverage, PeriodParams};
use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage};

use crate::doc::page::costed;
format_word!(AuthorsFormat, "bigbrotr.stats.authors/1");
costed!(AuthorsDoc: page.cost);

/// A page of the active authors per day, week or month, and the one-time keys apart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorsDoc {
    pub format: AuthorsFormat,
    pub meaning: AuthorsMeaning,
    /// `day`, `week` or `month`.
    pub params: PeriodParams,
    pub range: AnswerRange,
    // docs/spec/statistics.md#author-dist.
    /// The keys whose every stored event is of a kind that a fresh key signs (445, 1059), as of the last month end; in
    /// no item. Null with `not_yet` before the first run of that count.
    pub one_time_keys: Option<u64>,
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

/// The keys with a stored event of another kind than those and whose `created_at` is in the period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorsPerPeriod {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    /// The keys that signed an event in the period.
    #[schemars(title = "Authors")]
    pub authors: u64,
    /// Those with an event on two or more days of the month, as of the last month end (`author_cohort`): many keys of a
    /// month never write again. Null for a day, for a week and for a month that has not ended by then.
    pub two_days: Option<u64>,
    #[serde(flatten)]
    pub against: Option<Against<AuthorsThen>>,
}

/// The item of another period.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorsThen {
    /// The first day of the period, `YYYY-MM-DD`.
    pub start: String,
    /// The keys that signed an event in the period.
    pub authors: u64,
    /// Those with an event on two or more days of the month; null as in an item.
    pub two_days: Option<u64>,
}
