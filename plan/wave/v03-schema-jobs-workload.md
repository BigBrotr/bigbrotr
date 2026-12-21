Title: The INSERT … SELECT and SELECT statements of the bulk door run in the ClickHouse workload jobs, each under a memory limit from the ClickHouse share
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store-ops
Depends on: #1940

**Goal.** Each `INSERT … SELECT` and `SELECT` of the bulk door runs in the workload `jobs` under a memory limit that `migrate` derives from the machine, so a heavy statement fails alone and the writer goes on.

**Context.** `docs/spec/flow.md#jobs-limits` (the rule, its start values, why `BACKUP`, `RESTORE` and `OPTIMIZE` are outside it) and its `DECISIONS.md` row; the risk review of 2026-12-21, risk 4. Today only `reader` is limited (`migrations/clickhouse/0006_reader.sql`). maintain sends rebuild, repair, scrub and the reads of `backup verify` as `admin` through one door, `store::ops::bulk::Ids::tag` (`crates/store/src/ops/bulk.rs`). #1940 gives `migrate` the share and the cores: the same input here. The jobs crate of v0.4 uses the door (#1987). The writers' workload `writes` stays a finding on #674.

**Design.** `migrate`, at each run: `CREATE WORKLOAD IF NOT EXISTS jobs IN all` and then its settings, `priority = 2`, `max_concurrent_threads = max(1, cores / 4)`; the profile `bb_jobs` (no user) with `max_memory_usage = share / 3`, `max_bytes_before_external_group_by` and `max_bytes_before_external_sort` = share / 6, `workload = 'jobs'`. The door applies `bb_jobs` to each `INSERT … SELECT` and `SELECT` it tags (by the setting `profile`, which 26.8 takes in a query); `BACKUP`, `RESTORE` and `OPTIMIZE` keep their settings. The test kit passes one fixed set of values, as in #1940. Hostile, race and restricted cases: a statement above its limit (code 241, reported; the writer goes on); two databases that migrate at once; one core (threads 1). Out of scope: the reader limits (#1940), merges, the slices of the jobs (v0.4).

**Acceptance**
- [ ] A migrate test at the ClickHouse shares of `memory = "6GB"` and `"24GB"`, with 4 and 28 cores, reads `system.workloads` and `system.settings_profile_elements` and finds the derived values; a second run with other values replaces them; a run killed between the workload and the profile is completed by the next (fault injection)
- [ ] `bulk::limit_enforced`: with a test limit, an `INSERT … SELECT` whose `IN` set needs more than it (a set does not spill) fails with code 241 through the door (its `system.query_log` row in workload `jobs`) and passes without the door, its `memory_usage` above the limit
- [ ] On a ClickHouse with `mem_limit` at the share of `"6GB"`, a door statement that needs more than its limit fails with code 241, and an `INSERT` of the writer at the same time succeeds
- [ ] `docs/spec/flow.md#jobs-limits` names each formula (Spec change line)
