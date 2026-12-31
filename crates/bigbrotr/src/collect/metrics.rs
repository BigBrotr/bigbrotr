//! The metrics of the admission stage, prefix `bb_collect_`, on the registry of the process
//! (docs/spec/flow.md#metrics; docs/spec/code.md#metrics). No metric has a relay label: the per-relay counts are in the
//! session rows.

use bigbrotr_core::verify::Reject;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

/// Of `Verdict::result`: the relay gave an event that the question did not ask.
pub(super) const OUT_OF_FILTER: &str = "out_of_filter";

/// The `result` of `bb_collect_admitted_total`: `new`, `known`, `skipped`, `out_of_filter`, `extra_key`, or a
/// reject reason of docs/spec/collect.md#verification (`too_large` without its kind).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub(crate) struct Verdict {
    pub(crate) result: String,
}

/// Every `result`. Each has its series at 0 from the start, so a scrape lists the name before the first copy and a rate
/// has its first point.
const RESULTS: [&str; 12] = [
    "new",
    "known",
    Reject::SKIPPED,
    OUT_OF_FILTER,
    "extra_key",
    "bad_json",
    "duplicate_key",
    "missing_field",
    "bad_field",
    "too_large",
    "bad_id",
    "bad_sig",
];

/// The handles of the admission metrics. Clones count into the same series.
#[derive(Clone, Debug, Default)]
pub(crate) struct AdmitMetrics {
    pub(crate) admitted: Family<Verdict, Counter>,
    /// The ids that wait for the answer of the known read, the one in flight included.
    pub(crate) known_queue: Gauge,
    /// The `missing` of each final `neg` row: ids announced by NIP-77 and not served after 3 attempts
    /// (`scheduler::unserved`).
    pub(crate) unserved_ids: Counter,
    /// The bytes of the bodies that a NIP-77 session asked and that came from another relay meanwhile
    /// (docs/spec/collect.md#nip77, "Bodies").
    pub(crate) repeated_bytes: Counter,
}

impl AdmitMetrics {
    /// Counts `n` verdicts of `result`.
    pub(crate) fn count(&self, result: &str, n: u64) {
        if n > 0 {
            self.admitted
                .get_or_create(&Verdict {
                    result: result.to_owned(),
                })
                .inc_by(n);
        }
    }
}

/// Registers the metrics of collect under `bb_collect_` and returns the handles. One call per registry.
pub(crate) fn register(r: &mut Registry) -> AdmitMetrics {
    let m = AdmitMetrics::default();
    for result in RESULTS {
        let _ = m.admitted.get_or_create(&Verdict {
            result: result.to_owned(),
        });
    }
    let r = r.sub_registry_with_prefix("bb_collect");
    // The text encoder adds `_total` to a counter name.
    r.register(
        "admitted",
        "Copies read from relays, by verdict: new, known, skipped, out_of_filter, a reject reason; extra_key counts dropped keys of admitted copies",
        m.admitted.clone(),
    );
    r.register(
        "known_queue",
        "Ids that wait for the known read, the read in flight included",
        m.known_queue.clone(),
    );
    r.register(
        "unserved_ids",
        "Ids that a relay announced by NIP-77 and did not serve in 3 attempts: the sum of missing over the final neg rows",
        m.unserved_ids.clone(),
    );
    r.register(
        "repeated_body_bytes",
        "Bytes of the bodies that a NIP-77 session asked and that came from another relay before the answer",
        m.repeated_bytes.clone(),
    );
    m
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::{EventId, Kind};

    use super::*;

    // Property: a scrape before the first copy has one `bb_collect_admitted_total` series at 0 per verdict, and no
    // reject reason comes as a new series later. Source of truth: docs/spec/collect.md#verification ("Where counters
    // go"), its five words written here by hand, and the reason of each variant of `Reject`; a new variant stops the
    // build of the match.
    #[test]
    fn every_verdict_from_the_start() {
        let skipped = Reject::Skipped {
            id: EventId([0; 32]),
            created_at: 0,
        };
        let rejects = [
            Reject::BadJson,
            Reject::DuplicateKey,
            Reject::MissingField,
            Reject::BadField,
            Reject::TooLarge(Kind(1)),
            Reject::BadId,
            Reject::BadSig,
        ];
        for r in rejects.iter().chain([&skipped]) {
            match r {
                Reject::BadJson
                | Reject::DuplicateKey
                | Reject::MissingField
                | Reject::BadField
                | Reject::TooLarge(_)
                | Reject::BadId
                | Reject::BadSig
                | Reject::Skipped { .. } => {}
            }
        }
        let mut registry = Registry::default();
        let _ = register(&mut registry);
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        let mut got: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("bb_collect_admitted_total"))
            .collect();
        got.sort_unstable();
        let mut want: Vec<String> = ["new", "known", "skipped", "out_of_filter", "extra_key"]
            .into_iter()
            .chain(rejects.iter().map(Reject::reason))
            .map(|r| format!("bb_collect_admitted_total{{result=\"{r}\"}} 0"))
            .collect();
        want.sort_unstable();
        assert_eq!(got, want);
    }
}
