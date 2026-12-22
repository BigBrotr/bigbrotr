Title: Each list read of the query core walks its created_at range in slices inside the budget, so the newest page of a large kind is never refused
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: #683

**Goal.** Each newest-first path reads its `created_at` range in slices inside the budget, so the newest page of a kind, an author or a tag value comes back at any size.

**Context.** The rule: `docs/spec/api.md#read-paths` ("Slices"); its numbers: its `DECISIONS.md` row. PR #2224 (#683) estimates the whole range (`located`, `direct`, `on_relay`): `{"kinds": [1]}` is refused past 200 M `by_time` rows (#2122), and its `IN` of one key value makes the engine sort.

**Design.** One slicer in `walk.rs` for each newest-first path. Sorted reads (`events_key`; several kinds, authors or tag values) take the hour first, and the rest of the range when it costs at most twice the slice and a quarter of the budget. Cursor and page order stay. Hostile, race and restricted cases: thousands of events of one second; an event dated after the request; `since` above `until`. Out of scope: the window (#v04-serve-window-path), the arrival walk (#v04-serve-arrival-slices).

Fixture F: 50,000 events of one author, kind 1, tag `t`, over 10 h, each on 3 relays; one part a table.

**Acceptance**
- [ ] `slices::paths_equal_direct`: on F, `events_key`, `by_author`, `tags`, `by_time` with a budget of 20,000 (12,288 needed) and `relay_sightings` with 140,000 (114,224 needed of 150,000) give three pages at sizes 1, 5 and 500, each equal to the direct query over `events`, each request inside the budget
- [ ] `slices::bodies_keep_their_share`: 98,000 events of 20,000 authors over 10 h: the newest 100 pass a budget of 100,000 (9,936 locator, 60,112 body rows); 50,000 gives `422` with `lower limit` in `fix`
- [ ] `slices::key_order_reads_little`, `slices::sorted_read_starts_with_an_hour`: with the operator budget the newest 100 on F read at most 5,000 `by_time` rows for kind 1 (`system.query_log`: 1,872) and 10,000 rows for `kinds` 1 and 7 and for `authors` with `kinds`; an author with 20 events over three years takes one locator read
- [ ] `slices::quiet_values_take_the_rest`: 10 authors of 8 events each over three years among 327,600 events of others, `by_author` in 8 parts, budget 300,000: `{"authors": [the 10]}` gives the 80 events, equal to the direct query (121,936 rows needed)
- [ ] `slices::future_and_crowded_second`: an event dated one hour after the request is first on its page, with no `until` and with one a year ahead; 5,000 events of one second with a budget of 1,000 give `422` with the estimate of that slice
- [ ] `budget_refuses_before_running` passes with a budget below one granule: only estimates ran
