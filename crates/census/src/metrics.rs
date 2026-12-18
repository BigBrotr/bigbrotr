//! The metrics of the census, prefix `bb_census_`, on the registry that the binary passes in (docs/spec/code.md#metrics,
//! the census rows of docs/spec/flow.md#metrics). The labels are the state and the health of a relay, fixed words; no
//! metric has a relay label.

use bigbrotr_core::doc::{Health, RelayState};
use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

/// A label value: the word of a state or a health of the registry (docs/spec/data.md#postgresql, `relay`), never
/// text that a relay sent. Only `RelaysLabel::new` makes one.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct Word(&'static str);

impl EncodeLabelValue for Word {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
        std::fmt::Write::write_str(encoder, self.0)
    }
}

/// The label of `bb_census_relays`: the state and the health of the relays it counts.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct RelaysLabel {
    state: Word,
    health: Word,
}

impl RelaysLabel {
    pub fn new(state: RelayState, health: Health) -> RelaysLabel {
        let state = match state {
            RelayState::Active => "active",
            RelayState::Dormant => "dormant",
            RelayState::Alias => "alias",
            RelayState::Blocked => "blocked",
        };
        let health = match health {
            Health::Up => "up",
            Health::Flaky => "flaky",
            Health::Down => "down",
            Health::Unknown => "unknown",
        };
        RelaysLabel {
            state: Word(state),
            health: Word(health),
        }
    }
}

/// The handles of the census metrics. Clones share the same series.
#[derive(Clone, Debug, Default)]
pub struct CensusMetrics {
    /// The relays of the registry per state and health, at the end of the last round; a pair with no relay has no
    /// series.
    pub relays: Family<RelaysLabel, Gauge>,
    /// The end of the last finished round, in Unix seconds; 0 before the first.
    pub last_round_timestamp_seconds: Gauge,
    /// 1 when the canary of the last finished round passed.
    pub canary_ok: Gauge,
}

impl CensusMetrics {
    /// A round that ended at `finished_ms`, with its canary result.
    pub fn round_closed(&self, finished_ms: i64, canary_ok: bool) {
        self.last_round_timestamp_seconds
            .set(finished_ms.div_euclid(1_000));
        self.canary_ok.set(i64::from(canary_ok));
    }
}

/// Registers the census metrics under `bb_census_` and returns the handles. One call per registry.
pub fn register(r: &mut Registry) -> CensusMetrics {
    let m = CensusMetrics::default();
    let r = r.sub_registry_with_prefix("bb_census");
    r.register(
        "relays",
        "Relays of the registry per state and health, at the end of the last round",
        m.relays.clone(),
    );
    r.register(
        "last_round_timestamp_seconds",
        "End of the last finished census round, in Unix seconds; 0 before the first",
        m.last_round_timestamp_seconds.clone(),
    );
    r.register(
        "canary_ok",
        "1 when the canary of the last finished census round passed: the network of this host was sound",
        m.canary_ok.clone(),
    );
    m
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: a scrape lists the three v0.3 metrics of the census with a HELP line each, the relay counts with the
    // words of the registry as label values, and the time of the last round in whole seconds.
    // Source of truth: the census rows of docs/spec/flow.md#metrics (names, gauge, units); the state and health
    // words of docs/spec/data.md#postgresql (`relay`); the OpenMetrics text format, read here by hand.
    #[test]
    fn scrape_has_the_v03_metrics() {
        let mut registry = Registry::default();
        let m = register(&mut registry);
        m.relays
            .get_or_create(&RelaysLabel::new(RelayState::Dormant, Health::Down))
            .set(16_880);
        m.round_closed(1_796_854_699_999, true);
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        for line in [
            "# TYPE bb_census_relays gauge",
            "bb_census_relays{state=\"dormant\",health=\"down\"} 16880",
            "# TYPE bb_census_last_round_timestamp_seconds gauge",
            "bb_census_last_round_timestamp_seconds 1796854699",
            "# TYPE bb_census_canary_ok gauge",
            "bb_census_canary_ok 1",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
        let helps = text
            .lines()
            .filter(|l| l.starts_with("# HELP bb_census_"))
            .count();
        assert_eq!(helps, 3, "{text}");
        m.round_closed(1_796_854_999_999, false);
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        assert!(text.lines().any(|l| l == "bb_census_canary_ok 0"), "{text}");
    }
}
