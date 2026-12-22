Title: A sorted read of several key values takes the rest of its range when that is cheap, so quiet authors or tag values cost one statement and a refusal names fewer values
Type: Feature
Labels: critical
Milestone: v0.4
Lane: serve
Depends on: v04-serve-list-slices

**Goal.** A filter with several quiet authors, tag values or kinds gets its page in one or two statements, also with a small `limit` and a rare match on the bodies, and its refusal says to send fewer values.

**Context.** `docs/spec/api.md#read-paths`, "Slices": "The rest of the range of a sorted read", "More than one statement", "The refusal"; its `DECISIONS.md` row. A statement over several key values costs about one granule of each part for each value, whatever its slice, so slices alone end in `422` where `crates/query/src/walk.rs` (#683) answers today; its `fix` names "add kinds" for tag values, which cuts nothing.

**Design.** In the slicer of #v04-serve-list-slices. Beside each slice of a sorted read that fits with no halving, estimate the rest of the range, and take it as the slice when it costs at most twice the slice and a quarter of the budget. The first statement takes `limit` + 1 rows; each next one of a sorted read takes up to 500, cut to its first half, down to the rows the page still needs, while its bodies do not fit. A refused slice over several key values puts fewer values of that field in `fix` (`fewer authors`), in place of the fields to add. Hostile, race and restricted cases: 1,000 values (the filter's limit); values with many rows each (the hour is read, not the rest); a budget below one granule a value. Out of scope: the window (#v04-serve-window-path); another share for the rest (#2122).

Fixture Q: 10 authors of 8 events each over three years among 327,600 events of others; `by_author` in 8 parts; the tag `t` = `rare` on the oldest of the 80 events alone.

**Acceptance**
- [ ] `values::quiet_take_the_rest`: on Q with a budget of 340,000, `{"authors": [the 10]}` gives the 80 events, equal to the direct query, in at most two locator reads, inside the budget
- [ ] `values::refusal_names_fewer`: on Q with a budget of 200,000 the same filter gives `422 query-too-broad` whose `fix` holds `fewer authors` and no "add kinds"; each half of the authors gives its 40 events
- [ ] `values::rare_match_small_page`: on Q with a budget of 340,000, the 10 authors with that tag and `limit` 1, 5 and 20 give the one event, in two locator reads
- [ ] `slices::sorted_read_starts_with_an_hour` still passes: `kinds` 1 and 7 on F of #v04-serve-list-slices do not take the rest
