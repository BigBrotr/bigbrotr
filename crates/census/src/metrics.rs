//! The metrics of the census, prefix `bb_census_`, on the registry that the binary passes in (docs/spec/code.md#metrics,
//! the census rows of docs/spec/flow.md#metrics). The labels are the state and the health of a relay, fixed words; no
//! metric has a relay label.

use bigbrotr_core::doc::{Health, RelayState};
use bigbrotr_store::census::RelayCount;
use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder};
use prometheus_client::metrics::counter::Counter;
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
    /// The relays of the registry per state and health, as read at the start and after each stored round; a pair with
    /// no relay has no series.
    pub relays: Family<RelaysLabel, Gauge>,
    /// The end of the last finished round, in Unix seconds; 0 before the first.
    pub last_round_timestamp_seconds: Gauge,
    /// 1 when the canary of the last finished round passed.
    pub canary_ok: Gauge,
    /// How far the clock of this host was ahead at the end of the last finished round, in seconds; no series while it is
    /// not known (docs/spec/census.md#clock).
    pub clock_offset_seconds: Family<[(&'static str, &'static str); 0], Gauge>,
    /// The events with more URLs than discovery reads of one, each once a UTC day.
    pub discover_capped: Counter,
    /// The URLs over the cap of new candidates of their host, each once a UTC day.
    pub discover_host_capped: Counter,
    /// The times that a relay of the subscription of discovery had no room for what it named.
    pub discover_waits: Counter,
}

/// Every state and every health of the registry: the pairs that `bb_census_relays` can have.
const STATES: [RelayState; 4] = [
    RelayState::Active,
    RelayState::Dormant,
    RelayState::Alias,
    RelayState::Blocked,
];
const HEALTHS: [Health; 3] = [Health::Up, Health::Down, Health::Unknown];

impl CensusMetrics {
    /// The registry counts of a read: each pair with relays gets its count, and the series of a pair with none goes,
    /// so a pair that dropped to 0 shows no old value. No pair is ever missing in between: a scrape sees the last
    /// count or the new one.
    pub fn set_relays(&self, counts: &[RelayCount]) {
        for state in STATES {
            for health in HEALTHS {
                let label = RelaysLabel::new(state, health);
                let n = counts
                    .iter()
                    .filter(|c| c.state == state && c.health.unwrap_or(Health::Unknown) == health)
                    .map(|c| c.relays)
                    .sum::<u64>();
                if n == 0 {
                    self.relays.remove(&label);
                } else {
                    self.relays
                        .get_or_create(&label)
                        .set(i64::try_from(n).unwrap_or(i64::MAX));
                }
            }
        }
    }

    /// A round that ended at `finished_ms`, with its canary result and the offset of the clock.
    pub fn round_closed(&self, finished_ms: i64, canary_ok: bool, clock_offset_s: Option<i64>) {
        self.last_round_timestamp_seconds
            .set(finished_ms.div_euclid(1_000));
        self.canary_ok.set(i64::from(canary_ok));
        match clock_offset_s {
            Some(s) => {
                self.clock_offset_seconds.get_or_create(&[]).set(s);
            }
            None => {
                self.clock_offset_seconds.remove(&[]);
            }
        }
    }
}

/// Registers the census metrics under `bb_census_` and returns the handles. One call per registry.
pub fn register(r: &mut Registry) -> CensusMetrics {
    let m = CensusMetrics::default();
    let r = r.sub_registry_with_prefix("bb_census");
    r.register(
        "relays",
        "Relays of the registry per state and health, read at the start and after each stored census round",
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
    r.register(
        "clock_offset_seconds",
        "How far the clock of this host is ahead of the hosts that answer the census, after each finished round; no \
         series while fewer than 10 hosts say a time",
        m.clock_offset_seconds.clone(),
    );
    r.register(
        "discover_capped",
        "Events that name more relay URLs than discovery reads of one event, each once per UTC day",
        m.discover_capped.clone(),
    );
    r.register(
        "discover_host_capped",
        "Discovered relay URLs dropped over the daily cap of new candidates of their host, each once per UTC day",
        m.discover_host_capped.clone(),
    );
    r.register(
        "discover_waits",
        "Times that the census read no more of a relay of its own subscription until the next discovery pass, because \
         the relay had named as many URLs as it may",
        m.discover_waits.clone(),
    );
    m
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::doc::Network;

    use super::*;

    // Property: a scrape lists the three v0.3 metrics of the census, the clock offset and the counters of discovery
    // (v0.5) with a HELP line each and no other, the relay counts with the words of the registry as label values, and
    // the time of the last round in whole seconds. A clock offset that is not known has no series.
    // Source of truth: the census rows of docs/spec/flow.md#metrics (names, types, units); the state and health
    // words of docs/spec/data.md#postgresql (`relay`); the OpenMetrics text format, read here by hand.
    #[test]
    fn scrape_has_the_v03_metrics() {
        let mut registry = Registry::default();
        let m = register(&mut registry);
        m.relays
            .get_or_create(&RelaysLabel::new(RelayState::Dormant, Health::Down))
            .set(16_880);
        m.round_closed(1_796_854_699_999, true, Some(-2));
        m.discover_capped.inc();
        m.discover_host_capped.inc_by(3);
        m.discover_waits.inc_by(2);
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        for line in [
            "# TYPE bb_census_relays gauge",
            "bb_census_relays{state=\"dormant\",health=\"down\"} 16880",
            "# TYPE bb_census_last_round_timestamp_seconds gauge",
            "bb_census_last_round_timestamp_seconds 1796854699",
            "# TYPE bb_census_canary_ok gauge",
            "bb_census_canary_ok 1",
            "# TYPE bb_census_clock_offset_seconds gauge",
            "bb_census_clock_offset_seconds -2",
            "# TYPE bb_census_discover_capped counter",
            "bb_census_discover_capped_total 1",
            "# TYPE bb_census_discover_host_capped counter",
            "bb_census_discover_host_capped_total 3",
            "# TYPE bb_census_discover_waits counter",
            "bb_census_discover_waits_total 2",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
        let helps = text
            .lines()
            .filter(|l| l.starts_with("# HELP bb_census_"))
            .count();
        assert_eq!(helps, 7, "{text}");
        m.round_closed(1_796_854_999_999, false, None);
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        assert!(text.lines().any(|l| l == "bb_census_canary_ok 0"), "{text}");
        let offset = |l: &str| l.starts_with("bb_census_clock_offset_seconds");
        assert!(!text.lines().any(offset), "{text}");
    }

    // Property: a read of the registry sets one series per pair with relays, with its count, and a pair that has no
    // relay at the next read has no series, also when two reads name the same pair twice (summed). Source of truth:
    // the HELP line ("a pair with no relay has no series"), the counts typed here.
    #[test]
    fn relays_follow_each_read() {
        let mut registry = Registry::default();
        let m = register(&mut registry);
        let pair = |state, health, relays| RelayCount {
            state,
            health: Some(health),
            network: Network::Clearnet,
            relays,
            refusing: 0,
            paused: 0,
        };
        let scrape = |registry: &Registry| {
            let mut text = String::new();
            prometheus_client::encoding::text::encode(&mut text, registry).unwrap();
            text.lines()
                .filter(|l| l.starts_with("bb_census_relays{"))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        m.set_relays(&[
            pair(RelayState::Active, Health::Up, 4),
            pair(RelayState::Dormant, Health::Down, 2),
        ]);
        let mut first = scrape(&registry);
        first.sort();
        assert_eq!(
            first,
            [
                "bb_census_relays{state=\"active\",health=\"up\"} 4",
                "bb_census_relays{state=\"dormant\",health=\"down\"} 2"
            ]
        );
        m.set_relays(&[
            pair(RelayState::Dormant, Health::Down, 1),
            pair(RelayState::Dormant, Health::Down, 2),
        ]);
        assert_eq!(
            scrape(&registry),
            ["bb_census_relays{state=\"dormant\",health=\"down\"} 3"]
        );
        m.set_relays(&[]);
        assert!(scrape(&registry).is_empty());
    }
}
