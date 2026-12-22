Title: author_volume_month counts the authors and their events per kind, NIP, family and month, with the events of the most active authors, equal to its direct query
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1995, v04-schema-catalogue

**Goal.** The monthly runner fills `author_volume_month` for a month in two steps, so "how many people wrote a note", "how many did nothing else" and "what share of the events comes from the most active keys" are rows of a table.

**Context.** `docs/spec/statistics.md#author-volume-month` (both statements, the rules, the measured cost: 4.7 s and under 0.6 GiB for the month 2026-03 of the test corpus), `#monthly` (the re-run rule, the partition replace, the kept months), `docs/spec/data.md#kind-registry`. The runner: #1995.

**Design.** `crates/jobs/sql/author_month_work.sql` (step 1: the month in the order of the `events` key, kind 1059 left out, one row per author and kind) and `author_volume_month.sql` (step 2, from the working table, with the three arrays of `kinds` as parameters). The working table is truncated at the start of a run with the drop settings. A month above K events is read in ranges of `kind`. The table joins the monthly runner as one more table of a run, after `overlap`. A release whose `kinds` rows moved a kind makes the months with events of that kind (`kind_day`) due, whatever their last run: the runner compares the fingerprint of `kinds` that it stored with the last run. Ordinary edges: a month with no author, an author with one event, an event stored twice before a merge (counted once), more than 1,000 authors of a group. Out of scope: the view, a rebuild beyond "the runner runs every month".

**Acceptance**
- [ ] `author_volume_month_equals_direct`: the fixture of `docs/spec/statistics.md#claim-tests`; every row of the table equals a direct query on `events`, for the scopes `kind`, `nip`, `family` and `all`
- [ ] `author_volume::one_author_per_group`: an author with events of two kinds of one family counts once in the family and once in `all`, and is in `in_no_other` of the family and of no kind
- [ ] `author_volume::top_holds_the_largest`: with 1,001 authors of one kind, `top` holds the 1,000 largest counts in descending order and the view gives `top10` as the sum of the first ten
- [ ] `author_volume::month_replaced`: a second run of the month after one more event of an author replaces the month: no row of the first run stays
- [ ] `author_volume::moved_kind_reruns`: after `kinds` moves one kind to another family, the months with events of that kind are due and their rows show the new family; a month without that kind is not due
