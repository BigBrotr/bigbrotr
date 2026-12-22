Title: author_cohort and author_dist are computed whole at each month end: cohorts, new, stayed, returned and left authors, active days, and the distributions over the authors
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1995, #695, v04-schema-questions

**Goal.** On the first closed day after a month ends, the monthly runner computes two whole tables in chunks and puts each in place with one exchange: what the authors of each month did before and after it, and how events, kinds, lifetime and relays are spread over all authors.

**Context.** `docs/spec/statistics.md#author-cohort`, `#author-dist` (the statements, the classes, the metrics of v0.4), `#monthly-whole` (when they run), `#in-place`. Inputs: `author_day`, `author_kind`, `author_relay` (#695).

**Design.** `crates/jobs/sql/author_cohort.sql` (one chunk: `cityHash64(pk8) % C = c`; C from the keys of `author_day` and the jobs memory) and `author_dist.sql` with `author_dist_relays.sql` (256 chunks by the first byte of the key, in key order). Each run makes `<table>_next` new, fills it chunk by chunk on the go-ahead, then exchanges; a run that stops starts again from its first chunk. The checkpoint is the job row `whole:<table>` with the month end that it served. Only months that ended before the run have cohort rows. Ordinary edges: an author with a day before 2020 (its first month is its first month from 2020), an installation with one month (no `left` row), an author seen on no relay (no `seen_on_relays` row). Out of scope: the graph metrics (#v10-data-author-dist-graph), the views.

**Acceptance**
- [ ] `author_cohort_equals_direct`: the fixture of `docs/spec/statistics.md#claim-tests`; every cell equals a direct query on `events`, and for each ended month `new` + `stayed` + `returned` equals the month row of `active_authors`
- [ ] `author_cohort::chunks_sum`: the run with C = 3 gives, through the sum of the chunk rows, the cells of the run with C = 1
- [ ] `author_dist_equals_direct`: a fixture with an author of one event, an author of three kinds over two years, an author with one event of 2026 and one at `created_at` 2^64 − 1 (`lifetime` 64, and the table is built), a key with kind 1059 events only and an author on two relays with a kind 1059 event on a third (`seen_on_relays` 2); each metric equals a direct query, the sum of `events` over `b` equals the authors, and `gift_wrap_keys` is 1
- [ ] `monthly::whole_tables_at_month_end`: with a test clock, both tables run on the first closed day after a month ends and not on the day after; before the first run a reader finds no row, and during a run the rows of the run before
