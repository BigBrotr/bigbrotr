Title: The day pass computes the facets of each new event from the tags it reads once, reads content for six kinds only, and fills day_tags per key and day
Type: Feature
Labels: critical
Milestone: v0.8
Lane: data
Depends on: #1994, v08-schema-facets

**Goal.** The pass gives every new event its facets in the statement that fills `day_new`, and one more statement per slice fills `day_tags`, so no step reads `events` again for a tag and the content of other kinds is never read.

**Context.** `docs/spec/statistics.md#day-tags` (the table of facets, the expressions `{facets}` and `{content_facets}`, the content kinds 0, 1, 7, 42, 1111 and 30023, `day_tags`), `#day-job` (the statement of `day_new`, sent twice per slice with `{kind_set}`). Measured for one test corpus day: 7 to 23 s more for the fill, 8.4 s for `day_tags`, 13.0 M rows in about 110 MiB.

**Design.** The pass file of `day_new` takes the two expressions and the kind set as parameters; before this issue it wrote `[]`. The job sends it for the content kinds, then for the others, each on the go-ahead, then `day_tags.sql` for the slice. A rebuild fills both the same way, for the tables whose step file names `day_tags` or `facets`. An event stored at `meta` has no facet; a `lean` event has the tag facets and no content facet. Ordinary edges: a tag with one element, a tag name of 200 bytes (cut at 32), a `t` value in upper case, two `client` tags (the first), an `imeta` tag with two `url` entries on one host (one value), a `p` tag that is not 64 hex characters, a self-reaction (no `reacted` value), an event with 5,000 tags. Out of scope: the steps that read the facets (#v08-data-facet-steps, #880).

**Acceptance**
- [ ] `pass::facets_of_each_event`: on a fixture with one event per row of the table of `#day-tags` and per edge above, `day_new.facets` equals the values written by hand, for the day job and for a rebuild of the month
- [ ] `pass::content_only_for_content_kinds`: the statement of the other kinds names no `content` column, a kind 30078 event whose content holds an `nsec1` string has no `nsec` value, and a kind 1 event stored at `lean` has none
- [ ] `pass::day_tags_per_key_and_day`: a key with 3 events of one day and kind that carry the same hashtag gives one row with `n` = 3; the facets `reacted` and `reported` give no row
- [ ] `pass::day_tags_slices_add_up`: the day in two slices that cut one created day gives, summed by the key, the rows of the day in one slice
