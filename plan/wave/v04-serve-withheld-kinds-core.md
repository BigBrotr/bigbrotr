Title: The query core knows its caller: an anonymous reader gets no list and no view per key of the withheld kinds, and their counts only over all relays by ended periods
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve
Depends on: #685, #693, #700, #701, v04-core-statistics-document-names

**Goal.** No surface built on the query core can give a visitor "who wrote to whom, and when".

**Context.** `docs/spec/api.md#withheld` (points 1 to 6), `docs/spec/README.md#vocabulary`, `docs/spec/security.md#public-mode`. Today no read names these kinds: at `lean` the tags stay, so a reader lists kind 4 events by `#p`. `author_relay` holds no pair of a withheld kind (`docs/spec/statistics.md#author-relay`).

**Design.** Every read of `crates/query` takes a `Caller`: `Operator` or `Anonymous`. For `Anonymous`, one function serves every read: a list, a count that names a key and the author document get "kind not in the set" (`seen` and `expected` of `relay_list` among them); `not_found` and a cursor never name such an event; a key with only such events is `not-found`; a read by id gives the marked form with `versions` `null`; by a coordinate of a withheld kind it is `token-required`, stored or not. A count of a withheld kind is read from `kind_day` at its last closed insert day, for ended UTC days and months over all relays, and never else (point 1). Each such answer has `withheld_kinds`, the kinds that the filter could match. `MissingWord::TokenRequired`. The set is a constant of `core::kinds`. The CLI is `Operator`. Ordinary cases: a filter with no `kinds`. Out of scope: HTTP, the cost of a read, the totals of one relay (#v06-serve-withheld-kinds).

**Acceptance**
- [ ] `access::public_withholds_kinds` (real engines): on a fixture with events of kind 4, 1059, 30078 and 1234 of one author, `Anonymous` gets none in any list; the author document and a count with `authors` equal those of the record without the four; a key with only such events is `not-found`; the read by id has no `content`, `tags`, `sig` or `versions`; by coordinate it is `token-required`, stored or not
- [ ] `access::public_never_lists_withheld`: for `Anonymous`, over every read of the core and a table of filters, no item, no `not_found` and no cursor names such an event, but for the read by its id; for `Operator` all are there
- [ ] `access::withheld_counts_whole_ended_periods` (real engines): kind 4 by an ended day and month equals the test's own SQL; one hour, the running day, `relay` and a key give no number; with two collected relays none is given
- [ ] `access::withheld_marker_is_constant`: `withheld_kinds` is the same for a key with and without such events, and a filter of withheld kinds only gives `items` `null` with `token_required`
