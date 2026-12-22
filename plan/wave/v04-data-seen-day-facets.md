Title: seen_day counts what each insert day brought per month, and facet_month counts events by content size, by hour of the week and by storage level, each equal to its direct query
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1994, #1996, v04-schema-questions

**Goal.** Two step files fill `seen_day` and the facets `size`, `hour` and `level` of `facet_month` from the working tables of each insert day, so a total of the installation is one small read that no rebuild lowers, and the size, the weekly rhythm and the stored level of each kind are tables.

**Context.** `docs/spec/statistics.md#seen-day`, `#facet-month` (the SQL and the rules), `#replay` (both are `ReplacingMergeTree` with `ins` in the key), `#rebuild` step 5 (the rows of a month removed as a whole are copied), `#level-raise` (every raise of a kind marks `facet_month`); `docs/spec/data.md#conventions` (`mon_date`: one `Date` for each overflow value of `mon`). The day job and the range form `{d1}`, `{d2}`: #1994; the rebuild: #1996.

**Design.** `crates/jobs/sql/seen_day.sql` and `facet_month.sql`, written for a range of insert days; both in the step list of the day job with no dependency on another table. `seen_day` reads `day_new` and `day_pairs`; the facets read `day_new` only. The rebuild runs the same files month by month and copies the removed months, as for `kind_day`. `facet_month` joins the tables of the level-raise rule, for every raise of a kind: from `meta` and from `lean` to `full` (step 1 of the rule). One direct query per table in the tests, over `events`, `sightings` and `relays`, with no working table. Ordinary edges: an event with no content (`size` 0), a `created_at` of 0 and one of 2^64 − 1 (the months `1970-01-01` and `2040-01-01`), an event re-added in a removed month (in no row). Out of scope: the tag facets (#v08-data-facet-steps), the roll-up.

**Acceptance**
- [ ] `stats::seen_day_equals_direct`: after the job over 3 insert days of a fixture with a late sighting of an old event, an alias address and an import pseudo relay, each (insert day, month) row equals the direct counts, and the sums equal the sums of `kind_day` and `relay_day`
- [ ] `stats::facet_size_hour_level_equal_direct`: the same fixture; each cell of the three facets equals the direct count, an event with empty content is in bucket `0`, an event of Sunday 23:30 UTC is in hour 167, and the `level` rows of a kind add up to its events
- [ ] `stats::facet_month_as_of`: the sum with `ins ≤ T` for the first of the 3 days gives the cells of that day alone
- [ ] `rebuild::seen_day_keeps_removed_months`: after `prune --before` removes a month and a rebuild of `seen_day`, the rows of that month are unchanged and the totals are those of before the prune; a rebuild of `facet_month` gives the rows of the day job
- [ ] `level_raise::facet_month_marked`: a `config_log` row that raises kind 1 from `lean` to `full` writes one `level_raise` row, for `facet_month`, in state `waiting`; a raise of kind 30023 from `meta` writes one for `facet_month` too
