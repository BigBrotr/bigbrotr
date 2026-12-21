Title: The bulk statements of maintain run in the ClickHouse workload jobs, each under a memory limit from the ClickHouse share
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store-ops
Depends on: #1940

**Goal.** No job of `maintain` takes the CPU or the memory that the writer needs: each bulk statement runs in the workload `jobs` under a memory limit that `migrate` derives from the machine, so a heavy job fails alone and the chain goes on.

**Context.** `docs/spec/flow.md#jobs-limits` (the rule and its start values) and `DECISIONS.md` (row "The bulk statements of maintain and of the statistics jobs"); the risk review of 2026-12-21, risk 4. Today only `reader` is limited (`migrations/clickhouse/0006_reader.sql`). maintain sends its bulk statements as `admin` through one door, `store::ops::bulk::Ids::tag` (`crates/store/src/ops/bulk.rs`), and the `OPTIMIZE`s of compaction with the ids `compact_<database>_<table>` (`crates/store/src/ops/compact.rs`). #1940 gives `migrate` the share and the cores and sets the reader limits at each run: the same input here. The jobs crate of v0.4 uses the same door (#1987). The writers' workload `writes` stays a finding on #674.

**Design.** `migrate`, at each run: `CREATE WORKLOAD IF NOT EXISTS jobs IN all` and then its settings, `priority = 2`, `max_concurrent_threads = max(1, cores / 4)`; the profile `bb_jobs` (no user) with `max_memory_usage = share / 3`, `max_bytes_before_external_group_by` and `max_bytes_before_external_sort` = share / 6, `workload = 'jobs'`. The door applies `bb_jobs` to each bulk statement and to each `OPTIMIZE` of compaction: by the setting `profile` when ClickHouse 26.8 takes it in a query, else by those values, read once per run. The test kit passes one fixed set of values, as in #1940. Hostile, race and restricted cases: a statement above its limit (code 241, reported; the writer goes on); two databases that migrate at once; one core (threads 1). Out of scope: the reader limits (#1940), the slices of the jobs (v0.4).

**Acceptance**
- [ ] A migrate test at the ClickHouse shares of `memory = "6GB"` and `"24GB"`, with 4 and 28 cores, reads `system.workloads` and `system.settings_profile_elements` and finds the derived values; a second run with other values replaces them; a run killed between the workload and the profile is completed by the next (fault injection)
- [ ] `bulk::statements_run_in_jobs`: a rebuild insert, a `BACKUP` and a compaction `OPTIMIZE` of maintain each show in `system.query_log` the workload `jobs` and the derived `max_memory_usage`
- [ ] On a ClickHouse with `mem_limit` at the share of `"6GB"`, a bulk statement that needs more than its limit fails with code 241, and an `INSERT` of the writer at the same time succeeds
- [ ] `docs/spec/flow.md#jobs-limits` names each formula (Spec change line)
