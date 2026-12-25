//! `bigbrotr.stats.relay_reach/1`: the reachable_share and the latency of each relay from this installation
//! (`relay_reach`, docs/spec/statistics.md#relay-reach). The two are apart in every item, never one score.

use std::collections::BTreeSet;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyticsError, RelayReachMeaning, same_share, share, sum};
use crate::doc::page::costed;
use crate::doc::{Citation, Complete, Missing, Network, StatsPage};

format_word!(RelayReachFormat, "bigbrotr.stats.relay_reach/1");
costed!(RelayReachDoc: 0.page.cost);

/// A page of the reach of the relays, as given; `RelayReachDoc::try_from` checks each `reachable_share` against its
/// seconds and `params.min_checks`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayReachDocFields {
    pub format: RelayReachFormat,
    pub meaning: RelayReachMeaning,
    pub params: RelayReachParams,
    /// By `reachable_share`, highest first, then `relay`; a relay not measured last. Null with `not_measured` in
    /// `missing` when the census is off.
    pub items: Option<Vec<RelayReach>>,
    pub missing: Missing,
    #[serde(flatten)]
    pub complete: Complete,
    #[serde(flatten)]
    pub citation: Citation,
    #[serde(flatten)]
    pub page: StatsPage,
}

/// A page of the reach of the relays: one item per relay, whose `reachable_share` is the one its seconds, its checks and
/// `params.min_checks` give.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "RelayReachDocFields", into = "RelayReachDocFields")]
pub struct RelayReachDoc(RelayReachDocFields);

impl Deref for RelayReachDoc {
    type Target = RelayReachDocFields;

    fn deref(&self) -> &RelayReachDocFields {
        &self.0
    }
}

impl From<RelayReachDoc> for RelayReachDocFields {
    fn from(d: RelayReachDoc) -> RelayReachDocFields {
        d.0
    }
}

impl RelayReachDoc {
    /// The relay of each item.
    pub(in crate::doc) fn relays_mut(&mut self) -> impl Iterator<Item = &mut String> {
        self.0
            .items
            .iter_mut()
            .flatten()
            .map(|item| &mut item.relay)
    }
}

impl TryFrom<RelayReachDocFields> for RelayReachDoc {
    type Error = AnalyticsError;

    fn try_from(f: RelayReachDocFields) -> Result<RelayReachDoc, AnalyticsError> {
        let mut relays = BTreeSet::new();
        for item in f.items.iter().flatten() {
            let bad = |rule| {
                Err(AnalyticsError {
                    row: item.relay.clone(),
                    rule,
                })
            };
            if !relays.insert(&item.relay) {
                return bad("no two items have one relay");
            }
            if !same_share(
                item.reachable_share,
                item.measured_share(f.params.min_checks),
            ) {
                return bad(
                    "reachable_share is reachable_s / (reachable_s + unreachable_s), and null under \
                     params.min_checks checks or with no judged second",
                );
            }
        }
        Ok(RelayReachDoc(f))
    }
}

// docs/spec/api.md#res-stats.
/// The read parameters of `relay-reach`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayReachParams {
    /// The window: this many ended days, up to `cut.as_of`; start value 30.
    pub days: u64,
    /// A `reachable_share` needs at least this many checks; start value 5.
    pub min_checks: u64,
    /// The one network of the items; absent when the answer has every network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Network")]
    pub network: Option<Network>,
}

/// The reach of one relay in the window. The four counts of seconds are apart: only `reachable_s` and `unreachable_s`
/// were judged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayReach {
    /// Canonical.
    pub relay: String,
    /// The latencies of two relays compare only inside one network.
    pub network: Network,
    /// The last day of the window, an ended UTC day of the census, `YYYY-MM-DD`.
    pub as_of: String,
    /// The days of the window.
    pub days: u64,
    /// The seconds in which the relay answered.
    pub reachable_s: u64,
    /// The seconds in which the relay could not be reached from this installation.
    pub unreachable_s: u64,
    /// Not judged: health or round outcome `unknown`, or the census did not run.
    pub unknown_s: u64,
    /// The relay refused this installation: not judged, and never unreachable.
    pub refused_s: u64,
    /// `reachable_s / (reachable_s + unreachable_s)`; null under `min_checks` checks or with no judged second: not
    /// measured.
    pub reachable_share: Option<f64>,
    /// The census `open` checks of the window that ran.
    pub checks: u64,
    /// The nearest-rank median of the census `open` times; null with no value.
    pub open_p50_ms: Option<u32>,
    /// The nearest-rank median of the times from the REQ to the first EVENT or EOSE; null with no value.
    pub read_p50_ms: Option<u32>,
    /// The `open` times that `open_p50_ms` is the median of.
    pub open_values: u64,
    /// The times that `read_p50_ms` is the median of.
    pub read_values: u64,
}

impl RelayReach {
    /// The `reachable_share` that the seconds and the checks give with `min_checks`.
    pub fn measured_share(&self, min_checks: u64) -> Option<f64> {
        if self.checks < min_checks {
            return None;
        }
        share(
            self.reachable_s,
            sum(&[self.reachable_s, self.unreachable_s])?,
        )
    }
}
