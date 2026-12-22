Title: An anonymous reader gets the counts of encrypted kinds and no list of such events on any page
Type: Feature
Labels: blocked
Milestone: v0.6
Lane: web
Depends on: #812, #815, #791

**Goal.** In `public` mode no page lists the events of an encrypted kind for an anonymous reader and none shows them per author, while their counts stay; a token holder sees all.

**Context.** Blocked until `docs/spec/api.md#access` has the row of this rule and its issue exists: the planner adds it to `Depends on` and removes the label. The decision: `DECISIONS.md`, "In `public` mode an anonymous reader gets the counts of the encrypted kinds". `docs/spec/web.md#encrypted`: the event list answers a filter that selects an encrypted kind with "not listed for an anonymous reader" and the count of the filter; the author page prints the count of each encrypted kind with no link, and "Latest events" holds none of them; the kind page of an encrypted kind has no list of events; one such event opened by its id follows the row of `docs/spec/api.md#access`. `docs/spec/web.md#states` (the row "Encrypted kind, anonymous reader"). `docs/spec/README.md#vocabulary` (the encrypted kinds). The pages: #812, #815; the access modes: #791.

**Design.** The pages print what the documents give: the rule is enforced in the query core, and the page turns the `missing` word or the problem of the answer into the words of the specification. No page filters rows by itself. Out of scope: the rule in the core and on the relay interface.

**Acceptance**
- [ ] `web::encrypted_event_list`: an anonymous request for `/events?kinds=4` in `public` mode gets no row and the words "not listed for an anonymous reader" with the count; the same request with a session gets the rows.
- [ ] `web::encrypted_author_page`: for an author with kind 4 and kind 1 events an anonymous view shows the count of kind 4 with no link and no kind 4 row in "Latest events"; with a session both are there.
- [ ] `web::encrypted_mixed_filter`: `/events?kinds=1,4` from an anonymous request lists the kind 1 events and says that kind 4 is not listed, never an empty page.
