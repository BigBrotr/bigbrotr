//! The metrics of the process (docs/spec/code.md#metrics): one explicit registry, with the sub-registry of each crate
//! (`bb_net`, `bb_store`, `bb_bigbrotr`), the `bb_bigbrotr_*` names of docs/spec/flow.md#metrics, and the metrics
//! reference that `bigbrotr schema metrics` prints from the HELP lines. The endpoints are in `serve`.
//!
//! No label value comes from a relay: each label of this crate is an enum of fixed words.

mod serve;

use std::sync::atomic::AtomicU64;

use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

pub(crate) use serve::{COLLECT_PORT, serving};

/// The registry of a role: every crate registers into it. The handles reach the role with #1285 and #1286; until
/// then each series stays at its start value.
pub(crate) fn registry() -> Registry {
    let mut registry = Registry::default();
    let _ = bigbrotr_net::metrics::register(&mut registry);
    let _ = bigbrotr_store::metrics::register(&mut registry);
    let _ = register(&mut registry);
    registry
}

/// The `result` of a copy through admission (docs/spec/flow.md#metrics, "admission").
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum Admitted {
    New,
    Known,
    Rejected,
    Skipped,
}

impl Admitted {
    const EVERY: [Admitted; 4] = [
        Admitted::New,
        Admitted::Known,
        Admitted::Rejected,
        Admitted::Skipped,
    ];

    fn word(self) -> &'static str {
        match self {
            Admitted::New => "new",
            Admitted::Known => "known",
            Admitted::Rejected => "rejected",
            Admitted::Skipped => "skipped",
        }
    }
}

/// The `kind` of a spot check; `deleted_target` comes with v0.8 (docs/spec/flow.md#metrics, "spot checks").
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum SpotKind {
    Need,
    Have,
    Walk,
    Elsewhere,
    Probe,
}

impl SpotKind {
    const EVERY: [SpotKind; 5] = [
        SpotKind::Need,
        SpotKind::Have,
        SpotKind::Walk,
        SpotKind::Elsewhere,
        SpotKind::Probe,
    ];

    fn word(self) -> &'static str {
        match self {
            SpotKind::Need => "need",
            SpotKind::Have => "have",
            SpotKind::Walk => "walk",
            SpotKind::Elsewhere => "elsewhere",
            SpotKind::Probe => "probe",
        }
    }
}

/// The `result` of a spot check.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum SpotResult {
    Passed,
    Failed,
    NotCheckable,
}

impl SpotResult {
    const EVERY: [SpotResult; 3] = [
        SpotResult::Passed,
        SpotResult::Failed,
        SpotResult::NotCheckable,
    ];

    fn word(self) -> &'static str {
        match self {
            SpotResult::Passed => "passed",
            SpotResult::Failed => "failed",
            SpotResult::NotCheckable => "not_checkable",
        }
    }
}

/// A label value is one of the fixed words above, never text that a relay sent.
macro_rules! word_label {
    ($($t:ty),*) => {$(
        impl EncodeLabelValue for $t {
            fn encode(&self, encoder: &mut LabelValueEncoder) -> Result<(), std::fmt::Error> {
                std::fmt::Write::write_str(encoder, self.word())
            }
        }
    )*};
}
word_label!(Admitted, SpotKind, SpotResult);

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub(crate) struct AdmittedLabel {
    pub(crate) result: Admitted,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub(crate) struct SpotLabel {
    pub(crate) kind: SpotKind,
    pub(crate) result: SpotResult,
}

/// The handles of the `bb_bigbrotr_*` metrics. Clones count into the same series.
#[derive(Clone, Debug, Default)]
pub(crate) struct BigbrotrMetrics {
    pub(crate) live_lag_seconds: Gauge<f64, AtomicU64>,
    pub(crate) admitted: Family<AdmittedLabel, Counter>,
    pub(crate) dedupe_hit_ratio: Gauge<f64, AtomicU64>,
    pub(crate) fallback_queue: Gauge,
    pub(crate) spot_checks: Family<SpotLabel, Counter>,
    pub(crate) relays_without_live: Gauge,
    pub(crate) clock_offset_seconds: Gauge<f64, AtomicU64>,
}

/// Registers every `bb_bigbrotr_*` metric and returns the handles. One call per registry. Each series of a family
/// exists from the start at 0, so a scrape lists every name and a rate has its first point.
pub(crate) fn register(registry: &mut Registry) -> BigbrotrMetrics {
    let m = BigbrotrMetrics::default();
    for result in Admitted::EVERY {
        let _ = m.admitted.get_or_create(&AdmittedLabel { result });
    }
    for kind in SpotKind::EVERY {
        for result in SpotResult::EVERY {
            let _ = m.spot_checks.get_or_create(&SpotLabel { kind, result });
        }
    }
    let r = registry.sub_registry_with_prefix("bb_bigbrotr");
    r.register(
        "live_lag_seconds",
        "Age of the oldest live copy that is received and not yet in an acknowledged epoch",
        m.live_lag_seconds.clone(),
    );
    // The text encoder adds `_total` to a counter name.
    r.register(
        "admitted",
        "Copies through admission, by result: new, known, rejected, skipped",
        m.admitted.clone(),
    );
    r.register(
        "dedupe_hit_ratio",
        "Share of the copies that the dedupe map in memory resolved, 0 to 1",
        m.dedupe_hit_ratio.clone(),
    );
    r.register(
        "fallback_queue",
        "Ids that wait for the fallback read of the events key",
        m.fallback_queue.clone(),
    );
    r.register(
        "spot_checks",
        "Spot checks of the claims of relays, by kind and result",
        m.spot_checks.clone(),
    );
    r.register(
        "relays_without_live",
        "Listed relays outside the live budget, collected by the daily req revisit",
        m.relays_without_live.clone(),
    );
    r.register(
        "clock_offset_seconds",
        "Offset of the clock of this host from network time",
        m.clock_offset_seconds.clone(),
    );
    m
}

/// One row of the metrics reference: the name as a scrape shows it, the type, the unit and the HELP text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) unit: Option<&'static str>,
    pub(crate) help: Option<String>,
}

/// The rows of every metric of `registry`, read from its text exposition: the HELP and TYPE lines are what a scrape
/// sees, so the reference cannot differ from it.
pub(crate) fn reference(registry: &Registry) -> Vec<Row> {
    let mut text = String::new();
    // Writing into a String fails only on a metric whose own encoder fails; none of the registered ones does.
    let _ = prometheus_client::encoding::text::encode(&mut text, registry);
    let mut rows: Vec<Row> = Vec::new();
    let mut help: Option<(String, String)> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# HELP ") {
            let (family, text) = rest.split_once(' ').unwrap_or((rest, ""));
            help = Some((family.to_owned(), text.to_owned()));
        } else if let Some(rest) = line.strip_prefix("# TYPE ") {
            let (family, kind) = rest.split_once(' ').unwrap_or((rest, ""));
            // A counter is sampled as `<family>_total` (OpenMetrics).
            let name = if kind == "counter" {
                format!("{family}_total")
            } else {
                family.to_owned()
            };
            rows.push(Row {
                unit: unit(&name),
                kind: kind.to_owned(),
                help: help
                    .take()
                    .filter(|(f, t)| f == family && has_text(t))
                    .map(|(_, t)| t),
                name,
            });
        }
    }
    rows
}

/// A HELP text says something: the encoder ends each with a `.`, so an empty one is `.`.
fn has_text(help: &str) -> bool {
    !help.trim_end_matches('.').trim().is_empty()
}

/// The unit suffix of a sample name (docs/spec/code.md#metrics): `_seconds`, `_bytes`, `_ratio`, alone or before
/// `_total`, else `_total`.
pub(crate) fn unit(name: &str) -> Option<&'static str> {
    let base = name.strip_suffix("_total");
    for u in ["seconds", "bytes", "ratio"] {
        if base.unwrap_or(name).ends_with(&format!("_{u}")) {
            return Some(u);
        }
    }
    base.map(|_| "total")
}

/// The metrics reference as Markdown: a header and one row per metric.
pub(crate) fn markdown(rows: &[Row]) -> String {
    let mut out = String::from("| Metric | Type | Unit | Help |\n|---|---|---|---|\n");
    for r in rows {
        out.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            r.name,
            r.kind,
            r.unit.unwrap_or("-"),
            r.help.as_deref().unwrap_or("-").replace('|', "\\|")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    // Property: every metric of every crate's registry is in a scrape, has a HELP line, and has a sample name that
    // ends in a unit suffix of docs/spec/code.md#metrics (`_seconds`, `_bytes`, `_total`, `_ratio`).
    // Source of truth: the list of code.md#metrics, read by hand into `SUFFIXES`; the text exposition of the
    // registry, the bytes that a scrape gets; the registered descriptors, counted in the debug form of the registry
    // (the encoder leaves out a family with no series, and the registry lists its metrics in no other way).
    #[test]
    fn every_metric_has_help_and_unit() {
        const SUFFIXES: [&str; 4] = ["_seconds", "_bytes", "_total", "_ratio"];
        let registry = registry();
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        let registered = format!("{registry:?}")
            .matches("Descriptor { name: ")
            .count();
        let mut families = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (family, kind) = rest.split_once(' ').unwrap();
                let help = format!("# HELP {family} ");
                assert!(
                    text.lines()
                        .any(|l| l.strip_prefix(&help).is_some_and(has_text)),
                    "{family}: no HELP line"
                );
                let sample = if kind == "counter" {
                    format!("{family}_total")
                } else {
                    family.to_owned()
                };
                families.push(sample);
            }
        }
        assert_eq!(
            families.len(),
            registered,
            "a registered metric is not in a scrape: {families:?}"
        );
        let without: Vec<&String> = families
            .iter()
            .filter(|n| !SUFFIXES.iter().any(|s| n.ends_with(s)))
            .collect();
        assert!(
            without.is_empty(),
            "names without a unit suffix: {without:?}"
        );
    }

    // Property: no registered metric has a label named `relay`, `url` or `host`, and no label value holds a URL or a
    // host: each value is one lower-case word. Every series of this crate exists from the start; a family of another
    // crate with a free-text label gets one series here so that its label name shows.
    // Source of truth: docs/spec/code.md#metrics ("No per-relay label"); the text exposition of the registry.
    #[test]
    fn no_relay_label() {
        let mut registry = Registry::default();
        let _ = bigbrotr_net::metrics::register(&mut registry);
        let store = bigbrotr_store::metrics::register(&mut registry);
        let _ = register(&mut registry);
        let _ = store
            .parts_max
            .get_or_create(&bigbrotr_store::metrics::TableLabel {
                table: "events".into(),
            });
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &registry).unwrap();
        let mut labels = 0;
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            let Some((_, rest)) = line.split_once('{') else {
                continue;
            };
            let (set, _) = rest.rsplit_once('}').unwrap();
            for pair in set.split(',') {
                let (name, value) = pair.split_once('=').unwrap();
                let value = value.trim_matches('"');
                assert!(!["relay", "url", "host"].contains(&name), "{line}");
                assert!(
                    !value.is_empty() && value.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                    "{line}"
                );
                labels += 1;
            }
        }
        // 4 admission results, 5 x 3 spot checks with two labels each, one table.
        assert_eq!(labels, 4 + 15 * 2 + 1);
    }

    // Property: the reference has one row per TYPE line, the sample name of a counter ends in `_total`, the unit is
    // the suffix, and a `|` in a HELP text cannot break the table.
    // Source of truth: the OpenMetrics text format (a counter family `x` is sampled as `x_total`); the rows written
    // here by hand.
    #[test]
    fn reference_rows() {
        let mut registry = Registry::default();
        let r = registry.sub_registry_with_prefix("bb_test");
        r.register("reads", "Reads | writes", Counter::<u64>::default());
        r.register("wait_seconds", "Wait", Gauge::<f64, AtomicU64>::default());
        r.register("queue", " ", Gauge::<i64>::default());
        let rows = reference(&registry);
        assert_eq!(
            rows,
            [
                Row {
                    name: "bb_test_reads_total".into(),
                    kind: "counter".into(),
                    unit: Some("total"),
                    help: Some("Reads | writes.".into()),
                },
                Row {
                    name: "bb_test_wait_seconds".into(),
                    kind: "gauge".into(),
                    unit: Some("seconds"),
                    help: Some("Wait.".into()),
                },
                Row {
                    name: "bb_test_queue".into(),
                    kind: "gauge".into(),
                    unit: None,
                    help: None,
                },
            ]
        );
        let md = markdown(&rows);
        assert_eq!(md.lines().count(), 2 + 3);
        assert!(md.contains("| `bb_test_reads_total` | counter | total | Reads \\| writes. |"));
        assert_eq!(unit("bb_net_read_pause_seconds_total"), Some("seconds"));
        assert_eq!(unit("bb_store_disk_free_min_bytes"), Some("bytes"));
    }
}
