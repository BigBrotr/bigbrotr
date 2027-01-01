//! The metrics of core, prefix `bb_permits_`, on the registry that the binary passes in (docs/spec/code.md#metrics,
//! docs/spec/flow.md#metrics, row "permits"). The one label is the pool, a fixed word; no metric has a relay label.

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder};
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

use crate::permit::PoolKind;

/// A gauge of bytes: unsigned, so no value below 0 can be set.
pub type BytesGauge = Gauge<u64, AtomicU64>;

impl EncodeLabelValue for PoolKind {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
        let word = match self {
            PoolKind::Live => "live",
            PoolKind::History => "history",
            PoolKind::OldLive => "old_live",
            PoolKind::OldHistory => "old_history",
            PoolKind::Message => "message",
        };
        std::fmt::Write::write_str(encoder, word)
    }
}

/// The label of a permit gauge: the pool.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct PoolLabel {
    pub pool: PoolKind,
}

/// The handles of the permit gauges. Clones share the same series. Only `permit::Pool::with_metrics` sets them, under
/// the lock of the pool, so one pool per handle: a second pool built with the same handle writes into the same
/// series.
#[derive(Clone, Debug, Default)]
pub struct PermitMetrics {
    pub permits_bytes: Family<PoolLabel, BytesGauge>,
    pub permits_capacity_bytes: Family<PoolLabel, BytesGauge>,
}

/// Registers the core metrics under `bb_permits_` and returns the handles. One call per registry. A series exists once a
/// pool is built with the handle: a scrape before that shows no pool, never a size of 0.
pub fn register(r: &mut Registry) -> PermitMetrics {
    let m = PermitMetrics::default();
    let r = r.sub_registry_with_prefix("bb_permits");
    r.register(
        "bytes",
        "Bytes held by the permits of each pool",
        m.permits_bytes.clone(),
    );
    r.register(
        "capacity_bytes",
        "Size of each pool",
        m.permits_capacity_bytes.clone(),
    );
    m
}
