Title: facet_month counts events by tag name, client, bridge, media host, report type, note type, reaction and key-shaped strings, and facet_day counts hashtags, clients, bridges and note types by day with their keys
Type: Feature
Labels: critical
Milestone: v0.8
Lane: data
Depends on: v08-data-pass-facets, v04-data-seen-day-facets, #1996

**Goal.** Two step files read `day_tags` and fill the tag and content facets of `facet_month` and the table `facet_day`, with the bound that keeps free text from filling a table.

**Context.** `docs/spec/statistics.md#day-tags` (the statement of the tag facets; "The bound of free text": the 1,000 values with the most keys and at least 3 keys, per insert day and month; the row `''` counts uses; the denominators are rows of the facet `level`), `#facet-day` (the statement; `keys` is 0 in the row `''`), `#level-raise`. Measured for one test corpus day: 1.1 to 1.7 s and 0.7 to 1.0 s, under 0.80 GB.

**Design.** `crates/jobs/sql/facet_month_tags.sql` and `facet_day.sql`, written for a range of insert days so the rebuild (#1996) runs them; both write into the `_next` of their table with the rows of #v04-data-seen-day-facets in one attach. The two bounds are parameters of the files (3 and 1,000; the tests set 2 and 2). The tables join the list of the level-raise rule (the value `facet_day` of `level_raise::Table`: #v08-schema-facets) and `facet_month` the roll-up list. Ordinary edges: a value used by 2 keys (the row `''`), a tie at the last kept place (the lower value), a closed facet (`note`: never bounded), a day with no tagged event (no row). Out of scope: the views, the documents.

**Acceptance**
- [ ] `facets_say_what_was_tagged`: the fixture of `docs/spec/statistics.md#claim-tests`; `facet_month` equals a direct query on `events` with the bound applied, for every facet
- [ ] `facet_day_equals_direct`: on the same fixture, `events` of each kept value and `keys` of each (value, insert day) row equal a direct query on `events`; one note with two left-out hashtags gives 2 uses and `keys` 0 in the row `''`
- [ ] `facets::free_text_bound`: with the bounds 2 and 2, of five client names of one insert day and month the two with the most keys are kept and the uses of the others are in the row `''`; the day job and a rebuild of the month keep the same two
- [ ] `facet_day_keys_per_insert_day`: a key whose notes of one day with one hashtag were stored on two insert days is in the `keys` of both rows; `events` adds up to the notes
- [ ] `level_raise::facet_tables_marked`: a raise of kind 30023 from `meta` marks both tables; a raise of kind 30078 from `lean` to `full` marks `facet_month` only
