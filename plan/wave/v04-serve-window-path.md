Title: A filter with only since and until, or with no field, reads by_time on its window, so every kind of a time window comes back newest first
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: v04-serve-list-slices

**Goal.** The last row of the read paths answers: `{"since": a, "until": b}` and `{}` give the events of every kind newest first through `by_time` on the window, inside the budget, so the box `plan::paths_equal_direct` of #683 holds on every row.

**Context.** `docs/spec/api.md#read-paths`, the row "only `since` / `until`, or no field" (`by_time` on the `created_at` window alone, no kind condition; the measured cost) and "Slices". `DECISIONS.md`, the row "A filter with only `since` and `until`, or with no field, reads `by_time` on its window alone": the kinds of `kind_day` would leave out the insert days that the day job has not done, and the path would wait for the statistics jobs (#1989, #1994). PR #2224 (#683) answers such a filter `422 query-too-broad` with no estimate (`crates/query/src/walk.rs`, `refused`) and leaves `plan::paths_equal_direct` open for this row; its finding line on #2122 is placed here.

**Design.** `Plan::Window` reads `by_time` with the `created_at` bound of each slice and no `kind` condition, `ORDER BY created_at DESC, id8` (not the key order: the engine sorts the rows of the slice, bounded by its estimate), then the bodies on the key of `events` as the `by_time` path does; the plan name stays `by_time`. Hostile, race and restricted cases: a kind stored in the last epoch, with no job of the day run (first page); 300 kinds of one event each in one window (one page); a window whose newest second passes the budget (`422` with "add kinds" in `fix`). Out of scope: `kind_day`, counts of a window.

**Acceptance**
- [ ] `plan::paths_equal_direct` passes with the window row: `{"since": a, "until": b}` and `{}` on a fixture of 3 kinds give their pages at page sizes 1, 5 and 500, each equal to the direct query over `events` (`created_at` DESC, id ASC), with `plan` `by_time`
- [ ] `window::no_kind_condition`: the locator reads of a window in `system.query_log` hold no `kind` condition, and an event of a kind that no other row has, stored in the last epoch with no job of the day run, is on the first page
- [ ] `window::sliced_inside_budget`: 3 kinds of 20,000 events each over 10 h with a budget of 20,000 rows give the newest 100 of the window, equal to the direct query, the estimates adding up to at most 20,000; 5,000 events in one second with a budget of 1,000 give `422 query-too-broad` whose `fix` holds "add kinds"
