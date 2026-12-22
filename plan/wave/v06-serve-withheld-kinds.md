Title: An anonymous reader gets the counts of the withheld kinds, no list of them and no view of them per key
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve
Depends on: #791, #787, #701

**Goal.** A `public` installation gives no visitor "who wrote to whom, and when": the encrypted and the restricted kinds are counted for everyone and listed for a token only.

**Context.** `docs/spec/api.md#withheld` (the nine points and the two tests), `docs/spec/security.md#public-mode`, `docs/spec/README.md#vocabulary` (withheld kinds: 14). Today no rule names these kinds on a read surface: at `lean` the tags stay, so an anonymous reader lists kind 4 events by author or by `#p`.

**Design.** One function of the query core, `withheld(caller, filter)`, used by every read: for `Anonymous` it adds "kind not in the set" to a list, to a count that names a key and to the author document; it leaves a count by kind, relay and period as it is; it gives the marked form for a read by id and `token-required` for a read by a coordinate of a withheld kind, stored or not. Each such answer carries `withheld_kinds`, the kinds of the set that the filter could match, never the kinds that the key has; when every kind of the filter is withheld, `items` or `count` is `null` with the word `token_required`. `GET /v1` and `/v1/meta` hold `anonymous.withheld_kinds`. The set is a constant of `core::kinds`. Ordinary cases: a filter with no `kinds`; a key with only withheld events; the walk by arrival. Out of scope: the pages; the relay interface (v0.9); `export --public`.

**Acceptance**
- [ ] `access::public_withholds_kinds` (real engines): on a fixture with events of kind 4, 1059 and 30078 of one author, an anonymous request gets none in any list; the counts by kind hold them; the author document and a count with `authors` equal those of the record without the three; the read by id has no `content`, `tags` or `sig`; the read by coordinate is `401`, stored or not
- [ ] `access::public_never_lists_withheld`: for the anonymous caller, over every route of the router and 1,000 filters, no answer holds the id of an event of a withheld kind but for the read by that id; with a `read` token every one is there
- [ ] `access::withheld_marker_is_constant`: `withheld_kinds` of an answer is the same for a key with and without such events, and a filter of withheld kinds only gives `items` `null` with `token_required`
- [ ] `/v1/meta` and `GET /v1` hold `anonymous.withheld_kinds` equal to the set of `core::kinds`
