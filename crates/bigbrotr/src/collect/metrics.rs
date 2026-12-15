//! The metrics of collect, prefix `bb_bigbrotr_`, on the registry of the process (docs/spec/flow.md#metrics, the rows
//! "admission" and `bb_bigbrotr_unserved_ids_total`; docs/spec/code.md#metrics). No metric has a relay label: the
//! per-relay counts are in the session rows.

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

/// The `result` of `bb_bigbrotr_admitted_total`: `new`, `known`, `skipped`, `out_of_filter`, `extra_key`, or a
/// reject reason of docs/spec/collect.md#verification (`too_large` without its kind).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub(crate) struct Verdict {
    pub(crate) result: String,
}

/// The handles of the admission metrics. Clones count into the same series.
#[derive(Clone, Debug, Default)]
pub(crate) struct AdmitMetrics {
    pub(crate) admitted: Family<Verdict, Counter>,
    /// The copies whose id the map knew, over every copy the map was asked about, since the start.
    pub(crate) dedupe_hit_ratio: Gauge<f64, AtomicU64>,
    /// The ids that wait for the answer of the fallback read, the one in flight included.
    pub(crate) fallback_queue: Gauge,
    /// The `missing` of each final `neg` row: ids announced by NIP-77 and not served after 3 attempts
    /// (`scheduler::unserved`).
    pub(crate) unserved_ids: Counter,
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

/// Registers the metrics of collect under `bb_bigbrotr_` and returns the handles. One call per registry.
pub(crate) fn register(r: &mut Registry) -> AdmitMetrics {
    let m = AdmitMetrics::default();
    let r = r.sub_registry_with_prefix("bb_bigbrotr");
    // The text encoder adds `_total` to a counter name.
    r.register(
        "admitted",
        "Copies read from relays, by verdict: new, known, skipped, out_of_filter, a reject reason; extra_key counts dropped keys of admitted copies",
        m.admitted.clone(),
    );
    r.register(
        "dedupe_hit_ratio",
        "The share of copies whose id the dedupe map knew in RAM, since the start of collect",
        m.dedupe_hit_ratio.clone(),
    );
    r.register(
        "fallback_queue",
        "Ids that wait for the batched fallback read of the events key, the read in flight included",
        m.fallback_queue.clone(),
    );
    r.register(
        "unserved_ids",
        "Ids that a relay announced by NIP-77 and did not serve after the 3 attempts of wanted: the sum of missing over the final neg rows",
        m.unserved_ids.clone(),
    );
    m
}
