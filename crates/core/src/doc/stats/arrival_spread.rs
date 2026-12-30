//! `bigbrotr.stats.arrival_spread/1`: for one event, the time between its first and its last local live arrival on
//! distinct relays, per month, kind and band of k (`arrival_spread`, docs/spec/statistics.md#arrival-spread).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Deref;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::{ArrivalSpreadMeaning, NoParams, sum};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, Missing, RuleError, StatsPage};

format_word!(ArrivalSpreadFormat, "bigbrotr.stats.arrival_spread/1");
costed!(ArrivalSpreadDoc: page.cost);

/// A page of the arrival spread per month, kind and band of k: the histogram, with the buckets of its nearest-rank p50
/// and p95 and its largest one. Two bands are never pooled: the spread grows with k.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArrivalSpreadDoc {
    pub format: ArrivalSpreadFormat,
    pub meaning: ArrivalSpreadMeaning,
    /// The question has no read parameter: `{}`.
    pub params: NoParams,
    pub range: AnswerRange,
    /// The insert day whose rows are the first ones, `YYYY-MM-DD`, while it is not closed: an event has 7 days to arrive
    /// on other relays, from the end of the day on which it came first. Null after it.
    pub first_day: Option<String>,
    // docs/spec/statistics.md#rules, rule 7.
    /// The months of the filter that are not recorded: provenance was off on an insert day that wrote an event of the
    /// month, so no number of it is in the answer; `[]` when none.
    pub not_recorded: Vec<String>,
    /// The oldest month first, then by kind and band. Null with its word in `missing` when none is known.
    pub items: Option<Vec<ArrivalSpread>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// The spread of the events of one month, kind and band of k: its three buckets and its `events` are those of its histogram.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArrivalSpread {
    /// `YYYY-MM` of `created_at`.
    pub month: String,
    pub kind: u16,
    pub k_band: KBand,
    /// The events of the band; a band with no event has no item.
    pub events: u64,
    /// The bucket of the nearest-rank median spread.
    pub p50_ms: SpreadBucket,
    /// The bucket of the nearest-rank 95th percentile of the spread.
    pub p95_ms: SpreadBucket,
    /// The bucket of the largest spread.
    pub max_ms: SpreadBucket,
    /// The events of the band by their spread, the shortest first; a bucket with no event is left out.
    pub buckets: Vec<SpreadEvents>,
}

/// The events of one bucket of the spread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpreadEvents {
    #[serde(flatten)]
    pub bounds: SpreadBucket,
    /// The events of the bucket.
    pub events: u64,
}

impl ArrivalSpread {
    /// The item of a month (`YYYY-MM`), kind and band from its histogram, the events by the column `b`; `None` for a value of
    /// `b` that no spread has, and for a band with no event.
    pub fn of(
        month: String,
        kind: u16,
        k_band: KBand,
        histogram: &BTreeMap<i8, u64>,
    ) -> Option<ArrivalSpread> {
        let mut buckets = Vec::new();
        for (b, events) in histogram.iter().filter(|(_, events)| **events > 0) {
            buckets.push(SpreadEvents {
                bounds: SpreadBucket::from_b(*b)?,
                events: *events,
            });
        }
        let events = sum(&buckets.iter().map(|b| b.events).collect::<Vec<u64>>())?;
        let nearest_rank = |percent: u128| {
            let rank = (u128::from(events) * percent).div_ceil(100);
            let mut seen = 0;
            let reaches = |b: &&SpreadEvents| {
                seen += u128::from(b.events);
                seen >= rank
            };
            buckets.iter().find(reaches).map(|b| b.bounds)
        };
        Some(ArrivalSpread {
            month,
            kind,
            k_band,
            events,
            p50_ms: nearest_rank(50)?,
            p95_ms: nearest_rank(95)?,
            max_ms: nearest_rank(100)?,
            buckets,
        })
    }
}

/// The band of k, the relays with a live arrival of the event within the horizon, by its lower bound: 2, 3 (3-4), 5
/// (5-9), 10 (10-19), 20 (20-49), 50 (50 and more); the column `kb` of `arrival_spread`. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub enum KBand {
    Two,
    Three,
    Five,
    Ten,
    Twenty,
    Fifty,
}

impl KBand {
    /// The six bands, in order.
    pub const ALL: [KBand; 6] = [
        KBand::Two,
        KBand::Three,
        KBand::Five,
        KBand::Ten,
        KBand::Twenty,
        KBand::Fifty,
    ];
}

impl From<KBand> for u8 {
    fn from(band: KBand) -> u8 {
        match band {
            KBand::Two => 2,
            KBand::Three => 3,
            KBand::Five => 5,
            KBand::Ten => 10,
            KBand::Twenty => 20,
            KBand::Fifty => 50,
        }
    }
}

impl TryFrom<u8> for KBand {
    type Error = RuleError;

    fn try_from(kb: u8) -> Result<KBand, RuleError> {
        KBand::ALL
            .into_iter()
            .find(|band| u8::from(*band) == kb)
            .ok_or(RuleError("a band of k is 2, 3, 5, 10, 20 or 50"))
    }
}

impl JsonSchema for KBand {
    fn schema_name() -> Cow<'static, str> {
        "KBand".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let bands: Vec<u8> = KBand::ALL.into_iter().map(u8::from).collect();
        json_schema!({
            "description": "The band of the number of relays by its lower bound: 2, 3 (3-4), 5 (5-9), 10 (10-19), 20 (20-49), 50 (50 and more). A closed list.",
            "type": "integer",
            "enum": bands,
        })
    }
}

/// The bounds of a bucket of the spread in milliseconds, `from_ms ≤ spread < to_ms`, as given; `SpreadBucket::try_from`
/// checks that they are those of a bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpreadBounds {
    /// The start of the bucket in milliseconds, included.
    pub from_ms: u64,
    /// The end of the bucket in milliseconds, not included.
    pub to_ms: u64,
}

// docs/spec/api.md#conventions.
/// A bucket of the spread, the column `b` of `arrival_spread`: `b` 0 is `[0, 1)` (under 1 ms), `b` i is `[2^(i-1),
/// 2^i)`. The largest is `b` 52, `[2^51, 2^52)`: every integer of a document is below 2^53, and the `to_ms` of `b` 53
/// is 2^53. A spread within the horizon of 7 days is in `b` 30 or below.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "SpreadBounds", into = "SpreadBounds")]
pub struct SpreadBucket(SpreadBounds);

const MAX_B: i8 = 52;

impl SpreadBucket {
    /// The bucket of the column `b`; `None` for a `b` below 0 or above 52.
    pub fn from_b(b: i8) -> Option<SpreadBucket> {
        match b {
            0 => Some(SpreadBucket(SpreadBounds {
                from_ms: 0,
                to_ms: 1,
            })),
            1..=MAX_B => {
                let to_ms = 1u64 << b;
                Some(SpreadBucket(SpreadBounds {
                    from_ms: to_ms / 2,
                    to_ms,
                }))
            }
            _ => None,
        }
    }
}

impl Deref for SpreadBucket {
    type Target = SpreadBounds;

    fn deref(&self) -> &SpreadBounds {
        &self.0
    }
}

impl From<SpreadBucket> for SpreadBounds {
    fn from(b: SpreadBucket) -> SpreadBounds {
        b.0
    }
}

impl TryFrom<SpreadBounds> for SpreadBucket {
    type Error = RuleError;

    fn try_from(bounds: SpreadBounds) -> Result<SpreadBucket, RuleError> {
        (0..=MAX_B)
            .filter_map(SpreadBucket::from_b)
            .find(|bucket| bucket.0 == bounds)
            .ok_or(RuleError(
                "a bucket of the spread is [0, 1) or [2^(b-1), 2^b)",
            ))
    }
}
