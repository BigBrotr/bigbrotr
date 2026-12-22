//! `bigbrotr.stats.relay_reach/1`: the reachable_share and the latency of each relay from this installation
//! (`relay_reach`, docs/spec/statistics.md#relay-reach). The two are apart in every item, never one score.

use std::collections::BTreeSet;
use std::ops::Deref;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{AnalyticsError, same_share, share, sum};
use crate::doc::{Citation, Complete, Missing, Network, StatsPage};

format_word!(RelayReachFormat, "bigbrotr.stats.relay_reach/1");

sentence!(
    RelayReachMeaning,
    "Two numbers per relay, each \"from this installation\", never combined into one score. Availability: reachable time over judged time. Latency: the median of the census open and read times of the window."
);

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

/// The read parameters of `relay-reach` (docs/spec/api.md#res-stats).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelayReachParams {
    /// The window: this many closed days; start value 30.
    pub days: u32,
    /// A `reachable_share` needs at least this many checks; start value 5.
    pub min_checks: u64,
    /// The one network of the items; absent when the answer has every network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Network")]
    pub network: Option<Network>,
}

impl RelayReachParams {
    /// The denominator slot of `cite` (docs/spec/api.md#cut): `days 30 · min_checks 5 · network clearnet`.
    pub fn slot(&self) -> String {
        let network = match self.network {
            None => "",
            Some(Network::Clearnet) => " · network clearnet",
            Some(Network::Tor) => " · network tor",
            Some(Network::I2p) => " · network i2p",
            Some(Network::Loki) => " · network loki",
        };
        format!(
            "days {} · min_checks {}{network}",
            self.days, self.min_checks
        )
    }
}

/// The reach of one relay in the window. The four counts of seconds are apart: only `reachable_s` and `unreachable_s`
/// were judged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelayReach {
    /// Canonical.
    pub relay: String,
    /// The latencies of two relays compare only inside one network.
    pub network: Network,
    /// The days of the window.
    pub days: u32,
    pub reachable_s: u64,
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
    /// The median of the census `open` times; null with no value.
    pub open_p50_ms: Option<u32>,
    /// The median of the times from the REQ to the first EVENT or EOSE; null with no value.
    pub read_p50_ms: Option<u32>,
    /// The values of the medians.
    pub latency_values: u64,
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
