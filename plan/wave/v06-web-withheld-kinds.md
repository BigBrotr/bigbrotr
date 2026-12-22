Title: An anonymous reader gets the counts of the withheld kinds and "listed for the operator only" in place of every list of them
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #812, #815, #791

**Goal.** In `public` mode no page lists the events of a withheld kind for an anonymous reader and none shows them per author, while their counts stay; a token holder sees all.

**Context.** The decision: `DECISIONS.md`, "In `public` mode an anonymous reader …". `docs/spec/web.md#withheld`: the withheld kinds (14, `anonymous.withheld_kinds` of `/v1/meta`); where a list is held back the page says "listed for the operator only" (the `missing` word `token_required`); the event list draws no row of a withheld kind, keeps the rows of the other kinds, and gives a count of such a kind only when the filter has no `ids`, `authors`, `coordinates` or tag; the author page names each withheld kind with the words, with no count and no link, and its totals and months leave these kinds out and say so; a deletion target of a withheld kind is not named or linked; one such event opened by its id shows the marked form.

**Open before claim.** `docs/spec/api.md#access` has no row of this rule, and no issue builds it in the query core: the API plan (#2291, #2292) adds both. The planner then adds the issue to `Depends on` and removes the label.

**Design.** The pages print what the documents give: the rule is enforced in the query core, and a page turns the `missing` word of the answer into the words of the specification. No page filters rows by itself. Out of scope: the rule in the core and on the relay interface.

**Acceptance**
- [ ] `web::withheld_event_list`: an anonymous request for `/events?kinds=4` in `public` mode gets no row and "kind 4: listed for the operator only" with the count; `/events?authors=A&kinds=4` gets the words and no count; with a session both get the rows.
- [ ] `web::withheld_mixed_filter`: `/events?kinds=1,4` from an anonymous request lists the kind 1 events and the words for kind 4, never an empty page.
- [ ] `web::withheld_author_page`: for an author with kind 4 and kind 1 events an anonymous view names kind 4 with the words, with no count and no link, has no kind 4 row in "Latest events", and its totals and months count the kind 1 events only and say so; with a session all are there.
- [ ] `web::withheld_event_by_id`: an anonymous view of one kind 4 event by its id has its metadata and the words, no content, tag or signature; with a session every stored field.
