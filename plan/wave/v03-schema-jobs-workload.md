Title: The INSERT … SELECT and SELECT statements of the bulk door run in the ClickHouse workload jobs, each under a memory limit from the ClickHouse share, the statements of the jobs crate too
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store-ops
Depends on: #1940, v03-ops-job-query-door

**Goal.** Each `INSERT … SELECT` and `SELECT` of the bulk door runs in the workload `jobs` under a memory limit that `migrate` derives from the machine, so a heavy statement fails alone and the writer goes on; the jobs crate of v0.4 uses the same door.

**Context.** `docs/spec/flow.md#jobs-limits` (the rule, its start values, what is outside it) and its `DECISIONS.md` row; the risk review of 2026-12-21, risk 4. Only `reader` is limited today. maintain sends rebuild, repair, scrub and the reads of `backup verify` as `admin` through one door, `store::ops::bulk::Ids::tag`; `crates/jobs` reaches it as `Store::job_query` (#v03-ops-job-query-door). #1940 gives `migrate` the share and the cores: the same input here. The v0.4 runner (#1987) sends its statements through it, checked by #v04-data-jobs-in-workload.

**Design.** `migrate`, at each run: `CREATE WORKLOAD IF NOT EXISTS jobs IN all` and then its settings, `priority = 2`, `max_concurrent_threads = max(1, cores / 4)`; the profile `bb_jobs` (no user) with `max_memory_usage = share / 3`, `max_bytes_before_external_group_by` and `max_bytes_before_external_sort` = share / 6, `workload = 'jobs'`. The door applies `bb_jobs` to each `INSERT … SELECT` and `SELECT` it tags (by the setting `profile`, which 26.8 takes in a query); `BACKUP`, `RESTORE` and `OPTIMIZE` keep their settings. `Store::job_query` applies `bb_jobs` the same way. The test kit passes one fixed set of values, as in #1940. Hostile, race and restricted cases: a statement above its limit (code 241, reported); two databases that migrate at once; one core (threads 1). Out of scope: the reader limits (#1940), merges.

**Acceptance**
- [ ] A migrate test at the ClickHouse shares of `memory = "6GB"` and `"24GB"`, with 4 and 28 cores, reads `system.workloads` and `system.settings_profile_elements` and finds the derived values; a second run with other values replaces them
- [ ] `bulk::limit_enforced`: with a test limit, an `INSERT … SELECT` whose `IN` set needs more than it (a set does not spill) fails with code 241 through the door (`Settings['workload']` of its `system.query_log` row is `jobs`) and passes without the door, its `memory_usage` above the limit
- [ ] `bulk::job_query_in_workload`: a test of `crates/store/tests/` sends a `SELECT` through `Store::job_query`; `Settings['workload']` of its `system.query_log` row is `jobs`, and its `max_memory_usage` is the value of `bb_jobs` in `system.settings_profile_elements`
- [ ] `docs/spec/flow.md#jobs-limits` names each formula (Spec change line)

Harden-phase boxes: on #2114 (build first, 2026-12-21).
