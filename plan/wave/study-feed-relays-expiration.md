Title: Study: do the NIP-66 feed relays drop a 30166 for its `expiration` or for its key
Type: Task
Milestone: v1.0
Depends on: #1063

**Goal.** One `DECISIONS.md` row says why `relaypag.es` and `relay.nostr.watch` did not keep the events of a new key, whether the 30166 keeps its `expiration`, and whether the deliverer reads back.

**Context.** `docs/spec/nip66.md#size`, `#expiration`, `#open`; the row "NIP-66 feed relays" of `DECISIONS.md`. In #1063 each relay served the first 30166 within 20 s and not 59 minutes later. Every event of that key carried `expiration`; no other 30166 on the two relays or in the test corpus does. Both relays keep the single 30166 of keys with no 10166.

Options:
- A: the form and the delivery stay.
- B: the deliverer reads back one own event per publish relay and day, by id, T after its `OK true`; `config check` and `status` name a relay that did not keep it.
- C: the 30166 carries no `expiration`, as that of every other monitor.

**Design.** A step `keep` of the kept probe `gates/nip66-readers/run` (lane `gates`, its own PR). The `tools/longrun` job `nip66-feed` runs it, about 2.5 h, with a new DIR, at the pace of the row "A probe of live relays". Two new keys, kept in memory, send at the same time, to these two relays only:

1. Key E: its 10166, and 1 minute later one 30166 of the size of example 1, each with `expiration` after 3 h. Key P: the same with no `expiration`.
2. A send waits 60 s for its `OK`.
3. One `REQ` per relay for the four ids, on a new connection, 1, 5, 15, 30, 60 and 120 minutes after the 30166, with its end (`EOSE`, `CLOSED`); no answer is `fault`.
4. At the end, also after a failure: one kind 5 per key, at most 3 times until `OK true`; then a `REQ` by author.

Output: `accepted`, `served` at each read, `left N`. An event of key P that a relay keeps after the kind 5 stays there. Depth: `scale` medium; no literature.

Threshold, on the 30166 at 60 minutes: C when both relays serve that of key P and neither that of key E. B when neither serves either; T is twice the time of the first read without the event. Else A.

Out of scope: an older key; AUTH; the upstream conversation.

**Acceptance**
- [ ] A comment of at most one page and a draft PR "Plan decision: NIP-66 feed relays and expiration" with the `DECISIONS.md` row
