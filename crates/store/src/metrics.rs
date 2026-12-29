//! The metrics of store, prefix `bb_store_`, on the registry that the binary passes in (docs/spec/code.md#metrics,
//! docs/spec/flow.md#metrics). No metric has a relay label.

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;

use crate::client::Refusals;
use crate::engines::LastLook;
use crate::writer::Lane;

/// The label of a metric per ClickHouse table.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct TableLabel {
    pub table: String,
}

/// The label of a step of the chain: whose chain it is, a lane of collect (`writer::Lane`) or `census`, and the table
/// it inserts into, `open_epoch` for the number of the epoch with its journal row, `journal` for the journal row of an
/// epoch that is sent again, `unsure` for the read of the `Unsure` keys, or `postgres` for the epoch transaction.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct StepLabel {
    pub lane: String,
    pub step: String,
}

/// The label of a metric per lane of the writer of collect.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub struct LaneLabel {
    pub lane: String,
}

impl LaneLabel {
    pub fn of(lane: Lane) -> LaneLabel {
        LaneLabel {
            lane: lane.as_str().to_owned(),
        }
    }
}

/// The time of one chain step: 5 ms to about 10 s, doubling, around the target of a whole chain at p95 1 s
/// (docs/spec/flow.md#epoch).
fn step_histogram() -> Histogram {
    Histogram::new(exponential_buckets(0.005, 2.0, 12))
}

/// The handles of the store metrics. Clones share the same series.
#[derive(Clone, Debug)]
pub struct StoreMetrics {
    pub chain_seconds: Family<StepLabel, Histogram, fn() -> Histogram>,
    pub epoch_rows_total: Family<TableLabel, Counter>,
    pub governor_credit_ratio: Gauge<f64, AtomicU64>,
    pub epoch_commit_limit_seconds: Family<LaneLabel, Gauge<f64, AtomicU64>>,
    pub unsynced_bytes: Gauge,
    pub parts_max: Family<TableLabel, Gauge>,
    pub merge_pool_ratio: Gauge<f64, AtomicU64>,
    pub inserts_delayed_total: Counter,
    pub inserts_rejected_total: Counter,
    pub wanted_ids: Gauge,
    pub days_marked: Gauge,
    pub cold_bytes: Gauge,
    pub disk_free_ratio: Gauge<f64, AtomicU64>,
    pub disk_free_min_bytes: Gauge,
    pub dedupe_entries: Gauge,
    /// What ClickHouse refused to the stores of `Store::with_metrics`.
    pub refusals: Refusals,
    /// No series: `/readyz` reads it.
    pub engines: LastLook,
}

impl Default for StoreMetrics {
    fn default() -> StoreMetrics {
        StoreMetrics {
            chain_seconds: Family::new_with_constructor(step_histogram),
            epoch_rows_total: Family::default(),
            governor_credit_ratio: Gauge::default(),
            epoch_commit_limit_seconds: Family::default(),
            unsynced_bytes: Gauge::default(),
            parts_max: Family::default(),
            merge_pool_ratio: Gauge::default(),
            inserts_delayed_total: Counter::default(),
            inserts_rejected_total: Counter::default(),
            wanted_ids: Gauge::default(),
            days_marked: Gauge::default(),
            cold_bytes: Gauge::default(),
            disk_free_ratio: Gauge::default(),
            disk_free_min_bytes: Gauge::default(),
            dedupe_entries: Gauge::default(),
            refusals: Refusals::default(),
            engines: LastLook::default(),
        }
    }
}

/// Registers every store metric under `bb_store_` and returns the handles. One call per registry.
pub fn register(r: &mut Registry) -> StoreMetrics {
    let m = StoreMetrics::default();
    let r = r.sub_registry_with_prefix("bb_store");
    r.register(
        "chain_seconds",
        "The time of each step of the chain of an epoch, by lane, a failed step included",
        m.chain_seconds.clone(),
    );
    // The text encoder adds `_total` to a counter name.
    r.register(
        "epoch_rows",
        "The rows that acknowledged epochs inserted, by ClickHouse table",
        m.epoch_rows_total.clone(),
    );
    r.register(
        "governor_credit_ratio",
        "The history credit set by the governor, as a part of the history cap",
        m.governor_credit_ratio.clone(),
    );
    r.register(
        "epoch_commit_limit_seconds",
        "The time limit of the epoch transaction in PostgreSQL, by lane: 3 x the p99 of the last 100, 5 to 60 s",
        m.epoch_commit_limit_seconds.clone(),
    );
    r.register(
        "unsynced_bytes",
        "The bytes of the live epochs that PostgreSQL keeps until a sync of the disk of ClickHouse has covered them",
        m.unsynced_bytes.clone(),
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
        "Inserts that ClickHouse refused for too many parts (RejectedInserts) or for free disk (NOT_ENOUGH_SPACE) \
         since the start of the governor",
        m.inserts_rejected_total.clone(),
    );
    r.register(
        "wanted_ids",
        "The ids that wait for a body, in the memory of collect and in the table refetch",
        m.wanted_ids.clone(),
    );
    r.register(
        "days_marked",
        "The insert days marked for a locator rebuild, at the last governor tick",
        m.days_marked.clone(),
    );
    r.register(
        "cold_bytes",
        "The bytes of the rows that wait in the cold buffers of the writer",
        m.cold_bytes.clone(),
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
    r.register(
        "dedupe_entries",
        "The ids that the dedupe map of collect holds, read at the 10 s tick of collect",
        m.dedupe_entries.clone(),
    );
    // The text encoder adds `_total` to a counter name.
    r.register(
        "statements_refused",
        "Statements that ClickHouse refused because it ran as many as it takes (code 202); each waits and goes out again",
        m.refusals.counter(),
    );
    m
}
