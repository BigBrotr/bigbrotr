Title: A metric is named after the part it measures, the reference lists its labels, and bb_build_info names the version
Type: Task
Labels: critical
Milestone: v0.3
Lane: app, core

**Goal.** No metric name holds a crate name that is no word of `status`, and `bigbrotr schema metrics` is enough to write a rule.

**Context.** `docs/spec/code.md#metrics` (the prefix rule and its reason, `Labels`, `bb_build_info`), `docs/spec/flow.md#metrics` (the tables, which a gate test of `crates/bigbrotr/src/metrics/mod.rs` reads). Of the 32 metrics of 2026-12-22, six carry such a crate name: `bb_bigbrotr_live_lag_seconds`, `bb_bigbrotr_spot_checks_total`, `bb_bigbrotr_relays_without_live`, `bb_bigbrotr_clock_offset_seconds`, `bb_core_permits_bytes`, `bb_core_permits_capacity_bytes`. The reference has the columns Metric, Type, Unit, Help; the labels are inside the help sentence.

**Design.** The sub-registry of `crates/bigbrotr` registers `bb_collect_live_lag_seconds`, `bb_collect_spot_checks_total`, `bb_collect_relays_without_live` and `bb_host_clock_offset_seconds`; that of `crates/core` registers `bb_permits_bytes` and `bb_permits_capacity_bytes`. `bb_store_`, `bb_net_` and `bb_census_` stay: each is a part. `bb_build_info{version, commit}` is a gauge of 1 in every role. `metrics::reference` gains the column `Labels` with the label names of each family, from the registry, and the help sentences lose their label lists. The same pull request changes every consumer: the rows of `flow.md#metrics`, the alert rules and the generated Prometheus rules file, `docs/guide/`. No old name stays. Out of scope: the metrics of the verdict (#v03-app-verdict-for-machines).

**Acceptance**
- [ ] `metrics::names_follow_the_part`: every family of the reference registry starts with `bb_collect_`, `bb_store_`, `bb_net_`, `bb_permits_`, `bb_census_`, `bb_host_` or is `bb_build_info`; the rows of `docs/spec/flow.md#metrics` name the same families
- [ ] `metrics::reference_has_labels`: the reference of `schema metrics` has five columns, and the `Labels` cell of each family equals the label names of its series
- [ ] `/metrics` of collect serves `bb_build_info{version="…",commit="…"} 1`
- [ ] `git grep -n -e bb_bigbrotr_ -e bb_core_ -- crates docs deploy tests` finds nothing
