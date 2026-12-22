Title: The table expiration holds every stored event with an expiration tag, by the day on which it passes
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data
Depends on: v05-store-lowered-row, #1994, #1996

**Goal.** The day job finds the events that expire on a day with one key read, though no row about them comes in on that day.

**Context.** `docs/spec/statistics.md#expiration` (DDL and step), `docs/spec/statistics.md#day-job` (`day_new.exp`), `docs/spec/statistics.md#rebuild` (reads `events` only), `docs/spec/statistics.md#replay` (a set). Numbers: 0.27% of the events of bucket 00 have the tag, 70 B per row.

**Design.** The pass of #1994 already gives `day_new.exp`, `level` and `tags` from the row with the highest `ver`, so a lowered row counts as it is. `crates/jobs/sql/expiration.sql` is one step of the day job, run whatever `[collect] marked` says, with its `derived` row and its place in the rebuild. Hostile, race and restricted cases: `expiration` with a minus sign, a fraction, letters, an empty value or `0` (no row, and no mark `expired`); with a plus sign (the engine reads the number); above `UInt64` (no row); a day above `UInt32` (the last day); an event of a month that a prune removed and that came again (it gets its row). Out of scope: the step that lowers (#v05-data-marked-step).

**Acceptance**
- [ ] `stats::expiration_equals_direct`: over 5 insert days in 2 slices, with each case above, an event at `meta` and one stored twice, the table equals the direct query on `events`, and a rebuild equals the job
- [ ] `stats::day_new_reads_winner`: an event with a `full` row and a lowered `meta` row has `level` `meta` and two tags in `day_new`
- [ ] The step run twice for one day leaves the table equal, and `EXPLAIN` of the read of one day reads only the granules of its day
