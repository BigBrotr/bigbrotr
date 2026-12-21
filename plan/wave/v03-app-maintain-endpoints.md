Title: maintain serves /healthz, /readyz and /metrics with the alert and job lag metrics, and health maintain gives its readiness
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #558, #622, #625

**Goal.** maintain has the endpoints of every role, so Prometheus and the Compose health check read it, and the generated rules file reads a metric that exists.

**Context.** `cli::Role` has only `collect` and `census` (`crates/bigbrotr/src/cli/mod.rs:134`), and `maintain::role` (`crates/bigbrotr/src/maintain.rs:33-145`) serves nothing. Spec: `docs/spec/deploy.md#monitoring` (the endpoints; `/readyz` of maintain, added by this plan; port 9467 in the table of services; `BIGBROTR_METRICS_LISTEN`), `docs/spec/code.md#metrics` (each crate registers with its prefix), `docs/spec/flow.md#metrics` (the alert rows and the job lag rows, named `bb_bigbrotr_*` by this plan: maintain measures them in the crate `bigbrotr`, and no crate `jobs` exists before v0.4). The rules file (`crates/bigbrotr/src/alerts/rules_file.rs`) reads `bb_jobs_alerts_firing`, which no process serves. The evaluation, the delivery and the tick: #558, #622, #625. The health check of maintain in the release Compose: #564.

**Design.** `Role::Maintain` in `metrics::serving`; the tick sets `bb_bigbrotr_alerts_firing{alert}`, counts `bb_bigbrotr_notify_failed_total` and `bb_bigbrotr_heartbeat_sent_total`, and sets `bb_bigbrotr_job_lag_seconds{job}` for `backup` and `compact` by the rows of `docs/spec/flow.md#metrics` (the compaction run keeps the end of the oldest run that left a harmed partition in the checkpoint of its job row `compact`). `/readyz`: 200 while a tick ended in the last 30 s with both engines answering, else 503 with the reason; `health maintain` is the same check. The rules file reads the new name. Hostile, race and restricted cases: a scrape during a tick (one consistent set); an engine down (`/readyz` 503, `/healthz` 200); a port that is taken (exit 1 with the address).

**Acceptance**
- [ ] `maintain::endpoints` (real engines): `/healthz` answers 200, `/readyz` 200 after the first tick and 503 with the reason while ClickHouse is stopped; `bigbrotr health maintain` exits 0 and 1 in the same states
- [ ] `maintain::alert_metrics`: a forced `BackupLate` sets `bb_bigbrotr_alerts_firing{alert="BackupLate"}` to 1 and to 0 after it resolves; a dead webhook adds to `bb_bigbrotr_notify_failed_total`; each heartbeat adds 1 to `bb_bigbrotr_heartbeat_sent_total`
- [ ] `maintain::job_lags` (injected clock): a backup 3 h old gives a `backup` lag of 3 h and no series without a target; a compaction run that leaves a pruned partition gives a `compact` lag from the end of that run, and 0 after the run that compacts it
- [ ] `alerts::rules_file_matches_code` passes with `bb_bigbrotr_alerts_firing`, and `bigbrotr schema metrics` lists each new metric with its row of `docs/spec/flow.md#metrics`
