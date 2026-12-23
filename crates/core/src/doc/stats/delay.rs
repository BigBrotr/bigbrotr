//! `bigbrotr.stats.delay/1`: how long after `created_at` events first arrive live, by kind, kind 1059 left out, with
//! the late first live arrivals by class (`delay_first`, docs/spec/statistics.md#delay-first).

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{DelayMeaning, NoParams};
use crate::doc::{Citation, Complete, Missing, RuleError, StatsPage};

format_word!(StatsDelayFormat, "bigbrotr.stats.delay/1");

/// A page of the first live arrivals per month, kind, delay bucket and class.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatsDelayDoc {
    pub format: StatsDelayFormat,
    pub meaning: DelayMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub items: Vec<DelayBucket>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The events of one bucket as given; `DelayBucket::try_from` checks the bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DelayFields {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    pub kind: u16,
    /// `from_s ≤ delay < to_s`, in whole seconds; null with `to_s` 0 for the arrivals before `created_at`.
    pub from_s: Option<u64>,
    /// The end of the bucket in seconds, not included; null for the last one, which has no end.
    #[schemars(title = "Delay below")]
    pub to_s: u64,
    pub late: Late,
    /// The events of the bucket.
    pub events: u64,
}

/// The events of one month and kind whose first live arrival came a delay of one log2 bucket after `created_at`, by
/// class: the column `b` of `delay_first`. `b = -1` is `from_s` null and `to_s` 0; `b = 0`, the same second, is 0 to
/// 1; `b = i` is 2^(i-1) to 2^i. A bucket with other bounds is never built and never read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "DelayFields", into = "DelayFields")]
pub struct DelayBucket(DelayFields);

impl Deref for DelayBucket {
    type Target = DelayFields;

    fn deref(&self) -> &DelayFields {
        &self.0
    }
}

impl From<DelayBucket> for DelayFields {
    fn from(b: DelayBucket) -> DelayFields {
        b.0
    }
}

impl TryFrom<DelayFields> for DelayBucket {
    type Error = RuleError;

    fn try_from(b: DelayFields) -> Result<DelayBucket, RuleError> {
        let bucket = match b.from_s {
            None => b.to_s == 0,
            Some(0) => b.to_s == 1,
            Some(from) => from.is_power_of_two() && from.checked_mul(2) == Some(b.to_s),
        };
        if !bucket {
            return Err(RuleError(
                "delay: a bucket is null to 0, 0 to 1, or 2^(i-1) to 2^i seconds",
            ));
        }
        Ok(DelayBucket(b))
    }
}

// docs/spec/statistics.md#delay-first.
/// The class of a first live arrival: `no` under 1 h (start value); a late one is `sync` (the relay of the first live
/// arrival delivered at least 20 late first live arrivals in the same UTC minute), `backdated` (a history session of
/// another relay covered `created_at` and ended before the event's insert day), or `unclassified`. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Late {
    No,
    Unclassified,
    Sync,
    Backdated,
}
