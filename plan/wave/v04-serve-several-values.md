Title: A sorted read of several key values takes the rest of its range when that is cheap, so quiet authors or tag values cost one statement and a refusal names fewer values
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: v04-serve-list-slices

**Goal.** Several quiet key values get their page in a few statements, also with a rare match or a `relay` condition; a refusal names fewer values.

**Context.** `docs/spec/api.md#read-paths`, "Slices", from "The rest of the range of a sorted read" to "The refusal". Several key values cost one granule a value and part in each slice: slices alone end in `422` where `walk.rs` (#683) answers today.

**Design.** In the slicer of #v04-serve-list-slices. Beside a slice that fits unhalved, a sorted read takes the rest of its range when that costs at most twice the slice and a quarter of the budget. The first statement takes `limit` + 1 rows, each next one of a sorted read up to 500. A batch whose bodies, or their sightings for a `relay` condition, do not fit is cut to its first half, at a whole group, down to the rows the page still needs; the walk goes on after the last row it decided. A refused slice over several key values names fewer of them in `fix` (`fewer authors`). Hostile, race and restricted cases: 1,000 values; values of many rows each; a budget below one granule a value.

Fixture Q: 10 authors of 8 events each over three years among 327,600 events of others; `by_author` in 8 parts, the other tables in one part a month; the tag `t` = `rare` on the oldest of the 80 events alone. Fixture R: 200,000 kind 1 events of one month, 600 by one author; 8 sightings an event, one on relay R for half of the events; 2 parts a table.

**Acceptance**
- [ ] `values::quiet_take_the_rest`: on Q, budget 340,000, `{"authors": [the 10]}` gives the 80 events, equal to the direct query, in at most two locator reads, inside the budget
- [ ] `values::refusal_names_fewer`: on Q, budget 200,000, the same filter gives `422 query-too-broad` whose `fix` holds `fewer authors` and no "add kinds"; each half of the authors gives its 40 events
- [ ] `values::rare_match_small_page`: on Q, budget 340,000, the 10 authors with that tag and `limit` 1, 5 and 20 give the one event, in two locator reads; on R, budget 1,000,000, its author with `kinds` 1, `relay` R and `limit` 1 and 20 gives the page of the direct query
- [ ] `slices::sorted_read_starts_with_an_hour` still passes: `kinds` 1 and 7 on F of #v04-serve-list-slices do not take the rest
