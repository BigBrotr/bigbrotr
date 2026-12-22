Title: seen_day counts what each insert day brought, and facet_month counts events by content size and by hour of the week, each equal to its direct query
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1994, v04-schema-catalogue

**Goal.** Two step files fill `seen_day` and the facets `size` and `hour` of `facet_month` from the working tables of each insert day, so a total of the installation is one small read and the size and the weekly rhythm of each kind are tables.

**Context.** `docs/spec/statistics.md#seen-day`, `#facet-month` (the SQL and the rules), `#replay` (both are `ReplacingMergeTree` with `ins` in the key), `#rebuild` step 4 (`seen_day` has no `created_at` in its key: its months go through `seen_day_part`). The day job, its order and the range form `{d1}`, `{d2}`: #1994. Measured for one test corpus day: 0.43 s and under 0.7 s.

**Design.** `crates/jobs/sql/seen_day.sql` and `facet_month.sql`, written for a range of insert days; both in the step list of the day job with no dependency on another table. `seen_day` reads `day_new` and `day_pairs`; the facets read `day_new` only. The rebuild runs the same files: `seen_day` in its list of tables with a `_part` table, `facet_month` month by month. One direct query per table in the tests, over `events`, `sightings` and `relays`, with no working table. Ordinary edges: an event with no content (`size` 0), an event dated 0 and one dated after 2106 (the day convention), a day with no new pair, an event re-added in a removed month (in no row). Out of scope: the tag facets (#v08-data-facet-steps), the roll-up.

**Acceptance**
- [ ] `stats::seen_day_equals_direct`: after the job over 3 insert days of a fixture with a late sighting of an old event, an alias address and an import pseudo relay, `events`, `bytes` and `pairs` of each day equal the direct counts, and their sums equal the sums of `kind_day` and `relay_day`
- [ ] `stats::facet_size_hour_equal_direct`: the same fixture; each cell of `size` and of `hour` equals the direct count, an event with empty content is in bucket `0`, and an event of Sunday 23:30 UTC is in hour 167
- [ ] `stats::facet_month_as_of`: the sum with `ins ≤ T` for the first of the 3 days gives the cells of that day alone
- [ ] `rebuild::seen_day_sums_months`: `maintain rebuild seen_day` on a fixture whose insert day wrote events of two months gives one row for that day with both months summed, and `maintain rebuild facet_month` gives the rows of the day job
