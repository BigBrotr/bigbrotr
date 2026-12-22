Title: An anonymous reader gets the counts of the withheld kinds and "listed for the operator only" in place of every list of them
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #812, #815, #791

**Goal.** In `public` mode no page lists the events of a withheld kind for an anonymous reader and none shows them per author, while their counts stay; a token holder sees all.

**Context.** Blocked until `docs/spec/api.md#access` has the row of this rule and its issue exists: the planner adds it to `Depends on` and removes the label. The decision: `DECISIONS.md`, "In `public` mode an anonymous reader gets the counts of the withheld kinds". `docs/spec/web.md#withheld`: the withheld kinds are the encrypted and the restricted kinds together (14 kinds, `withheld_kinds`); where a list is held back the page says "listed for the operator only" (the `missing` word `token_required`); the event list draws no row of a withheld kind and keeps the rows of the other kinds of the filter; the author page prints the count of each withheld kind with no link, and "Latest events" holds none of them; the kind page of a withheld kind has no list of events; one such event opened by its id shows the marked form, without content, tags and signature. `docs/spec/web.md#states` (the row "Withheld kind, anonymous reader"). The pages: #812, #815; the access modes: #791.

**Design.** The pages print what the documents give: the rule is enforced in the query core, and a page turns the `missing` word of the answer into the words of the specification. No page filters rows by itself. Out of scope: the rule in the core and on the relay interface.

**Acceptance**
- [ ] `web::withheld_event_list`: an anonymous request for `/events?kinds=4` in `public` mode gets no row and the words "kind 4: listed for the operator only" with the count; the same request with a session gets the rows.
- [ ] `web::withheld_mixed_filter`: `/events?kinds=1,4` from an anonymous request lists the kind 1 events and says that kind 4 is listed for the operator only, never an empty page.
- [ ] `web::withheld_author_page`: for an author with kind 4 and kind 1 events an anonymous view shows the count of kind 4 with the words and no link, and no kind 4 row in "Latest events"; with a session both are there.
- [ ] `web::withheld_event_by_id`: an anonymous view of one kind 4 event by its id has its metadata and the words, and no content, tag or signature; with a session it has every stored field.
