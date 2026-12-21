//! `bigbrotr.stats.id_checks/1`: what a relay did when a spot check asked it for an id by id, per relay and month
//! (`id_checks`, docs/spec/statistics.md#id-checks). The two claims select different ids, so the document keeps them
//! apart and publishes two rates, never one pooled rate.

use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyticsError, Items, PageItem, same_share, share};
use crate::doc::{Answer, Page};

format_word!(IdChecksFormat, "bigbrotr.stats.id_checks/1");

sentence!(
    IdChecksMeaning,
    "\"Answers to id checks\": what a relay did when a spot check asked it for an id by id."
);

/// A page of the answers to id checks per relay and month, as given; `IdChecksDoc::try_from` checks each rate
/// against its counts and `params.min_answers`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IdChecksDocFields {
    pub format: IdChecksFormat,
    /// Ordered by the parameter `sort`: `not_served_rate` (the default) or `served_rate`, highest first, a `null`
    /// rate last, then `relay`; or `relay`.
    pub items: Items<IdChecks>,
    pub meaning: IdChecksMeaning,
    pub params: IdChecksParams,
    #[serde(flatten)]
    pub answer: Answer,
    #[serde(flatten)]
    pub page: Page,
}

/// A page of the answers to id checks per relay and month whose every rate is the one its counts and
/// `params.min_answers` give.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "IdChecksDocFields", into = "IdChecksDocFields")]
pub struct IdChecksDoc(IdChecksDocFields);

impl Deref for IdChecksDoc {
    type Target = IdChecksDocFields;

    fn deref(&self) -> &IdChecksDocFields {
        &self.0
    }
}

impl From<IdChecksDoc> for IdChecksDocFields {
    fn from(d: IdChecksDoc) -> IdChecksDocFields {
        d.0
    }
}

impl TryFrom<IdChecksDocFields> for IdChecksDoc {
    type Error = AnalyticsError;

    fn try_from(f: IdChecksDocFields) -> Result<IdChecksDoc, AnalyticsError> {
        let min = f.params.min_answers;
        for item in f.items.iter() {
            let a = &item.announced;
            let c = &item.claimed_absent;
            if !same_share(a.not_served_rate, a.counts.rate(a.counts.not_served, min))
                || !same_share(c.served_rate, c.counts.rate(c.counts.served, min))
            {
                return Err(AnalyticsError {
                    row: format!("{} {}", item.relay, item.month),
                    rule: "a rate is its part of served + not_served, and null under params.min_answers \
                           classified answers",
                });
            }
        }
        Ok(IdChecksDoc(f))
    }
}

/// The read parameters of `id-checks` (docs/spec/api.md#res-stats).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdChecksParams {
    /// A rate needs at least this many classified answers (`served + not_served`); start value 20.
    pub min_answers: u64,
}

impl IdChecksParams {
    /// The denominator slot of `cite` (docs/spec/api.md#cut): `min_answers 20`.
    pub fn slot(&self) -> String {
        format!("min_answers {}", self.min_answers)
    }
}

/// The answers to the id checks of one relay in one month, by claim.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IdChecks {
    /// Canonical.
    pub relay: String,
    /// `YYYY-MM` of `asked_at`.
    pub month: String,
    /// Claim `announced`: the relay listed the id in its NIP-77 set.
    pub announced: AnnouncedAnswers,
    /// Claims `known` and `elsewhere`: the walk or the set said "not here".
    pub claimed_absent: ClaimedAbsentAnswers,
}

impl PageItem for IdChecks {
    type Key = String;

    fn key(&self) -> (&str, Option<String>) {
        (&self.month, Some(self.relay.clone()))
    }
}

/// The answers of the id checks of one claim. `not_checkable` is beside them and never enters a rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdCheckCounts {
    pub served: u64,
    pub not_served: u64,
    pub not_checkable: u64,
}

impl IdCheckCounts {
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
    pub counts: IdCheckCounts,
    /// `not_served / (served + not_served)`; null under `min_answers` classified answers.
    pub not_served_rate: Option<f64>,
}

impl AnnouncedAnswers {
    pub fn new(
        served: u64,
        not_served: u64,
        not_checkable: u64,
        min_answers: u64,
    ) -> AnnouncedAnswers {
        let counts = IdCheckCounts {
            served,
            not_served,
            not_checkable,
        };
        AnnouncedAnswers {
            counts,
            not_served_rate: counts.rate(not_served, min_answers),
        }
    }
}

/// Claims `known` and `elsewhere`: the rate is the share of answers that served an id said not to be there. A
/// `not_served` answer is the expected outcome here, so only `served` carries information.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClaimedAbsentAnswers {
    #[serde(flatten)]
    pub counts: IdCheckCounts,
    /// `served / (served + not_served)`; null under `min_answers` classified answers.
    pub served_rate: Option<f64>,
}

impl ClaimedAbsentAnswers {
    pub fn new(
        served: u64,
        not_served: u64,
        not_checkable: u64,
        min_answers: u64,
    ) -> ClaimedAbsentAnswers {
        let counts = IdCheckCounts {
            served,
            not_served,
            not_checkable,
        };
        ClaimedAbsentAnswers {
            counts,
            served_rate: counts.rate(served, min_answers),
        }
    }
}
