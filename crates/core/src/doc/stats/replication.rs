//! `bigbrotr.stats.replication/1`: on how many relays the events of a month were seen holding (`replication`,
//! `replication_month`).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Against, CompareParams, MonthKindCoverage, ReplicationMeaning, share, sum};
use crate::doc::{AnswerRange, Citation, Complete, CountBy, KeptMonth, Missing, StatsPage};

use crate::doc::page::costed;
format_word!(ReplicationFormat, "bigbrotr.stats.replication/1");
costed!(ReplicationDoc: page.cost);

/// A page of the events of each month and kind by the number of relays that held them, by `count_by`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplicationDoc {
    pub format: ReplicationFormat,
    pub meaning: ReplicationMeaning,
    /// `{}` without `compare`.
    pub params: CompareParams,
    pub range: AnswerRange,
    pub count_by: CountBy,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter, and with `compare` those that they stand against, that are not recorded: provenance was
    /// off on an insert day that wrote an event of the month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<Replication>>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip` now, so a month with no item of one of them says
    /// nothing; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    /// The kinds of the filter that the question never counts, so the answer has no item of them; `[]` when none.
    pub left_out_kinds: Vec<u16>,
    /// One item per month and kind of the answer.
    pub coverage: Vec<MonthKindCoverage>,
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

/// The events of one month and kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Replication {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`: that of the cut, or with another `count_by` that
    /// of the run that counted it.
    pub as_of: String,
    /// The kind number.
    pub kind: u16,
    #[serde(flatten)]
    pub numbers: ReplicationNumbers,
    #[serde(flatten)]
    pub against: Option<Against<ReplicationThen>>,
}

/// The item of the same kind in another month.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplicationThen {
    /// `YYYY-MM`.
    pub month: String,
    /// The last insert day in the numbers of the month, `YYYY-MM-DD`.
    pub as_of: String,
    #[serde(flatten)]
    pub numbers: ReplicationNumbers,
}

/// The histogram of the relays (or content groups) per event, whole: no page cuts it. `ReplicationNumbers::of` computes
/// the other numbers from it, for every `count_by`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReplicationNumbers {
    /// The total of the histogram.
    pub events: u64,
    /// The mean number of relays of an event.
    #[schemars(title = "Relays per event, mean")]
    pub relays_mean: f64,
    /// The nearest-rank median: the fewest relays that at least half of the events reach or stay under.
    pub relays_p50: u32,
    /// The nearest-rank 90th percentile.
    pub relays_p90: u32,
    /// The events seen on one relay.
    pub one_relay: u64,
    /// `one_relay / events`.
    #[schemars(title = "Seen on one relay only")]
    pub one_relay_share: f64,
    /// By the number of relays, the fewest first.
    pub buckets: Vec<RelaysBucket>,
}

/// The events held by `relays_min` to `relays_max` relays, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelaysBucket {
    /// The fewest relays of an event of the bucket.
    pub relays_min: u32,
    /// The most relays of an event of the bucket.
    pub relays_max: u32,
    /// The events of the bucket.
    pub events: u64,
}

impl ReplicationNumbers {
    /// The numbers of a histogram, `(relays, events)`; `None` with no event.
    pub fn of(histogram: &BTreeMap<u32, u64>) -> Option<ReplicationNumbers> {
        let buckets: Vec<RelaysBucket> = histogram
            .iter()
            .filter(|(_, events)| **events > 0)
            .map(|(&relays, &events)| RelaysBucket {
                relays_min: relays,
                relays_max: relays,
                events,
            })
            .collect();
        let events = sum(&buckets.iter().map(|b| b.events).collect::<Vec<u64>>())?;
        // The fewest relays that `percent` of the events, rounded up to a whole event, do not pass.
        let nearest_rank = |percent: u128| {
            let rank = (u128::from(events) * percent).div_ceil(100);
            let mut seen = 0;
            let reaches = |b: &&RelaysBucket| {
                seen += u128::from(b.events);
                seen >= rank
            };
            buckets.iter().find(reaches).map(|b| b.relays_max)
        };
        let on_a_relay = buckets
            .iter()
            .map(|b| u64::from(b.relays_max).checked_mul(b.events))
            .collect::<Option<Vec<u64>>>()?;
        let one_relay = histogram.get(&1).copied().unwrap_or_default();
        Some(ReplicationNumbers {
            events,
            relays_mean: share(sum(&on_a_relay)?, events)?,
            relays_p50: nearest_rank(50)?,
            relays_p90: nearest_rank(90)?,
            one_relay,
            one_relay_share: share(one_relay, events)?,
            buckets,
        })
    }
}
