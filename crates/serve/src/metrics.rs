//! The metrics of serve, prefix `bb_serve_`, on the registry that the binary passes in (docs/spec/code.md#metrics, the
//! serve row of docs/spec/flow.md#metrics).

use std::sync::atomic::AtomicU64;

use bigbrotr_query::live::Lane;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct LaneLabel {
    lane: &'static str,
}

/// The handles of the metrics of serve. Clones share the same series.
#[derive(Clone, Debug)]
pub struct ServeMetrics {
    tail_lag_seconds: Family<LaneLabel, Gauge<f64, AtomicU64>>,
}

impl Default for ServeMetrics {
    fn default() -> ServeMetrics {
        let metrics = ServeMetrics {
            tail_lag_seconds: Family::default(),
        };
        for lane in Lane::ALL {
            metrics.tail_lag(lane, 0.0);
        }
        metrics
    }
}

impl ServeMetrics {
    /// `seconds`: how long ago the last epoch of `lane` that the live tail has read was sealed, while a later one waits.
    pub fn tail_lag(&self, lane: Lane, seconds: f64) {
        let label = LaneLabel {
            lane: lane.as_str(),
        };
        self.tail_lag_seconds.get_or_create(&label).set(seconds);
    }
}

/// Registers the metrics of serve and returns their handles. One call per registry.
pub fn register(registry: &mut Registry) -> ServeMetrics {
    let metrics = ServeMetrics::default();
    registry.sub_registry_with_prefix("bb_serve").register(
        "tail_lag_seconds",
        "How far the live tail of the archive relay is behind the last epoch of a lane; 0 when no epoch waits",
        metrics.tail_lag_seconds.clone(),
    );
    metrics
}
