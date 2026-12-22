Title: author_volume_month counts the authors and their events per kind, NIP, family and month, with the events of the most active authors, equal to its direct query
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1995, v04-schema-questions

**Goal.** The monthly runner fills `author_volume_month` for a month in two steps, so "how many people wrote a note", "how many did nothing else" and "what share of the events comes from the most active keys" are rows of a table.

**Context.** `docs/spec/statistics.md#author-volume-month` (both statements; step 2 groups the authors once, in the order of the working table), `#author-volume-rerun` (the re-run rule of this table reads events), `#monthly` (the partition replace, the kept months), `docs/spec/data.md#kind-registry`, `#conventions` (`mon_date`). The runner: #1995.

**Design.** `crates/jobs/sql/author_month_work.sql` (step 1: the month in the order of the `events` key, kind 1059 left out) and `author_volume_month.sql` (step 2, with the three arrays of `kinds` as parameters). The working table is made new at the start and at the end of a run (`place::next`, `place::exchange`, then the drop of `author_month_work_next`: `docs/spec/statistics.md#working-new`), never truncated: the fill of a run whose client is gone writes on after a `TRUNCATE`. A month above K events is read in ranges of `kind`. `month` is a `Date` here, so the id of the partition that the job gives `place::replace_partition` is `YYYYMMDD`, the first day of the month, not `YYYYMM` (`docs/spec/statistics.md#month-replace`). A month is due again when its last run is at least 30 days old and `kind_day` shows 1% more events of the month: so the table is kept with provenance `off`. A release whose `kinds` rows moved a kind makes the months with events of that kind due. Ordinary edges: a month with no author, an event stored twice before a merge (counted once), the values 0 and 1 of `mon` (no row). Out of scope: the view; the document of the authors per kind (q-110): its issue is in the plan of the HTTP API (plan pull request #2292), not in this plan.

**Acceptance**
- [ ] `author_volume_month_equals_direct`: the fixture of `docs/spec/statistics.md#claim-tests`, with events at `created_at` 0, in 2019 and at 2^64 − 1; every row equals a direct query on `events` for the four scopes over the months 2020-01 to 2039-12, and the three events are in no row
- [ ] `author_volume::one_author_per_group`: an author with events of two kinds of one family counts once in the family and once in `all`, and is in `in_no_other` of the family and of no kind
- [ ] `author_volume::top_holds_the_largest`: with 1,001 authors of one kind, `top` holds the 1,000 largest counts in descending order
- [ ] `author_volume::reruns_on_events`: with provenance `off`, a month whose last run is 30 days old and that got 1% more events is due, and one with fewer is not; a run through `place::replace_partition` leaves the rows of the month in the table, and a second run replaces the month and no row of the first stays
- [ ] `author_volume::moved_kind_reruns`: after `kinds` moves one kind to another family, the months with events of that kind are due and their rows show the new family
