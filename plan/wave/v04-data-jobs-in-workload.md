Title: Every statement of the jobs crate goes through the bulk door, so it runs in the ClickHouse workload jobs under its memory limit
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data, data-io
Depends on: #1987, v03-schema-jobs-workload

**Goal.** No statement of `crates/jobs` reaches ClickHouse but through `Store::job_query`, so each one runs in the workload `jobs` with the memory limit of `docs/spec/flow.md#jobs-limits`, fails alone above it, and never takes the memory of the writer.

**Context.** `docs/spec/flow.md#jobs-limits` (Release: v0.4, the statements of the jobs crate in `jobs`) and its `DECISIONS.md` row; the risk review of 2026-12-21, risk 4, and the review of PR #2102 at db31921e, must-fix 2. The door: `Store::job_query` (#v03-ops-job-query-door), the one public path from `crates/jobs` to ClickHouse; its profile `bb_jobs`: #v03-schema-jobs-workload. The runner and the SQL loader: #1987 (`stats::run::days`, `stats::sql::load`). Why: one `overlap` month took 12.8 GB (measured), against a ClickHouse share of 5.49 GB at `memory = "11GB"`; at the server limit the engine stops any query, an `INSERT` of the writer too (#2025). A statement over its limit fails with code 241 and its job tries again at its next run (`docs/spec/statistics.md#day-job`: the step is `failed`, its `done_ins` kept).

**Design.** `stats::run` sends each statement as `store.job_query(sql, kind)`, with `kind` the name of its SQL file; the io commands of `crates/jobs/src/io/` that are built send theirs the same way. One text check in `crates/jobs/tests/layers.rs` (lane data). Out of scope: the limits themselves (#v03-schema-jobs-workload), the slices of the day pass (#v04-data-day-pass-slices) and of `overlap` (#698).

**Acceptance**
- [ ] `run::statement_in_jobs_workload` (real engines): a block of `stats::run::days` has in `system.query_log` a `bulk:` id named after its SQL file, `Settings['workload']` = `jobs`, and the `max_memory_usage` that `system.settings_profile_elements` gives for `bb_jobs`
- [ ] `run::statement_over_limit`: with the test limit of the test kit, a job statement whose `IN` set needs more fails with code 241, `days` returns that error for its block, and the block wrote no row, by the test's own count
- [ ] `layers::jobs_only_through_the_door` (`crates/jobs/tests/layers.rs`): fails on a planted call of a ClickHouse client of its own in a `.rs` file of `crates/jobs/`, passes without it
