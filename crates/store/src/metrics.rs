//! The metrics of store, prefix `bb_store_`, on the registry that the binary passes in (docs/spec/code.md#metrics,
//! docs/spec/flow.md#metrics). No metric has a relay label.

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

/// The label of a metric per ClickHouse table.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TableLabel {
    pub table: String,
}

/// The handles of the store metrics. Clones share the same series.
#[derive(Clone, Debug, Default)]
pub struct StoreMetrics {
    pub governor_credit_ratio: Gauge<f64, AtomicU64>,
    pub epoch_seconds: Gauge<f64, AtomicU64>,
    pub parts_max: Family<TableLabel, Gauge>,
    pub merge_pool_ratio: Gauge<f64, AtomicU64>,
    pub inserts_delayed_total: Counter,
    pub inserts_rejected_total: Counter,
    pub wanted_rows: Gauge,
    pub disk_free_ratio: Gauge<f64, AtomicU64>,
    pub disk_free_min_bytes: Gauge,
}

/// Registers every store metric under `bb_store_` and returns the handles. One call per registry.
pub fn register(r: &mut Registry) -> StoreMetrics {
    let m = StoreMetrics::default();
    let r = r.sub_registry_with_prefix("bb_store");
    r.register(
        "governor_credit_ratio",
        "The history credit set by the governor, as a part of the history cap",
        m.governor_credit_ratio.clone(),
    );
    r.register(
        "epoch_seconds",
        "The epoch length that the governor sends to the writer",
        m.epoch_seconds.clone(),
    );
    r.register(
        "parts_max",
        "The most active parts in one partition of the table, at the last governor tick",
        m.parts_max.clone(),
    );
    r.register(
        "merge_pool_ratio",
        "The use of the ClickHouse merge pool, 0 to 1, at the last governor tick",
        m.merge_pool_ratio.clone(),
    );
    // The text encoder adds `_total` to a counter name.
    r.register(
        "inserts_delayed",
        "Inserts that ClickHouse delayed (DelayedInserts) since the start of the governor",
        m.inserts_delayed_total.clone(),
    );
    r.register(
        "inserts_rejected",
        "Inserts that ClickHouse rejected (RejectedInserts) since the start of the governor",
        m.inserts_rejected_total.clone(),
    );
    r.register(
        "wanted_rows",
        "The rows of the wanted table: ids that wait for a body",
        m.wanted_rows.clone(),
    );
    r.register(
        "disk_free_ratio",
        "Free space of the record disk with the least free space, 0 to 1, at the last governor tick",
        m.disk_free_ratio.clone(),
    );
    r.register(
        "disk_free_min_bytes",
        "disk_free_min in bytes: the engine refusal; the guards are 4/3 and 5/3 of it",
        m.disk_free_min_bytes.clone(),
    );
    m
}
