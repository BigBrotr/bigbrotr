//! For how long each line of the worker waits: `bb_jobs_lag_seconds{job}`, set at each tick of maintain.

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

use super::worker::Lateness;
use crate::render::form::float;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct JobLabel {
    job: &'static str,
}

/// One series for each line that this installation has. Clones share them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lag(Family<JobLabel, Gauge<f64, AtomicU64>>);

/// Registers the metric and returns its handle. One call per registry.
pub(crate) fn register(registry: &mut Registry) -> Lag {
    let lag = Lag::default();
    registry.sub_registry_with_prefix("bb_jobs").register(
        "lag_seconds",
        "For how long this line of the upkeep waits: with work that is not done, or to be asked for work while another line runs",
        lag.0.clone(),
    );
    lag
}

impl Lag {
    /// `lines`: none in a maintain that is not the worker, which measures nothing and has no series.
    pub(crate) fn set(&self, lines: &[Lateness]) {
        if lines.is_empty() {
            self.0.clear();
        }
        for line in lines {
            let job = line.act.name();
            let ms = float(u64::try_from(line.ms).unwrap_or(0));
            self.0.get_or_create(&JobLabel { job }).set(ms / 1000.0);
        }
    }
}
