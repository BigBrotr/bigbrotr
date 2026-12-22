Title: maintain writes the headline values of each closed insert day once into headline_log, and no rebuild changes them
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data, app
Depends on: #1994, #2001, v04-schema-catalogue-views

**Goal.** After the job of an insert day ended for every statistics table, the headline values of that cut are kept as rows that stay, so a reader can see what was shown before and how a past period was revised.

**Context.** `docs/spec/statistics.md#headline-log` (the list of names, the periods, the rule), `docs/spec/data.md#small-record` (the table). The tables that keep only their last state cannot answer at an earlier cut (`docs/spec/statistics.md#reads`). The job table of maintain: #2001.

**Design.** `jobs::stats::headline`: one file `crates/jobs/sql/headline.sql`, one `SELECT` per name over the `bb.*` views, with the cut `{d}` and the periods computed from it; one `INSERT` per day through the bulk door. It runs for day *d* when every table of the day job has `done_ins ≥ d`, the oldest day first, and its checkpoint is the job row `headline`. A name whose table has no `derived` row yet, or is `rebuilding`, writes no row for that day and is not filled later: the log says what was shown. The app adds the job to the job table of maintain. Ordinary edges: the first day of an installation (no period before: one row), a month end (the month rows change period), a day with no event. Out of scope: the names of v0.5, the documents that read the log.

**Acceptance**
- [ ] `headline::rows_of_a_closed_day`: after the day job of day *d* on a fixture, each name of the v0.4 list has its rows for the last ended period and the one before, each value equal to the same read of its view at the cut, with the coverage of its period
- [ ] `headline::written_once`: a second run for day *d* writes no row, and the rows of *d* stay after the job of *d* + 1 changed the value of the same period (two rows of one name and period at two cuts)
- [ ] `headline::not_rebuilt`: a rebuild of `kind_day` and a `prune --before` of an old month leave every row of the log as it was
- [ ] `headline::no_table_no_row`: with `author_cohort` not built yet, its names have no row for the day and the other names have theirs; no value is 0 for a table that does not exist
