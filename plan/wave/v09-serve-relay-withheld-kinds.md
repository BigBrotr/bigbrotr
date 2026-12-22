Title: The archive relay sends no event of a withheld kind to an anonymous connection, in REQ, COUNT and NEG-OPEN
Type: Feature
Labels: critical
Milestone: v0.9
Lane: serve
Depends on: #854, #864, v06-serve-withheld-kinds

**Goal.** The relay interface of a `public` installation gives a stranger no more than its HTTP API does.

**Context.** `docs/spec/api.md#withheld` (point 7: "The relay interface"), `#archive-relay` ("The rule of the withheld kinds comes first"; the protected events), `#access` (the fifth field of a line of the tokens file: the key that makes a relay connection a token reader). #854 and #864 build `REQ`, `COUNT` and NIP-77 with no word on these kinds: an anonymous `REQ` for kind 78 or 30078, which are stored `full` by default, by author would be served. The core holds the rule by the class of the caller (#v04-serve-withheld-kinds-core).

**Design.** A relay connection is `Anonymous` until it proves, by NIP-42, a key that a line of the tokens file names; then it is a reader with the scope and the quota of that token. For an anonymous connection `REQ`, `COUNT` and `NEG-OPEN` use one set, from the query core with the caller `Anonymous`: it holds no event of a withheld kind, so a `COUNT` counts what a `REQ` with the same filter would send. A filter whose kinds are all withheld gets `CLOSED` with the prefix `auth-required:`, before the rule of the level (`unsupported:`); an event of a withheld kind asked by its id is not sent. In `private` mode every connection must authenticate. Ordinary cases: a filter with no `kinds` (the other kinds are sent); a mixed list of kinds; a connection that authenticates in the middle of a subscription (the next `REQ` sees all). Out of scope: the live tail of new events (#854 applies the same set).

**Acceptance**
- [ ] `relay::req_holds_no_withheld_kind` (real engines): on a fixture with events of kind 1, 4, 78 and 30078 of one author, an anonymous `REQ` by author gets the kind 1 events only; a `REQ` for kinds 4 and 78 only gets `CLOSED auth-required:`; after NIP-42 with a key of the tokens file it gets all
- [ ] `relay::count_equals_req`: for a table of filters, an anonymous `COUNT` equals the number of events that the `REQ` of the same filter sends
- [ ] `relay::neg_open_set_equals_req`: the set that an anonymous `NEG-OPEN` reconciles holds no id of a withheld kind, and equals the ids of the `REQ`
- [ ] `relay::withheld_comes_before_level`: with kind 4 at `lean`, an anonymous `REQ` for kind 4 gets `auth-required:`, and an authenticated one `unsupported:`
