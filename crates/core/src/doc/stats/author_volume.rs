//! `bigbrotr.stats.author_volume/1`: how many authors signed an event of a kind, a NIP or a family in a month, and how
//! the events are spread over them (`author_volume_month`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Against, AuthorVolumeMeaning, By, Compare, KindGroup, MonthCoverage, share};
use crate::doc::{AnswerRange, Citation, Complete, KeptMonth, Missing, StatsPage};

use crate::doc::page::costed;
format_word!(AuthorVolumeFormat, "bigbrotr.stats.author_volume/1");
costed!(AuthorVolumeDoc: page.cost);

/// A page of the authors of each month and group of kinds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorVolumeDoc {
    pub format: AuthorVolumeFormat,
    pub meaning: AuthorVolumeMeaning,
    pub params: ByParams,
    pub range: AnswerRange,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<AuthorVolume>>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip` now, so a month with no item of one of them says
    /// nothing; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    /// The kinds of the filter that the question never counts, so the answer has no item of them; `[]` when none.
    pub left_out_kinds: Vec<u16>,
    /// One item per month of the answer, kind-less.
    pub coverage: Vec<MonthCoverage>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    // docs/spec/statistics.md#month-kept.
    /// The months of the answer that a removal of their source kept as they were; `[]` when none.
    pub kept: Vec<KeptMonth>,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// `params` of a question with the read parameter `by`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ByParams {
    pub by: By,
    /// Absent when no comparison was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Compare")]
    pub compare: Option<Compare>,
}

/// The authors of the group in one month: an author counts once in it, so a sum over groups counts a person twice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorVolume {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    #[serde(flatten)]
    pub group: KindGroup,
    #[serde(flatten)]
    pub numbers: AuthorVolumeNumbers,
    #[serde(flatten)]
    pub against: Option<Against<AuthorVolumeThen>>,
}

/// The item of the same group in another month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorVolumeThen {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the run that counted it.
    pub as_of: String,
    #[serde(flatten)]
    pub numbers: AuthorVolumeNumbers,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuthorVolumeNumbers {
    /// The authors with an event of the group in the month.
    #[schemars(title = "Authors")]
    pub authors: u64,
    /// Their events of the group.
    pub events: u64,
    /// Of the authors, those whose every event of the month is in the group.
    pub in_no_other: u64,
    /// The share of the events that the 10 authors with the most of them signed; 1 when the group has no more authors.
    pub top10_share: f64,
    /// The same of the 100 authors with the most events.
    pub top100_share: f64,
    /// The same of the 1,000 authors with the most events.
    pub top1000_share: f64,
    /// The authors by how many events of the group they signed, the fewest first.
    pub buckets: Vec<VolumeBucket>,
}

/// The authors with `events_min` to `events_max` events of the group, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VolumeBucket {
    /// The fewest events of an author of the bucket.
    pub events_min: u64,
    /// The most events of an author of the bucket.
    pub events_max: u64,
    /// The authors of the bucket.
    pub authors: u64,
    /// Their events of the group.
    pub events: u64,
}

impl VolumeBucket {
    /// The bucket of the column `b` of the table: `2^(b-1)` to `2^b - 1` events. `None` for 0, which is every author.
    pub fn of(b: u8, authors: u64, events: u64) -> Option<VolumeBucket> {
        let events_min = 1_u64.checked_shl(u32::from(b.checked_sub(1)?))?;
        Some(VolumeBucket {
            events_min,
            events_max: events_min - 1 + events_min,
            authors,
            events,
        })
    }
}

/// The parts of the events that the most active authors signed: `top` has the events of each, the most first.
pub fn top_shares(top: &[u64], events: u64) -> Option<[f64; 3]> {
    let of = |n: usize| {
        let signed: u128 = top.iter().take(n).map(|e| u128::from(*e)).sum();
        share(u64::try_from(signed).ok()?, events)
    };
    Some([of(10)?, of(100)?, of(1_000)?])
}
