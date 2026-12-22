Title: The home shows the change of each headline number, its series, and what changed
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #809, v06-web-chart-forms

**Goal.** Each tile of the home says how its number moved against the month before, and the home lists what changed, each a field of the summary document.

**Context.** Fields provisional. `docs/spec/web.md#home`: the first line under a value (the change on the month before with its value; no change against a running period; with `low_coverage` on either month the line names the value and has no percent), the series of 13 months, the second lines (the keys that wrote a note, the new keys), tiles 4 to 6, "What changed" (at most five sentences from the list of the document, each with its two values and one link; with none, "No change passed a threshold this week."), the events of the month by family. `docs/spec/web.md#conventions` (the form of a change). The home and its tiles: #809. The series and the ranked list: #v06-web-chart-forms.

**Open before claim.** `/v1/stats/summary` (q-108) has no issue: the statistics plan (#2285) plans it, with the source of each line of "What changed". The planner then adds the issue to `Depends on` and removes the label.

**Design.** The tile partial of #809 gains the change line and the series, each drawn only when its field exists; one partial for "What changed". The page computes no change: both values and the percent are fields. Out of scope: the document.

**Acceptance**
- [ ] `web::home_change_lines`: on a fixture with two complete months each change line equals the fields of the summary document, in the form `+4.0 % on 2027-04 (56.0 M)`.
- [ ] `web::home_change_low_coverage`: with `low_coverage` on either month the line holds the value of the month before and the words "low coverage", and no percent sign.
- [ ] `web::home_what_changed`: the sentences equal the list of the document in order, at most five, each with one link; with an empty list the page says "No change passed a threshold this week."
- [ ] `web::home_tiles_later`: on a fixture with their documents, each number of tiles 4, 5 and 6 equals its field, and the sentences of tile 4 say "were seen holding".
