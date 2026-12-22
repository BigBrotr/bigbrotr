Title: maintain writes the headline values of each closed insert day once into headline_log, only for the tables that stand at that day, and no rebuild changes them
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data, app
Depends on: #1994, #2001, v04-schema-questions-views

**Goal.** At the end of the job of an insert day, the headline values of that cut are kept as rows that stay, so a reader sees what was shown before and how a past period was revised; a value of another cut is never stored under the day.

**Context.** `docs/spec/statistics.md#headline-log` (the names, the periods, "When a row is written"), `docs/spec/data.md#small-record` (the table). Several tables keep only their last state, and no rebuild corrects a record table. The job table of maintain: #2001.

**Design.** `jobs::stats::headline`: one file `crates/jobs/sql/headline.sql`, one `SELECT` per name over the `bb.*` views with the cut `{d}`; one `INSERT` per day through the bulk door. It runs as the last step of the job of day *d*, before any table starts *d* + 1. A name is written only when each table that it reads stands at exactly *d*: `done_ins = d` for a table of the day job; for a monthly or whole table, its newest run that is due at *d* has ended. Else the name has no row for *d*, and no later run fills it. The app adds the step to the job table. Ordinary edges: the first day of an installation (no period before), a month end, a table in state `rebuilding` (no row for its names). Out of scope: `relays_answered` (#v05-data-relay-census-day); the document `/v1/stats/summary`, which reads this table: its issue is in the plan of the HTTP API (plan pull request #2292), not in this plan.

**Acceptance**
- [ ] `headline::rows_of_a_closed_day`: after the day job of day *d* on a fixture, each name of the v0.4 list has its rows for the last ended period and the one before, each equal to the same read of its view at the cut, with its coverage
- [ ] `headline::written_once`: a second run for day *d* writes no row, and the rows of *d* stay after the job of *d* + 1 changed the value of the same period (two cuts of one name and period)
- [ ] `headline::not_rebuilt`: a rebuild of `kind_day` and a `prune --before` of an old month leave every row of the log as it was
- [ ] `headline::no_table_no_row`: with `author_cohort` not built yet, its names have no row and the other names have theirs; when `active_authors` failed on *d* and caught up after the other tables passed *d* + 1, the names that read it have no row for *d* and for *d* + 1, and no row of the log holds a value of a later cut
