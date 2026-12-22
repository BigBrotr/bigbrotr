Title: The day pass computes the facets of each new event from the tags it reads once, reads content for six kinds only, and fills day_tags per key and day
Type: Feature
Labels: critical
Milestone: v0.8
Lane: data
Depends on: #1994, #1996, v08-schema-facets

**Goal.** The pass gives every new event its facets in the statement that fills `day_new`, and one more statement per slice fills `day_tags`, so no step reads `events` again for a tag and the content of other kinds is never read.

**Context.** `docs/spec/statistics.md#day-tags` (the table of facets, the expressions `{facets}` and `{content_facets}`, the content kinds 0, 1, 7, 42, 1111 and 30023, `day_tags`), `#day-job` (the statement of `day_new`, sent twice per slice with the `Bool` parameter `{content}`).

**Design.** The pass file of `day_new` gains the two expressions as its text and one `Bool` parameter, `{content}`, which chooses the kinds and the content facets: a job file is one statement and only its values are parameters (`crates/jobs/src/stats/sql.rs`). Before this issue the file wrote `[]`. The job sends it with `true` for the content kinds, then with `false` for the others, each on the go-ahead, then `day_tags.sql` for the slice. `day_tags` is made new with the other working tables at the start of each day (`docs/spec/statistics.md#working-new`). A rebuild fills both the same way, for the tables whose step file names `day_tags` or `facets`. An event stored at `meta` has no facet; a `lean` event has the tag facets and no content facet. Ordinary edges: a tag with one element, a tag name of 200 characters (cut at 32 characters), a hashtag of nine 3-byte characters (whole), a kind 1059 event (no facet), a `t` value in upper case, two `client` tags (the first), an `imeta` tag with two `url` entries on one host (one value), a `p` tag that is not 64 hex characters, a self-reaction (no `reacted` value), an event with 5,000 tags. Out of scope: the steps that read the facets (#v08-data-facet-steps, #880).

**Acceptance**
- [ ] `pass::facets_of_each_event`: on a fixture with one event per row of the table of `#day-tags` and per edge above, `day_new.facets` equals the values written by hand, for the day job and for a rebuild of the month
- [ ] `pass::content_only_for_content_kinds`: the send for the other kinds reads no `content` column (`system.query_log`), a kind 30078 event whose content holds an `nsec1` string has no `nsec` value, and a kind 1 event stored at `lean` has none
- [ ] `pass::day_tags_per_key_and_day`: a key with 3 events of one day and kind that carry the same hashtag gives one row with `n` = 3; the facets `reacted` and `reported` give no row
- [ ] `pass::day_tags_slices_add_up`: the day in two slices that cut one created day gives, summed by the key, the rows of the day in one slice, with a note at the last second of the first slice in one row
