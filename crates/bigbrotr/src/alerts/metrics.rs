//! The metrics that say what `status` says (docs/spec/flow.md#metrics, the rows `verdict` and `alerts`): the verdict,
//! what fires, whether the notification reaches its target, and the last good backup.

use std::collections::BTreeMap;
use std::fmt::Error;
use std::sync::{Arc, PoisonError, RwLock};

use bigbrotr_core::doc::VerdictState;
use prometheus_client::encoding::{EncodeLabelSet, EncodeMetric, MetricEncoder};
use prometheus_client::metrics::MetricType;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

use super::RULES;

/// The handles of the alert metrics. Clones count into the same series.
#[derive(Clone, Debug, Default)]
pub(crate) struct AlertMetrics {
    pub(crate) verdict: Verdict,
    pub(crate) firing: Firing,
    /// The posts that failed, each attempt counted once.
    pub(crate) notify_failed: Counter,
    pub(crate) heartbeat_sent: Counter,
    /// The end of the last good backup, Unix seconds; 0 before the first.
    pub(crate) last_backup: Gauge,
}

/// One series per state of the verdict, 1 for the one of now; none before the first tick of maintain, so the scrape of
/// another role has none. A scrape reads them under one lock: it never sees two states at 1.
#[derive(Clone, Debug, Default)]
pub(crate) struct Verdict(Arc<RwLock<Option<VerdictState>>>);

impl Verdict {
    pub(crate) fn set(&self, state: VerdictState) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(state);
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct StateLabel {
    state: &'static str,
}

impl EncodeMetric for Verdict {
    fn encode(&self, mut encoder: MetricEncoder) -> Result<(), Error> {
        let Some(now) = *self.0.read().unwrap_or_else(PoisonError::into_inner) else {
            return Ok(());
        };
        for (state, word) in [
            (VerdictState::Ok, "ok"),
            (VerdictState::Warn, "warn"),
            (VerdictState::Fail, "fail"),
            (VerdictState::Starting, "starting"),
            (VerdictState::Unknown, "unknown"),
        ] {
            encoder
                .encode_family(&StateLabel { state: word })?
                .encode_gauge(&i64::from(now == state))?;
        }
        Ok(())
    }

    fn metric_type(&self) -> MetricType {
        MetricType::Gauge
    }
}

/// One series per rule. The rules of an evaluation are set under one lock, which a scrape takes for all series: it
/// never reads half of a tick.
#[derive(Clone, Debug)]
pub(crate) struct Firing(Arc<RwLock<BTreeMap<&'static str, bool>>>);

impl Default for Firing {
    /// Every rule at 0: no rule fires before the first evaluation.
    fn default() -> Firing {
        let rules = RULES.iter().map(|r| (r.name, false)).collect();
        Firing(Arc::new(RwLock::new(rules)))
    }
}

impl Firing {
    /// The rules that fire after an evaluation; every other one does not.
    pub(crate) fn set(&self, firing: &[&str]) {
        let mut rules = self.0.write().unwrap_or_else(PoisonError::into_inner);
        for (rule, fires) in rules.iter_mut() {
            *fires = firing.contains(rule);
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct AlertLabel {
    alert: &'static str,
}

impl EncodeMetric for Firing {
    fn encode(&self, mut encoder: MetricEncoder) -> Result<(), Error> {
        let rules = self.0.read().unwrap_or_else(PoisonError::into_inner);
        for (alert, fires) in rules.iter() {
            encoder
                .encode_family(&AlertLabel { alert })?
                .encode_gauge(&i64::from(*fires))?;
        }
        Ok(())
    }

    fn metric_type(&self) -> MetricType {
        MetricType::Gauge
    }
}

/// Registers the alert metrics and returns the handles. One call per registry.
pub(crate) fn register(registry: &mut Registry) -> AlertMetrics {
    let m = AlertMetrics::default();
    registry.register(
        "bb_verdict",
        "The verdict of bigbrotr status at the last tick of maintain: 1 for the state of now, 0 for the others",
        m.verdict.clone(),
    );
    let r = registry.sub_registry_with_prefix("bb_jobs");
    r.register(
        "alerts_firing",
        "Whether the alert rule fires, by the last evaluation of maintain: 1 or 0",
        m.firing.clone(),
    );
    r.register(
        "notify_failed",
        "Posts to notify_url with no 2xx answer, each attempt counted",
        m.notify_failed.clone(),
    );
    r.register(
        "heartbeat_sent",
        "Requests sent to heartbeat_url",
        m.heartbeat_sent.clone(),
    );
    r.register(
        "backup_last_success_timestamp_seconds",
        "End of the last good backup, in Unix seconds; 0 before the first",
        m.last_backup.clone(),
    );
    m
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use prometheus_client::encoding::text::encode;

    use super::*;

    // Property: while the rules change between all and none again and again, each scrape has one series per rule and
    // gives them all the same value: the one evaluation that it reads. Source of truth: docs/spec/flow.md#metrics, the
    // two sets written here.
    #[test]
    fn a_scrape_reads_one_evaluation() {
        let mut registry = Registry::default();
        let firing = register(&mut registry).firing;
        let all: Vec<&str> = RULES.iter().map(|r| r.name).collect();
        let values = || {
            let mut text = String::new();
            encode(&mut text, &registry).unwrap();
            let series = text.lines().filter(|l| l.contains("_firing{"));
            series
                .map(|l| l.rsplit_once(' ').unwrap().1.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(values(), vec!["0"; RULES.len()]);
        std::thread::scope(|s| {
            let sets = s.spawn(|| {
                for _ in 0..2_000 {
                    firing.set(&all);
                    firing.set(&[]);
                }
                firing.set(&all);
            });
            while !sets.is_finished() {
                let read = values();
                assert_eq!(read.len(), RULES.len());
                assert!(read.iter().all(|v| *v == read[0]), "{read:?}");
            }
        });
        assert_eq!(values(), vec!["1"; RULES.len()]);
    }
}
