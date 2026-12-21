Title: The day pass fills its working tables in slices, a created_at month at a time and each month in N parts by a hash of id, so a backfill day fits the memory limit of a job statement
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1994, v04-study-day-pass-memory

**Goal.** The day pass of each insert day fills `day_pairs`, `day_events` and `day_new` in the slices of `docs/spec/statistics.md#day-slices`, so that a backfill day runs within the memory limit of a job statement and the statistics never stop on it.

**Context.** `docs/spec/statistics.md#day-job` (the three `INSERT`s of the pass) and `#day-slices` (a month at a time, each month in N parts by `cityHash64(id) % N`; exact because all sightings of an event share `created_at` and `id`); the `DECISIONS.md` row "The day pass fills its working tables in slices". N, as a rule of the ClickHouse share: the row of the study #v04-study-day-pass-memory. The memory limit of a job statement: `docs/spec/flow.md#jobs-limits` (#v03-schema-jobs-workload). The pass and its restart: #1994 (`jobs::stats::day::pass`). The risk review of 2026-12-21, risk 5, and the review of PR #2102.

**Design.** `jobs::stats::day::pass` reads the months of the day once (`SELECT DISTINCT mon(created_at)` of the rows with `ins = d` in `sightings` and `events`) and N from the share by the study's rule, then runs each `INSERT` of the pass once per slice, in month order and part order, with that month's `created_at` range and `cityHash64(id) % N = k` in each `WHERE` and `IN` subquery; the SQL files take the range, N and k as named parameters. A restart after a crash starts the pass again from its first slice (the working tables are emptied first, as in #1994). Hostile, race and restricted cases: a day with rows in the overflow partitions `0` and `1`; a sighting whose month got a new row after the months were read (the late row has a later `ins`); a slice above the limit (the step fails alone with code 241, `state = 'failed'`). Out of scope: the slices of `overlap` (#698).

**Acceptance**
- [ ] `day_job::pass_slices_equal_whole`: on a fixture day with rows in 3 months and both overflow partitions, with N = 1 and N = 4, the working tables equal those of one statement over the day, by the test's own SQL, also after a kill after the second slice and a run again (fault injection)
- [ ] `day_job::pass_one_insert_per_slice`: `system.query_log` shows one `INSERT` per slice per working table
- [ ] `day_job::slice_fits_limit`: with `max_memory_usage` set by the test below the memory of one month of a 2-month day, the pass with N = 4 passes and one statement per month fails with code 241
