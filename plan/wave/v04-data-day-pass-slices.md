Title: The day pass fills its working tables one created_at month at a time, so a backfill day is not one statement over every month
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1994, #2123

**Goal.** The day pass of each insert day fills `day_pairs`, `day_events` and `day_new` one `created_at` month at a time (`docs/spec/statistics.md#day-slices`), so that the `IN` set of one statement holds the keys of one month, not of the day.

**Context.** `docs/spec/statistics.md#day-job` (the three `INSERT`s of the pass) and `#day-slices` (a month at a time; exact because all sightings of an event share `created_at`; why: a backfill day touches about 91 M keys, 4 to 7 GB as a hash set, against 1.83 GB at `"11GB"`); the `DECISIONS.md` row "The day pass fills its working tables in slices". The memory limit of a job statement: `docs/spec/flow.md#jobs-limits` (#v03-schema-jobs-workload). The pass: #1994 (`jobs::stats::day::pass`). Whether one month fits at `"6GB"` is measured in the harden phase on this pass (#v10-study-day-pass-memory); nothing here waits for it. Risk 5 of 2026-12-21. #2123 (the design of the statistics jobs) keeps or replaces this design.

**Design.** `jobs::stats::day::pass` reads the months of the day once (`SELECT DISTINCT mon(created_at)` of the rows with `ins = d` in `sightings` and `events`), then runs each `INSERT` of the pass once per month, in month order, with that month's `created_at` range in each `WHERE` and `IN` subquery and in the rows of `day_events` that `day_new` joins; the SQL files take the range as named parameters. A restart starts the pass again from its first month (the working tables are emptied first, #1994). Hostile, race and restricted cases: a day with rows in the overflow partitions `0` and `1`; a sighting whose month got a new row after the months were read (the late row has a later `ins`); a month above the limit (the pass fails with code 241 and the day is tried again at the next check, `docs/spec/statistics.md#day-slices`). Out of scope: a cut below the month, the slices of `overlap` (#698).

**Acceptance**
- [ ] `day_job::pass_slices_equal_whole`: on a fixture day with rows in 3 months and both overflow partitions, the working tables equal those of one statement over the day, by the test's own SQL
- [ ] `day_job::pass_one_insert_per_slice`: `system.query_log` shows one `INSERT` per month of the day per working table, and none for a month with no row of the day
- [ ] `day_job::steps_after_slices`: on the fixture day of box 1, the steps of #1994 run after the pass and each table holds the day once, by the test's own count

Harden-phase boxes: on #2120 (build first, 2026-12-21).
