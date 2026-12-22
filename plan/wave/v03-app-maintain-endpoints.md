Title: maintain serves /healthz, /readyz and /metrics with the metrics of the alerts, and health maintain gives its readiness
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #558, #622

**Goal.** maintain has the endpoints of every role, so Prometheus and the Compose health check read it, and the generated rules file reads a metric that exists.

**Context.** `docs/spec/deploy.md#monitoring` (the endpoints; `/readyz` of maintain; the port 9467 in the table of services; `BIGBROTR_METRICS_LISTEN`), `docs/spec/code.md#metrics`, `docs/spec/flow.md#metrics` (the alert rows). `metrics::serving` and `cli::Role` (`crates/bigbrotr/src/metrics/serve.rs`, `crates/bigbrotr/src/cli/mod.rs`) know collect and census only, and `maintain::role` (`crates/bigbrotr/src/maintain.rs`) serves nothing, so `bb_jobs_alerts_firing`, which the rules file reads (`crates/bigbrotr/src/alerts/rules_file.rs`), comes from no process. The evaluation and the delivery are #558 and #622. Two issues need this one: the verdict on a scrape (#2421) and the health check in the release Compose (#564).

**Design.** `Role::Maintain` in `metrics::serving`. Each tick sets `bb_jobs_alerts_firing{alert}` for every rule, 0 or 1, from the evaluation of that tick; the courier counts `bb_jobs_notify_failed_total` and `bb_jobs_heartbeat_sent_total`. A tick sets its values together, so a scrape during a tick reads one evaluation. `/readyz` is 200 while a tick that both engines answered ended in the last 30 s, else 503 with the reason; `bigbrotr health maintain` is the same check. A port that is taken exits 1 with the address, before the first tick. Out of scope: the lag of the jobs (#v04-app-job-lag), the tick with the jobs (#625).

**Acceptance**
- [ ] `maintain::endpoints` (real engines): `/healthz` is 200; `/readyz` is 503 before the first tick, 200 after it, and 503 with the reason while ClickHouse does not answer; `bigbrotr health maintain` exits 0 and 1 in the same states
- [ ] `maintain::alert_metrics`: a forced `BackupLate` sets `bb_jobs_alerts_firing{alert="BackupLate"}` to 1, and to 0 after it ends, while every other rule has its series at 0; a webhook that refuses adds to `bb_jobs_notify_failed_total`, and each heartbeat adds 1 to `bb_jobs_heartbeat_sent_total`
- [ ] `alerts::rules_file_matches_code` passes on the series that a scrape of maintain gives, and `metrics::every_metric_has_help_and_unit` on its rows of `docs/spec/flow.md#metrics`
