Title: Each list read of the query core walks its created_at range in slices inside the budget, so the newest page of a large kind is never refused
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #683

**Goal.** Each newest-first path reads its `created_at` range in slices whose estimates fit the budget, so the newest page of a kind, an author or a tag value comes back at any size, and no request reads more than its budget.

**Context.** `docs/spec/api.md#read-paths` ("Slices"), `#budget`, `#counts` (a count is not sliced). `DECISIONS.md`, the row "A list read of the query core walks its key range in slices": the engine refuses a `LIMIT` read and its `EXPLAIN ESTIMATE` on a range over `max_rows_to_read` (code 158, measured). PR #2224 (#683) estimates the whole range of a locator first (`crates/query/src/walk.rs`: `located`, `direct`, `on_relay`), so `{"kinds": [1]}` is refused past 200 M `by_time` rows of the kind for `reader`, 20 M for `reader_public` (finding line "load at full density" on #2122).

**Design.** One slicer in `walk.rs` that each newest-first path calls with a `created_at` bound: the rest, else the next slice; it adds the estimate of each read to the spent rows and sends the rest of the budget with each read as hard limits. The cursor and the page order stay. Hostile, race and restricted cases: thousands of events of one `created_at` (refused); an event dated after the request (first page); `since` above `until` (empty page). Out of scope: the window path (#v04-serve-window-path), the arrival walk (#v04-serve-arrival-slices).

**Acceptance**
- [ ] `slices::latest_of_large_kind`: with 50,000 events of one author, kind 1 and tag `t` over 10 h and a budget of 10,000 rows, `{"kinds": [1]}` gives the newest 100, equal to the direct query over `events`; each read in `system.query_log` has a `created_at` bound and the rest of the budget in its settings, estimates adding up to at most the budget
- [ ] `slices::paths_equal_direct`: on that fixture and budget, `events_key`, `by_author`, `tags`, `by_time` and `relay_sightings` give their first three pages at page sizes 1, 5 and 500, each equal to the direct query, no id twice
- [ ] `slices::future_and_crowded_second`: an event dated one hour after the request is first on its page; 5,000 events of one `created_at` with a budget of 1,000 give `422 query-too-broad` with the estimate of the one-second slice, and no read in `system.query_log`
- [ ] `budget_refuses_before_running` passes by the rule of slices: a refused request ran estimates only, and its problem carries the budget, the estimate of the slice that did not fit and the fields to add
