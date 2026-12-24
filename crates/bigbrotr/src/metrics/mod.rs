//! The metrics of the process (docs/spec/code.md#metrics): one explicit registry, with the sub-registry of each crate
//! (`bb_core`, `bb_net`, `bb_store`, `bb_census`, `bb_bigbrotr`), the `bb_bigbrotr_*` names of
//! docs/spec/flow.md#metrics, and the metrics reference that `bigbrotr schema metrics` prints from the HELP lines.
//! The endpoints are in `serve`. The names of the admission stage are registered by `collect/metrics.rs`, and those of
//! the alerts and of the lag of the jobs (`bb_jobs`) by `alerts/metrics.rs` and `maintain/lag.rs`.
//!
//! No label value comes from a relay: each label of this crate is an enum of fixed words.

mod serve;

use std::sync::atomic::AtomicU64;

use bigbrotr_census::metrics::RelaysLabel;
use bigbrotr_core::doc::{Health, RelayState};
use prometheus_client::encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;

pub(crate) use serve::{health, serving};

use crate::alerts::metrics::AlertMetrics;
use crate::collect::metrics::AdmitMetrics;
use crate::maintain::lag::Lag;
use crate::render::reference::table;

/// The handles that the `register` of each crate returns. Clones count into the same series.
#[derive(Clone, Debug)]
pub(crate) struct Handles {
    pub(crate) core: bigbrotr_core::metrics::PermitMetrics,
    pub(crate) net: bigbrotr_net::metrics::NetMetrics,
    pub(crate) store: bigbrotr_store::metrics::StoreMetrics,
    // The reference needs no placeholder series of this crate: every series exists from the start.
    pub(crate) bigbrotr: BigbrotrMetrics,
    pub(crate) admission: AdmitMetrics,
    pub(crate) census: bigbrotr_census::metrics::CensusMetrics,
    pub(crate) alerts: AlertMetrics,
    pub(crate) lag: Lag,
}

/// The registry of a role and the handles of each crate: the one place where the crates register, so the served
/// registry and the reference cannot list different crates. `serving` keeps the registry for `/metrics` and passes
/// the handles to the role; a second call makes a second registry, whose counts never show in the first.
pub(crate) fn registry() -> (Registry, Handles) {
    let mut registry = Registry::default();
    let handles = Handles {
        core: bigbrotr_core::metrics::register(&mut registry),
        net: bigbrotr_net::metrics::register(&mut registry),
        store: bigbrotr_store::metrics::register(&mut registry),
        bigbrotr: register(&mut registry),
        admission: crate::collect::metrics::register(&mut registry),
        census: bigbrotr_census::metrics::register(&mut registry),
        alerts: crate::alerts::metrics::register(&mut registry),
        lag: crate::maintain::lag::register(&mut registry),
    };
    (registry, handles)
}

/// The registry that the reference reads: `registry()`, with one series in each family whose label values are free
/// text. A scrape leaves out a family with no series (docs/spec/code.md#metrics), and the reference has a row for
/// every registered metric. The values are placeholders: the reference prints no label value.
pub(crate) fn reference_registry() -> Registry {
    let (
        registry,
        Handles {
            core,
            net,
            store,
            census,
            lag,
            ..
        },
    ) = registry();
    // A pool built with the handle makes these series; the reference is read before any pool is.
    let live = bigbrotr_core::metrics::PoolLabel {
        pool: bigbrotr_core::permit::PoolKind::Live,
    };
    let _ = core.permits_bytes.get_or_create(&live);
    let _ = core.permits_capacity_bytes.get_or_create(&live);
    let _ = net
        .refused
        .get_or_create(&bigbrotr_net::metrics::AnswerLabel {
            answer: "notice_rate".into(),
        });
    let _ = net.received(bigbrotr_core::Method::Req);
    let _ = net
        .sockets
        .get_or_create(&bigbrotr_net::metrics::StateLabel {
            state: "connected".into(),
        });
    let table = bigbrotr_store::metrics::TableLabel {
        table: "events".into(),
    };
    let _ = store.parts_max.get_or_create(&table);
    let _ = store.epoch_rows_total.get_or_create(&table);
    let _ = store
        .chain_seconds
        .get_or_create(&bigbrotr_store::metrics::StepLabel {
            lane: "live".into(),
            step: "events".into(),
        });
    let _ = census
        .relays
        .get_or_create(&RelaysLabel::new(RelayState::Active, Health::Up));
    // It has no series before the offset of the clock is known.
    let _ = census.clock_offset_seconds.get_or_create(&[]);
    lag.set(crate::maintain::lag::STATS, Some(0));
    registry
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

    pub(crate) fn word(self) -> &'static str {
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

    pub(crate) fn word(self) -> &'static str {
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
word_label!(SpotKind, SpotResult);

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
pub(crate) struct SpotLabel {
    pub(crate) kind: SpotKind,
    pub(crate) result: SpotResult,
}

/// The handles of the `bb_bigbrotr_*` metrics but those of the admission stage. Clones count into the same series. The
/// tick of collect sets each gauge from its stage summary.
#[derive(Clone, Debug, Default)]
pub(crate) struct BigbrotrMetrics {
    pub(crate) live_lag_seconds: Gauge<f64, AtomicU64>,
    pub(crate) relays_without_live: Gauge,
    pub(crate) dedupe_hit_ratio: Gauge<f64, AtomicU64>,
    pub(crate) spot_checks: Family<SpotLabel, Counter>,
}

/// Registers every `bb_bigbrotr_*` metric but those of the admission stage and returns the handles. One call per
/// registry.
/// Each series of a family exists from the start at 0, so a scrape lists every name and a rate has its first point.
pub(crate) fn register(registry: &mut Registry) -> BigbrotrMetrics {
    let m = BigbrotrMetrics::default();
    for kind in SpotKind::EVERY {
        for result in SpotResult::EVERY {
            let _ = m.spot_checks.get_or_create(&SpotLabel { kind, result });
        }
    }
    // As in the stage summary: no copy needed a read while none came.
    m.dedupe_hit_ratio.set(1.0);
    let r = registry.sub_registry_with_prefix("bb_bigbrotr");
    r.register(
        "live_lag_seconds",
        "Age of the oldest live copy that is received and not yet in an acknowledged epoch",
        m.live_lag_seconds.clone(),
    );
    r.register(
        "relays_without_live",
        "Listed relays outside the live budget, collected by the daily req revisit",
        m.relays_without_live.clone(),
    );
    r.register(
        "dedupe_hit_ratio",
        "The share of copies of known ids that the dedupe map answered without a read of the engine, since the start of collect",
        m.dedupe_hit_ratio.clone(),
    );
    r.register(
        "spot_checks",
        "Spot checks of the claims of relays, by kind and result",
        m.spot_checks.clone(),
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

/// The unit of a sample name by the name rule of docs/spec/code.md#metrics: `timestamp_seconds`, `seconds`, `bytes`
/// or `ratio`, alone or before `_total`. A count or a state has no unit suffix: `None`.
pub(crate) fn unit(name: &str) -> Option<&'static str> {
    let base = name.strip_suffix("_total").unwrap_or(name);
    UNITS.into_iter().find(|u| base.ends_with(&format!("_{u}")))
}

/// The unit suffixes of the name rule; `timestamp_seconds` comes before `seconds`, which it ends with.
const UNITS: [&str; 4] = ["timestamp_seconds", "seconds", "bytes", "ratio"];

/// The metrics reference as Markdown: a header and one row per metric.
pub(crate) fn markdown(rows: &[Row]) -> String {
    let cells = |r: &Row| {
        vec![
            format!("`{}`", r.name),
            r.kind.clone(),
            r.unit.unwrap_or_default().to_owned(),
            r.help.clone().unwrap_or_default(),
        ]
    };
    table(&["Metric", "Type", "Unit", "Help"], rows.iter().map(cells))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// One row of the tables of docs/spec/flow.md#metrics: the metric, its type and its unit.
    #[derive(Debug)]
    struct SpecRow {
        name: String,
        kind: String,
        unit: String,
    }

    /// The rows of the tables between `<a id="metrics">` and the next anchor of `flow`, in a table whose header has
    /// `Metric`, `Type` and `Unit`. The name is the first `bb_` word in backticks of the `Metric` cell, without its
    /// `{…}`. No prose line is read. In such a table, a line that is not the separator is a row: a row with fewer
    /// cells than the header names, or with no `bb_` name in backticks, is an error, never skipped.
    fn spec_rows(flow: &str) -> Result<Vec<SpecRow>, String> {
        const ANCHOR: &str = "<a id=\"metrics\">";
        let start = flow.find(ANCHOR).expect("no metrics anchor") + ANCHOR.len();
        let section = &flow[start..];
        let section = &section[..section.find("<a id=").unwrap_or(section.len())];
        let mut rows = Vec::new();
        // The columns of Metric, Type and Unit in the table that the line is in; `None` out of such a table.
        let mut columns: Option<Option<[usize; 3]>> = None;
        for line in section.lines().map(str::trim) {
            if !line.starts_with('|') {
                columns = None;
                continue;
            }
            // A line `|` alone has no cell; a missing last `|` leaves the last cell out, so the row is short.
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            let cells = parts.get(1..parts.len() - 1).unwrap_or_default();
            let Some(header) = columns else {
                let at = |h: &str| cells.iter().position(|c| *c == h);
                columns = Some(
                    at("Metric")
                        .zip(at("Type"))
                        .zip(at("Unit"))
                        .map(|((m, t), u)| [m, t, u]),
                );
                continue;
            };
            let Some([m, t, u]) = header else { continue };
            let separator = !cells.is_empty()
                && cells
                    .iter()
                    .all(|c| !c.is_empty() && c.bytes().all(|b| b == b'-' || b == b':'));
            if separator {
                continue;
            }
            if cells.len() <= m.max(t).max(u) {
                return Err(format!("a row with too few cells: {line}"));
            }
            let Some(name) = cells[m]
                .split('`')
                .skip(1)
                .step_by(2)
                .find(|w| w.starts_with("bb_"))
            else {
                return Err(format!("a row with no `bb_` name in backticks: {line}"));
            };
            rows.push(SpecRow {
                name: name.split('{').next().unwrap_or(name).to_owned(),
                kind: cells[t].to_owned(),
                unit: cells[u].to_owned(),
            });
        }
        Ok(rows)
    }

    /// Why `row` breaks the name rule of docs/spec/code.md#metrics by its type and unit, or `None`.
    fn breaks_rule(row: &SpecRow) -> Option<String> {
        let family = match row.kind.as_str() {
            "counter" => match row.name.strip_suffix("_total") {
                Some(family) => family,
                None => return Some(format!("{}: a counter ends with _total", row.name)),
            },
            "gauge" | "histogram" if row.name.ends_with("_total") => {
                return Some(format!("{}: only a counter ends with _total", row.name));
            }
            "gauge" | "histogram" => row.name.as_str(),
            other => return Some(format!("{}: no type {other}", row.name)),
        };
        let ok = match row.unit.as_str() {
            "seconds" => family.ends_with("_seconds") && !family.ends_with("_timestamp_seconds"),
            u @ ("timestamp_seconds" | "bytes" | "ratio") => family.ends_with(&format!("_{u}")),
            "count" | "state" => !["_seconds", "_bytes", "_ratio"]
                .iter()
                .any(|s| family.ends_with(s)),
            other => return Some(format!("{}: no unit {other}", row.name)),
        };
        (!ok).then(|| {
            format!(
                "{}: the name breaks the rule of the unit {}",
                row.name, row.unit
            )
        })
    }

    /// The names of the registered descriptors, in the order of the debug form of `registry`, each after the prefix
    /// of its sub-registry. The encoder leaves out a family with no series, and the registry lists its metrics in no
    /// other way.
    fn descriptors(registry: &Registry) -> Vec<String> {
        let debug = format!("{registry:?}");
        let mut names = Vec::new();
        let mut prefix = "";
        for (i, _) in debug.match_indices('"') {
            let before = &debug[..i];
            let quoted = debug[i + 1..].split('"').next().unwrap_or("");
            if before.ends_with("Prefix(") {
                prefix = quoted;
            } else if before.ends_with("Descriptor { name: ") {
                names.push(format!("{prefix}_{quoted}"));
            }
        }
        names
    }

    /// Why the metrics of a registry break docs/spec/code.md#metrics against the rows of flow.md: a family with no
    /// HELP text, a family name with a kept suffix, a metric with no row of its exact name and type, or a registered
    /// metric that is not in the reference.
    fn registry_errors(registry: &Registry, spec: &[SpecRow]) -> Vec<String> {
        const KEPT: [&str; 8] = [
            "_total", "_count", "_sum", "_bucket", "_gcount", "_gsum", "_created", "_info",
        ];
        let rows = reference(registry);
        // The encoder leaves out a family with no series, and the registry lists its metrics in no other way.
        let registered = descriptors(registry).len();
        let mut errors = Vec::new();
        if rows.len() != registered {
            errors.push(format!(
                "{registered} registered metrics, {} in the reference",
                rows.len()
            ));
        }
        for row in &rows {
            let family = match row.kind.as_str() {
                "counter" => row.name.strip_suffix("_total").unwrap_or(&row.name),
                _ => row.name.as_str(),
            };
            if row.help.is_none() {
                errors.push(format!("{family}: no HELP text"));
            }
            if let Some(kept) = KEPT.iter().find(|k| family.ends_with(*k)) {
                errors.push(format!("{family}: the family name ends with {kept}"));
            }
            match spec.iter().find(|s| s.name == row.name) {
                None => errors.push(format!("{}: no row in flow.md#metrics", row.name)),
                Some(s) if s.kind != row.kind => {
                    errors.push(format!(
                        "{}: registered as {}, the row says {}",
                        row.name, row.kind, s.kind
                    ));
                }
                Some(_) => {}
            }
        }
        errors
    }

    fn flow_md() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/flow.md");
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    // Property: every metric of every crate's registry has a HELP line and a name of the rule of
    // docs/spec/code.md#metrics (erratum of plan PR #1299): no family name ends with a kept suffix, each row of the
    // tables of flow.md#metrics obeys the name rule by its type and unit, each registered metric has a row of its
    // exact name and type, and the reference has a row for every registered metric.
    // Source of truth: the tables of docs/spec/flow.md#metrics, read from the file; the text exposition of the
    // registry, the bytes that a scrape gets; the registered descriptors, counted in the debug form of the registry.
    #[test]
    fn every_metric_has_help_and_unit() {
        let spec = spec_rows(&flow_md()).unwrap();
        assert!(spec.iter().any(|r| r.name == "bb_bigbrotr_admitted_total"
            && r.kind == "counter"
            && r.unit == "count"));
        let mut errors = registry_errors(&reference_registry(), &spec);
        errors.extend(spec.iter().filter_map(breaks_rule));
        assert!(errors.is_empty(), "{errors:#?}");
    }

    // Property: the check above fails on a metric whose name is only a prefix of a row, on a kept suffix, and on a
    // registered metric that a scrape leaves out; and the rule fails on a row whose name does not end with its unit.
    // Source of truth: the cases of the Spec answer on PR #1293, written here by hand.
    #[test]
    fn every_metric_check_fails_on_a_bad_name() {
        let spec = spec_rows(&flow_md()).unwrap();
        let mut prefix = Registry::default();
        prefix.sub_registry_with_prefix("bb_store").register(
            "cold",
            "Cold",
            Gauge::<i64>::default(),
        );
        assert_eq!(
            registry_errors(&prefix, &spec),
            ["bb_store_cold: no row in flow.md#metrics"]
        );

        let mut kept = Registry::default();
        kept.sub_registry_with_prefix("bb_test").register(
            "queue_count",
            "Queue",
            Gauge::<i64>::default(),
        );
        let errors = registry_errors(&kept, &spec);
        assert!(
            errors.contains(&"bb_test_queue_count: the family name ends with _count".to_owned()),
            "{errors:?}"
        );

        let mut empty = Registry::default();
        empty.register(
            "bb_store_parts_max",
            "Parts",
            Family::<SpotLabel, Gauge>::default(),
        );
        assert_eq!(
            registry_errors(&empty, &spec),
            ["1 registered metrics, 0 in the reference"]
        );
        // `registry()` has families with no series, so only `reference_registry()` passes.
        assert_ne!(registry_errors(&registry().0, &spec), Vec::<String>::new());

        let text = "<a id=\"metrics\"></a>\n\
                    | Stage | Metric | Type | Unit | Question |\n|---|---|---|---|---|\n\
                    | | `bb_test_bytes_received_total` | counter | bytes | |\n\
                    | | `bb_test_wait_seconds{step}` | histogram | seconds | |\n\
                    A prose line with `bb_test_prose_total` | counter | bytes |\n\
                    <a id=\"alerts\"></a>\n| Metric | Type | Unit |\n|---|---|---|\n| `bb_test_after_total` | gauge | count |\n";
        let rows = spec_rows(text).unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["bb_test_bytes_received_total", "bb_test_wait_seconds"]
        );
        assert_eq!(
            rows.iter().filter_map(breaks_rule).collect::<Vec<_>>(),
            ["bb_test_bytes_received_total: the name breaks the rule of the unit bytes"]
        );
        for (bad, why) in [
            (
                "| | `bb_census_new_total` | gauge |",
                "a row with too few cells",
            ),
            (
                "| | bb_census_other_total | gauge | rows | |",
                "a row with no `bb_` name in backticks",
            ),
            (
                "| | | gauge | count | |",
                "a row with no `bb_` name in backticks",
            ),
            ("|", "a row with too few cells"),
        ] {
            let text = format!(
                "<a id=\"metrics\"></a>\n| Stage | Metric | Type | Unit | Question |\n|---|---|---|---|---|\n\
                 | | `bb_test_rows` | gauge | count | |\n{bad}\n"
            );
            let error = spec_rows(&text).unwrap_err();
            assert!(error.starts_with(why), "{bad}: {error}");
        }
        for (name, kind, unit, ok) in [
            ("bb_a_time_timestamp_seconds", "gauge", "seconds", false),
            (
                "bb_a_time_timestamp_seconds",
                "gauge",
                "timestamp_seconds",
                true,
            ),
            ("bb_a_lag_seconds", "gauge", "seconds", true),
            ("bb_a_rows", "gauge", "count", true),
            ("bb_a_rows_total", "gauge", "count", false),
            ("bb_a_rows", "counter", "count", false),
            ("bb_a_free_ratio", "gauge", "state", false),
            ("bb_a_rows", "summary", "count", false),
            ("bb_a_rows", "gauge", "rows", false),
        ] {
            let row = SpecRow {
                name: name.into(),
                kind: kind.into(),
                unit: unit.into(),
            };
            assert_eq!(breaks_rule(&row).is_none(), ok, "{row:?}");
        }
    }

    // Property: no registered metric has a label named `relay`, `url` or `host`, and no label value holds a URL or a
    // host: each value is one lower-case word, or the name of an alert rule. Every series of this crate exists from the
    // start; a family of another crate with a free-text label has one series in the reference registry, so that its
    // label name shows.
    // Source of truth: docs/spec/code.md#metrics ("No per-relay label"); the text exposition of the registry.
    #[test]
    fn no_relay_label() {
        let registry = reference_registry();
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
                // `le` is the bucket bound of a histogram sample (OpenMetrics), a number.
                if name == "le" {
                    continue;
                }
                assert!(!["relay", "url", "host"].contains(&name), "{line}");
                if name == "alert" {
                    assert!(crate::alerts::rule(value).is_some(), "{line}");
                    labels += 1;
                    continue;
                }
                assert!(
                    !value.is_empty() && value.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                    "{line}"
                );
                labels += 1;
            }
        }
        // 5 x 3 spot checks with two labels each; the 12 verdicts of admission; one answer; one table in each of the two
        // table families; one step on each of the 13 bucket samples, the sum and the count of the chain histogram;
        // one pool in each of the two permit families; one method of the received bytes; one socket state; one state
        // and health of the census relays; one job of the lags of maintain; one series per alert rule.
        let rules = crate::alerts::RULES.len();
        assert_eq!(
            labels,
            15 * 2 + 12 + 1 + 2 + (13 + 2) + 2 + 1 + 1 + 2 + 1 + rules
        );
    }

    // Property: the registry that `/metrics` serves and the one that the reference reads hold the same metrics of the
    // same crates, so a crate registered in only one of them fails here; and the descriptors are read with their
    // prefix, so a crate is told apart from another.
    // Source of truth: the registered descriptors, read in the debug form of each registry; the prefix of each crate
    // (docs/spec/code.md#metrics), written here by hand.
    #[test]
    fn served_and_reference_registries_agree() {
        let served = descriptors(&registry().0);
        assert_eq!(served, descriptors(&reference_registry()));
        for name in [
            "bb_core_permits_bytes",
            "bb_core_permits_capacity_bytes",
            "bb_net_requests",
            "bb_store_parts_max",
            "bb_bigbrotr_live_lag_seconds",
            "bb_bigbrotr_admitted",
            "bb_census_canary_ok",
            "bb_jobs_alerts_firing",
        ] {
            assert!(served.iter().any(|n| n == name), "{name}: {served:?}");
        }
        let (mut more, _) = registry();
        let _ = bigbrotr_net::metrics::register(&mut more);
        assert_ne!(descriptors(&more), served);
    }

    // Property: no two crates register the same name in the served registry, so a scrape has one family per name;
    // a crate that registers a name of another crate is found by name, and its scrape repeats the family, which no
    // OpenMetrics reader takes.
    // Source of truth: the registered descriptors, read in the debug form of each registry; the OpenMetrics text
    // format (a MetricFamily name is unique in an exposition).
    #[test]
    fn no_name_twice() {
        let twice = |registry: &Registry| {
            let mut names = descriptors(registry);
            names.sort();
            let mut seen: Vec<String> = names
                .windows(2)
                .filter(|w| w[0] == w[1])
                .map(|w| w[0].clone())
                .collect();
            seen.dedup();
            seen
        };
        assert_eq!(twice(&registry().0), Vec::<String>::new());

        let (mut clash, _) = registry();
        let _ = register(&mut clash);
        let names = twice(&clash);
        assert!(
            names.contains(&"bb_bigbrotr_live_lag_seconds".to_owned()),
            "{names:?}"
        );
        let mut text = String::new();
        prometheus_client::encoding::text::encode(&mut text, &clash).unwrap();
        assert_eq!(
            text.matches("# TYPE bb_bigbrotr_live_lag_seconds gauge\n")
                .count(),
            2
        );
    }

    // Property: the reference has one row per TYPE line, the sample name of a counter ends in `_total`, the unit is
    // the unit suffix of the name rule (none for a count), and a `|` in a HELP text cannot break the table.
    // Source of truth: the OpenMetrics text format (a counter family `x` is sampled as `x_total`); the name rule of
    // docs/spec/code.md#metrics; the rows written here by hand.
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
                    unit: None,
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
        assert!(md.contains("| `bb_test_reads_total` | counter | - | Reads \\| writes. |"));
        assert_eq!(unit("bb_net_read_pause_seconds_total"), Some("seconds"));
        assert_eq!(unit("bb_store_disk_free_min_bytes"), Some("bytes"));
        assert_eq!(
            unit("bb_census_last_round_timestamp_seconds"),
            Some("timestamp_seconds")
        );
        assert_eq!(unit("bb_net_requests_total"), None);
    }
}
