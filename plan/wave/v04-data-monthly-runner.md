Title: The monthly runner computes a month after it ends, again at +1% pairs, by one partition replace, and keeps a month whose source is gone
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: v04-data-day-steps

Replaces: #688

**Goal.** `jobs::stats::monthly` runs a monthly table's SQL for month M on the first closed day after M ends and again when the month's pairs grew by 1%, writes it by one partition replace, and never runs a month whose source was removed, so that every monthly table of v0.4 and later is exact and never loses a month it observed.

**Context.** `docs/spec/statistics.md#monthly` (after M ends; again at +1% pairs; the input counters), `#month-replace` (`<table>_next`, `REPLACE PARTITION`, `DROP PARTITION` for an empty month; test `month_replace_leaves_no_old_row`), `#month-kept` (a month removed from the record keeps its rows; `kept_months` names it; test `month_kept_after_source_removed`, a test of this runner). The monthly tables of v0.4 are `overlap`, `seen_only_here`, `replication_month` (#697 and #698 add their SQL); v0.8 adds more on this runner. The closed days and the day pass: #v04-data-day-steps.

**Design.** `jobs::stats::monthly::{due, run, all}`: `due` reads the input counter of each month against the count at its last run; `run` fills `<table>_next` for one month, replaces the partition, drops the partition of an empty month, and records the counter; `all` is the rebuild of a monthly table (`docs/spec/statistics.md#rebuild`: the monthly job for every month), which keeps each removed month, and which #v04-data-rebuild-run calls. The tests run the runner on a fixture monthly table whose SQL file is in the test's folder. Out of scope: the slices of at most 200 M sightings (#698), the SQL of each table, the note of a read (the query core).

**Acceptance**
- [ ] `day_job::monthly_due`: month M runs on the first closed day after it ends, not again at +0.9% pairs, again at +1%
- [ ] `month_replace_leaves_no_old_row`: a month computed twice, and a month that became empty, leave no row of the earlier run (`docs/spec/statistics.md#month-replace`)
- [ ] `month_kept_after_source_removed`: a computed month, then `prune --before` of it, then re-added rows past the threshold: `run` and `all` leave its rows byte-equal, and `kept_months` names it
- [ ] `monthly::killed_before_replace` (fault injection): the runner killed after `<table>_next` is filled and before the replace, then run again, gives the rows of one clean run
