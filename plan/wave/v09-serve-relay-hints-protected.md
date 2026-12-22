Title: The archive relay says with NIP-67 whether an answer is complete, serves no protected event to an anonymous reader, and counts and syncs the set that REQ serves
Type: Feature
Milestone: v0.9
Lane: serve
Depends on: #854, #858, #864, v06-serve-protected-public

**Goal.** A client knows when to page on, a public archive republishes no protected event, and `COUNT` and NIP-77 never name an event that `REQ` would not send.

**Context.** `docs/spec/api.md#archive-relay` (the rules "NIP-67", "Protected events (NIP-70)", "One set for `REQ`, `COUNT` and NIP-77"; `supported_nips` 67 and 70). NIP-67 is in the NIPs repository (read at `6de9d24`): `["EOSE", <sub>, ["finish"]]` or `["more"]`. The mark of a protected event is #v06-serve-protected-public. Found by the review of the network side (2026-12-22, P9 to P11).

**Design.** The relay asks the core for one item more than the `limit` of each filter: `more` when any filter has one, `finish` when none has; a `limit: 0` gives `finish`. For a connection with no token and no accepted AUTH in `public` mode, the servable set leaves out events with `marks.protected`, in `REQ`, in `Query::count` and in the record set of `NEG-OPEN`, with the rule of deleted events. `COUNT` and `NEG-OPEN` take the own events for a filter whose `authors` names a signing key, as `REQ` does (#855). Hostile, race and restricted cases: a second with more matching events than `max_limit` gives `more` at each page, and the test shows that NIP-77 reads it whole; a client that authenticates after a `REQ` gets protected events only on a new `REQ`. Out of scope: reading NIP-67 hints as a client in collect (a later row of `docs/spec/collect.md#req-walk`).

**Acceptance**
- [ ] `relay::eose_hint`: a filter with 3 matches and `limit` 5 ends `["EOSE", sub, ["finish"]]`; with `limit` 2 it ends `["more"]`; two filters, one cut, end `["more"]`
- [ ] `relay::protected_not_for_anonymous`: in `public` mode an event with `["-"]` is in no `REQ` answer, no `COUNT` and no NIP-77 set of an anonymous connection, and in each for a connection with a token; in `private` mode in each
- [ ] `relay::count_and_neg_equal_req`: on 100 filters of the fixture file, `COUNT` equals the number of events of a `REQ` read to its end, and the ids of a NIP-77 sync equal its ids; a filter by the identity key includes the own events in all three
- [ ] The NIP-11 document lists 67 and 70
