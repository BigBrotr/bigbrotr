Title: Every metric has the prefix of the part it measures, and health with no role, bb_verdict and the info family bb_build give the verdict to machines
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core, collect, measure
Depends on: #558

**Goal.** No metric name holds a crate name, and one call of cron or one scrape answers "is the installation alive".

**Context.** `docs/spec/code.md#metrics` (the prefixes, the info family `bb_build`, `bb_verdict`, the one alert metric `bb_jobs_alerts_firing{alert}`, the column `Labels`), `docs/spec/flow.md#metrics` (the tables, which `metrics::every_metric_has_help_and_unit` reads; no family name ends with a kept suffix such as `_info`), `docs/spec/cli.md#short-commands` (`health [<role>]`). Ten names carry a crate: `bb_bigbrotr_admitted_total`, `bb_bigbrotr_live_lag_seconds`, `bb_bigbrotr_unserved_ids_total`, `bb_bigbrotr_spot_checks_total`, `bb_bigbrotr_relays_without_live`, `bb_bigbrotr_fallback_queue`, `bb_bigbrotr_dedupe_hit_ratio`, `bb_bigbrotr_clock_offset_seconds`, `bb_core_permits_bytes`, `bb_core_permits_capacity_bytes`. They are in `collect/metrics.rs`, `admit.rs` and `history.rs`, and `crates/replay/src/loadtest/` reads them. Texts outside the tables keep them too: `flow.md#idle-pools`, `collect.md` ("Unserved ids", "Where counters go"), `code.md` (the rows "Caused by the relay", `OversizedTwoForms` and `idle`). `status` exits 0 with any verdict, and no metric holds the verdict.

**Design.** The first seven register under `bb_collect_`, the clock as `bb_host_clock_offset_seconds`, the permits as `bb_permits_bytes` and `bb_permits_capacity_bytes`; `bb_store_`, `bb_net_`, `bb_census_` and `bb_jobs_` stay. The info family `bb_build` has the labels `version` and `commit`. maintain sets `bb_verdict{state}` (1 for the state of now) and `bb_jobs_backup_last_success_timestamp_seconds` at each tick from the evaluation of #558; `bb_jobs_alerts_firing{alert}` stays the one alert metric. `metrics::reference` gains the column `Labels`. `health` with no role reads what `status` reads and exits 0 for `ok` and `warn`, 1 for `fail` with the reason on stderr. The same pull request changes the rows of `flow.md#metrics`, the texts above, the alert rules and the generated rules file.

**Acceptance**
- [ ] `metrics::names_follow_the_part`: every family starts with `bb_collect_`, `bb_store_`, `bb_net_`, `bb_permits_`, `bb_census_`, `bb_host_`, `bb_jobs_`, or is `bb_build` or `bb_verdict`; `metrics::every_metric_has_help_and_unit` passes on the rows of `docs/spec/flow.md#metrics`
- [ ] `metrics::reference_has_labels`: the reference has five columns, and the `Labels` cell of each family equals the label names of its series
- [ ] `metrics::build_and_verdict`: a scrape of collect has `bb_build_info{version="…",commit="…"} 1`; with a firing `BackupLate`, a scrape of maintain has `bb_verdict{state="warn"} 1` and `bb_verdict{state="ok"} 0`
- [ ] `metrics::last_backup_time`: after a backup job that ended at T, `bb_jobs_backup_last_success_timestamp_seconds` is T in Unix seconds
- [ ] `health::installation_follows_the_verdict` (real engines, injected clock): `ok` and `warn` exit 0 with no output; a collect row 31 s old exits 1 with `RoleDown` on stderr; PostgreSQL stopped exits 1
- [ ] `metrics::no_crate_prefix`: no registry of `crates/*/src` has the prefix `bb_bigbrotr` or `bb_core` (`sub_registry_with_prefix`), no metric name of `docs/spec` and no rule of the generated rules file has one, and the line `Built today:` of `flow.md#metrics` is gone
