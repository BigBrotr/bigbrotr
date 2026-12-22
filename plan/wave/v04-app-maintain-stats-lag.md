Title: maintain serves the lag of the statistics: the age of the oldest closed insert day that a statistics table has not done
Type: Feature
Milestone: v0.4
Lane: app
Depends on: v03-app-maintain-endpoints, #2001

**Goal.** `bb_bigbrotr_job_lag_seconds{job="stats"}` tells how far the statistics are behind the record, so an operator sees a day job that does not keep up.

**Context.** `docs/spec/flow.md#metrics` (the row `statistics`: an insert day closed → its job done in every statistics table, the oldest closed insert day above the lowest `done_ins` of `derived`), `docs/spec/statistics.md#day-job` (the closed day, `done_ins`), `docs/spec/data.md#postgresql` (`derived`). maintain serves its metrics from #v03-app-maintain-endpoints and runs the day job from its job table from #2001. The design of the statistics jobs is plan PR #2146 (design L, merged); it keeps the job per insert day and `done_ins`, which this lag reads.

**Design.** At each tick maintain reads the newest closed insert day and the lowest `done_ins` of the statistics tables in `derived` (a table in `rebuilding` counts with its `done_ins`); the lag is now − the end of the first closed insert day above that lowest value, 0 when every table has done the newest closed day; no series before the first statistics table has a `derived` row. Hostile, race and restricted cases: a `derived` row of a table that this build does not know (skipped); a day that closes during the read (one snapshot); PostgreSQL down at a tick (the last value stays, `/readyz` says why).

**Acceptance**
- [ ] `maintain::stats_lag` (real engines, injected clock): two closed insert days and the day job done for the first gives the age of the end of the second; after the job of the second, 0
- [ ] `maintain::stats_lag_rebuilding`: a table in `rebuilding` whose `done_ins` is 3 days behind gives the lag of those 3 days; with no `derived` row of a statistics table there is no `stats` series
- [ ] `/metrics` of maintain lists the `stats` series, and `bigbrotr schema metrics` its row of `docs/spec/flow.md#metrics`
