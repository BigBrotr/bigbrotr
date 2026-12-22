Title: A slice of a statistics job that does not fit its memory is cut in two, down to one event
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1994, #1995

**Goal.** No day and no month stops the statistics of an installation because one slice needs more memory than a job has, whatever a stranger wrote into its events.

**Context.** `docs/spec/statistics.md#slice-cut` (the rule, the bounds of the blocks, the measured slices) and `#slices`; the `DECISIONS.md` row on the slices of the day pass; the review of PR #2464 and its box on #2120 (`day_job::real_day_at_the_smallest_memory`). Today `stats::run::slices` packs hours, minutes and seconds, `day::pass` and `monthly::run` send one statement per slice straight into the table that they fill, and an error of any code ends the fill. The limit comes with #2138; a test sets its own.

**Design.** One function of `crates/jobs/src/stats/run/` sends a statement of a slice for `pass`, for `monthly::run` and for the rebuild once #1996 is built: it makes `<table>_slice` new, sends the statement with the three settings, proves the lock, attaches; on code 241 it cuts the slice and does each half. `Slice` gains the range of ids, and each sliced file of `crates/jobs/sql/` its `{i}` and `{j}`. A monthly table attaches the partition of its month by its id. Hostile, race and restricted cases: many events with one `created_at`; a block written before the failure; a slice that one event alone overflows. Out of scope: the limit (#2138), K (#2001), the statements that read a whole working table.

**Acceptance**
- [ ] `run::slice_over_the_limit_is_cut`: with a limit of the test below the need of the day in one slice and above that of its parts, the three working tables equal those of the pass with no limit (the test's own checksum), and `system.query_log` shows the failed statement and parts that do not overlap
- [ ] `run::failed_slice_leaves_no_row`: a statement that fails after its first block: each row of the slice is in the table once
- [ ] `run::one_second_is_cut_by_id`: 5,000 events with one `created_at` over the limit give the rows of one slice; one event over the limit alone makes the fill fail with code 241
- [ ] `run::other_error_is_sent_once`: a statement that fails with another code is sent once, and the step is `failed`
- [ ] `monthly::cut_slices_equal_one`: a month whose slices were cut equals the month computed in one slice
- [ ] `layers::sliced_files_name_the_ids` (text check): fails on a planted file with `{b:UInt64}` and no `{j:…}`, passes without it
