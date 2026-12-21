Title: The day pass fills its working tables one created_at month at a time, so a backfill day fits the memory limit of a job statement
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1994, v04-study-day-pass-memory

**Goal.** The day pass of each insert day fills `day_pairs`, `day_events` and `day_new` one `created_at` month at a time, as `docs/spec/statistics.md#day-slices` says, so that a backfill day that touches every month runs within the memory limit of a job statement and the statistics never stop on it.

**Context.** `docs/spec/statistics.md#day-job` (the three `INSERT`s of the pass) and `#day-slices` (one month at a time; exact because all sightings of an event share `created_at`); the `DECISIONS.md` row "The day pass fills its working tables one `created_at` month at a time". The study #v04-study-day-pass-memory measures the slices at `memory = "11GB"` and `"6GB"`; when its row cuts a month again (its option C), this issue builds that cut too. The memory limit of a job statement: `docs/spec/flow.md#jobs-limits` (#v03-schema-jobs-workload). The pass and its restart: #1994 (`jobs::stats::day::pass`). The risk review of 2026-12-21, risk 5.

**Design.** `jobs::stats::day::pass` reads the months of the day once (`SELECT DISTINCT mon(created_at)` of the rows with `ins = d` in `sightings` and `events`), then runs each `INSERT` of the pass once per month, in month order, with that month's `created_at` range in each `WHERE` and `IN` subquery; the SQL files take the range as named parameters. A restart after a crash starts the pass again from its first month (the working tables are emptied first, as in #1994). Hostile, race and restricted cases: a day with rows in the overflow partitions `0` and `1`; a sighting whose month got a new row after the months were read (the late row has a later `ins`); a month slice above the limit (the step fails alone with code 241, `state = 'failed'`). Out of scope: the slices of `overlap` (#698).

**Acceptance**
- [ ] `day_job::pass_slices_equal_whole`: on a fixture day with rows in 3 months and both overflow partitions, the working tables equal those of one statement over the day, by the test's own SQL, also after a kill after the second month and a run again (fault injection)
- [ ] `day_job::pass_one_insert_per_month`: `system.query_log` shows one `INSERT` per month per working table
- [ ] `day_job::slice_fits_limit`: with `max_memory_usage` set by the test below the memory of the whole pass, the sliced pass of a 12-month day passes and one statement over the day fails with code 241
