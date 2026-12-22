Title: An anonymous reader gets the withheld kinds only as counts over all relays for ended days and months, and "listed for the operator only" in place of the rest
Type: Feature
Labels: blocked, critical
Milestone: v0.6
Lane: web
Depends on: #810, #811, #812, #815, #791, v06-web-kinds

**Goal.** In `public` mode an anonymous reader gets no list of the events of a withheld kind and no number of them per relay or per key; their counts over all collected relays stay, for ended days and months; a token holder sees all.

**Context.** `docs/spec/web.md#withheld`: the rule (`DECISIONS.md`, "In `public` mode an anonymous reader …"), what follows per page, the words: "listed for the operator only" (`token_required`), "withheld kinds left out" (`withheld_kinds`).

**Open before claim.** `docs/spec/api.md#access` has no row of this rule, and no issue builds it in the query core: the API plan (#2292) adds both. Then the planner adds it to `Depends on` and removes the label.

**Design.** The query core applies the rule; a page turns `token_required` and `withheld_kinds` of an answer into the words and filters nothing by itself. Out of scope: the rule in the core.

**Acceptance**
- [ ] `web::withheld_count_limits`: on a fixture with kind 4 events of author A on three collected relays, an anonymous view of `/stats/events?kinds=4` has the count of an ended day and month, equal to the test's own SQL. One relay: a relay page, the relay list and "where it is held" of `/kinds/4` hold no number of kind 4, and a relay's events seen equal its count without kind 4. The running day: a day after `cut.as_of` has no kind 4 item, and its total over kinds leaves kind 4 out. Two collected relays: `/kinds/4` prints the words, no count. A key: `/events?authors=A&kinds=4` prints the words, no count.
- [ ] `web::withheld_event_list`: an anonymous view of `/events?kinds=4&month=M` (M ended) has no row, the words and the count; `/events?kinds=1,4` lists the kind 1 events and the words for kind 4, never an empty page; with a session both list the rows.
- [ ] `web::withheld_author_page`: an anonymous view of A (kinds 4 and 1) has the one line of the withheld kinds, no kind 4 row, and each number and date as for the same record without kind 4; a key with kind 4 events only is not found, also through `/go`; with a session all are there.
- [ ] `web::withheld_event_by_id`: an anonymous view of a kind 30078 event by its id has its metadata and the words, no content, tag, signature, number of versions or link to another version; by its coordinate `401` with the words, stored or not; with a session every stored field.
