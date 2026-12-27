//! How far each job of maintain is behind the record: `bb_jobs_lag_seconds{job}` (docs/spec/flow.md#metrics), read at
//! each tick. A read that fails leaves the last values: `/readyz` then says which engine did not answer.

use std::sync::atomic::AtomicU64;
use std::time::SystemTime;

use bigbrotr_jobs::stats::day;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::doctor;
use bigbrotr_store::{Error, Store};
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

use crate::alerts::Behind;
use crate::date::unix_ms;
use crate::render::form::float;

const DAY_MS: i64 = 86_400_000;
/// The jobs that bring the statistics forward (`jobs::Job::row`), as the rule `DerivedLag` names them.
const OF_STATISTICS: [(&str, &str); 3] = [
    ("maintain:statistics", "the daily statistics"),
    ("maintain:rebuilds", "the rebuilds of the statistics"),
    ("maintain:monthly", "the monthly statistics"),
];
pub(crate) const STATS: &str = "stats";
const COMPACT: &str = "compact";
const BACKUP: &str = "backup";

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct JobLabel {
    job: &'static str,
}

/// The series of the metric, one per job that has a value. Clones share the same series.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lag(Family<JobLabel, Gauge<f64, AtomicU64>>);

/// Registers the metric and returns its handle. One call per registry.
pub(crate) fn register(registry: &mut Registry) -> Lag {
    let lag = Lag::default();
    registry.sub_registry_with_prefix("bb_jobs").register(
        "lag_seconds",
        "How long the oldest work of the job waits: a closed insert day, a partition to compact, rows with no backup",
        lag.0.clone(),
    );
    lag
}

impl Lag {
    /// The age `ms` of the oldest work of `job`; `None`: there is no such work to measure, and no series.
    pub(crate) fn set(&self, job: &'static str, ms: Option<i64>) {
        let label = JobLabel { job };
        match ms {
            // A clock that went back is behind the time that it wrote: nothing waits for less than no time.
            Some(ms) => {
                let ms = float(u64::try_from(ms).unwrap_or(0));
                let _ = self.0.get_or_create(&label).set(ms / 1000.0);
            }
            None => {
                let _ = self.0.remove(&label);
            }
        }
    }

    /// Reads how far the jobs are at `now` and sets the three series; `target`: a backup target is set. Returns what the
    /// rule `DerivedLag` judges.
    pub(super) async fn read(
        &self,
        store: &Store,
        coordination: &Coordination,
        target: bool,
        now: SystemTime,
    ) -> Result<Behind, Error> {
        let now_ms = unix_ms(now);
        let tables = day::tables_of_insert_days();
        let jobs = OF_STATISTICS.map(|(row, _)| row);
        let done = coordination.jobs_done(&tables, &jobs, now).await?;
        let waits = done.waits_since.map_or(0, |since| now_ms - since);
        self.set(COMPACT, Some(waits));
        let backup = done.backup.filter(|_| target);
        self.set(BACKUP, backup.map(|at| now_ms - unix_ms(at)));
        let for_ms = |since: SystemTime| now_ms - unix_ms(since);
        let mut behind = Behind {
            statistics_ms: 0,
            incomplete: done
                .incomplete
                .into_iter()
                .map(|(table, since)| (table, for_ms(since)))
                .collect(),
            marked_ms: done.marked_since.map_or(0, for_ms),
            cut: OF_STATISTICS
                .into_iter()
                .filter_map(|(row, name)| Some((name, *done.starts.get(row)?)))
                .max_by_key(|(_, starts)| *starts),
        };
        let Some(day) = done.day else {
            self.set(STATS, None);
            return Ok(behind);
        };
        let next = day.saturating_add(1);
        let today = doctor::Day::try_from(now_ms.div_euclid(DAY_MS)).unwrap_or(doctor::Day::MAX);
        let closed = doctor::is_closed(store, next, today).await?;
        let end_ms = (i64::from(next) + 1) * DAY_MS;
        behind.statistics_ms = if closed { now_ms - end_ms } else { 0 };
        self.set(STATS, Some(behind.statistics_ms));
        Ok(behind)
    }
}
