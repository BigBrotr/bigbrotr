//! `bigbrotr.stats.spot_checks/1`: what a relay did when a spot check asked it for an id by id, per relay and month
//! (`id_checks`, docs/spec/statistics.md#id-checks). The two claims select different ids, so the document keeps them
//! apart and publishes two rates, never one pooled rate.

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyticsError, Items, PageItem, SpotChecksMeaning, same_share, share};
use crate::doc::page::costed;
use crate::doc::{AnswerRange, Citation, Complete, Missing, StatsPage};

format_word!(SpotChecksFormat, "bigbrotr.stats.spot_checks/1");
costed!(SpotChecksDoc: 0.page.cost);

/// A page of the answers to id checks per relay and month, as given; `SpotChecksDoc::try_from` checks each rate
/// against its counts and `params.min_answers`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpotChecksDocFields {
    pub format: SpotChecksFormat,
    pub meaning: SpotChecksMeaning,
    pub params: SpotChecksParams,
    pub range: AnswerRange,
    /// Ordered by the parameter `sort`: `not_served_share` (the default) or `served_share`, highest first, a `null`
    /// rate last, then `relay` and `month`; or `relay`, then `month`. Null with its word in `missing` when none is known.
    pub items: Option<Items<SpotChecks>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// A page of the answers to id checks per relay and month whose every rate is the one its counts and
/// `params.min_answers` give.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "SpotChecksDocFields", into = "SpotChecksDocFields")]
pub struct SpotChecksDoc(SpotChecksDocFields);

impl Deref for SpotChecksDoc {
    type Target = SpotChecksDocFields;

    fn deref(&self) -> &SpotChecksDocFields {
        &self.0
    }
}

impl From<SpotChecksDoc> for SpotChecksDocFields {
    fn from(d: SpotChecksDoc) -> SpotChecksDocFields {
        d.0
    }
}

impl SpotChecksDoc {
    /// The relay of each item.
    pub(in crate::doc) fn relays_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let items = self.0.items.iter_mut().flat_map(Items::iter_mut);
        items.map(|item| &mut item.relay)
    }
}

impl TryFrom<SpotChecksDocFields> for SpotChecksDoc {
    type Error = AnalyticsError;

    fn try_from(f: SpotChecksDocFields) -> Result<SpotChecksDoc, AnalyticsError> {
        let min = f.params.min_answers;
        for item in f.items.iter().flat_map(|items| items.iter()) {
            let a = &item.announced;
            let c = &item.claimed_absent;
            if !same_share(a.not_served_share, a.counts.rate(a.counts.not_served, min))
                || !same_share(c.served_share, c.counts.rate(c.counts.served, min))
            {
                return Err(AnalyticsError {
                    row: format!("{} {}", item.relay, item.month),
                    rule: "a share is its part of served + not_served, and null under params.min_answers \
                           classified answers",
                });
            }
        }
        Ok(SpotChecksDoc(f))
    }
}

// docs/spec/api.md#res-stats.
/// The read parameters of `spot-checks`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpotChecksParams {
    /// A rate needs at least this many classified answers (`served + not_served`); start value 20.
    pub min_answers: u64,
}

/// The answers to the id checks of one relay in one month, by claim.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpotChecks {
    /// Canonical.
    pub relay: String,
    /// `YYYY-MM` of `asked_at`.
    pub month: String,
    /// Claim `announced`: the relay listed the id in its NIP-77 set.
    pub announced: AnnouncedAnswers,
    /// Claims `known` and `elsewhere`: the walk or the set said "not here".
    pub claimed_absent: ClaimedAbsentAnswers,
}

impl PageItem for SpotChecks {
    type Key = String;

    fn key(&self) -> (&str, Option<String>) {
        (&self.month, Some(self.relay.clone()))
    }
}

/// The answers of the id checks of one claim. `not_checkable` is beside them and never enters a rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpotCheckCounts {
    /// The answers with the event.
    pub served: u64,
    /// The answers without the event.
    pub not_served: u64,
    /// The answers that say nothing: the relay was not reached or refused.
    pub not_checkable: u64,
}

impl SpotCheckCounts {
    /// `part / (served + not_served)`; null under `min_answers` classified answers, and with none.
    fn rate(&self, part: u64, min_answers: u64) -> Option<f64> {
        let classified = self.served.checked_add(self.not_served)?;
        if classified < min_answers {
            return None;
        }
        share(part, classified)
    }
}

/// Claim `announced`: the rate is the share of answers that did not serve an id the relay had listed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AnnouncedAnswers {
    #[serde(flatten)]
    pub counts: SpotCheckCounts,
    /// `not_served / (served + not_served)`; null under `min_answers` classified answers.
    pub not_served_share: Option<f64>,
}

impl AnnouncedAnswers {
    pub fn new(
        served: u64,
        not_served: u64,
        not_checkable: u64,
        min_answers: u64,
    ) -> AnnouncedAnswers {
        let counts = SpotCheckCounts {
            served,
            not_served,
            not_checkable,
        };
        AnnouncedAnswers {
            counts,
            not_served_share: counts.rate(not_served, min_answers),
        }
    }
}

/// Claims `known` and `elsewhere`: the rate is the share of answers that served an id said not to be there. A
/// `not_served` answer is the expected outcome here, so only `served` carries information.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClaimedAbsentAnswers {
    #[serde(flatten)]
    pub counts: SpotCheckCounts,
    /// `served / (served + not_served)`; null under `min_answers` classified answers.
    pub served_share: Option<f64>,
}

impl ClaimedAbsentAnswers {
    pub fn new(
        served: u64,
        not_served: u64,
        not_checkable: u64,
        min_answers: u64,
    ) -> ClaimedAbsentAnswers {
        let counts = SpotCheckCounts {
            served,
            not_served,
            not_checkable,
        };
        ClaimedAbsentAnswers {
            counts,
            served_share: counts.rate(served, min_answers),
        }
    }
}
