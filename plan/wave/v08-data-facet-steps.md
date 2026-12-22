Title: facet_month counts events by tag name, client, bridge, media host, report type, note type, reaction and key-shaped strings, and facet_day counts hashtags, clients, bridges and note types by day with their keys
Type: Feature
Labels: critical
Milestone: v0.8
Lane: data
Depends on: v08-data-pass-facets, v04-data-seen-day-facets

**Goal.** Two step files read `day_tags` and fill the tag and content facets of `facet_month` and the table `facet_day`, with the bound that keeps free text from filling a table.

**Context.** `docs/spec/statistics.md#day-tags` (the statement of the tag facets, "The bound of free text": at least 3 keys and the 1,000 values with the most keys, per insert day and month; the denominators), `#facet-day` (the statement, what `keys` counts), `#level-raise` (both tables are marked for any kind raised from `meta`; `facet_month` for a content kind raised from `lean` to `full`). Measured for one test corpus day: 1.1 to 1.7 s and 0.7 to 1.0 s, under 0.80 GB.

**Design.** `crates/jobs/sql/facet_month_tags.sql` and `facet_day.sql`, written for a range of insert days; both write into the `_next` of their table with the `size` and `hour` rows of #v04-data-seen-day-facets in one attach. The two bounds are parameters of the files (3 and 1,000; the tests set 2 and 2). The tables join the list of the level-raise rule and the roll-up list (`facet_month`). Ordinary edges: a value used by 2 keys (the row `''`), a tie at the last kept position (the lower value), a closed facet (`note`: never bounded), a day with no tagged event (no row). Out of scope: the views, the documents, a rebuild beyond the files of the day job.

**Acceptance**
- [ ] `facets_say_what_was_tagged`: the fixture of `docs/spec/statistics.md#claim-tests`; `facet_month` equals a direct query on `events` with the bound applied, for every facet
- [ ] `facets::free_text_bound`: with the bounds 2 and 2, of five client names of one insert day and month the two with the most keys are kept and the events of the others are in the row `''`; the day job and a rebuild of the month keep the same two
- [ ] `facet_day_keys_per_insert_day`: a key whose notes of one day with one hashtag were stored on two insert days is in the `keys` of both rows, and `events` adds up to the notes
- [ ] `facets::tag_denominator`: for a kind with 10 events, 4 at `meta`, the `tag` rows count only the 6 others, and the events with `expiration` are the row of that name
- [ ] `level_raise::facet_tables_marked`: a raise of kind 30023 from `meta` marks both tables; a raise of kind 1 from `lean` to `full` marks `facet_month` only; a raise of kind 30078 from `lean` to `full` marks neither
