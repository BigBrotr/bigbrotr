Title: /stats/summary shows the headline numbers month by month, as they were shown and as they are now
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #811

**Goal.** A reader who quoted a headline number of the home in one month can read it again later, also for a table that keeps only its last state.

**Context.** Blocked until the issue of `/v1/stats/summary` with its indicator log (q-108 of the statistics plan) exists: the planner adds it to `Depends on` and removes the label. Fields provisional. `docs/spec/web.md#stats-summary`: one row per headline number of the home, one column per month, the value as the home showed it at the end of that month and the value now; a small series per row; `format=csv`. `docs/spec/web.md#stats-index` (the page is a question of the theme "Size and growth"). `docs/spec/web.md#conventions` (the forms of a count and of a month; "now counts" for the same period at a later cut). The statistics template: #811.

**Design.** One template on the statistics layout; the page reads the one document and computes nothing. A month with `low_coverage` carries the words beside its value. Out of scope: the document and the log.

**Acceptance**
- [ ] `web::summary_rows_equal_log`: on a fixture with three closed months each cell holds the value of the log for its number and month, and the last column the value now.
- [ ] `web::summary_low_coverage`: a month flagged `low_coverage` has the words beside each of its values.
- [ ] `web::summary_csv`: `format=csv` gives one row per number and month with both values, and its numbers equal the page.
