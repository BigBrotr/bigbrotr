//! `bigbrotr.stats.delay/1`: how long after `created_at` events first arrive live, by kind, kind 1059 left out, with
//! the late first live arrivals by class (`delay_first`, docs/spec/statistics.md#delay-first).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DelayMeaning, NoParams, sum};
use crate::doc::{AnswerRange, Citation, Complete, Missing, RuleError, StatsPage};

use crate::doc::page::costed;
format_word!(StatsDelayFormat, "bigbrotr.stats.delay/1");
costed!(StatsDelayDoc: page.cost);

/// A page of the delay of the first live arrival, one item per month and kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsDelayDoc {
    pub format: StatsDelayFormat,
    pub meaning: DelayMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    // docs/spec/api.md#res-stats, "An empty answer".
    /// Null, with its word, when an empty list would read as "none exist" and it is not known.
    pub items: Option<Vec<Delay>>,
    /// The kinds of the filter that `[collect.kinds]` stores at `skip` now, so a month with no item of one of them says
    /// nothing; `[]` when none.
    pub skipped_kinds: Vec<u16>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The delays of one month and kind, with the histogram whole: no page cuts it. `Delay::of` computes the other numbers
/// from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Delay {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    pub kind: u16,
    /// Every published event of the month and kind, with a live arrival or not.
    pub events: u64,
    /// Those with a live arrival: the total of the histogram.
    pub events_live: u64,
    /// The first UTC day of the month, or after it, on which an event of any kind arrived here live, `YYYY-MM-DD`; null when
    /// none did. Later than the first of the month, this installation did not hear the whole month: most of what came live of
    /// it came late, so the histogram does not say how fast its events arrive.
    pub live_from: Option<String>,
    /// The bucket that holds the nearest-rank median; null with no live arrival, and in a month that live did not hear from
    /// its first day.
    pub p50_s: Option<DelayBounds>,
    /// The bucket that holds the nearest-rank 95th percentile; null as `p50_s`.
    pub p95_s: Option<DelayBounds>,
    /// The shortest delay first, then by class.
    pub buckets: Vec<DelayBucket>,
}

/// The bounds of a bucket as given; `DelayBounds::try_from` checks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DelayBoundsFields {
    /// `from_s ≤ delay < to_s`, in whole seconds; null with `to_s` 0 for the arrivals before `created_at`.
    pub from_s: Option<u64>,
    /// The end of the bucket in seconds, not included.
    #[schemars(title = "Delay below")]
    pub to_s: u64,
}

/// A log2 bucket of the delay: the column `b` of `delay_first`. `b = -1` is `from_s` null and `to_s` 0; `b = 0`, the
/// same second, is 0 to 1; `b = i` is 2^(i-1) to 2^i. A bucket with other bounds is never built and never read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "DelayBoundsFields", into = "DelayBoundsFields")]
pub struct DelayBounds(DelayBoundsFields);

impl DelayBounds {
    /// The bucket of a value of the column `b`; `None` for one that no delay has.
    pub fn of(b: i8) -> Option<DelayBounds> {
        let (from_s, to_s) = match u32::try_from(b) {
            Err(_) if b == -1 => (None, 0),
            Err(_) => return None,
            Ok(0) => (Some(0), 1),
            Ok(i) => (Some(1_u64.checked_shl(i - 1)?), 1_u64.checked_shl(i)?),
        };
        Some(DelayBounds(DelayBoundsFields { from_s, to_s }))
    }

    /// The start of the bucket in seconds, included; `None` before `created_at`.
    pub fn from_s(self) -> Option<u64> {
        self.0.from_s
    }

    /// The end of the bucket in seconds, excluded.
    pub fn to_s(self) -> u64 {
        self.0.to_s
    }
}

impl From<DelayBounds> for DelayBoundsFields {
    fn from(bounds: DelayBounds) -> DelayBoundsFields {
        bounds.0
    }
}

impl TryFrom<DelayBoundsFields> for DelayBounds {
    type Error = RuleError;

    fn try_from(b: DelayBoundsFields) -> Result<DelayBounds, RuleError> {
        let is_bucket = match b.from_s {
            None => b.to_s == 0,
            Some(0) => b.to_s == 1,
            Some(from) => from.is_power_of_two() && from.checked_mul(2) == Some(b.to_s),
        };
        if !is_bucket {
            return Err(RuleError(
                "delay: a bucket is null to 0, 0 to 1, or 2^(i-1) to 2^i seconds",
            ));
        }
        Ok(DelayBounds(b))
    }
}

/// The events of one bucket and class.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DelayBucket {
    #[serde(flatten)]
    pub bounds: DelayBounds,
    pub late: Late,
    /// The events of the bucket.
    pub events: u64,
}

impl Delay {
    /// The item of a month (`YYYY-MM`) and kind from its `events`, from its histogram, the events with a live arrival by the
    /// column `b` and the class, and from `live_from`; `None` for a value of `b` that no delay has.
    pub fn of(
        month: String,
        kind: u16,
        events: u64,
        histogram: &BTreeMap<(i8, Late), u64>,
        live_from: Option<String>,
    ) -> Option<Delay> {
        let mut buckets = Vec::new();
        for ((b, late), events) in histogram.iter().filter(|(_, events)| **events > 0) {
            buckets.push(DelayBucket {
                bounds: DelayBounds::of(*b)?,
                late: *late,
                events: *events,
            });
        }
        let events_live = sum(&buckets.iter().map(|b| b.events).collect::<Vec<u64>>())?;
        let is_whole = live_from
            .as_deref()
            .and_then(|day| day.strip_prefix(&*month))
            == Some("-01");
        let nearest_rank = |percent: u128| {
            let rank = (u128::from(events_live) * percent).div_ceil(100);
            let mut seen = 0;
            let reaches = |b: &&DelayBucket| {
                seen += u128::from(b.events);
                seen >= rank
            };
            let of = buckets.iter().find(reaches).filter(|_| is_whole);
            of.map(|b| b.bounds)
        };
        Some(Delay {
            month,
            kind,
            events,
            events_live,
            live_from,
            p50_s: nearest_rank(50),
            p95_s: nearest_rank(95),
            buckets,
        })
    }
}

// docs/spec/statistics.md#delay-first.
/// The class of a first live arrival: `no` under 1 h (start value); a late one is `sync` (the address of the first live
/// arrival delivered at least 20 late first live arrivals in the same UTC minute), `backdated` (a history session of
/// another address covered `created_at` and ended before the event's insert day), or `unclassified`. A closed list.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Late {
    No,
    Unclassified,
    Sync,
    Backdated,
}
