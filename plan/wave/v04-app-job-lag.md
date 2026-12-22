Title: maintain serves the lag of its jobs: the statistics, the compaction and the backup
Type: Feature
Labels: critical
Milestone: v0.4
Lane: app, store-ops
Depends on: v03-app-maintain-endpoints, #625, #2001

**Goal.** `bb_jobs_lag_seconds{job}` says how far each job of maintain is behind the record, so an operator sees a job that does not keep up before an alert fires.

**Context.** `docs/spec/flow.md#metrics` (the three rows, and "What each job of maintain measures"), `docs/spec/statistics.md#day-job` (the closed day, `done_ins` of `derived`), `docs/spec/data.md#compaction` (the harm rules, the daily run), `docs/spec/deploy.md#backup`. maintain serves its metrics from #v03-app-maintain-endpoints, runs its daily jobs from #625 and the day job from #2001. The report of a compaction run (`crates/store/src/ops/compact.rs`, `Report`) names the partitions that it leaves (`waiting`, `held`, `no_room`), and nothing keeps since when.

**Design.** `compact` keeps `waits_since` in the checkpoint of its job row: the end of the first run that left a partition, removed by the run that leaves none; the current month is never one. At each tick maintain reads in one PostgreSQL snapshot the lowest `done_ins` of the statistics tables of `derived`, that value and the newest complete backup, and sets the three series: `stats` is the time since the end of the first closed insert day above the lowest `done_ins`, 0 when there is none; a table in `rebuilding` counts with its `done_ins`; the locators and a name that this build does not know do not count. With PostgreSQL down the values stay, and `/readyz` says why. No new alert.

**Acceptance**
- [ ] `maintain::lag_stats` (real engines, injected clock): with two closed insert days and the day job done for the first, the time since the end of the second; after its job 0; a table in `rebuilding` 3 days behind gives those 3 days; with no statistics table in `derived` there is no series
- [ ] `maintain::lag_compact`: a run with no go-ahead leaves a pruned partition: the lag counts from the end of that run, also after a second run that leaves it and after a restart of maintain; the run that rewrites it gives 0
- [ ] `maintain::lag_backup`: a backup that started 3 h ago gives 3 h; a failed run changes nothing; with no target there is no series
- [ ] `metrics::every_metric_has_help_and_unit` passes on the three rows of `docs/spec/flow.md#metrics`
