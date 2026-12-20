//! The samples of a run, one set a second: the cgroup files of collect and ClickHouse, the most active parts in one
//! partition of the record, and the metrics of collect that the rows read. They become `metrics.parquet`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::ch::Ch;
use super::now_ms;
use super::stack::{self, read_cgroup};

/// The metrics of collect that the rows read; one that this build does not register has no sample.
pub(super) const METRICS: [&str; 3] = [
    "bb_net_read_pause_seconds_total",
    "bb_store_governor_credit_ratio",
    "bb_bigbrotr_admitted_total",
];

/// The series of `bb_net_received_bytes_total` of every method but `live`: the history bytes of load test row 3.
pub(super) const HISTORY_BYTES: &str = "history_received_bytes";
const RECEIVED: &str = "bb_net_received_bytes_total";
const LIVE: &str = "method=\"live\"";

/// One sampled value.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sample {
    pub(super) ms: u64,
    pub(super) series: &'static str,
    pub(super) value: f64,
}

/// The sampler thread and its samples.
pub(super) struct Sampler {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<Sample>>>,
    thread: Option<JoinHandle<()>>,
}

const EVERY: Duration = Duration::from_secs(1);

impl Sampler {
    pub(super) fn start(
        collect: PathBuf,
        clickhouse: PathBuf,
        ch: Ch,
        record: String,
        metrics: String,
    ) -> Sampler {
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        let (s, out) = (Arc::clone(&stop), Arc::clone(&samples));
        let thread = std::thread::spawn(move || {
            let parts = format!(
                "SELECT max(c) FROM (SELECT count() AS c FROM system.parts WHERE active AND database = '{record}' \
                 GROUP BY table, partition)"
            );
            while !s.load(Ordering::Relaxed) {
                let ms = now_ms();
                let mut set = Vec::new();
                for (cgroup, who) in [(&collect, "collect"), (&clickhouse, "clickhouse")] {
                    let c = read_cgroup(cgroup);
                    let names: [&'static str; 2] = if who == "collect" {
                        ["collect_memory", "collect_cpu_usec"]
                    } else {
                        ["clickhouse_memory", "clickhouse_cpu_usec"]
                    };
                    for (series, v) in names.into_iter().zip([c.memory, c.cpu_usec]) {
                        set.push((series, super::float(v)));
                    }
                }
                if let Ok(v) = ch.number(&parts) {
                    set.push(("parts_max", v));
                }
                if let Some(text) = stack::scrape(&metrics) {
                    for name in METRICS {
                        if let Some(v) = stack::metric(&text, name) {
                            set.push((name, v));
                        }
                    }
                    if let Some(v) = stack::metric_without(&text, RECEIVED, Some(LIVE)) {
                        set.push((HISTORY_BYTES, v));
                    }
                }
                let mut out = crate::lock(&out);
                out.extend(
                    set.into_iter()
                        .map(|(series, value)| Sample { ms, series, value }),
                );
                drop(out);
                std::thread::sleep(EVERY);
            }
        });
        Sampler {
            stop,
            samples,
            thread: Some(thread),
        }
    }

    /// The samples of `series` with `ms` in `[from, to)`, in time order.
    pub(super) fn series(&self, series: &str, from: u64, to: u64) -> Vec<(u64, f64)> {
        crate::lock(&self.samples)
            .iter()
            .filter(|s| s.series == series && s.ms >= from && s.ms < to)
            .map(|s| (s.ms, s.value))
            .collect()
    }

    /// Stops the thread and returns every sample.
    pub(super) fn finish(mut self) -> Vec<Sample> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        std::mem::take(&mut *crate::lock(&self.samples))
    }
}
